use crate::daemon::{run_remote_turn, DaemonRequest};
use crate::handoff::build_handoff_prompt;
use crate::mcp::{
    conduit_mcp_path, discover_mcp_servers, save_conduit_servers, sync_servers_to_providers,
    McpServerConfig,
};
use crate::plugins::{discover_plugins, scaffold_plugin, set_plugin_enabled, PluginInfo};
use crate::providers::{ProviderRegistry, TurnRequest};
use crate::quota::{fetch_all_quotas, ProviderQuota};
use crate::skills::{discover_skills, Skill};
use crate::store::{git_sync_sessions, SearchHit, SessionRecord, SessionStore};
use crate::types::{
    Attachment, AttachmentKind, ChatMessage, MessageRole, ModelInfo, ProviderKind, Session,
    SessionMeta, StreamEvent,
};
use crate::workflow::{
    auto_route_prompt, build_compacted_summary, builtin_and_user_presets, capture_voice_prompt,
    create_git_worktree, discover_sidebar_files, export_session_markdown, extract_last_code_block,
    load_git_diff_entries, prompt_requires_approval, revert_git_file, send_desktop_notification,
    DiffFileEntry, PresetProfile, SidebarFile,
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
    SkillsPicker,
    McpManager,
    PluginsManager,
    UsageDashboard,
    DiffViewer,
    CompareArena,
    PresetPicker,
    SearchSessions,
    ApprovalGate {
        prompt: String,
        attachments: Vec<Attachment>,
    },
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
        name: "/skills",
        description: "Browse & toggle skills",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/skill",
        description: "Toggle a skill by name: /skill <name>",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/mcp",
        description: "Manage & sync MCP servers (/mcp add|remove|sync)",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/computer",
        description: "Enable/disable Windows Computer-Use MCP (/computer [off])",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/web",
        description: "Enable/disable zero-key Web Search/Fetch/Crawl MCP (/web [off])",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/browser",
        description: "Enable Playwright Browser MCP (/browser [brave|off])",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/plugins",
        description: "Manage Conduit plugin bundles (skills + MCP)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/plugin",
        description: "Create/toggle plugin: /plugin create|enable|disable <name>",
        takes_arg: true,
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
        name: "/attach",
        description: "Attach image/video/file: /attach <path> (or Ctrl+V)",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/clear-attachments",
        description: "Clear all pending attachments",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/copy",
        description: "Copy selected text or last reply (Alt+C)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/copy-code",
        description: "Copy last code block from reply (Alt+K)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/usage",
        description: "Show live quota & usage monitor",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/diff",
        description: "Inspect git diff & revert files",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/undo",
        description: "Revert last uncommitted file change",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/worktree",
        description: "Create/switch to git worktree: /worktree <name>",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/compare",
        description: "Run prompt across all 3 providers side-by-side",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/chain",
        description: "Pipeline: Plan (agy) -> Code (codex) -> Review (opencode)",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/preset",
        description: "Apply profile preset (/preset [fast|deep|agy|review])",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/compact",
        description: "Compact older turns into a summary checkpoint",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/find",
        description: "Search across all saved/synced sessions",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/export",
        description: "Export session to Markdown: /export [path.md]",
        takes_arg: true,
    },
    SlashCommandDef {
        name: "/mic",
        description: "Dictate prompt using microphone",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/autoroute",
        description: "Toggle smart auto-routing by prompt intent",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/warm",
        description: "Toggle warm persistent backends (agy/opencode)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/safemode",
        description: "Toggle command/write approval gate",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/notify",
        description: "Toggle desktop toast & bell notifications",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/sidebar",
        description: "Toggle file & git sidebar (Ctrl+B)",
        takes_arg: false,
    },
    SlashCommandDef {
        name: "/tools",
        description: "Toggle tool activity visibility (Ctrl+T)",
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

pub enum BgEvent {
    Availability(ProviderKind, bool),
    Models(ProviderKind, Vec<ModelInfo>),
    Skills(Vec<Skill>),
    Mcp(Vec<McpServerConfig>),
    Plugins(Vec<PluginInfo>),
    Quotas(Vec<ProviderQuota>),
    Diffs(Vec<DiffFileEntry>),
    SearchHits(Vec<SearchHit>),
    SidebarFiles(Vec<SidebarFile>),
    VoiceResult(std::result::Result<String, String>),
    CompareDelta(ProviderKind, String),
    CompareDone(ProviderKind),
    Status(String),
}

pub struct App {
    pub workspace: PathBuf,
    pub store: Arc<dyn SessionStore>,
    pub registry: Arc<ProviderRegistry>,
    pub session: Session,

    pub input: String,
    pub cursor_pos: usize,
    pub input_history: Vec<String>,
    pub history_index: Option<usize>,
    pub history_draft: String,
    pub scroll_from_bottom: u16,
    pub max_scroll: Cell<u16>,
    pub scroll_offset: Cell<u16>,
    pub chat_area: Cell<Rect>,
    pub rendered_lines: RefCell<Vec<String>>,
    pub selection: Option<((usize, usize), (usize, usize))>,

    pub is_running: bool,
    pub run_started_at: Option<DateTime<Utc>>,
    pub current_activity: String,
    pub streaming_buffer: String,
    pub active_tool_notes: Vec<String>,
    pub show_tool_notes: bool,
    pub status_message: String,
    pub auto_failover: bool,
    pub auto_route: bool,
    pub safe_mode: bool,
    pub use_warm: bool,
    pub web_search: bool,
    pub notify_enabled: bool,
    pub remote_addr: Option<String>,

    pub cooldowns: HashMap<ProviderKind, DateTime<Utc>>,
    pub quotas: Vec<ProviderQuota>,
    pub models_cache: HashMap<ProviderKind, Vec<ModelInfo>>,
    pub available_providers: HashMap<ProviderKind, bool>,

    pub show_sidebar: bool,
    pub sidebar_focused: bool,
    pub sidebar_files: Vec<SidebarFile>,
    pub sidebar_selected: usize,

    pub diff_entries: Vec<DiffFileEntry>,
    pub diff_selected: usize,

    pub compare_prompt: String,
    pub compare_outputs: HashMap<ProviderKind, String>,
    pub compare_done: HashMap<ProviderKind, bool>,

    pub presets: Vec<PresetProfile>,
    pub preset_selected: usize,

    pub search_query: String,
    pub search_hits: Vec<SearchHit>,
    pub search_selected: usize,

    pub chain_queue: Vec<(ProviderKind, &'static str, String)>,

    pub modal: ActiveModal,
    pub switcher_provider: ProviderKind,
    pub switcher_filter: String,
    pub switcher_selected: usize,

    pub sessions_list: Vec<SessionMeta>,
    pub sessions_selected: usize,
    pub skills_catalog: Vec<Skill>,
    pub active_skills: Vec<String>,
    pub skills_filter: String,
    pub skills_selected: usize,
    pub mcp_servers: Vec<McpServerConfig>,
    pub mcp_selected: usize,
    pub plugins_list: Vec<PluginInfo>,
    pub plugins_selected: usize,
    pub slash_selected: usize,

    pub pending_attachments: Vec<Attachment>,
    pub pending_retry_prompt: Option<String>,
    pub pending_retry_attachments: Vec<Attachment>,
    pub stream_rx: Option<mpsc::UnboundedReceiver<StreamEvent>>,
    pub bg_tx: mpsc::UnboundedSender<BgEvent>,
    pub bg_rx: mpsc::UnboundedReceiver<BgEvent>,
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
        remote_addr: Option<String>,
    ) -> Self {
        let mut available_providers = HashMap::new();
        for p in ProviderKind::ALL {
            available_providers.insert(p, true);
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

        let (bg_tx, bg_rx) = mpsc::unbounded_channel();

        let app = Self {
            workspace,
            store,
            registry: registry.clone(),
            session,
            input: String::new(),
            cursor_pos: 0,
            input_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            scroll_from_bottom: 0,
            max_scroll: Cell::new(0),
            scroll_offset: Cell::new(0),
            chat_area: Cell::new(Rect::default()),
            rendered_lines: RefCell::new(Vec::new()),
            selection: None,
            is_running: false,
            run_started_at: None,
            current_activity: String::new(),
            streaming_buffer: String::new(),
            active_tool_notes: Vec::new(),
            show_tool_notes: true,
            status_message,
            auto_failover: false,
            auto_route: false,
            safe_mode: false,
            use_warm: true,
            web_search: true,
            notify_enabled: true,
            remote_addr,
            cooldowns: HashMap::new(),
            quotas: Vec::new(),
            models_cache: HashMap::new(),
            available_providers,
            show_sidebar: false,
            sidebar_focused: false,
            sidebar_files: Vec::new(),
            sidebar_selected: 0,
            diff_entries: Vec::new(),
            diff_selected: 0,
            compare_prompt: String::new(),
            compare_outputs: HashMap::new(),
            compare_done: HashMap::new(),
            presets: builtin_and_user_presets(),
            preset_selected: 0,
            search_query: String::new(),
            search_hits: Vec::new(),
            search_selected: 0,
            chain_queue: Vec::new(),
            modal: ActiveModal::None,
            switcher_provider: initial_provider,
            switcher_filter: String::new(),
            switcher_selected: 0,
            sessions_list: Vec::new(),
            sessions_selected: 0,
            skills_catalog: Vec::new(),
            active_skills: Vec::new(),
            skills_filter: String::new(),
            skills_selected: 0,
            mcp_servers: Vec::new(),
            mcp_selected: 0,
            plugins_list: Vec::new(),
            plugins_selected: 0,
            slash_selected: 0,
            pending_attachments: Vec::new(),
            pending_retry_prompt: None,
            pending_retry_attachments: Vec::new(),
            stream_rx: None,
            bg_tx: bg_tx.clone(),
            bg_rx,
            cancel_tx: None,
            should_quit: false,
        };

        // Discover skills, MCP servers & plugins in the background so startup stays instant.
        {
            let ws = app.workspace.clone();
            let tx = bg_tx.clone();
            tokio::spawn(async move {
                let ws_mcp = ws.clone();
                let ws_plg = ws.clone();
                let skills = tokio::task::spawn_blocking(move || discover_skills(&ws))
                    .await
                    .unwrap_or_default();
                let _ = tx.send(BgEvent::Skills(skills));
                let mcp = tokio::task::spawn_blocking(move || discover_mcp_servers(&ws_mcp))
                    .await
                    .unwrap_or_default();
                let _ = tx.send(BgEvent::Mcp(mcp));
                let plugins = tokio::task::spawn_blocking(move || discover_plugins(&ws_plg))
                    .await
                    .unwrap_or_default();
                let _ = tx.send(BgEvent::Plugins(plugins));
                let quotas = fetch_all_quotas().await;
                let _ = tx.send(BgEvent::Quotas(quotas));
            });
        }

        // Probe provider availability and preload models in the background so TUI starts instantly.
        for p in ProviderKind::ALL {
            let reg = registry.clone();
            let tx = bg_tx.clone();
            tokio::spawn(async move {
                let reg_avail = reg.clone();
                let avail = tokio::task::spawn_blocking(move || reg_avail.get(p).is_available())
                    .await
                    .unwrap_or(true);
                let _ = tx.send(BgEvent::Availability(p, avail));
                if avail {
                    if let Ok(models) = reg.get(p).list_models().await {
                        let _ = tx.send(BgEvent::Models(p, models));
                    }
                }
            });
        }

        app
    }

    pub fn spawn_refresh_models(&self, provider: ProviderKind) {
        let reg = self.registry.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            if let Ok(models) = reg.get(provider).list_models().await {
                let _ = tx.send(BgEvent::Models(provider, models));
            }
        });
    }

    #[allow(dead_code)]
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
            let quota_ok = self
                .quotas
                .iter()
                .find(|q| q.provider == candidate)
                .map(|q| q.healthy)
                .unwrap_or(true);
            if candidate != exclude
                && quota_ok
                && !self.is_on_cooldown(candidate)
                && *self.available_providers.get(&candidate).unwrap_or(&true)
            {
                return candidate;
            }
            candidate = candidate.next();
        }
        exclude.next()
    }

    pub fn attach_path(&mut self, raw_path: &str) {
        let trimmed = raw_path.trim().trim_matches('"').trim_matches('\'');
        if trimmed.is_empty() {
            self.status_message = "Usage: /attach <path>".to_string();
            return;
        }
        let candidate = PathBuf::from(trimmed);
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            self.workspace.join(&candidate)
        };
        if !resolved.exists() || !resolved.is_file() {
            self.status_message = format!("File not found: {}", resolved.display());
            return;
        }
        let kind = AttachmentKind::from_path(&resolved);
        let name = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();
        let path_str = resolved.to_string_lossy().to_string();
        self.pending_attachments.push(Attachment {
            path: path_str,
            name: name.clone(),
            kind,
        });
        self.status_message = format!(
            "Attached [{}] {} ({} total)",
            kind.label(),
            name,
            self.pending_attachments.len()
        );
    }

    pub fn paste_from_clipboard(&mut self) {
        let Ok(mut cb) = arboard::Clipboard::new() else {
            self.status_message = "Clipboard unavailable.".to_string();
            return;
        };

        if let Ok(img) = cb.get_image() {
            let att_dir = dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".conduit")
                .join("attachments");
            if let Err(e) = std::fs::create_dir_all(&att_dir) {
                self.status_message = format!("Failed to create attachments dir: {e}");
                return;
            }
            let file_name = format!("paste-{}.png", uuid::Uuid::new_v4());
            let file_path = att_dir.join(&file_name);
            let width = img.width as u32;
            let height = img.height as u32;
            if let Some(buf) =
                image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, img.bytes.into_owned())
            {
                if let Err(e) = buf.save(&file_path) {
                    self.status_message = format!("Failed to save pasted image: {e}");
                    return;
                }
                self.pending_attachments.push(Attachment {
                    path: file_path.to_string_lossy().to_string(),
                    name: file_name.clone(),
                    kind: AttachmentKind::Image,
                });
                self.status_message = format!(
                    "Pasted image {} ({}x{})",
                    file_name, width, height
                );
                return;
            }
        }

        if let Ok(text) = cb.get_text() {
            let trimmed = text.trim().trim_matches('"');
            if !trimmed.is_empty() && !trimmed.contains('\n') {
                let p = PathBuf::from(trimmed);
                if p.exists() && p.is_file() {
                    self.attach_path(trimmed);
                    return;
                }
            }
            let clean = text.replace("\r\n", " ").replace('\n', " ");
            self.input.insert_str(self.cursor_pos, &clean);
            self.cursor_pos += clean.len();
            self.slash_selected = 0;
        }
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

    pub fn filtered_skills(&self) -> Vec<&Skill> {
        if self.skills_filter.trim().is_empty() {
            return self.skills_catalog.iter().collect();
        }
        let q = self.skills_filter.to_lowercase();
        self.skills_catalog
            .iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&q) || s.description.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn open_plugins_manager(&mut self) {
        self.plugins_list = discover_plugins(&self.workspace);
        self.plugins_selected = 0;
        self.modal = ActiveModal::PluginsManager;
    }

    pub fn toggle_plugin_selected(&mut self) {
        let Some(p) = self.plugins_list.get_mut(self.plugins_selected) else {
            return;
        };
        let next = !p.manifest.enabled;
        match set_plugin_enabled(p, next) {
            Ok(()) => {
                let name = p.manifest.name.clone();
                self.skills_catalog = discover_skills(&self.workspace);
                self.mcp_servers = discover_mcp_servers(&self.workspace);
                self.status_message = format!(
                    "Plugin '{}' {} (refreshed skills & MCP).",
                    name,
                    if next { "enabled" } else { "disabled" }
                );
            }
            Err(e) => {
                self.status_message = format!("Failed to update plugin.json: {e}");
            }
        }
    }

    pub fn open_mcp_manager(&mut self) {
        self.mcp_servers = discover_mcp_servers(&self.workspace);
        self.mcp_selected = 0;
        self.modal = ActiveModal::McpManager;
    }

    pub fn spawn_mcp_sync(&mut self) {
        let conduit_servers: Vec<McpServerConfig> = self
            .mcp_servers
            .iter()
            .filter(|s| s.source == "conduit" || s.source == "project")
            .cloned()
            .collect();
        let tx = self.bg_tx.clone();
        self.status_message = "Syncing MCP servers to Antigravity, Codex, and OpenCode...".to_string();
        tokio::spawn(async move {
            let msg = sync_servers_to_providers(conduit_servers).await;
            let _ = tx.send(BgEvent::Status(msg));
        });
    }

    pub fn toggle_mcp_selected(&mut self) {
        let Some(srv) = self.mcp_servers.get_mut(self.mcp_selected) else {
            return;
        };
        if srv.source != "conduit" {
            self.status_message = format!(
                "'{}' is managed by {} (add to Conduit with /mcp add to manage across all CLIs)",
                srv.name, srv.source
            );
            return;
        }
        srv.enabled = !srv.enabled;
        let conduit_only: Vec<McpServerConfig> = self
            .mcp_servers
            .iter()
            .filter(|s| s.source == "conduit")
            .cloned()
            .collect();
        if let Err(e) = save_conduit_servers(&conduit_only) {
            self.status_message = format!("Failed to save mcp.json: {e}");
        }
    }

    pub fn open_skills_picker(&mut self) {
        self.skills_filter.clear();
        self.skills_selected = 0;
        self.modal = ActiveModal::SkillsPicker;
    }

    pub fn toggle_skill(&mut self, name: &str) {
        if let Some(pos) = self
            .active_skills
            .iter()
            .position(|s| s.eq_ignore_ascii_case(name))
        {
            self.active_skills.remove(pos);
            self.status_message = format!("Deactivated skill: {name}");
        } else if let Some(skill) = self
            .skills_catalog
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
        {
            let canonical = skill.name.clone();
            self.active_skills.push(canonical.clone());
            self.status_message = format!("Activated skill: {canonical}");
        } else {
            self.status_message = format!("Skill not found: {name}");
        }
    }

    pub fn build_skills_prefix(&self) -> String {
        if self.active_skills.is_empty() {
            return String::new();
        }
        let mut out = String::from("[CONDUIT ACTIVE SKILLS]\n");
        for name in &self.active_skills {
            if let Some(skill) = self
                .skills_catalog
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(name))
            {
                out.push_str(&format!(
                    "\n## Skill: {}\nSkill directory: {}\n{}\n",
                    skill.name,
                    skill.dir.display(),
                    skill.body
                ));
            }
        }
        out.push_str("\n[END ACTIVE SKILLS]\n\n");
        out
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
            self.spawn_refresh_models(self.switcher_provider);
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
                    self.spawn_refresh_models(provider);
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
            attachments: Vec::new(),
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
        if self.input_history.last().map(String::as_str) != Some(raw.as_str()) {
            self.input_history.push(raw.clone());
        }
        self.history_index = None;
        self.history_draft.clear();
        self.input.clear();
        self.cursor_pos = 0;

        if raw.starts_with('/') {
            self.handle_slash_command(&raw).await;
            return;
        }

        let attachments = std::mem::take(&mut self.pending_attachments);
        if self.safe_mode && prompt_requires_approval(&raw) {
            self.modal = ActiveModal::ApprovalGate {
                prompt: raw,
                attachments,
            };
            return;
        }

        self.execute_user_prompt(raw, attachments).await;
    }

    pub async fn execute_user_prompt(&mut self, raw: String, attachments: Vec<Attachment>) {
        if self.auto_route {
            let (p, m, reason) = auto_route_prompt(&raw, &self.available_providers);
            if p != self.session.active_provider || (m.is_some() && m != self.session.active_model) {
                self.switch_provider_and_model(p, m).await;
                self.status_message = format!("Auto-routed ({reason}) to {}", p.display_name());
            }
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
            attachments: attachments.clone(),
        };
        let _ = self
            .store
            .append_record(&self.session.id, &SessionRecord::Message(user_msg.clone()))
            .await;
        self.session.messages.push(user_msg);

        self.start_turn(raw, attachments, None).await;
    }

    pub async fn start_turn(
        &mut self,
        user_prompt: String,
        attachments: Vec<Attachment>,
        handoff_reason: Option<String>,
    ) {
        let provider = self.session.active_provider;
        let model = self.session.active_model.clone();

        // Build handoff context if switching providers or resuming from another device
        let skills_prefix = self.build_skills_prefix();
        let prompt_with_skills = if skills_prefix.is_empty() {
            user_prompt.clone()
        } else {
            format!("{skills_prefix}{user_prompt}")
        };

        let final_prompt = if self.session.needs_handoff_for(provider) || handoff_reason.is_some()
        {
            build_handoff_prompt(
                &self.session,
                &prompt_with_skills,
                provider,
                handoff_reason.as_deref(),
            )
            .await
        } else {
            prompt_with_skills
        };

        let native_sid = self.session.provider_sessions.get(&provider).cloned();
        let req = TurnRequest {
            prompt: final_prompt.clone(),
            model: model.clone(),
            workspace: self.workspace.clone(),
            native_session_id: native_sid.clone(),
            attachments: attachments.clone(),
            safe_mode: self.safe_mode,
            use_warm: self.use_warm,
            web_search: self.web_search,
        };

        let (tx, rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(false);

        self.stream_rx = Some(rx);
        self.cancel_tx = Some(cancel_tx);
        self.is_running = true;
        self.run_started_at = Some(Utc::now());
        self.current_activity = "Connecting & thinking...".to_string();
        self.streaming_buffer.clear();
        self.active_tool_notes.clear();
        self.pending_retry_prompt = Some(user_prompt);
        self.pending_retry_attachments = attachments.clone();
        self.scroll_from_bottom = 0;
        self.status_message = format!(
            "Running {} ({})...",
            provider.display_name(),
            model.as_deref().unwrap_or("default")
        );

        if let Some(addr) = self.remote_addr.clone() {
            let d_req = DaemonRequest::RunTurn {
                provider,
                model,
                prompt: final_prompt,
                native_session_id: native_sid,
                attachments,
                safe_mode: self.safe_mode,
                use_warm: self.use_warm,
                web_search: self.web_search,
            };
            tokio::spawn(async move {
                if let Err(e) = run_remote_turn(addr, d_req, tx.clone(), cancel_rx).await {
                    let _ = tx.send(StreamEvent::Error(e.to_string()));
                    let _ = tx.send(StreamEvent::Done);
                }
            });
        } else {
            let adapter = self.registry.get(provider);
            tokio::spawn(async move {
                if let Err(e) = adapter.run_turn(req, tx.clone(), cancel_rx).await {
                    let _ = tx.send(StreamEvent::Error(e.to_string()));
                    let _ = tx.send(StreamEvent::Done);
                }
            });
        }
    }

    pub fn cancel_running(&mut self) {
        if let Some(tx) = &self.cancel_tx {
            let _ = tx.send(true);
        }
        self.status_message = "Cancelling...".to_string();
    }

    pub async fn poll_stream(&mut self) {
        while let Ok(bg) = self.bg_rx.try_recv() {
            match bg {
                BgEvent::Availability(p, avail) => {
                    self.available_providers.insert(p, avail);
                }
                BgEvent::Models(p, models) => {
                    if p == self.session.active_provider && self.session.active_model.is_none() {
                        if let Some(first) = models.first() {
                            self.session.active_model = Some(first.id.clone());
                        }
                    }
                    self.models_cache.insert(p, models);
                }
                BgEvent::Skills(skills) => {
                    self.skills_catalog = skills;
                }
                BgEvent::Mcp(servers) => {
                    self.mcp_servers = servers;
                }
                BgEvent::Plugins(plugins) => {
                    self.plugins_list = plugins;
                }
                BgEvent::Quotas(quotas) => {
                    self.quotas = quotas;
                }
                BgEvent::Diffs(diffs) => {
                    self.diff_entries = diffs;
                    self.diff_selected = 0;
                }
                BgEvent::SearchHits(hits) => {
                    self.search_hits = hits;
                    self.search_selected = 0;
                }
                BgEvent::SidebarFiles(files) => {
                    self.sidebar_files = files;
                    self.sidebar_selected = 0;
                }
                BgEvent::VoiceResult(res) => match res {
                    Ok(text) => {
                        if !self.input.is_empty() && !self.input.ends_with(' ') {
                            self.input.push(' ');
                        }
                        self.input.push_str(&text);
                        self.cursor_pos = self.input.len();
                        self.status_message = format!("Voice captured: {text}");
                    }
                    Err(e) => {
                        self.status_message = e;
                    }
                },
                BgEvent::CompareDelta(p, delta) => {
                    self.compare_outputs.entry(p).or_default().push_str(&delta);
                }
                BgEvent::CompareDone(p) => {
                    self.compare_done.insert(p, true);
                }
                BgEvent::Status(msg) => {
                    self.status_message = msg;
                }
            }
        }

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
                    self.current_activity = "Writing response...".to_string();
                    self.scroll_from_bottom = 0;
                }
                StreamEvent::ToolNote(note) => {
                    self.current_activity = note.clone();
                    self.status_message = note.clone();
                    if self.active_tool_notes.last() != Some(&note) {
                        self.active_tool_notes.push(note);
                    }
                }
                StreamEvent::NativeSessionId(sid) => {
                    let provider = self.session.active_provider;
                    if self.session.provider_sessions.get(&provider) != Some(&sid) {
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
                }
                StreamEvent::Usage(u) => {
                    self.session.usage.add(&u);
                    let _ = self
                        .store
                        .append_record(&self.session.id, &SessionRecord::Usage(u))
                        .await;
                }
                StreamEvent::RateLimited(reason) => {
                    let limited = self.session.active_provider;
                    self.cooldowns
                        .insert(limited, Utc::now() + Duration::minutes(5));
                    self.is_running = false;
                    self.run_started_at = None;
                    self.current_activity.clear();
                    self.stream_rx = None;
                    self.cancel_tx = None;

                    let suggested = self.next_available_provider(limited);
                    self.push_system_note(&format!(
                        "{} hit rate limit: {}",
                        limited.display_name(),
                        reason
                    ))
                    .await;

                    if self.notify_enabled {
                        send_desktop_notification(
                            "Conduit — Rate Limit",
                            &format!("{} hit limit: {}", limited.display_name(), reason),
                        );
                    }

                    if self.notify_enabled {
                        send_desktop_notification(
                            "Conduit — Rate Limit",
                            &format!("{} hit limit: {}", limited.display_name(), reason),
                        );
                    }

                    if self.auto_failover {
                        if let Some(prompt) = self.pending_retry_prompt.clone() {
                            let atts = self.pending_retry_attachments.clone();
                            self.switch_provider_and_model(suggested, None).await;
                            self.start_turn(
                                prompt,
                                atts,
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
                    self.run_started_at = None;
                    self.current_activity.clear();
                    self.stream_rx = None;
                    self.cancel_tx = None;

                    if !self.active_tool_notes.is_empty() {
                        let notes = std::mem::take(&mut self.active_tool_notes);
                        let tool_msg = ChatMessage {
                            id: uuid::Uuid::new_v4().to_string(),
                            role: MessageRole::Tool,
                            content: notes.join("\n"),
                            provider: Some(self.session.active_provider),
                            model: self.session.active_model.clone(),
                            timestamp: Utc::now(),
                            attachments: Vec::new(),
                        };
                        let _ = self
                            .store
                            .append_record(&self.session.id, &SessionRecord::Message(tool_msg.clone()))
                            .await;
                        self.session.messages.push(tool_msg);
                    }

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
                            attachments: Vec::new(),
                        };
                        let _ = self
                            .store
                            .append_record(&self.session.id, &SessionRecord::Message(msg.clone()))
                            .await;
                        self.session.last_turn_provider = Some(provider);
                        self.session.messages.push(msg);
                    }
                    self.pending_retry_prompt = None;
                    if !self.chain_queue.is_empty() {
                        let (next_p, stage_name, stage_prompt) = self.chain_queue.remove(0);
                        self.switch_provider_and_model(next_p, None).await;
                        self.push_system_note(&format!(
                            "Pipeline advancing -> Stage: {stage_name} ({})",
                            next_p.display_name()
                        ))
                        .await;
                        self.start_turn(stage_prompt, Vec::new(), Some(format!("Pipeline stage: {stage_name}")))
                            .await;
                        return;
                    }
                    if self.notify_enabled {
                        send_desktop_notification(
                            "Conduit — Turn Complete",
                            &format!(
                                "{} finished ({} total tokens)",
                                self.session.active_provider.display_name(),
                                self.session.usage.total_tokens
                            ),
                        );
                    }
                    if self.show_sidebar {
                        self.refresh_sidebar_files();
                    }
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

    fn dedicated_mcp_binary(&self) -> String {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("conduit"));
        let mcp_bin_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".conduit")
            .join("bin");
        let _ = std::fs::create_dir_all(&mcp_bin_dir);
        let dedicated_exe = mcp_bin_dir.join(if cfg!(windows) {
            "conduit-mcp.exe"
        } else {
            "conduit-mcp"
        });
        if std::fs::copy(&exe, &dedicated_exe).is_ok() || dedicated_exe.exists() {
            dedicated_exe.to_string_lossy().to_string()
        } else {
            exe.to_string_lossy().to_string()
        }
    }

    async fn handle_computer_command(&mut self, arg: &str) {
        let disable = matches!(arg.trim().to_lowercase().as_str(), "off" | "disable" | "remove");
        let mut servers = discover_mcp_servers(&self.workspace)
            .into_iter()
            .filter(|s| s.source == "conduit" && !s.name.eq_ignore_ascii_case("computer"))
            .collect::<Vec<_>>();

        if disable {
            if let Err(e) = save_conduit_servers(&servers) {
                self.push_system_note(&format!("Failed to update mcp.json: {e}"))
                    .await;
                return;
            }
            self.mcp_servers = discover_mcp_servers(&self.workspace);
            self.push_system_note("Disabled Windows Computer-Use MCP ('computer') in Conduit.")
                .await;
            return;
        }

        servers.push(McpServerConfig {
            name: "computer".to_string(),
            command_or_url: self.dedicated_mcp_binary(),
            args: vec!["mcp-computer".to_string()],
            env: HashMap::new(),
            is_http: false,
            enabled: true,
            source: "conduit".to_string(),
        });

        if let Err(e) = save_conduit_servers(&servers) {
            self.push_system_note(&format!("Failed to save mcp.json: {e}"))
                .await;
            return;
        }
        self.mcp_servers = discover_mcp_servers(&self.workspace);
        self.spawn_mcp_sync();
        self.push_system_note(
            "Enabled Windows Computer-Use MCP ('computer') and synced to Antigravity, Codex, and OpenCode.\n\
             Tools: screenshot, screen_info, list_windows, focus_window, mouse_move, mouse_click, mouse_drag, mouse_scroll, keyboard_type, keyboard_hotkey, launch_app.\n\
             Emergency kill-switch: move mouse to top-left corner (0,0) or press Esc.",
        )
        .await;
    }

    async fn handle_web_command(&mut self, arg: &str) {
        let disable = matches!(arg.trim().to_lowercase().as_str(), "off" | "disable" | "remove");
        let mut servers = discover_mcp_servers(&self.workspace)
            .into_iter()
            .filter(|s| s.source == "conduit" && !s.name.eq_ignore_ascii_case("web"))
            .collect::<Vec<_>>();

        if disable {
            self.web_search = false;
            if let Err(e) = save_conduit_servers(&servers) {
                self.push_system_note(&format!("Failed to update mcp.json: {e}"))
                    .await;
                return;
            }
            self.mcp_servers = discover_mcp_servers(&self.workspace);
            self.push_system_note("Disabled Web Search/Fetch/Crawl MCP ('web') and Codex live search.")
                .await;
            return;
        }

        self.web_search = true;
        servers.push(McpServerConfig {
            name: "web".to_string(),
            command_or_url: self.dedicated_mcp_binary(),
            args: vec!["mcp-web".to_string()],
            env: HashMap::new(),
            is_http: false,
            enabled: true,
            source: "conduit".to_string(),
        });

        if let Err(e) = save_conduit_servers(&servers) {
            self.push_system_note(&format!("Failed to save mcp.json: {e}"))
                .await;
            return;
        }
        self.mcp_servers = discover_mcp_servers(&self.workspace);
        self.spawn_mcp_sync();
        self.push_system_note(
            "Enabled zero-key Web Search MCP ('web') + Codex live search and synced to Antigravity, Codex, and OpenCode.\n\
             Tools: web_search, web_fetch, web_crawl (up to 15 pages).",
        )
        .await;
    }

    async fn handle_browser_command(&mut self, arg: &str) {
        let mode = arg.trim().to_lowercase();
        let mut servers = discover_mcp_servers(&self.workspace)
            .into_iter()
            .filter(|s| {
                s.source == "conduit"
                    && !s.name.eq_ignore_ascii_case("playwright")
                    && !s.name.eq_ignore_ascii_case("brave")
            })
            .collect::<Vec<_>>();

        if matches!(mode.as_str(), "off" | "disable" | "remove") {
            if let Err(e) = save_conduit_servers(&servers) {
                self.push_system_note(&format!("Failed to update mcp.json: {e}"))
                    .await;
                return;
            }
            self.mcp_servers = discover_mcp_servers(&self.workspace);
            self.push_system_note("Disabled Playwright/Brave browser MCP in Conduit.")
                .await;
            return;
        }

        let (name, args, note) = if mode == "brave" {
            (
                "brave",
                vec![
                    "-y".to_string(),
                    "@playwright/mcp@latest".to_string(),
                    "--cdp-endpoint".to_string(),
                    "http://localhost:9222".to_string(),
                ],
                "Enabled Playwright Browser MCP ('brave' -> http://localhost:9222) and synced to Antigravity, Codex, and OpenCode.\n\
                 Make sure Brave is started with: brave.exe --remote-debugging-port=9222",
            )
        } else {
            (
                "playwright",
                vec!["-y".to_string(), "@playwright/mcp@latest".to_string()],
                "Enabled Playwright Browser MCP ('playwright') and synced to Antigravity, Codex, and OpenCode.",
            )
        };

        servers.push(McpServerConfig {
            name: name.to_string(),
            command_or_url: "npx".to_string(),
            args,
            env: HashMap::new(),
            is_http: false,
            enabled: true,
            source: "conduit".to_string(),
        });

        if let Err(e) = save_conduit_servers(&servers) {
            self.push_system_note(&format!("Failed to save mcp.json: {e}"))
                .await;
            return;
        }
        self.mcp_servers = discover_mcp_servers(&self.workspace);
        self.spawn_mcp_sync();
        self.push_system_note(note).await;
    }

    async fn handle_plugin_command(&mut self, arg: &str) {
        let tokens: Vec<&str> = arg.split_whitespace().collect();
        if tokens.is_empty() {
            self.open_plugins_manager();
            return;
        }
        match tokens[0] {
            "create" => {
                if tokens.len() < 2 {
                    self.push_system_note("Usage: /plugin create <name> [description]")
                        .await;
                    return;
                }
                let name = tokens[1];
                let desc = if tokens.len() > 2 {
                    tokens[2..].join(" ")
                } else {
                    "Conduit plugin bundle".to_string()
                };
                match scaffold_plugin(name, &desc) {
                    Ok(dir) => {
                        self.plugins_list = discover_plugins(&self.workspace);
                        self.push_system_note(&format!(
                            "Created plugin '{}' at {} (add skills/*/SKILL.md or mcp.json inside)",
                            name,
                            dir.display()
                        ))
                        .await;
                    }
                    Err(e) => {
                        self.push_system_note(&format!("Failed to create plugin: {e}"))
                            .await;
                    }
                }
            }
            "enable" | "disable" => {
                if tokens.len() < 2 {
                    self.push_system_note("Usage: /plugin enable|disable <name>")
                        .await;
                    return;
                }
                let enable = tokens[0] == "enable";
                let target = tokens[1];
                self.plugins_list = discover_plugins(&self.workspace);
                if let Some(p) = self
                    .plugins_list
                    .iter_mut()
                    .find(|p| p.manifest.name.eq_ignore_ascii_case(target))
                {
                    if let Err(e) = set_plugin_enabled(p, enable) {
                        self.push_system_note(&format!("Failed to update plugin: {e}"))
                            .await;
                        return;
                    }
                    self.skills_catalog = discover_skills(&self.workspace);
                    self.mcp_servers = discover_mcp_servers(&self.workspace);
                    self.push_system_note(&format!(
                        "Plugin '{}' {}.",
                        target,
                        if enable { "enabled" } else { "disabled" }
                    ))
                    .await;
                } else {
                    self.push_system_note(&format!("Plugin not found: {target}"))
                        .await;
                }
            }
            _ => {
                self.push_system_note(
                    "Usage: /plugins | /plugin create <name> [desc] | /plugin enable|disable <name>",
                )
                .await;
            }
        }
    }

    async fn handle_mcp_command(&mut self, arg: &str) {
        let tokens: Vec<&str> = arg.split_whitespace().collect();
        if tokens.is_empty() {
            self.open_mcp_manager();
            return;
        }
        match tokens[0] {
            "sync" => {
                self.mcp_servers = discover_mcp_servers(&self.workspace);
                self.spawn_mcp_sync();
            }
            "add" => {
                if tokens.len() < 3 {
                    self.push_system_note("Usage: /mcp add <name> <commandOrUrl> [args...]")
                        .await;
                    return;
                }
                let name = tokens[1].to_string();
                let cmd_or_url = tokens[2].to_string();
                let args: Vec<String> = tokens[3..].iter().map(|s| s.to_string()).collect();
                let is_http =
                    cmd_or_url.starts_with("http://") || cmd_or_url.starts_with("https://");

                let mut servers = discover_mcp_servers(&self.workspace)
                    .into_iter()
                    .filter(|s| s.source == "conduit" && !s.name.eq_ignore_ascii_case(&name))
                    .collect::<Vec<_>>();
                servers.push(McpServerConfig {
                    name: name.clone(),
                    command_or_url: cmd_or_url,
                    args,
                    env: HashMap::new(),
                    is_http,
                    enabled: true,
                    source: "conduit".to_string(),
                });
                if let Err(e) = save_conduit_servers(&servers) {
                    self.push_system_note(&format!("Failed to save {}: {e}", conduit_mcp_path().display()))
                        .await;
                    return;
                }
                self.mcp_servers = discover_mcp_servers(&self.workspace);
                self.spawn_mcp_sync();
                self.push_system_note(&format!(
                    "Added MCP server '{name}' to {} and started sync to agy/codex/opencode.",
                    conduit_mcp_path().display()
                ))
                .await;
            }
            "remove" | "rm" => {
                if tokens.len() < 2 {
                    self.push_system_note("Usage: /mcp remove <name>").await;
                    return;
                }
                let target = tokens[1];
                let servers = discover_mcp_servers(&self.workspace)
                    .into_iter()
                    .filter(|s| s.source == "conduit" && !s.name.eq_ignore_ascii_case(target))
                    .collect::<Vec<_>>();
                if let Err(e) = save_conduit_servers(&servers) {
                    self.push_system_note(&format!("Failed to update mcp.json: {e}"))
                        .await;
                    return;
                }
                self.mcp_servers = discover_mcp_servers(&self.workspace);
                self.push_system_note(&format!("Removed '{target}' from Conduit MCP config."))
                    .await;
            }
            _ => {
                self.push_system_note("Usage: /mcp | /mcp add <name> <cmdOrUrl> [args...] | /mcp remove <name> | /mcp sync")
                    .await;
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
            "/skills" => {
                self.open_skills_picker();
            }
            "/skill" => {
                if arg.is_empty() {
                    self.open_skills_picker();
                } else {
                    self.toggle_skill(arg);
                }
            }
            "/mcp" => {
                self.handle_mcp_command(arg).await;
            }
            "/computer" => {
                self.handle_computer_command(arg).await;
            }
            "/web" => {
                self.handle_web_command(arg).await;
            }
            "/browser" => {
                self.handle_browser_command(arg).await;
            }
            "/plugins" => {
                self.open_plugins_manager();
            }
            "/plugin" => {
                self.handle_plugin_command(arg).await;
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
            "/usage" => {
                self.open_usage_dashboard();
            }
            "/diff" => {
                self.open_diff_viewer();
            }
            "/undo" => {
                let entries = load_git_diff_entries(&self.workspace).await;
                if let Some(first) = entries.first() {
                    match revert_git_file(&self.workspace, &first.path).await {
                        Ok(msg) => self.push_system_note(&msg).await,
                        Err(e) => self.push_system_note(&format!("Undo error: {e}")).await,
                    }
                } else {
                    self.push_system_note("Working tree is clean — nothing to undo.")
                        .await;
                }
            }
            "/worktree" => {
                if arg.is_empty() {
                    self.push_system_note("Usage: /worktree <name>").await;
                } else {
                    match create_git_worktree(&self.workspace, arg).await {
                        Ok(wt_path) => {
                            self.workspace = wt_path.clone();
                            self.session.workspace = wt_path.to_string_lossy().to_string();
                            self.push_system_note(&format!(
                                "Switched workspace to git worktree: {}",
                                wt_path.display()
                            ))
                            .await;
                        }
                        Err(e) => {
                            self.push_system_note(&format!("Worktree error: {e}"))
                                .await;
                        }
                    }
                }
            }
            "/compare" => {
                if arg.is_empty() {
                    self.push_system_note("Usage: /compare <prompt>").await;
                } else {
                    self.start_compare_arena(arg.to_string());
                }
            }
            "/chain" => {
                if arg.is_empty() {
                    self.push_system_note("Usage: /chain <prompt>").await;
                } else {
                    self.start_chain_pipeline(arg.to_string()).await;
                }
            }
            "/preset" => {
                if arg.is_empty() {
                    self.open_preset_picker();
                } else {
                    self.apply_preset_by_name(arg).await;
                }
            }
            "/compact" => {
                self.compact_session().await;
            }
            "/find" => {
                self.open_search_sessions(arg.to_string());
            }
            "/export" => {
                let target = if arg.is_empty() {
                    self.workspace.join(format!("conduit-{}.md", &self.session.id[..8]))
                } else {
                    let p = PathBuf::from(arg);
                    if p.is_absolute() {
                        p
                    } else {
                        self.workspace.join(p)
                    }
                };
                match export_session_markdown(&self.session, &target) {
                    Ok(p) => {
                        self.push_system_note(&format!("Exported session to {}", p.display()))
                            .await;
                    }
                    Err(e) => {
                        self.push_system_note(&format!("Export failed: {e}")).await;
                    }
                }
            }
            "/mic" => {
                self.start_voice_capture();
            }
            "/autoroute" => {
                self.auto_route = !self.auto_route;
                self.push_system_note(&format!(
                    "Smart auto-routing: {}",
                    if self.auto_route { "ON" } else { "OFF" }
                ))
                .await;
            }
            "/warm" => {
                self.use_warm = !self.use_warm;
                self.push_system_note(&format!(
                    "Warm persistent backends (agy/opencode): {}",
                    if self.use_warm { "ON" } else { "OFF" }
                ))
                .await;
            }
            "/safemode" => {
                self.safe_mode = !self.safe_mode;
                self.push_system_note(&format!(
                    "Safe mode (approval gate): {}",
                    if self.safe_mode { "ON" } else { "OFF" }
                ))
                .await;
            }
            "/notify" => {
                self.notify_enabled = !self.notify_enabled;
                self.push_system_note(&format!(
                    "Desktop notifications: {}",
                    if self.notify_enabled { "ON" } else { "OFF" }
                ))
                .await;
            }
            "/sidebar" => {
                self.toggle_sidebar();
            }
            "/copy-code" => {
                self.copy_last_code_block();
            }
            "/attach" => {
                self.attach_path(arg);
            }
            "/clear-attachments" => {
                self.pending_attachments.clear();
                self.status_message = "Cleared pending attachments.".to_string();
            }
            "/copy" => {
                self.copy_last_response();
            }
            "/tools" => {
                self.toggle_tool_notes();
            }
            "/help" => {
                self.push_system_note(
                    "Commands: /switch, /model, /provider, /sessions, /skills, /mcp, /plugins, /usage, /diff, /undo, /worktree, /compare, /chain, /preset, /compact, /find, /export, /mic, /autoroute, /warm, /safemode, /notify, /sidebar, /copy, /copy-code, /tools, /new, /sync, /autofailover, /quit\n\
                     Shortcuts: Ctrl+P (model), Ctrl+N (next provider), Ctrl+S (sessions), Ctrl+B (file sidebar), Ctrl+V (paste), Alt+C (copy reply), Alt+K (copy code), Ctrl+T (tools), Ctrl+Y (sync), Esc (cancel), Ctrl+Q (quit)",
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

    pub fn insert_char(&mut self, c: char) {
        self.input.insert(self.cursor_pos, c);
        self.cursor_pos += c.len_utf8();
        self.slash_selected = 0;
    }

    pub fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    pub fn backspace(&mut self) {
        if self.cursor_pos == 0 || self.cursor_pos > self.input.len() {
            return;
        }
        let prev = self.input[..self.cursor_pos]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        self.input.drain(prev..self.cursor_pos);
        self.cursor_pos = prev;
        self.slash_selected = 0;
    }

    pub fn delete_char(&mut self) {
        if self.cursor_pos >= self.input.len() {
            return;
        }
        if let Some(ch) = self.input[self.cursor_pos..].chars().next() {
            self.input
                .drain(self.cursor_pos..self.cursor_pos + ch.len_utf8());
            self.slash_selected = 0;
        }
    }

    pub fn move_cursor_left(&mut self) {
        if self.cursor_pos == 0 {
            return;
        }
        self.cursor_pos = self.input[..self.cursor_pos]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
    }

    pub fn move_cursor_right(&mut self) {
        if self.cursor_pos >= self.input.len() {
            return;
        }
        if let Some(ch) = self.input[self.cursor_pos..].chars().next() {
            self.cursor_pos += ch.len_utf8();
        }
    }

    pub fn move_cursor_word_left(&mut self) {
        if self.cursor_pos == 0 {
            return;
        }
        let before = &self.input[..self.cursor_pos];
        let mut iter = before.char_indices().rev().peekable();
        while let Some(&(_, ch)) = iter.peek() {
            if ch.is_whitespace() {
                iter.next();
            } else {
                break;
            }
        }
        let mut target = 0;
        while let Some((idx, ch)) = iter.next() {
            if ch.is_whitespace() {
                break;
            }
            target = idx;
        }
        self.cursor_pos = target;
    }

    pub fn move_cursor_word_right(&mut self) {
        if self.cursor_pos >= self.input.len() {
            return;
        }
        let after = &self.input[self.cursor_pos..];
        let mut offset = 0;
        let mut in_word = false;
        for (idx, ch) in after.char_indices() {
            if ch.is_whitespace() {
                if in_word {
                    offset = idx;
                    break;
                }
            } else {
                in_word = true;
            }
            offset = idx + ch.len_utf8();
        }
        self.cursor_pos = (self.cursor_pos + offset).min(self.input.len());
    }

    pub fn move_cursor_line_start(&mut self) {
        let before = &self.input[..self.cursor_pos];
        self.cursor_pos = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    }

    pub fn move_cursor_line_end(&mut self) {
        let after = &self.input[self.cursor_pos..];
        self.cursor_pos = after
            .find('\n')
            .map(|i| self.cursor_pos + i)
            .unwrap_or(self.input.len());
    }

    pub fn move_cursor_up_or_history(&mut self) {
        let before = &self.input[..self.cursor_pos];
        if let Some(cur_line_start) = before.rfind('\n') {
            let col = before[cur_line_start + 1..].chars().count();
            let prev_line_start = before[..cur_line_start]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let prev_line = &self.input[prev_line_start..cur_line_start];
            let byte_off = prev_line
                .char_indices()
                .nth(col)
                .map(|(i, _)| i)
                .unwrap_or(prev_line.len());
            self.cursor_pos = prev_line_start + byte_off;
        } else {
            self.history_prev();
        }
    }

    pub fn move_cursor_down_or_history(&mut self) {
        let after = &self.input[self.cursor_pos..];
        if let Some(rel_nl) = after.find('\n') {
            let cur_line_start = self.input[..self.cursor_pos]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let col = self.input[cur_line_start..self.cursor_pos].chars().count();
            let next_line_start = self.cursor_pos + rel_nl + 1;
            let next_line_end = self.input[next_line_start..]
                .find('\n')
                .map(|i| next_line_start + i)
                .unwrap_or(self.input.len());
            let next_line = &self.input[next_line_start..next_line_end];
            let byte_off = next_line
                .char_indices()
                .nth(col)
                .map(|(i, _)| i)
                .unwrap_or(next_line.len());
            self.cursor_pos = next_line_start + byte_off;
        } else {
            self.history_next();
        }
    }

    pub fn history_prev(&mut self) {
        if self.input_history.is_empty() {
            return;
        }
        let next_idx = match self.history_index {
            None => {
                self.history_draft = self.input.clone();
                self.input_history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(next_idx);
        self.input = self.input_history[next_idx].clone();
        self.cursor_pos = self.input.len();
    }

    pub fn history_next(&mut self) {
        let Some(idx) = self.history_index else {
            return;
        };
        if idx + 1 < self.input_history.len() {
            let next_idx = idx + 1;
            self.history_index = Some(next_idx);
            self.input = self.input_history[next_idx].clone();
        } else {
            self.history_index = None;
            self.input = std::mem::take(&mut self.history_draft);
        }
        self.cursor_pos = self.input.len();
    }

    pub fn copy_last_response(&mut self) {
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

    pub fn toggle_tool_notes(&mut self) {
        self.show_tool_notes = !self.show_tool_notes;
        self.status_message = format!(
            "Tool activity: {}",
            if self.show_tool_notes { "SHOWN" } else { "COLLAPSED" }
        );
    }

    pub fn copy_last_code_block(&mut self) {
        for msg in self.session.messages.iter().rev() {
            if msg.role == MessageRole::Assistant {
                if let Some(code) = extract_last_code_block(&msg.content) {
                    self.copy_to_clipboard(&code);
                    return;
                }
            }
        }
        self.status_message = "No code block found in replies.".to_string();
    }

    pub fn toggle_sidebar(&mut self) {
        self.show_sidebar = !self.show_sidebar;
        if self.show_sidebar {
            self.sidebar_focused = true;
            self.refresh_sidebar_files();
            self.status_message = "File sidebar opened (Up/Down + Enter to attach, Ctrl+B to close)".to_string();
        } else {
            self.sidebar_focused = false;
            self.status_message = "File sidebar closed.".to_string();
        }
    }

    pub fn refresh_sidebar_files(&mut self) {
        let ws = self.workspace.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let files = tokio::task::spawn_blocking(move || discover_sidebar_files(&ws))
                .await
                .unwrap_or_default();
            let _ = tx.send(BgEvent::SidebarFiles(files));
        });
    }

    pub fn open_usage_dashboard(&mut self) {
        self.modal = ActiveModal::UsageDashboard;
        let tx = self.bg_tx.clone();
        self.status_message = "Refreshing live quota & usage...".to_string();
        tokio::spawn(async move {
            let quotas = fetch_all_quotas().await;
            let _ = tx.send(BgEvent::Quotas(quotas));
            let _ = tx.send(BgEvent::Status("Usage refreshed.".to_string()));
        });
    }

    pub fn open_diff_viewer(&mut self) {
        self.modal = ActiveModal::DiffViewer;
        let ws = self.workspace.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            let diffs = load_git_diff_entries(&ws).await;
            let _ = tx.send(BgEvent::Diffs(diffs));
        });
    }

    pub async fn revert_selected_diff(&mut self) {
        let Some(entry) = self.diff_entries.get(self.diff_selected).cloned() else {
            return;
        };
        if let Ok(msg) = revert_git_file(&self.workspace, &entry.path).await {
            self.status_message = msg;
            let diffs = load_git_diff_entries(&self.workspace).await;
            self.diff_entries = diffs;
            self.diff_selected = self.diff_selected.min(self.diff_entries.len().saturating_sub(1));
        }
    }

    pub fn start_compare_arena(&mut self, prompt: String) {
        self.compare_prompt = prompt.clone();
        self.compare_outputs.clear();
        self.compare_done.clear();
        self.modal = ActiveModal::CompareArena;

        for p in ProviderKind::ALL {
            self.compare_outputs.insert(p, String::new());
            self.compare_done.insert(p, false);

            let reg = self.registry.clone();
            let bg_tx = self.bg_tx.clone();
            let ws = self.workspace.clone();
            let model = self
                .models_cache
                .get(&p)
                .and_then(|v| v.first())
                .map(|m| m.id.clone());
            let pr = prompt.clone();
            let safe = self.safe_mode;
            let web_search = self.web_search;

            tokio::spawn(async move {
                let (tx, mut rx) = mpsc::unbounded_channel();
                let (_ctx, crx) = watch::channel(false);
                let adapter = reg.get(p);
                let req = TurnRequest {
                    prompt: pr,
                    model,
                    workspace: ws,
                    native_session_id: None,
                    attachments: Vec::new(),
                    safe_mode: safe,
                    use_warm: false,
                    web_search,
                };
                tokio::spawn(async move {
                    if let Err(e) = adapter.run_turn(req, tx.clone(), crx).await {
                        let _ = tx.send(StreamEvent::Error(e.to_string()));
                        let _ = tx.send(StreamEvent::Done);
                    }
                });
                while let Some(ev) = rx.recv().await {
                    match ev {
                        StreamEvent::TextDelta(t) => {
                            let _ = bg_tx.send(BgEvent::CompareDelta(p, t));
                        }
                        StreamEvent::Error(e) | StreamEvent::RateLimited(e) => {
                            let _ = bg_tx.send(BgEvent::CompareDelta(p, format!("\n[Error: {e}]")));
                        }
                        StreamEvent::Done => {
                            let _ = bg_tx.send(BgEvent::CompareDone(p));
                            break;
                        }
                        _ => {}
                    }
                }
            });
        }
    }

    pub async fn pick_compare_winner(&mut self, provider: ProviderKind) {
        let Some(output) = self.compare_outputs.get(&provider).cloned() else {
            return;
        };
        if output.trim().is_empty() {
            self.status_message = format!("{} has no output yet.", provider.display_name());
            return;
        }
        let user_msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: MessageRole::User,
            content: self.compare_prompt.clone(),
            provider: None,
            model: None,
            timestamp: Utc::now(),
            attachments: Vec::new(),
        };
        let asst_msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: MessageRole::Assistant,
            content: output,
            provider: Some(provider),
            model: None,
            timestamp: Utc::now(),
            attachments: Vec::new(),
        };
        let _ = self
            .store
            .append_record(&self.session.id, &SessionRecord::Message(user_msg.clone()))
            .await;
        let _ = self
            .store
            .append_record(&self.session.id, &SessionRecord::Message(asst_msg.clone()))
            .await;
        self.session.messages.push(user_msg);
        self.session.messages.push(asst_msg);
        self.session.last_turn_provider = Some(provider);
        self.modal = ActiveModal::None;
        self.status_message = format!("Kept {} response in session.", provider.display_name());
    }

    pub fn open_preset_picker(&mut self) {
        self.presets = builtin_and_user_presets();
        self.preset_selected = 0;
        self.modal = ActiveModal::PresetPicker;
    }

    pub async fn apply_preset_by_name(&mut self, name: &str) {
        self.presets = builtin_and_user_presets();
        if let Some(p) = self
            .presets
            .iter()
            .find(|pr| pr.name.eq_ignore_ascii_case(name))
            .cloned()
        {
            self.apply_preset(p).await;
        } else {
            self.push_system_note(&format!("Preset not found: {name}")).await;
        }
    }

    pub async fn apply_preset(&mut self, preset: PresetProfile) {
        self.safe_mode = preset.safe_mode;
        self.auto_failover = preset.auto_failover;
        for s in &preset.skills {
            if !self.active_skills.iter().any(|a| a.eq_ignore_ascii_case(s)) {
                self.active_skills.push(s.clone());
            }
        }
        self.switch_provider_and_model(preset.provider, preset.model.clone())
            .await;
        self.status_message = format!("Applied preset '{}'", preset.name);
    }

    pub async fn start_chain_pipeline(&mut self, goal: String) {
        let user_msg = ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: MessageRole::User,
            content: format!("[Pipeline] {goal}"),
            provider: None,
            model: None,
            timestamp: Utc::now(),
            attachments: Vec::new(),
        };
        let _ = self
            .store
            .append_record(&self.session.id, &SessionRecord::Message(user_msg.clone()))
            .await;
        self.session.messages.push(user_msg);

        self.chain_queue = vec![
            (
                ProviderKind::Codex,
                "Implement",
                format!("Implement the plan just created for this goal:\n{goal}"),
            ),
            (
                ProviderKind::OpenCode,
                "Review & Verify",
                format!("Review the implementation and verify tests/edge cases for:\n{goal}"),
            ),
        ];

        self.switch_provider_and_model(ProviderKind::Antigravity, None)
            .await;
        self.push_system_note("Pipeline started -> Stage 1: Plan (Antigravity)")
            .await;
        self.start_turn(
            format!("Create a concise, concrete implementation plan for:\n{goal}"),
            Vec::new(),
            None,
        )
        .await;
    }

    pub async fn compact_session(&mut self) {
        if self.session.messages.len() <= 6 {
            self.push_system_note("Session is already compact (<= 6 messages).")
                .await;
            return;
        }
        let split = self.session.messages.len() - 4;
        let summary = build_compacted_summary(&self.session.messages[..split]);
        self.session.compacted_summary = Some(summary.clone());
        self.session.compacted_until = split;
        let _ = self
            .store
            .append_record(
                &self.session.id,
                &SessionRecord::Compact {
                    summary,
                    compacted_until: split,
                    timestamp: Utc::now(),
                },
            )
            .await;
        self.push_system_note(&format!(
            "Compacted {split} older messages into a checkpoint (last 4 retained verbatim)."
        ))
        .await;
    }

    pub fn open_search_sessions(&mut self, query: String) {
        self.search_query = query;
        self.search_selected = 0;
        self.modal = ActiveModal::SearchSessions;
        self.run_search_sessions();
    }

    pub fn run_search_sessions(&mut self) {
        let store = self.store.clone();
        let q = self.search_query.clone();
        let tx = self.bg_tx.clone();
        tokio::spawn(async move {
            if let Ok(hits) = store.search_sessions(&q).await {
                let _ = tx.send(BgEvent::SearchHits(hits));
            }
        });
    }

    pub fn start_voice_capture(&mut self) {
        let tx = self.bg_tx.clone();
        self.status_message = "Listening on microphone (up to 8s)...".to_string();
        tokio::spawn(async move {
            let res = capture_voice_prompt().await.map_err(|e| e.to_string());
            let _ = tx.send(BgEvent::VoiceResult(res));
        });
    }
}
