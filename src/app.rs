use crate::handoff::build_handoff_prompt;
use crate::providers::{ProviderRegistry, TurnRequest};
use crate::store::{git_sync_sessions, SessionRecord, SessionStore};
use crate::types::{
    ChatMessage, MessageRole, ModelInfo, ProviderKind, Session, SessionMeta, StreamEvent,
};
use chrono::{DateTime, Duration, Utc};
use ratatui::layout::Rect;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    ModelSwitcher,
    SessionPicker,
    RateLimitFailover {
        limited_provider: ProviderKind,
        reason: String,
        suggested_provider: ProviderKind,
    },
}

pub struct SlashCommandDef {
    pub name: &'static str,
    pub description: &'static str,
    pub takes_arg: bool,
}

pub const SLASH_COMMANDS: &[SlashCommandDef] = &[
    SlashCommandDef {
        name: "/switch",
        description: "Open provider & model switcher (Ctrl+P)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/model",
        description: "Switch model: /model <model_id>",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/provider",
        description: "Switch provider: /provider <agy|codex|opencode>",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/sessions",
        description: "Open session picker (Ctrl+S)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/new",
        description: "Start a new session",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/sync",
        description: "Sync sessions via git (Ctrl+Y)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/autofailover",
        description: "Toggle automatic rate-limit failover",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/copy",
        description: "Copy selected text or last reply to clipboard",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/help",
        description: "Show commands & keyboard shortcuts",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/quit",
        description: "Exit Conduit (Ctrl+Q)",
        takes_arg: false,
    },
];

pub struct App {
    pub workspace: PathBuf,
    pub store: Arc<dyn SessionStore>,
    pub registry: Arc<ProviderRegistry>,
    pub session: Session,

    pub input: String,
    pub cursor_pos: usize,
    pub scroll_from_bottom: u16,
    pub max_scroll: Cell<u16>,
    pub scroll_offset: Cell<u16>,
    pub chat_area: Cell<Rect>,
    pub rendered_lines: RefCell<Vec<String>>,
    pub selection: Option<((usize, usize), (usize, usize))>,

    pub is_running: bool,
    pub streaming_buffer: String,
    pub status_message: String,
    pub auto_failover: bool,

    pub cooldowns: HashMap<ProviderKind, DateTime<Utc>>,
    pub models_cache: HashMap<ProviderKind, Vec<ModelInfo>>,
    pub available_providers: HashMap<ProviderKind, bool>,

    pub modal: ActiveModal,
    pub switcher_provider: ProviderKind,
    pub switcher_filter: String,
    pub switcher_selected: usize,

    pub sessions_list: Vec<SessionMeta>,
    pub sessions_selected: usize,
    pub slash_selected: usize,

    pub pending_retry_prompt: Option<String>,
    pub stream_rx: Option<mpsc::UnboundedReceiver<StreamEvent>>,
    pub cancel_tx: Option<watch::Sender<bool>>,
    pub should_quit: bool,
}

