use crate::types::{ChatMessage, MessageRole, ProviderKind, Session, SessionMeta, UsageStats};
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Append-only JSONL record so multi-device file sync (Syncthing, OneDrive, Git)
/// never corrupts a monolithic database.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionRecord {
    Header {
        id: String,
        title: String,
        workspace: String,
        created_at: DateTime<Utc>,
        active_provider: ProviderKind,
        active_model: Option<String>,
    },
    Message(ChatMessage),
    Switch {
        provider: ProviderKind,
        model: Option<String>,
        timestamp: DateTime<Utc>,
    },
    NativeSession {
        provider: ProviderKind,
        native_id: String,
        timestamp: DateTime<Utc>,
    },
    Title {
        title: String,
        timestamp: DateTime<Utc>,
    },
    Usage(UsageStats),
    Compact {
        summary: String,
        compacted_until: usize,
        timestamp: DateTime<Utc>,
    },
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub session_id: String,
    pub title: String,
    pub workspace: String,
    pub snippet: String,
    pub updated_at: DateTime<Utc>,
}

#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn create_session(&self, session: &Session) -> Result<()>;
    async fn append_record(&self, session_id: &str, record: &SessionRecord) -> Result<()>;
    async fn load_session(&self, session_id: &str) -> Result<Session>;
    async fn list_sessions(&self) -> Result<Vec<SessionMeta>>;
    async fn search_sessions(&self, query: &str) -> Result<Vec<SearchHit>>;
    fn root_dir(&self) -> &Path;
}

pub struct JsonlSessionStore {
    root: PathBuf,
}

impl JsonlSessionStore {
    pub fn new(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)
            .with_context(|| format!("failed to create session directory {}", root.display()))?;
        Ok(Self { root })
    }

    pub fn default_dir() -> PathBuf {
        if let Ok(env_dir) = std::env::var("CONDUIT_SESSIONS_DIR") {
            if !env_dir.trim().is_empty() {
                return PathBuf::from(env_dir);
            }
        }
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".conduit")
            .join("sessions")
    }

    fn session_path(&self, session_id: &str) -> PathBuf {
        self.root.join(format!("{session_id}.jsonl"))
    }

    fn parse_session_file(path: &Path) -> Result<Session> {
        let file = fs::File::open(path)
            .with_context(|| format!("failed to open session file {}", path.display()))?;
        let reader = BufReader::new(file);

        let mut session: Option<Session> = None;

        for line in reader.lines() {
            let line = line?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(record) = serde_json::from_str::<SessionRecord>(trimmed) else {
                continue;
            };

            match record {
                SessionRecord::Header {
                    id,
                    title,
                    workspace,
                    created_at,
                    active_provider,
                    active_model,
                } => {
                    session = Some(Session {
                        id,
                        title,
                        workspace,
                        created_at,
                        updated_at: created_at,
                        active_provider,
                        active_model,
                        messages: Vec::new(),
                        provider_sessions: Default::default(),
                        last_turn_provider: None,
                        usage: UsageStats::default(),
                        compacted_summary: None,
                        compacted_until: 0,
                    });
                }
                SessionRecord::Message(msg) => {
                    if let Some(s) = session.as_mut() {
                        s.updated_at = msg.timestamp;
                        if msg.role == MessageRole::Assistant {
                            if let Some(p) = msg.provider {
                                s.last_turn_provider = Some(p);
                            }
                        }
                        s.messages.push(msg);
                    }
                }
                SessionRecord::Switch {
                    provider,
                    model,
                    timestamp,
                } => {
                    if let Some(s) = session.as_mut() {
                        s.active_provider = provider;
                        s.active_model = model;
                        s.updated_at = timestamp;
                    }
                }
                SessionRecord::NativeSession {
                    provider,
                    native_id,
                    timestamp,
                } => {
                    if let Some(s) = session.as_mut() {
                        s.provider_sessions.insert(provider, native_id);
                        s.updated_at = timestamp;
                    }
                }
                SessionRecord::Title { title, timestamp } => {
                    if let Some(s) = session.as_mut() {
                        s.title = title;
                        s.updated_at = timestamp;
                    }
                }
                SessionRecord::Usage(u) => {
                    if let Some(s) = session.as_mut() {
                        s.usage.add(&u);
                    }
                }
                SessionRecord::Compact {
                    summary,
                    compacted_until,
                    timestamp,
                } => {
                    if let Some(s) = session.as_mut() {
                        s.compacted_summary = Some(summary);
                        s.compacted_until = compacted_until;
                        s.updated_at = timestamp;
                    }
                }
            }
        }

        session.context("session file missing header record")
    }
}

#[async_trait]
impl SessionStore for JsonlSessionStore {
    async fn create_session(&self, session: &Session) -> Result<()> {
        let header = SessionRecord::Header {
            id: session.id.clone(),
            title: session.title.clone(),
            workspace: session.workspace.clone(),
            created_at: session.created_at,
            active_provider: session.active_provider,
            active_model: session.active_model.clone(),
        };
        self.append_record(&session.id, &header).await
    }

