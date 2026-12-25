mod app;
mod computer;
mod daemon;
mod handoff;
mod mcp;
mod plugins;
mod providers;
mod quota;
mod skills;
mod store;
mod types;
mod ui;
mod web_mcp;
mod workflow;

use crate::app::{ActiveModal, App};
use crate::providers::ProviderRegistry;
use crate::store::{JsonlSessionStore, SessionStore};
use crate::types::ProviderKind;
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

enum CliMode {
    Tui,
    Serve { bind: String },
    Attach { addr: String },
    McpComputer,
    McpWeb,
}

fn parse_cli_args() -> (CliMode, PathBuf, PathBuf, ProviderKind, Option<String>) {
    let mut mode = CliMode::Tui;
    let mut workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut sessions_dir = JsonlSessionStore::default_dir();
    let mut provider = ProviderKind::Antigravity;
    let mut model = None;

    let mut args = std::env::args().skip(1).peekable();
    if let Some(first) = args.peek().map(String::as_str) {
        match first {
            "serve" => {
                args.next();
                mode = CliMode::Serve {
                    bind: "0.0.0.0:7878".to_string(),
                };
            }
            "attach" => {
                args.next();
                let addr = args
                    .next()
                    .unwrap_or_else(|| "127.0.0.1:7878".to_string());
                mode = CliMode::Attach { addr };
            }
            "mcp-computer" => {
                args.next();
                mode = CliMode::McpComputer;
            }
            "mcp-web" => {
                args.next();
                mode = CliMode::McpWeb;
            }
            _ => {}
        }
    }

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => {
                if let Some(v) = args.next() {
                    if let CliMode::Serve { bind } = &mut mode {
                        *bind = v;
                    }
                }
            }
            "--dir" | "-C" => {
                if let Some(v) = args.next() {
                    workspace = PathBuf::from(v);
                }
            }
            "--sessions-dir" => {
                if let Some(v) = args.next() {
                    sessions_dir = PathBuf::from(v);
                }
            }
            "--provider" | "-p" => {
                if let Some(v) = args.next() {
                    if let Some(p) = ProviderKind::from_str_loose(&v) {
                        provider = p;
                    }
                }
            }
            "--model" | "-m" => {
                model = args.next();
            }
            _ => {}
        }
    }

    (mode, workspace, sessions_dir, provider, model)
}

#[tokio::main]
async fn main() -> Result<()> {
    let (mode, workspace, sessions_dir, initial_provider, initial_model) = parse_cli_args();

    let remote_addr = match mode {
        CliMode::Serve { bind } => {
            return daemon::run_daemon_server(&bind, workspace).await;
        }
        CliMode::McpComputer => {
            return computer::run_mcp_computer_server().await;
        }
        CliMode::McpWeb => {
            return web_mcp::run_mcp_web_server().await;
        }
        CliMode::Attach { addr } => Some(addr),
        CliMode::Tui => None,
    };

    let store: Arc<dyn SessionStore> = Arc::new(JsonlSessionStore::new(sessions_dir)?);
    let registry = Arc::new(ProviderRegistry::new());
    let mut app = App::new(
        workspace,
        store,
        registry,
        initial_provider,
        initial_model,
        remote_addr,
    )
    .await;

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_event_loop(&mut terminal, &mut app).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    res
}