impl App {
    pub async fn new(
        workspace: PathBuf,
        store: Arc<dyn SessionStore>,
        registry: Arc<ProviderRegistry>,
        initial_provider: ProviderKind,
        initial_model: Option<String>,
    ) -> Self {
        let mut available_providers = HashMap::new();
        for p in ProviderKind::ALL {
            available_providers.insert(p, registry.get(p).is_available());
        }

        // Auto-resume the most recent session for this project directory if one exists.
        let canonical_ws = std::fs::canonicalize(&workspace)
            .unwrap_or_else(|_| workspace.clone())
            .to_string_lossy()
            .to_lowercase();
        let mut resumed_session: Option<Session> = None;
        if let Ok(sessions) = store.list_sessions().await {
            for meta in sessions {
                let meta_ws = std::fs::canonicalize(&meta.workspace)
                    .unwrap_or_else(|_| PathBuf::from(&meta.workspace))
                    .to_string_lossy()
                    .to_lowercase();
                if meta_ws == canonical_ws && meta.message_count > 0 {
                    if let Ok(loaded) = store.load_session(&meta.id).await {
                        resumed_session = Some(loaded);
                        break;
                    }
                }
            }
        }

        let (session, was_resumed) = match resumed_session {
            Some(s) => (s, true),
            None => {
                let s = Session::new(
                    workspace.to_string_lossy().to_string(),
                    initial_provider,
                    initial_model,
                );
                let _ = store.create_session(&s).await;
                (s, false)
            }
        };

        let status_message = if was_resumed {
            format!(
                "Resumed session: {} | Ctrl+P: switch | /help",
                session.title
            )
        } else {
            "Ready. Ctrl+P: switch provider/model | Ctrl+S: sessions | /help".to_string()
        };

        let mut app = Self {
            workspace,
            store,
            registry,
            session,
            input: String::new(),
            cursor_pos: 0,
            scroll_from_bottom: 0,
            max_scroll: Cell::new(0),
            scroll_offset: Cell::new(0),
            chat_area: Cell::new(Rect::default()),
            rendered_lines: RefCell::new(Vec::new()),
            selection: None,
            is_running: false,
            streaming_buffer: String::new(),
            status_message,
            auto_failover: false,
            cooldowns: HashMap::new(),
            models_cache: HashMap::new(),
            available_providers,
            modal: ActiveModal::None,
            switcher_provider: initial_provider,
            switcher_filter: String::new(),
            switcher_selected: 0,
            sessions_list: Vec::new(),
            sessions_selected: 0,
            slash_selected: 0,
            pending_retry_prompt: None,
            stream_rx: None,
            cancel_tx: None,
            should_quit: false,
        };

        // Preload models for the active provider
        let active_p = app.session.active_provider;
        app.refresh_models(active_p).await;
        if app.session.active_model.is_none() {
            if let Some(first) = app.models_cache.get(&active_p).and_then(|v| v.first()) {
                app.session.active_model = Some(first.id.clone());
            }
        }
        if !was_resumed {
            let _ = app
                .store
                .append_record(
                    &app.session.id,
                    &SessionRecord::Switch {
                        provider: app.session.active_provider,
                        model: app.session.active_model.clone(),
                        timestamp: Utc::now(),
                    },
                )
                .await;
        }

        app
    }

    pub async fn refresh_models(&mut self, provider: ProviderKind) {
        if let Ok(models) = self.registry.get(provider).list_models().await {
            self.models_cache.insert(provider, models);
        }
    }

    pub fn is_on_cooldown(&self, provider: ProviderKind) -> bool {
        self.cooldowns
            .get(&provider)
            .map(|until| *until > Utc::now())
            .unwrap_or(false)
    }

    pub fn next_available_provider(&self, exclude: ProviderKind) -> ProviderKind {
        let mut candidate = exclude.next();
        for _ in 0..ProviderKind::ALL.len() {
            if candidate != exclude
                && !self.is_on_cooldown(candidate)
                && *self.available_providers.get(&candidate).unwrap_or(&true)
            {
                return candidate;
            }
            candidate = candidate.next();
        }
        exclude.next()
    }