    async fn append_record(&self, session_id: &str, record: &SessionRecord) -> Result<()> {
        let path = self.session_path(session_id);
        let line = serde_json::to_string(record)?;
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .with_context(|| format!("failed to open {} for append", path.display()))?;
            writeln!(file, "{line}")?;
            file.flush()?;
            Ok(())
        })
        .await??;
        Ok(())
    }

    async fn load_session(&self, session_id: &str) -> Result<Session> {
        let path = self.session_path(session_id);
        tokio::task::spawn_blocking(move || Self::parse_session_file(&path)).await?
    }

    async fn list_sessions(&self) -> Result<Vec<SessionMeta>> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<SessionMeta>> {
            let mut metas = Vec::new();
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                if let Ok(s) = Self::parse_session_file(&path) {
                    metas.push(SessionMeta {
                        id: s.id,
                        title: s.title,
                        workspace: s.workspace,
                        created_at: s.created_at,
                        updated_at: s.updated_at,
                        active_provider: s.active_provider,
                        active_model: s.active_model,
                        message_count: s.messages.len(),
                    });
                }
            }
            metas.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            Ok(metas)
        })
        .await?
    }

    async fn search_sessions(&self, query: &str) -> Result<Vec<SearchHit>> {
        let root = self.root.clone();
        let q = query.trim().to_lowercase();
        tokio::task::spawn_blocking(move || -> Result<Vec<SearchHit>> {
            let mut hits = Vec::new();
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Ok(s) = Self::parse_session_file(&path) else {
                    continue;
                };
                if q.is_empty() {
                    hits.push(SearchHit {
                        session_id: s.id,
                        title: s.title,
                        workspace: s.workspace,
                        snippet: format!("{} message(s)", s.messages.len()),
                        updated_at: s.updated_at,
                    });
                    continue;
                }
                if s.title.to_lowercase().contains(&q) {
                    hits.push(SearchHit {
                        session_id: s.id,
                        title: s.title,
                        workspace: s.workspace,
                        snippet: "Matched session title".to_string(),
                        updated_at: s.updated_at,
                    });
                    continue;
                }
                if let Some(msg) = s
                    .messages
                    .iter()
                    .find(|m| m.content.to_lowercase().contains(&q))
                {
                    let snippet: String = msg
                        .content
                        .replace('\n', " ")
                        .chars()
                        .take(90)
                        .collect();
                    hits.push(SearchHit {
                        session_id: s.id,
                        title: s.title,
                        workspace: s.workspace,
                        snippet,
                        updated_at: s.updated_at,
                    });
                }
            }
            hits.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            Ok(hits)
        })
        .await?
    }

    fn root_dir(&self) -> &Path {
        &self.root
    }
}

/// Optional git-backed sync helper if the user initializes their sessions directory as a git repo.
pub async fn git_sync_sessions(sessions_dir: &Path) -> Result<String> {
    if !sessions_dir.join(".git").exists() {
        return Ok(format!(
            "Sessions saved in {} (Syncthing/OneDrive ready; initialize git there for /sync push/pull)",
            sessions_dir.display()
        ));
    }

    let pull = Command::new("git")
        .args(["pull", "--rebase", "--autostash"])
        .current_dir(sessions_dir)
        .output()
        .await?;

    let _ = Command::new("git")
        .args(["add", "-A"])
        .current_dir(sessions_dir)
        .output()
        .await?;

    let _ = Command::new("git")
        .args(["commit", "-m", "conduit: sync sessions"])
        .current_dir(sessions_dir)
        .output()
        .await?;

    let push = Command::new("git")
        .args(["push"])
        .current_dir(sessions_dir)
        .output()
        .await?;

    if pull.status.success() && push.status.success() {
        Ok("Git session sync complete (pulled & pushed).".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&push.stderr);
        Ok(format!("Git sync finished with note: {}", stderr.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[tokio::test]
    async fn roundtrip_jsonl_session_preserves_messages_and_switches() {
        let tmp = std::env::temp_dir().join(format!("conduit_test_{}", uuid::Uuid::new_v4()));
        let store = JsonlSessionStore::new(tmp.clone()).unwrap();

        let mut session = Session::new(
            "c:\\repo".to_string(),
            ProviderKind::Codex,
            Some("o3".to_string()),
        );
        session.title = "Fix auth bug".to_string();
        store.create_session(&session).await.unwrap();

        let msg = ChatMessage {
            id: "m1".to_string(),
            role: MessageRole::User,
            content: "Check login.rs".to_string(),
            provider: None,
            model: None,
            timestamp: Utc::now(),
            attachments: Vec::new(),
        };
        store
            .append_record(&session.id, &SessionRecord::Message(msg))
            .await
            .unwrap();

        store
            .append_record(
                &session.id,
                &SessionRecord::Switch {
                    provider: ProviderKind::OpenCode,
                    model: Some("opencode/big-pickle".to_string()),
                    timestamp: Utc::now(),
                },
            )
            .await
            .unwrap();

        let loaded = store.load_session(&session.id).await.unwrap();
        assert_eq!(loaded.title, "Fix auth bug");
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.active_provider, ProviderKind::OpenCode);
        assert_eq!(loaded.active_model.as_deref(), Some("opencode/big-pickle"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
