use crate::app::{ActiveModal, App};
use crate::types::{MessageRole, ProviderKind};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use ratatui::Frame;

pub fn draw(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header / status bar
            Constraint::Min(5),    // Chat timeline
            Constraint::Length(3), // Input box
            Constraint::Length(1), // Footer hints
        ])
        .split(frame.area());

    draw_header(frame, app, chunks[0]);
    draw_timeline(frame, app, chunks[1]);
    draw_input(frame, app, chunks[2]);
    draw_footer(frame, app, chunks[3]);

    match &app.modal {
        ActiveModal::None => {
            if !app.is_running {
                draw_slash_autocomplete(frame, app, chunks[2]);
            }
        }
        ActiveModal::ModelSwitcher => draw_model_switcher(frame, app),
        ActiveModal::SessionPicker => draw_session_picker(frame, app),
        ActiveModal::RateLimitFailover {
            limited_provider,
            reason,
            suggested_provider,
        } => draw_failover_modal(frame, *limited_provider, reason, *suggested_provider),
    }
}

fn provider_color(p: ProviderKind) -> Color {
    match p {
        ProviderKind::Antigravity => Color::Cyan,
        ProviderKind::Codex => Color::Green,
        ProviderKind::OpenCode => Color::Magenta,
    }
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let p = app.session.active_provider;
    let model = app
        .session
        .active_model
        .as_deref()
        .unwrap_or("default");

    let mut spans = vec![
        Span::styled(
            " CONDUIT ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            format!("[{}]", p.display_name()),
            Style::default()
                .fg(provider_color(p))
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(model, Style::default().fg(Color::Yellow)),
        Span::raw("  |  "),
        Span::styled(
            app.workspace.to_string_lossy().to_string(),
            Style::default().fg(Color::DarkGray),
        ),
    ];

    for kind in ProviderKind::ALL {
        if app.is_on_cooldown(kind) {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                format!("!{}:LIMITED", kind.cli_id()),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
        }
    }

    let header = Paragraph::new(Line::from(spans)).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" Session: {} ", app.session.title)),
    );
    frame.render_widget(header, area);
}

