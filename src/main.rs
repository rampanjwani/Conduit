mod app;
mod handoff;
mod providers;
mod store;
mod types;
mod ui;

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

fn parse_cli_args() -> (PathBuf, PathBuf, ProviderKind, Option<String>) {
    let mut workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut sessions_dir = JsonlSessionStore::default_dir();
    let mut provider = ProviderKind::Antigravity;
    let mut model = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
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

    (workspace, sessions_dir, provider, model)
}

#[tokio::main]
async fn main() -> Result<()> {
    let (workspace, sessions_dir, initial_provider, initial_model) = parse_cli_args();

    let store: Arc<dyn SessionStore> = Arc::new(JsonlSessionStore::new(sessions_dir)?);
    let registry = Arc::new(ProviderRegistry::new());
    let mut app = App::new(
        workspace,
        store,
        registry,
        initial_provider,
        initial_model,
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
                        app.refresh_models(app.switcher_provider).await;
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
                        app.switch_provider_and_model(suggested, None).await;
                        app.start_turn(
                            prompt,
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
        KeyCode::Enter => app.submit_input().await,
        KeyCode::PageUp => {
            let max = app.max_scroll.get();
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(8).min(max);
        }
        KeyCode::PageDown => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(8);
        }
        KeyCode::Up if key.modifiers.contains(KeyModifiers::CONTROL) || app.input.is_empty() => {
            let max = app.max_scroll.get();
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_add(2).min(max);
        }
        KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) || app.input.is_empty() => {
            app.scroll_from_bottom = app.scroll_from_bottom.saturating_sub(2);
        }
        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) || app.input.is_empty() => {
            app.scroll_from_bottom = app.max_scroll.get();
        }
        KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) || app.input.is_empty() => {
            app.scroll_from_bottom = 0;
        }
        KeyCode::Left => {
            app.cursor_pos = app.cursor_pos.saturating_sub(1);
        }
        KeyCode::Right => {
            if app.cursor_pos < app.input.len() {
                app.cursor_pos += 1;
            }
        }
        KeyCode::Backspace => {
            if app.cursor_pos > 0 && app.cursor_pos <= app.input.len() {
                app.cursor_pos -= 1;
                app.input.remove(app.cursor_pos);
                app.slash_selected = 0;
            }
        }
        KeyCode::Char(c) => {
            app.input.insert(app.cursor_pos, c);
            app.cursor_pos += c.len_utf8();
            app.slash_selected = 0;
        }
        _ => {}
    }
}
