use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Antigravity,
    Codex,
    OpenCode,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 3] = [
        ProviderKind::Antigravity,
        ProviderKind::Codex,
        ProviderKind::OpenCode,
    ];

    pub fn cli_id(&self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "agy",
            ProviderKind::Codex => "codex",
            ProviderKind::OpenCode => "opencode",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "Antigravity",
            ProviderKind::Codex => "Codex",
            ProviderKind::OpenCode => "OpenCode",
        }
    }

    pub fn next(&self) -> ProviderKind {
        match self {
            ProviderKind::Antigravity => ProviderKind::Codex,
            ProviderKind::Codex => ProviderKind::OpenCode,
            ProviderKind::OpenCode => ProviderKind::Antigravity,
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "agy" | "antigravity" => Some(ProviderKind::Antigravity),
            "codex" | "openai" => Some(ProviderKind::Codex),
            "opencode" | "oc" => Some(ProviderKind::OpenCode),
            _ => None,
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub provider: ProviderKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentKind {
    Image,
    Video,
    File,
}

impl AttachmentKind {
    pub fn from_path(path: &std::path::Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tiff" => Self::Image,
            "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => Self::Video,
            _ => Self::File,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Image => "img",
            Self::Video => "vid",
            Self::File => "file",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub path: String,
    pub name: String,
    pub kind: AttachmentKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageStats {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
}

impl UsageStats {
    pub fn add(&mut self, other: &UsageStats) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        if other.total_tokens > 0 {
            self.total_tokens += other.total_tokens;
        } else {
            self.total_tokens += other.input_tokens + other.output_tokens;
        }
        self.cost_usd += other.cost_usd;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: MessageRole,
    pub content: String,
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    pub timestamp: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub active_provider: ProviderKind,
    pub active_model: Option<String>,
    pub message_count: usize,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub active_provider: ProviderKind,
    pub active_model: Option<String>,
    pub messages: Vec<ChatMessage>,
    /// Native session/conversation IDs per provider for zero-overhead same-provider resume.
    pub provider_sessions: HashMap<ProviderKind, String>,
    /// Tracks which provider handled the last turn so we know when a cross-provider handoff is needed.
    pub last_turn_provider: Option<ProviderKind>,
    /// Cumulative token/cost usage for this session.
    pub usage: UsageStats,
    /// Optional compacted summary of earlier turns.
    pub compacted_summary: Option<String>,
    /// Index of first uncompacted message.
    pub compacted_until: usize,
}

impl Session {
    pub fn new(workspace: String, provider: ProviderKind, model: Option<String>) -> Self {
        let now = Utc::now();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            title: "New Session".to_string(),
            workspace,
            created_at: now,
            updated_at: now,
            active_provider: provider,
            active_model: model,
            messages: Vec::new(),
            provider_sessions: HashMap::new(),
            last_turn_provider: None,
            usage: UsageStats::default(),
            compacted_summary: None,
            compacted_until: 0,
        }
    }

    pub fn needs_handoff_for(&self, target: ProviderKind) -> bool {
        if self.messages.is_empty() {
            return false;
        }
        match self.last_turn_provider {
            Some(prev) if prev == target => false,
            Some(_) => true,
            // Loaded from another machine or no native session for target
            None => !self.provider_sessions.contains_key(&target),
        }
    }
}

#[derive(Debug, Clone)]
pub enum StreamEvent {
    TextDelta(String),
    ToolNote(String),
    NativeSessionId(String),
    Usage(UsageStats),
    RateLimited(String),
    Error(String),
    Done,
}