fn wrap_text_styled(text: &str, style: Style, width: usize) -> Vec<(String, Style)> {
    if width == 0 {
        return vec![(text.to_string(), style)];
    }
    if text.is_empty() {
        return vec![(String::new(), style)];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for ch in text.chars() {
        if current_len >= width {
            out.push((std::mem::take(&mut current), style));
            current_len = 0;
        }
        current.push(ch);
        current_len += 1;
    }
    out.push((current, style));
    out
}

fn draw_timeline(frame: &mut Frame, app: &App, area: Rect) {
    app.chat_area.set(area);
    let w = area.width.saturating_sub(2).max(1) as usize;
    let mut visual_lines: Vec<(String, Style)> = Vec::new();

    if app.session.messages.is_empty() && app.streaming_buffer.is_empty() {
        visual_lines.extend(wrap_text_styled(
            "Welcome to Conduit! Type a prompt below, or press Ctrl+P to switch provider/model.",
            Style::default().fg(Color::DarkGray),
            w,
        ));
    }

    for msg in &app.session.messages {
        let (label, color) = match msg.role {
            MessageRole::User => ("You".to_string(), Color::Blue),
            MessageRole::Assistant => {
                let p = msg
                    .provider
                    .map(|p| p.display_name())
                    .unwrap_or("Assistant");
                let m = msg.model.as_deref().unwrap_or("");
                (
                    if m.is_empty() {
                        p.to_string()
                    } else {
                        format!("{p} ({m})")
                    },
                    msg.provider.map(provider_color).unwrap_or(Color::Green),
                )
            }
            MessageRole::System => ("System".to_string(), Color::Yellow),
            MessageRole::Tool => ("Tool".to_string(), Color::DarkGray),
        };

        visual_lines.extend(wrap_text_styled(
            &format!("── {label} ──"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            w,
        ));
        for l in msg.content.lines() {
            visual_lines.extend(wrap_text_styled(l, Style::default(), w));
        }
        visual_lines.push((String::new(), Style::default()));
    }

    if app.is_running {
        let p = app.session.active_provider;
        visual_lines.extend(wrap_text_styled(
            &format!("── {} (streaming...) ──", p.display_name()),
            Style::default()
                .fg(provider_color(p))
                .add_modifier(Modifier::BOLD),
            w,
        ));
        for l in app.streaming_buffer.lines() {
            visual_lines.extend(wrap_text_styled(l, Style::default(), w));
        }
    }

    // Store exact wrapped strings for mouse selection / clipboard copy.
    {
        let mut stored = app.rendered_lines.borrow_mut();
        stored.clear();
        stored.extend(visual_lines.iter().map(|(s, _)| s.clone()));
    }

    let inner_height = area.height.saturating_sub(2) as usize;
    let total = visual_lines.len();
    let max_scroll = total.saturating_sub(inner_height) as u16;
    app.max_scroll.set(max_scroll);
    let offset = max_scroll.saturating_sub(app.scroll_from_bottom.min(max_scroll));
    app.scroll_offset.set(offset);

    let sel = app.normalized_selection();
    let sel_style = Style::default().bg(Color::Blue).fg(Color::White);

    let lines: Vec<Line> = visual_lines
        .into_iter()
        .enumerate()
        .map(|(idx, (text, base_style))| {
            if let Some(((s_line, s_col), (e_line, e_col))) = sel {
                if idx >= s_line && idx <= e_line {
                    let chars: Vec<char> = text.chars().collect();
                    let from = if idx == s_line { s_col.min(chars.len()) } else { 0 };
                    let to = if idx == e_line {
                        e_col.min(chars.len())
                    } else {
                        chars.len()
                    };
                    if from < to {
                        let before: String = chars[..from].iter().collect();
                        let mid: String = chars[from..to].iter().collect();
                        let after: String = chars[to..].iter().collect();
                        return Line::from(vec![
                            Span::styled(before, base_style),
                            Span::styled(mid, sel_style),
                            Span::styled(after, base_style),
                        ]);
                    }
                }
            }
            Line::from(Span::styled(text, base_style))
        })
        .collect();

    let para = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(
        if app.scroll_from_bottom > 0 {
            " Conversation (scrolled — End/PgDn to bottom) "
        } else {
            " Conversation (drag to select & copy | /copy) "
        },
    ));

    frame.render_widget(para.scroll((offset, 0)), area);

    if max_scroll > 0 {
        let mut scrollbar_state =
            ScrollbarState::new(max_scroll as usize).position(offset as usize);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(Some("▲"))
            .end_symbol(Some("▼"));
        frame.render_stateful_widget(scrollbar, area, &mut scrollbar_state);
    }
}

fn draw_input(frame: &mut Frame, app: &App, area: Rect) {
    let title = if app.is_running {
        " Running (Esc to cancel) "
    } else {
        " Prompt (/help for commands) "
    };
    let input = Paragraph::new(app.input.as_str())
        .block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(input, area);

    if app.modal == ActiveModal::None && !app.is_running {
        let x = area.x + 1 + app.cursor_pos as u16;
        let y = area.y + 1;
        frame.set_cursor_position((x.min(area.right().saturating_sub(2)), y));
    }
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let footer = Paragraph::new(Span::styled(
        format!(
            " {}  |  Auto-failover: {}",
            app.status_message,
            if app.auto_failover { "ON" } else { "OFF" }
        ),
        Style::default().fg(Color::DarkGray),
    ));
    frame.render_widget(footer, area);
}

fn draw_slash_autocomplete(frame: &mut Frame, app: &App, input_area: Rect) {
    let matches = app.filtered_slash_commands();
    if matches.is_empty() {
        return;
    }

    let height = (matches.len() as u16 + 2).min(11);
    let y = input_area.y.saturating_sub(height);
    let width = input_area.width.min(72);
    let area = Rect::new(input_area.x, y, width, height);

    frame.render_widget(Clear, area);

    let selected = app.slash_selected.min(matches.len().saturating_sub(1));
    let items: Vec<ListItem> = matches
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let is_sel = i == selected;
            let prefix = if is_sel { "> " } else { "  " };
            let name_style = if is_sel {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Cyan)
            };
            let desc_style = if is_sel {
                Style::default().fg(Color::White)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{prefix}{:<14}", cmd.name), name_style),
                Span::styled(cmd.description, desc_style),
            ]))
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Commands (Tab: complete | Up/Down: select) "),
    );
    frame.render_widget(list, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn draw_model_switcher(frame: &mut Frame, app: &App) {
    let area = centered_rect(72, 70, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(area);

    // Provider tabs
    let mut tab_spans = Vec::new();
    for p in ProviderKind::ALL {
        let active = p == app.switcher_provider;
        let avail = *app.available_providers.get(&p).unwrap_or(&true);
        let label = if avail {
            format!(" {} ", p.display_name())
        } else {
            format!(" {} (missing) ", p.display_name())
        };
        let style = if active {
            Style::default()
                .fg(Color::Black)
                .bg(provider_color(p))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        tab_spans.push(Span::styled(label, style));
        tab_spans.push(Span::raw("  "));
    }

    let tabs = Paragraph::new(Line::from(tab_spans)).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Switch Provider & Model (Tab: next provider) "),
    );
    frame.render_widget(tabs, chunks[0]);

    let filter = Paragraph::new(app.switcher_filter.as_str()).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Filter (or type custom model & press Ctrl+Enter) "),
    );
    frame.render_widget(filter, chunks[1]);

    let models = app.filtered_models();
    let items: Vec<ListItem> = models
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let prefix = if i == app.switcher_selected { "> " } else { "  " };
            let style = if i == app.switcher_selected {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let text = if m.display_name != m.id {
                format!("{prefix}{}  ({})", m.id, m.display_name)
            } else {
                format!("{prefix}{}", m.id)
            };
            ListItem::new(text).style(style)
        })
        .collect();

    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(" Models "));
    frame.render_widget(list, chunks[2]);

    let hint = Paragraph::new(" Enter: select  |  Tab: switch provider  |  Esc: close ")
        .style(Style::default().fg(Color::DarkGray));
    frame.render_widget(hint, chunks[3]);
}