    pub fn normalized_selection(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.selection?;
        if a == b {
            return None;
        }
        if a <= b {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    pub fn extract_selected_text(&self) -> Option<String> {
        let ((s_line, s_col), (e_line, e_col)) = self.normalized_selection()?;
        let lines = self.rendered_lines.borrow();
        if lines.is_empty() || s_line >= lines.len() {
            return None;
        }
        let end_line = e_line.min(lines.len() - 1);
        let mut out = Vec::new();
        for idx in s_line..=end_line {
            let line = &lines[idx];
            let chars: Vec<char> = line.chars().collect();
            let from = if idx == s_line { s_col.min(chars.len()) } else { 0 };
            let to = if idx == end_line {
                e_col.min(chars.len())
            } else {
                chars.len()
            };
            if from <= to {
                out.push(chars[from..to].iter().collect::<String>());
            } else {
                out.push(String::new());
            }
        }
        let joined = out.join("\n");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }

    pub fn copy_to_clipboard(&mut self, text: &str) {
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
            Ok(()) => {
                let chars = text.chars().count();
                self.status_message = format!("Copied {chars} chars to clipboard.");
            }
            Err(e) => {
                self.status_message = format!("Clipboard error: {e}");
            }
        }
    }

    pub fn filtered_slash_commands(&self) -> Vec<&'static SlashCommandDef> {
        if !self.input.starts_with('/') || self.input.contains(' ') {
            return Vec::new();
        }
        let q = self.input.to_lowercase();
        SLASH_COMMANDS
            .iter()
            .filter(|c| c.name.starts_with(&q))
            .collect()
    }