fn mouse_to_chat_pos(app: &App, col: u16, row: u16) -> Option<(usize, usize)> {
    let area = app.chat_area.get();
    if area.width < 3 || area.height < 3 {
        return None;
    }
    let inner_x = area.x + 1;
    let inner_y = area.y + 1;
    let inner_right = area.x + area.width - 1;
    let inner_bottom = area.y + area.height - 1;
    if row < inner_y || row >= inner_bottom || col < inner_x || col >= inner_right {
        return None;
    }
    let line_idx = app.scroll_offset.get() as usize + (row - inner_y) as usize;
    let char_col = (col - inner_x) as usize;
    Some((line_idx, char_col))
}

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> Result<()> {
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));

    loop {
        terminal.draw(|f| ui::draw(f, app))?;

        if app.should_quit {
            break;
        }

        tokio::select! {
            _ = tick.tick() => {
                app.poll_stream().await;
            }
            maybe_ev = events.next() => {
                match maybe_ev {
                    Some(Ok(Event::Key(key))) => handle_key(app, key).await,
                    Some(Ok(Event::Mouse(mouse))) if app.modal == ActiveModal::None => {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                let max = app.max_scroll.get();
                                app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(3).min(max);
                            }
                            MouseEventKind::ScrollDown => {
                                app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(3);
                            }
                            MouseEventKind::Down(MouseButton::Left) => {
                                if let Some(pos) = mouse_to_chat_pos(app, mouse.column, mouse.row) {
                                    app.selection = Some((pos, pos));
                                } else {
                                    app.selection = None;
                                }
                            }
                            MouseEventKind::Drag(MouseButton::Left) => {
                                if let Some((anchor, _)) = app.selection {
                                    let area = app.chat_area.get();
                                    let clamped_col = mouse
                                        .column
                                        .clamp(area.x + 1, (area.x + area.width).saturating_sub(2));
                                    let clamped_row = mouse
                                        .row
                                        .clamp(area.y + 1, (area.y + area.height).saturating_sub(2));
                                    if let Some(pos) = mouse_to_chat_pos(app, clamped_col, clamped_row) {
                                        app.selection = Some((anchor, pos));
                                    }
                                }
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                if let Some(text) = app.extract_selected_text() {
                                    app.copy_to_clipboard(&text);
                                } else {
                                    app.selection = None;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

async fn handle_key(app: &mut App, key: KeyEvent) {
    // Windows crossterm emits both Press and Release events; ignore Release to avoid double-typing.
    if key.kind == KeyEventKind::Release {
        return;
    }

    // Global quit
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q') {
        app.cancel_running();
        app.should_quit = true;
        return;
    }

    // Modal key handling
    match &app.modal {
        ActiveModal::ModelSwitcher => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Tab => {
                    app.switcher_provider = app.switcher_provider.next();
                    app.switcher_selected = 0;
                    if !app.models_cache.contains_key(&app.switcher_provider) {
                        app.spawn_refresh_models(app.switcher_provider);
                    }
                }
                KeyCode::Up => {
                    app.switcher_selected = app.switcher_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    let len = app.filtered_models().len();
                    if app.switcher_selected + 1 < len {
                        app.switcher_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    let chosen = if key.modifiers.contains(KeyModifiers::CONTROL)
                        && !app.switcher_filter.trim().is_empty()
                    {
                        Some(app.switcher_filter.trim().to_string())
                    } else {
                        app.filtered_models()
                            .get(app.switcher_selected)
                            .map(|m| m.id.clone())
                            .or_else(|| {
                                if app.switcher_filter.trim().is_empty() {
                                    None
                                } else {
                                    Some(app.switcher_filter.trim().to_string())
                                }
                            })
                    };
                    let target = app.switcher_provider;
                    app.modal = ActiveModal::None;
                    app.switch_provider_and_model(target, chosen).await;
                }
                KeyCode::Backspace => {
                    app.switcher_filter.pop();
                    app.switcher_selected = 0;
                }
                KeyCode::Char(c) => {
                    app.switcher_filter.push(c);
                    app.switcher_selected = 0;
                }
                _ => {}
            }
            return;
        }
        ActiveModal::SessionPicker => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.sessions_selected = app.sessions_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if app.sessions_selected + 1 < app.sessions_list.len() {
                        app.sessions_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(meta) = app.sessions_list.get(app.sessions_selected).cloned() {
                        if let Ok(loaded) = app.store.load_session(&meta.id).await {
                            app.session = loaded;
                            app.scroll_from_bottom = 0;
                            app.status_message = format!("Loaded session: {}", meta.title);
                        }
                    }
                    app.modal = ActiveModal::None;
                }
                _ => {}
            }
            return;
        }
        ActiveModal::SkillsPicker => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.skills_selected = app.skills_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    let len = app.filtered_skills().len();
                    if app.skills_selected + 1 < len {
                        app.skills_selected += 1;
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ')
                    if key.code == KeyCode::Enter || app.skills_filter.is_empty() =>
                {
                    if let Some(name) = app
                        .filtered_skills()
                        .get(app.skills_selected)
                        .map(|s| s.name.clone())
                    {
                        app.toggle_skill(&name);
                    }
                }
                KeyCode::Backspace => {
                    app.skills_filter.pop();
                    app.skills_selected = 0;
                }
                KeyCode::Char(c) => {
                    app.skills_filter.push(c);
                    app.skills_selected = 0;
                }
                _ => {}
            }
            return;
        }
        ActiveModal::McpManager => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.mcp_selected = app.mcp_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if app.mcp_selected + 1 < app.mcp_servers.len() {
                        app.mcp_selected += 1;
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    app.toggle_mcp_selected();
                }
                KeyCode::Char('s') | KeyCode::Char('S') => {
                    app.spawn_mcp_sync();
                }
                _ => {}
            }
            return;
        }
        ActiveModal::PluginsManager => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.plugins_selected = app.plugins_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if app.plugins_selected + 1 < app.plugins_list.len() {
                        app.plugins_selected += 1;
                    }
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    app.toggle_plugin_selected();
                }
                _ => {}
            }
            return;
        }
        ActiveModal::UsageDashboard => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    app.open_usage_dashboard();
                }
                _ => {}
            }
            return;
        }
        ActiveModal::DiffViewer => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.diff_selected = app.diff_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if app.diff_selected + 1 < app.diff_entries.len() {
                        app.diff_selected += 1;
                    }
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    app.revert_selected_diff().await;
                }
                _ => {}
            }
            return;
        }
        ActiveModal::CompareArena => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Char('1') => app.pick_compare_winner(ProviderKind::Antigravity).await,
                KeyCode::Char('2') => app.pick_compare_winner(ProviderKind::Codex).await,
                KeyCode::Char('3') => app.pick_compare_winner(ProviderKind::OpenCode).await,
                _ => {}
            }
            return;
        }
        ActiveModal::PresetPicker => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.preset_selected = app.preset_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if app.preset_selected + 1 < app.presets.len() {
                        app.preset_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(p) = app.presets.get(app.preset_selected).cloned() {
                        app.modal = ActiveModal::None;
                        app.apply_preset(p).await;
                    }
                }
                _ => {}
            }
            return;
        }
        ActiveModal::SearchSessions => {
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Up => {
                    app.search_selected = app.search_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if app.search_selected + 1 < app.search_hits.len() {
                        app.search_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(hit) = app.search_hits.get(app.search_selected).cloned() {
                        if let Ok(loaded) = app.store.load_session(&hit.session_id).await {
                            app.session = loaded;
                            app.scroll_from_bottom = 0;
                            app.status_message = format!("Opened session: {}", hit.title);
                        }
                    }
                    app.modal = ActiveModal::None;
                }
                KeyCode::Backspace => {
                    app.search_query.pop();
                    app.run_search_sessions();
                }
                KeyCode::Char(c) => {
                    app.search_query.push(c);
                    app.run_search_sessions();
                }
                _ => {}
            }
            return;
        }
        ActiveModal::ApprovalGate { prompt, attachments } => {
            let p = prompt.clone();
            let a = attachments.clone();
            match key.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.modal = ActiveModal::None;
                    app.execute_user_prompt(p, a).await;
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    app.modal = ActiveModal::None;
                    app.status_message = "Action denied by user.".to_string();
                }
                _ => {}
            }
            return;
        }
        ActiveModal::RateLimitFailover {
            limited_provider,
            reason,
            suggested_provider,
        } => {
            let limited = *limited_provider;
            let reason = reason.clone();
            let suggested = *suggested_provider;
            match key.code {
                KeyCode::Esc => app.modal = ActiveModal::None,
                KeyCode::Tab => {
                    app.modal = ActiveModal::RateLimitFailover {
                        limited_provider: limited,
                        reason,
                        suggested_provider: app.next_available_provider(suggested),
                    };
                }
                KeyCode::Enter => {
                    app.modal = ActiveModal::None;
                    if let Some(prompt) = app.pending_retry_prompt.clone() {
                        let atts = app.pending_retry_attachments.clone();
                        app.switch_provider_and_model(suggested, None).await;
                        app.start_turn(
                            prompt,
                            atts,
                            Some(format!("{} hit rate limit", limited.display_name())),
                        )
                        .await;
                    }
                }
                _ => {}
            }
            return;
        }
        ActiveModal::None => {}
    }

    // Main screen shortcuts
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('p') => {
                app.open_model_switcher().await;
                return;
            }
            KeyCode::Char('n') => {
                let next = app.session.active_provider.next();
                app.switch_provider_and_model(next, None).await;
                return;
            }
            KeyCode::Char('s') => {
                app.open_session_picker().await;
                return;
            }
            KeyCode::Char('y') => {
                if let Ok(msg) = crate::store::git_sync_sessions(app.store.root_dir()).await {
                    app.push_system_note(&msg).await;
                }
                return;
            }
            KeyCode::Char('t') => {
                app.toggle_tool_notes();
                return;
            }
            KeyCode::Char('b') => {
                app.toggle_sidebar();
                return;
            }
            KeyCode::Char('j') => {
                if !app.is_running {
                    app.insert_newline();
                }
                return;
            }
            KeyCode::Char('v') => {
                if !app.is_running {
                    app.paste_from_clipboard();
                }
                return;
            }
            KeyCode::Left => {
                app.move_cursor_word_left();
                return;
            }
            KeyCode::Right => {
                app.move_cursor_word_right();
                return;
            }
            KeyCode::Char('c') => {
                if let Some(text) = app.extract_selected_text() {
                    app.copy_to_clipboard(&text);
                    app.selection = None;
                } else if app.is_running {
                    app.cancel_running();
                } else {
                    app.should_quit = true;
                }
                return;
            }
            _ => {}
        }
    }

    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('c') {
        app.copy_last_response();
        return;
    }
    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('k') {
        app.copy_last_code_block();
        return;
    }

    if app.show_sidebar && key.code == KeyCode::Tab && app.filtered_slash_commands().is_empty() {
        app.sidebar_focused = !app.sidebar_focused;
        return;
    }

    if app.show_sidebar && app.sidebar_focused {
        match key.code {
            KeyCode::Esc => {
                app.sidebar_focused = false;
                return;
            }
            KeyCode::Up => {
                app.sidebar_selected = app.sidebar_selected.saturating_sub(1);
                return;
            }
            KeyCode::Down => {
                if app.sidebar_selected + 1 < app.sidebar_files.len() {
                    app.sidebar_selected += 1;
                }
                return;
            }
            KeyCode::Enter => {
                if let Some(f) = app.sidebar_files.get(app.sidebar_selected).cloned() {
                    app.attach_path(&f.rel_path);
                    app.sidebar_focused = false;
                }
                return;
            }
            _ => {}
        }
    }

    if key.code == KeyCode::Esc && app.is_running {
        app.cancel_running();
        return;
    }

    let slash_matches = if !app.is_running {
        app.filtered_slash_commands()
    } else {
        Vec::new()
    };

    if !slash_matches.is_empty() {
        let len = slash_matches.len();
        let selected = app.slash_selected.min(len.saturating_sub(1));
        match key.code {
            KeyCode::Up => {
                app.slash_selected = selected.saturating_sub(1);
                return;
            }
            KeyCode::Down => {
                if selected + 1 < len {
                    app.slash_selected = selected + 1;
                }
                return;
            }
            KeyCode::Tab => {
                let cmd = slash_matches[selected];
                app.input = if cmd.takes_arg {
                    format!("{} ", cmd.name)
                } else {
                    cmd.name.to_string()
                };
                app.cursor_pos = app.input.len();
                app.slash_selected = 0;
                return;
            }
            KeyCode::Enter => {
                let cmd = slash_matches[selected];
                if cmd.takes_arg && app.input.trim() != cmd.name {
                    app.input = format!("{} ", cmd.name);
                    app.cursor_pos = app.input.len();
                    app.slash_selected = 0;
                } else {
                    app.input = cmd.name.to_string();
                    app.cursor_pos = app.input.len();
                    app.slash_selected = 0;
                    app.submit_input().await;
                }
                return;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::Enter
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
        {
            if !app.is_running {
                app.insert_newline();
            }
        }
        KeyCode::Enter => app.submit_input().await,
        KeyCode::PageUp => {
            let max = app.max_scroll.get();
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(8).min(max);
        }
        KeyCode::PageDown => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(8);
        }
        KeyCode::Up if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let max = app.max_scroll.get();
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(2).min(max);
        }
        KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(2);
        }
        KeyCode::Up => {
            if !app.is_running {
                app.move_cursor_up_or_history();
            }
        }
        KeyCode::Down => {
            if !app.is_running {
                app.move_cursor_down_or_history();
            }
        }
        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) || app.input.is_empty() => {
            app.scroll_from_bottom = app.max_scroll.get();
        }
        KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) || app.input.is_empty() => {
            app.scroll_from_bottom = 0;
        }
        KeyCode::Home => app.move_cursor_line_start(),
        KeyCode::End => app.move_cursor_line_end(),
        KeyCode::Left => app.move_cursor_left(),
        KeyCode::Right => app.move_cursor_right(),
        KeyCode::Backspace => app.backspace(),
        KeyCode::Delete => app.delete_char(),
        KeyCode::Char(c) => app.insert_char(c),
        _ => {}
    }
}