fn draw_session_picker(frame: &mut Frame, app: &App) {
    let area = centered_rect(75, 65, frame.area());
    frame.render_widget(Clear, area);

    let items: Vec<ListItem> = app
        .sessions_list
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let prefix = if i == app.sessions_selected { "> " } else { "  " };
            let style = if i == app.sessions_selected {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(format!(
                "{prefix}{} [{} / {} msgs] ({})",
                s.title,
                s.active_provider.display_name(),
                s.message_count,
                s.updated_at.format("%Y-%m-%d %H:%M")
            ))
            .style(style)
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Resume Session (Enter: load | Esc: close) "),
    );
    frame.render_widget(list, area);
}

fn draw_failover_modal(
    frame: &mut Frame,
    limited: ProviderKind,
    reason: &str,
    suggested: ProviderKind,
) {
    let area = centered_rect(65, 35, frame.area());
    frame.render_widget(Clear, area);

    let text = vec![
        Line::from(Span::styled(
            format!("{} hit a rate/usage limit!", limited.display_name()),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("Details: {reason}")),
        Line::from(""),
        Line::from(Span::styled(
            format!(
                "Press Enter to switch to {} with full context handoff and retry your prompt.",
                suggested.display_name()
            ),
            Style::default().fg(Color::Green),
        )),
        Line::from("Press Tab to cycle target provider, or Esc to dismiss."),
    ];

    let modal = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Rate-Limit Failover "),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(modal, area);
}