    pub fn filtered_models(&self) -> Vec<ModelInfo> {
        let list = self
            .models_cache
            .get(&self.switcher_provider)
            .cloned()
            .unwrap_or_default();
        if self.switcher_filter.trim().is_empty() {
            return list;
        }
        let q = self.switcher_filter.to_lowercase();
        list.into_iter()
            .filter(|m| {
                m.id.to_lowercase().contains(&q) || m.display_name.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub async fn open_model_switcher(&mut self) {
        self.switcher_provider = self.session.active_provider;
        self.switcher_filter.clear();
        self.switcher_selected = 0;
        if !self.models_cache.contains_key(&self.switcher_provider) {
            self.refresh_models(self.switcher_provider).await;
        }
        self.modal = ActiveModal::ModelSwitcher;
    }

    pub async fn open_session_picker(&mut self) {
        if let Ok(list) = self.store.list_sessions().await {
            self.sessions_list = list;
        }
        self.sessions_selected = 0;
        self.modal = ActiveModal::SessionPicker;
    }

    pub async fn switch_provider_and_model(
        &mut self,
        provider: ProviderKind,
        model: Option<String>,
    ) {
        let chosen_model = match model {
            Some(m) => Some(m),
            None => {
                if !self.models_cache.contains_key(&provider) {
                    self.refresh_models(provider).await;
                }
                self.models_cache
                    .get(&provider)
                    .and_then(|v| v.first())
                    .map(|m| m.id.clone())
            }
        };

        self.session.active_provider = provider;
        self.session.active_model = chosen_model.clone();
        self.session.updated_at = Utc::now();

        let _ = self
            .store
            .append_record(
                &self.session.id,
                &SessionRecord::Switch {
                    provider,
                    model: chosen_model.clone(),
                    timestamp: Utc::now(),
                },
            )
            .await;

        self.push_system_note(&format!(
            "Switched to {} ({})",
            provider.display_name(),
            chosen_model.as_deref().unwrap_or("default")
        ))
        .await;
    }

    pub async fn push_system_note(&mut self, text: &str) {
        let msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: MessageRole::System,
            content: text.to_string(),
            provider: None,
            model: None,
            timestamp: Utc::now(),
        };
        let _ = self
            .store
            .append_record(&self.session.id, &SessionRecord::Message(msg.clone()))
            .await;
        self.session.messages.push(msg);
        self.scroll_from_bottom = 0;
    }

    pub async fn submit_input(&mut self) {
        let raw = self.input.trim().to_string();
        if raw.is_empty() || self.is_running {
            return;
        }
        self.input.clear();
        self.cursor_pos = 0;

        if raw.starts_with('/') {
            self.handle_slash_command(&raw).await;
            return;
        }

        // Record user message
        if self.session.title == "New Session" {
            let short: String = raw.chars().take(48).collect();
            self.session.title = short.clone();
            let _ = self
                .store
                .append_record(
                    &self.session.id,
                    &SessionRecord::Title {
                        title: short,
                        timestamp: Utc::now(),
                    },
                )
                .await;
        }

        let user_msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: MessageRole::User,
            content: raw.clone(),
            provider: None,
            model: None,
            timestamp: Utc::now(),
        };
        let _ = self
            .store
            .append_record(&self.session.id, &SessionRecord::Message(user_msg.clone()))
            .await;
        self.session.messages.push(user_msg);

        self.start_turn(raw, None).await;
    }

    pub async fn start_turn(&mut self, user_prompt: String, handoff_reason: Option<String>) {
        let provider = self.session.active_provider;
        let model = self.session.active_model.clone();

        // Build handoff context if switching providers or resuming from another device
        let final_prompt = if self.session.needs_handoff_for(provider) || handoff_reason.is_some()
        {
            build_handoff_prompt(
                &self.session,
                &user_prompt,
                provider,
                handoff_reason.as_deref(),
            )
            .await
        } else {
            user_prompt.clone()
        };

        let native_sid = self.session.provider_sessions.get(&provider).cloned();
        let req = TurnRequest {
            prompt: final_prompt,
            model: model.clone(),
            workspace: self.workspace.clone(),
            native_session_id: native_sid,
        };

        let (tx, rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(false);

        self.stream_rx = Some(rx);
        self.cancel_tx = Some(cancel_tx);
        self.is_running = true;
        self.streaming_buffer.clear();
        self.pending_retry_prompt = Some(user_prompt);
        self.scroll_from_bottom = 0;
        self.status_message = format!(
            "Running {} ({})...",
            provider.display_name(),
            model.as_deref().unwrap_or("default")
        );

        let adapter = self.registry.get(provider);
        tokio::spawn(async move {
            if let Err(e) = adapter.run_turn(req, tx.clone(), cancel_rx).await {
                let _ = tx.send(StreamEvent::Error(e.to_string()));
                let _ = tx.send(StreamEvent::Done);
            }
        });
    }

    pub fn cancel_running(&mut self) {
        if let Some(tx) = &self.cancel_tx {
            let _ = tx.send(true);
        }
        self.status_message = "Cancelling...".to_string();
    }

    pub async fn poll_stream(&mut self) {
        let mut events = Vec::new();
        if let Some(rx) = self.stream_rx.as_mut() {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }

        for ev in events {
            match ev {
                StreamEvent::TextDelta(delta) => {
                    self.streaming_buffer.push_str(&delta);
                    self.scroll_from_bottom = 0;
                }
                StreamEvent::ToolNote(note) => {
                    self.status_message = note;
                }
                StreamEvent::NativeSessionId(sid) => {
                    let provider = self.session.active_provider;
                    self.session.provider_sessions.insert(provider, sid.clone());
                    let _ = self
                        .store
                        .append_record(
                            &self.session.id,
                            &SessionRecord::NativeSession {
                                provider,
                                native_id: sid,
                                timestamp: Utc::now(),
                            },
                        )
                        .await;
                }
                StreamEvent::RateLimited(reason) => {
                    let limited = self.session.active_provider;
                    self.cooldowns
                        .insert(limited, Utc::now() + Duration::minutes(5));
                    self.is_running = false;
                    self.stream_rx = None;
                    self.cancel_tx = None;

                    let suggested = self.next_available_provider(limited);
                    self.push_system_note(&format!(
                        "{} hit rate limit: {}",
                        limited.display_name(),
                        reason
                    ))
                    .await;

                    if self.auto_failover {
                        if let Some(prompt) = self.pending_retry_prompt.clone() {
                            self.switch_provider_and_model(suggested, None).await;
                            self.start_turn(
                                prompt,
                                Some(format!("{} hit rate limit", limited.display_name())),
                            )
                            .await;
                            return;
                        }
                    } else {
                        self.modal = ActiveModal::RateLimitFailover {
                            limited_provider: limited,
                            reason,
                            suggested_provider: suggested,
                        };
                    }
                    return;
                }
                StreamEvent::Error(err) => {
                    self.push_system_note(&format!("Error: {err}")).await;
                    self.status_message = "Error occurred.".to_string();
                }
                StreamEvent::Done => {
                    self.is_running = false;
                    self.stream_rx = None;
                    self.cancel_tx = None;

                    if !self.streaming_buffer.trim().is_empty() {
                        let content = std::mem::take(&mut self.streaming_buffer);
                        let provider = self.session.active_provider;
                        let msg = ChatMessage {
                            id: uuid::Uuid::new_v4().to_string(),
                            role: MessageRole::Assistant,
                            content,
                            provider: Some(provider),
                            model: self.session.active_model.clone(),
                            timestamp: Utc::now(),
                        };
                        let _ = self
                            .store
                            .append_record(&self.session.id, &SessionRecord::Message(msg.clone()))
                            .await;
                        self.session.last_turn_provider = Some(provider);
                        self.session.messages.push(msg);
                    }
                    self.pending_retry_prompt = None;
                    self.status_message = format!(
                        "Ready ({} / {})",
                        self.session.active_provider.display_name(),
                        self.session
                            .active_model
                            .as_deref()
                            .unwrap_or("default")
                    );
                }
            }
        }
    }

    async fn handle_slash_command(&mut self, cmd: &str) {
        let mut parts = cmd.splitn(2, ' ');
        let head = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim();

        match head {
            "/switch" | "/models" => {
                self.open_model_switcher().await;
            }
            "/model" => {
                if arg.is_empty() {
                    self.open_model_switcher().await;
                } else {
                    self.switch_provider_and_model(
                        self.session.active_provider,
                        Some(arg.to_string()),
                    )
                    .await;
                }
            }
            "/provider" => {
                if let Some(p) = ProviderKind::from_str_loose(arg) {
                    self.switch_provider_and_model(p, None).await;
                } else {
                    self.push_system_note("Usage: /provider <agy|codex|opencode>")
                        .await;
                }
            }
            "/sessions" => {
                self.open_session_picker().await;
            }
            "/new" => {
                let s = Session::new(
                    self.workspace.to_string_lossy().to_string(),
                    self.session.active_provider,
                    self.session.active_model.clone(),
                );
                let _ = self.store.create_session(&s).await;
                self.session = s;
                self.status_message = "Started new session.".to_string();
            }
            "/sync" => {
                match git_sync_sessions(self.store.root_dir()).await {
                    Ok(msg) => self.push_system_note(&msg).await,
                    Err(e) => self.push_system_note(&format!("Sync error: {e}")).await,
                }
            }
            "/autofailover" => {
                self.auto_failover = !self.auto_failover;
                self.push_system_note(&format!(
                    "Auto-failover on rate limit: {}",
                    if self.auto_failover { "ON" } else { "OFF" }
                ))
                .await;
            }
            "/copy" => {
                if let Some(sel) = self.extract_selected_text() {
                    self.copy_to_clipboard(&sel);
                    self.selection = None;
                } else if let Some(last) = self
                    .session
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == MessageRole::Assistant)
                    .map(|m| m.content.clone())
                {
                    self.copy_to_clipboard(&last);
                } else {
                    self.status_message = "Nothing to copy.".to_string();
                }
            }
            "/help" => {
                self.push_system_note(
                    "Commands: /switch, /model <id>, /provider <agy|codex|opencode>, /sessions, /new, /sync, /autofailover, /quit\n\
                     Shortcuts: Ctrl+P (switch model/provider), Ctrl+N (next provider), Ctrl+S (sessions), Ctrl+Y (sync), Esc (cancel run), Ctrl+Q (quit)",
                )
                .await;
            }
            "/quit" | "/exit" => {
                self.should_quit = true;
            }
            _ => {
                self.push_system_note(&format!("Unknown command: {head} (try /help)"))
                    .await;
            }
        }
    }
}
