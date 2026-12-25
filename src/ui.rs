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
    let input_width = frame.area().width.saturating_sub(2).max(1) as usize;
    let (input_lines, _, _) = layout_input_lines(&app.input, app.cursor_pos, input_width);
    let input_height = (input_lines.len() as u16 + 2).clamp(3, 8);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),            // Header / status bar
            Constraint::Min(5),               // Chat timeline
            Constraint::Length(input_height), // Auto-growing multi-line input box
            Constraint::Length(1),            // Footer hints
        ])
        .split(frame.area());

    draw_header(frame, app, chunks[0]);
    if app.show_sidebar {
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(26), Constraint::Percentage(74)])
            .split(chunks[1]);
        draw_sidebar(frame, app, body[0]);
        draw_timeline(frame, app, body[1]);
    } else {
        draw_timeline(frame, app, chunks[1]);
    }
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
        ActiveModal::SkillsPicker => draw_skills_picker(frame, app),
        ActiveModal::McpManager => draw_mcp_manager(frame, app),
        ActiveModal::PluginsManager => draw_plugins_manager(frame, app),
        ActiveModal::UsageDashboard => draw_usage_dashboard(frame, app),
        ActiveModal::DiffViewer => draw_diff_viewer(frame, app),
        ActiveModal::CompareArena => draw_compare_arena(frame, app),
        ActiveModal::PresetPicker => draw_preset_picker(frame, app),
        ActiveModal::SearchSessions => draw_search_sessions(frame, app),
        ActiveModal::ApprovalGate { prompt, .. } => draw_approval_gate(frame, app, prompt),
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

    if let Some(addr) = &app.remote_addr {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            format!("[REMOTE:{addr}]"),
            Style::default().fg(Color::LightMagenta).add_modifier(Modifier::BOLD),
        ));
    }

    if app.session.usage.total_tokens > 0 {
        spans.push(Span::raw("  |  "));
        spans.push(Span::styled(
            format!("{} tok", app.session.usage.total_tokens),
            Style::default().fg(Color::LightGreen),
        ));
    }

    if let Some(agy_q) = app
        .quotas
        .iter()
        .find(|q| q.provider == ProviderKind::Antigravity)
        .and_then(|q| q.remaining_pct)
    {
        spans.push(Span::raw("  |  "));
        spans.push(Span::styled(
            format!("agy:{agy_q}%"),
            Style::default().fg(if agy_q <= 15 { Color::Red } else { Color::Cyan }),
        ));
    }

    if !app.active_skills.is_empty() {
        spans.push(Span::raw("  |  "));
        spans.push(Span::styled(
            format!("skills: {}", app.active_skills.join(", ")),
            Style::default().fg(Color::LightCyan),
        ));
    }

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

#[derive(Clone)]
struct VisualLine {
    segments: Vec<(String, Style)>,
}

impl VisualLine {
    fn empty() -> Self {
        Self {
            segments: Vec::new(),
        }
    }

    fn plain_text(&self) -> String {
        let mut out = String::new();
        for (s, _) in &self.segments {
            out.push_str(s);
        }
        out
    }
}

fn push_styled_char(segments: &mut Vec<(String, Style)>, ch: char, style: Style) {
    if let Some((last_text, last_style)) = segments.last_mut() {
        if *last_style == style {
            last_text.push(ch);
            return;
        }
    }
    let mut s = String::new();
    s.push(ch);
    segments.push((s, style));
}

/// Word-aware wrapper over styled segments. Preserves styles across line wraps and
/// only breaks mid-word if a single token exceeds `width`.
fn wrap_segments_word_aware(segments: Vec<(String, Style)>, width: usize) -> Vec<VisualLine> {
    if width == 0 {
        return vec![VisualLine { segments }];
    }

    // Flatten into styled chars to split cleanly on whitespace boundaries while preserving styles.
    let mut styled_chars: Vec<(char, Style)> = Vec::new();
    for (text, style) in segments {
        for ch in text.chars() {
            styled_chars.push((ch, style));
        }
    }
    if styled_chars.is_empty() {
        return vec![VisualLine::empty()];
    }

    // Tokenize into alternating runs of whitespace and non-whitespace.
    let mut tokens: Vec<(bool, Vec<(char, Style)>)> = Vec::new();
    for (ch, style) in styled_chars {
        let is_ws = ch.is_whitespace();
        if let Some((last_ws, chars)) = tokens.last_mut() {
            if *last_ws == is_ws {
                chars.push((ch, style));
                continue;
            }
        }
        tokens.push((is_ws, vec![(ch, style)]));
    }

    let mut lines: Vec<VisualLine> = Vec::new();
    let mut current = VisualLine::empty();
    let mut cur_len = 0usize;

    for (is_ws, tok) in tokens {
        let tok_len = tok.len();
        if is_ws {
            if cur_len == 0 {
                // Keep leading indentation on the first line, skip trailing wrapped whitespace.
                if lines.is_empty() {
                    let take = tok_len.min(width);
                    for &(ch, st) in &tok[..take] {
                        push_styled_char(&mut current.segments, ch, st);
                    }
                    cur_len += take;
                }
                continue;
            }
            if cur_len + tok_len <= width {
                for (ch, st) in tok {
                    push_styled_char(&mut current.segments, ch, st);
                }
                cur_len += tok_len;
            } else {
                lines.push(current);
                current = VisualLine::empty();
                cur_len = 0;
            }
        } else if cur_len + tok_len <= width {
            for (ch, st) in tok {
                push_styled_char(&mut current.segments, ch, st);
            }
            cur_len += tok_len;
        } else if tok_len <= width {
            if cur_len > 0 {
                lines.push(current);
                current = VisualLine::empty();
            }
            for (ch, st) in tok {
                push_styled_char(&mut current.segments, ch, st);
            }
            cur_len = tok_len;
        } else {
            // Single token wider than available width: hard-wrap it.
            if cur_len > 0 {
                lines.push(current);
                current = VisualLine::empty();
                cur_len = 0;
            }
            for (ch, st) in tok {
                if cur_len >= width {
                    lines.push(current);
                    current = VisualLine::empty();
                    cur_len = 0;
                }
                push_styled_char(&mut current.segments, ch, st);
                cur_len += 1;
            }
        }
    }

    if !current.segments.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn wrap_text_word_aware(text: &str, style: Style, width: usize) -> Vec<VisualLine> {
    wrap_segments_word_aware(vec![(text.to_string(), style)], width)
}

fn parse_inline_markdown(text: &str, base: Style) -> Vec<(String, Style)> {
    let mut out: Vec<(String, Style)> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut buf = String::new();

    let flush = |buf: &mut String, out: &mut Vec<(String, Style)>, st: Style| {
        if !buf.is_empty() {
            out.push((std::mem::take(buf), st));
        }
    };

    while i < chars.len() {
        if chars[i] == '`' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '`') {
                flush(&mut buf, &mut out, base);
                let code: String = chars[i + 1..i + 1 + end].iter().collect();
                out.push((code, base.fg(Color::Yellow)));
                i += end + 2;
                continue;
            }
        }
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(rel_end) = chars[i + 2..].windows(2).position(|w| w == ['*', '*']) {
                flush(&mut buf, &mut out, base);
                let inner: String = chars[i + 2..i + 2 + rel_end].iter().collect();
                out.push((inner, base.add_modifier(Modifier::BOLD)));
                i += rel_end + 4;
                continue;
            }
        }
        if chars[i] == '*' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '*') {
                if end > 0 {
                    flush(&mut buf, &mut out, base);
                    let inner: String = chars[i + 1..i + 1 + end].iter().collect();
                    out.push((inner, base.add_modifier(Modifier::ITALIC)));
                    i += end + 2;
                    continue;
                }
            }
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush(&mut buf, &mut out, base);
    if out.is_empty() {
        out.push((String::new(), base));
    }
    out
}

fn render_markdown_lines(content: &str, width: usize) -> Vec<VisualLine> {
    let mut out = Vec::new();
    let mut in_code_block = false;
    let code_style = Style::default().fg(Color::LightCyan);
    let fence_style = Style::default().fg(Color::DarkGray);

    for raw_line in content.split('\n') {
        let trimmed = raw_line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if !in_code_block {
                in_code_block = true;
                let lang = rest.trim();
                let header = if lang.is_empty() {
                    "┌─ code ─".to_string()
                } else {
                    format!("┌─ {lang} ─")
                };
                out.extend(wrap_text_word_aware(&header, fence_style, width));
            } else {
                in_code_block = false;
                out.extend(wrap_text_word_aware("└────", fence_style, width));
            }
            continue;
        }

        if in_code_block {
            let segments = vec![
                ("│ ".to_string(), fence_style),
                (raw_line.to_string(), code_style),
            ];
            out.extend(wrap_segments_word_aware(segments, width));
            continue;
        }

        if let Some(h) = trimmed.strip_prefix("### ") {
            out.extend(wrap_text_word_aware(
                h,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
                width,
            ));
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            out.extend(wrap_text_word_aware(
                h,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
                width,
            ));
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            out.extend(wrap_text_word_aware(
                h,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                width,
            ));
        } else if let Some(q) = trimmed.strip_prefix("> ") {
            let mut segs = vec![("│ ".to_string(), fence_style)];
            segs.extend(parse_inline_markdown(
                q,
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            ));
            out.extend(wrap_segments_word_aware(segs, width));
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* "))
        {
            let indent_len = raw_line.len().saturating_sub(trimmed.len());
            let indent = " ".repeat(indent_len);
            let mut segs = vec![(
                format!("{indent}• "),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )];
            segs.extend(parse_inline_markdown(item, Style::default()));
            out.extend(wrap_segments_word_aware(segs, width));
        } else {
            let segs = parse_inline_markdown(raw_line, Style::default());
            out.extend(wrap_segments_word_aware(segs, width));
        }
    }

    if in_code_block {
        out.extend(wrap_text_word_aware("└────", fence_style, width));
    }

    out
}

fn highlight_visual_line(
    line: VisualLine,
    sel_range: Option<(usize, usize)>,
    sel_style: Style,
) -> Line<'static> {
    let Some((from, to)) = sel_range else {
        let spans: Vec<Span<'static>> = line
            .segments
            .into_iter()
            .map(|(s, st)| Span::styled(s, st))
            .collect();
        return Line::from(spans);
    };

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut pos = 0usize;
    for (text, style) in line.segments {
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len();
        let seg_start = pos;
        let seg_end = pos + len;
        pos = seg_end;

        if seg_end <= from || seg_start >= to {
            spans.push(Span::styled(text, style));
            continue;
        }

        let local_from = from.saturating_sub(seg_start);
        let local_to = (to - seg_start).min(len);
        if local_from > 0 {
            let before: String = chars[..local_from].iter().collect();
            spans.push(Span::styled(before, style));
        }
        if local_from < local_to {
            let mid: String = chars[local_from..local_to].iter().collect();
            spans.push(Span::styled(mid, sel_style));
        }
        if local_to < len {
            let after: String = chars[local_to..].iter().collect();
            spans.push(Span::styled(after, style));
        }
    }
    Line::from(spans)
}

fn running_spinner_and_elapsed(app: &App) -> (&'static str, String) {
    const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let ms = app
        .run_started_at
        .map(|s| (chrono::Utc::now() - s).num_milliseconds().max(0))
        .unwrap_or(0);
    let frame = FRAMES[((ms / 100) as usize) % FRAMES.len()];
    let secs = ms as f64 / 1000.0;
    (frame, format!("{secs:.1}s"))
}

fn draw_timeline(frame: &mut Frame, app: &App, area: Rect) {
    app.chat_area.set(area);
    let w = area.width.saturating_sub(2).max(1) as usize;
    let mut visual_lines: Vec<VisualLine> = Vec::new();

    if app.session.messages.is_empty() && app.streaming_buffer.is_empty() {
        let banner = [
            "   ██████╗ ██████╗ ███╗   ██╗██████╗ ██╗   ██╗██╗████████╗",
            "  ██╔════╝██╔═══██╗████╗  ██║██╔══██╗██║   ██║██║╚══██╔══╝",
            "  ██║     ██║   ██║██╔██╗ ██║██║  ██║██║   ██║██║   ██║   ",
            "  ██║     ██║   ██║██║╚██╗██║██║  ██║██║   ██║██║   ██║   ",
            "  ╚██████╗╚██████╔╝██║ ╚████║██████╔╝╚██████╔╝██║   ██║   ",
            "   ╚═════╝ ╚═════╝ ╚═╝  ╚═══╝╚═════╝  ╚═════╝ ╚═╝   ╚═╝   ",
        ];
        let colors = [
            Color::LightCyan,
            Color::Cyan,
            Color::LightBlue,
            Color::Blue,
            Color::Magenta,
            Color::LightMagenta,
        ];
        visual_lines.push(VisualLine::empty());
        if w >= 60 {
            for (line, color) in banner.iter().zip(colors.iter()) {
                visual_lines.extend(wrap_text_word_aware(
                    line,
                    Style::default().fg(*color).add_modifier(Modifier::BOLD),
                    w,
                ));
            }
        } else {
            visual_lines.extend(wrap_text_word_aware(
                "  === CONDUIT ===",
                Style::default()
                    .fg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD),
                w,
            ));
        }
        visual_lines.push(VisualLine::empty());
        visual_lines.extend(wrap_text_word_aware(
            "  Unified Terminal Control Plane: Antigravity  •  Codex  •  OpenCode",
            Style::default().fg(Color::Yellow),
            w,
        ));
        visual_lines.extend(wrap_text_word_aware(
            "  Ctrl+P: switch model/provider  |  Ctrl+S: sessions  |  Ctrl+B: files  |  /: commands",
            Style::default().fg(Color::DarkGray),
            w,
        ));
        visual_lines.push(VisualLine::empty());
    }

    let mut idx = 0;
    while idx < app.session.messages.len() {
        let msg = &app.session.messages[idx];
        if msg.role == MessageRole::Tool {
            if !app.show_tool_notes {
                let mut count = 0usize;
                while idx < app.session.messages.len()
                    && app.session.messages[idx].role == MessageRole::Tool
                {
                    count += app.session.messages[idx].content.lines().count().max(1);
                    idx += 1;
                }
                visual_lines.extend(wrap_text_word_aware(
                    &format!("⚙ {count} tool step(s) collapsed (Ctrl+T to expand)"),
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::ITALIC),
                    w,
                ));
                visual_lines.push(VisualLine::empty());
                continue;
            }
            for l in msg.content.lines() {
                visual_lines.extend(wrap_text_word_aware(
                    &format!("⚙ {l}"),
                    Style::default().fg(Color::DarkGray),
                    w,
                ));
            }
            visual_lines.push(VisualLine::empty());
            idx += 1;
            continue;
        }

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
            MessageRole::Tool => unreachable!(),
        };

        visual_lines.extend(wrap_text_word_aware(
            &format!("── {label} ──"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            w,
        ));
        if msg.role == MessageRole::Assistant {
            visual_lines.extend(render_markdown_lines(&msg.content, w));
        } else {
            for l in msg.content.split('\n') {
                visual_lines.extend(wrap_text_word_aware(l, Style::default(), w));
            }
        }
        if !msg.attachments.is_empty() {
            let names: Vec<String> = msg
                .attachments
                .iter()
                .map(|a| format!("[{}:{}]", a.kind.label(), a.name))
                .collect();
            visual_lines.extend(wrap_text_word_aware(
                &format!("Attachments: {}", names.join(", ")),
                Style::default().fg(Color::Cyan),
                w,
            ));
        }
        visual_lines.push(VisualLine::empty());
        idx += 1;
    }

    if app.is_running {
        let p = app.session.active_provider;
        let (spinner, elapsed) = running_spinner_and_elapsed(app);
        let activity = if app.current_activity.is_empty() {
            "Working..."
        } else {
            app.current_activity.as_str()
        };
        visual_lines.extend(wrap_text_word_aware(
            &format!("── {spinner} {} • {activity} ({elapsed}) ──", p.display_name()),
            Style::default()
                .fg(provider_color(p))
                .add_modifier(Modifier::BOLD),
            w,
        ));
        if !app.active_tool_notes.is_empty() {
            let notes_iter: Box<dyn Iterator<Item = &String>> = if app.show_tool_notes {
                Box::new(app.active_tool_notes.iter())
            } else {
                let start = app.active_tool_notes.len().saturating_sub(3);
                Box::new(app.active_tool_notes[start..].iter())
            };
            for note in notes_iter {
                visual_lines.extend(wrap_text_word_aware(
                    &format!("  ⚙ {note}"),
                    Style::default().fg(Color::DarkGray),
                    w,
                ));
            }
        }
        if app.streaming_buffer.is_empty() {
            visual_lines.extend(wrap_text_word_aware(
                &format!("  {spinner} {activity} ({elapsed})"),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::ITALIC),
                w,
            ));
        } else {
            visual_lines.extend(render_markdown_lines(&app.streaming_buffer, w));
        }
    }

    // Store exact wrapped strings for mouse selection / clipboard copy.
    {
        let mut stored = app.rendered_lines.borrow_mut();
        stored.clear();
        stored.extend(visual_lines.iter().map(VisualLine::plain_text));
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
        .map(|(line_idx, vline)| {
            let sel_range = sel.and_then(|((s_line, s_col), (e_line, e_col))| {
                if line_idx < s_line || line_idx > e_line {
                    return None;
                }
                let line_len = vline.plain_text().chars().count();
                let from = if line_idx == s_line {
                    s_col.min(line_len)
                } else {
                    0
                };
                let to = if line_idx == e_line {
                    e_col.min(line_len)
                } else {
                    line_len
                };
                (from < to).then_some((from, to))
            });
            highlight_visual_line(vline, sel_range, sel_style)
        })
        .collect();

    let para = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(
        if app.scroll_from_bottom > 0 {
            " Conversation (scrolled — End/PgDn to bottom) "
        } else {
            " Conversation (drag to select | Alt+C: copy reply | Ctrl+T: tools) "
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

/// Wraps `input` into visual lines of at most `width` chars (preserving `\n`)
/// and returns `(lines, cursor_row, cursor_col)`.
fn layout_input_lines(input: &str, cursor_pos: usize, width: usize) -> (Vec<String>, usize, usize) {
    let w = width.max(1);
    let mut lines = Vec::new();
    let mut cur_line = String::new();
    let mut cur_col = 0usize;
    let mut cursor_row = 0usize;
    let mut cursor_col = 0usize;
    let mut cursor_set = false;

    for (byte_idx, ch) in input.char_indices() {
        if byte_idx == cursor_pos {
            cursor_row = lines.len();
            cursor_col = cur_col;
            cursor_set = true;
        }
        if ch == '\n' {
            lines.push(std::mem::take(&mut cur_line));
            cur_col = 0;
            continue;
        }
        if cur_col >= w {
            lines.push(std::mem::take(&mut cur_line));
            cur_col = 0;
        }
        cur_line.push(ch);
        cur_col += 1;
    }

    if !cursor_set {
        cursor_row = lines.len();
        cursor_col = cur_col;
    }
    lines.push(cur_line);
    (lines, cursor_row, cursor_col)
}

fn draw_input(frame: &mut Frame, app: &App, area: Rect) {
    let title = if app.is_running {
        let (spinner, elapsed) = running_spinner_and_elapsed(app);
        let activity = if app.current_activity.is_empty() {
            "Working..."
        } else {
            app.current_activity.as_str()
        };
        format!(" {spinner} {activity} ({elapsed}) — Esc to cancel ")
    } else if !app.pending_attachments.is_empty() {
        let names: Vec<String> = app
            .pending_attachments
            .iter()
            .map(|a| format!("{}:{}", a.kind.label(), a.name))
            .collect();
        format!(
            " Prompt [{} attached: {}] (/clear-attachments) ",
            app.pending_attachments.len(),
            names.join(", ")
        )
    } else {
        " Prompt (Shift+Enter: newline | Ctrl+V: paste | /attach | /help) ".to_string()
    };

    let width = area.width.saturating_sub(2).max(1) as usize;
    let inner_height = area.height.saturating_sub(2).max(1) as usize;
    let (wrapped_lines, cursor_row, cursor_col) =
        layout_input_lines(&app.input, app.cursor_pos, width);

    let scroll_y = cursor_row.saturating_sub(inner_height - 1) as u16;
    let display_lines: Vec<Line> = wrapped_lines.into_iter().map(Line::from).collect();

    let input = Paragraph::new(display_lines)
        .scroll((scroll_y, 0))
        .block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(input, area);

    if app.modal == ActiveModal::None && !app.is_running {
        let visible_row = cursor_row.saturating_sub(scroll_y as usize);
        let x = area.x + 1 + cursor_col as u16;
        let y = area.y + 1 + visible_row as u16;
        frame.set_cursor_position((
            x.min(area.right().saturating_sub(2)),
            y.min(area.bottom().saturating_sub(2)),
        ));
    }
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let footer = Paragraph::new(Span::styled(
        format!(
            " {}  |  Warm:{}  Safe:{}  Route:{}  Failover:{}  Tools:{}",
            app.status_message,
            if app.use_warm { "ON" } else { "OFF" },
            if app.safe_mode { "ON" } else { "OFF" },
            if app.auto_route { "ON" } else { "OFF" },
            if app.auto_failover { "ON" } else { "OFF" },
            if app.show_tool_notes { "ON" } else { "OFF" }
        ),
        Style::default().fg(Color::DarkGray),
    ));
    frame.render_widget(footer, area);
}

fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = if app.sidebar_files.is_empty() {
        vec![ListItem::new("  (no files)").style(Style::default().fg(Color::DarkGray))]
    } else {
        app.sidebar_files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let prefix = if i == app.sidebar_selected { "> " } else { "  " };
                let flag = f
                    .git_flag
                    .as_deref()
                    .map(|g| format!("[{g}] "))
                    .unwrap_or_default();
                let style = if i == app.sidebar_selected && app.sidebar_focused {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if f.git_flag.is_some() {
                    Style::default().fg(Color::LightRed)
                } else {
                    Style::default()
                };
                ListItem::new(format!("{prefix}{flag}{}", f.rel_path)).style(style)
            })
            .collect()
    };

    let title = if app.sidebar_focused {
        " Files [FOCUSED: Enter=attach, Tab=chat] "
    } else {
        " Files (Tab=focus, Ctrl+B=close) "
    };
    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(list, area);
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

fn draw_skills_picker(frame: &mut Frame, app: &App) {
    let area = centered_rect(76, 70, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(area);

    let filter = Paragraph::new(app.skills_filter.as_str()).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Skills Filter (.conduit/skills, ~/.conduit/skills, ~/.codex/skills, ~/.gemini/antigravity/skills) "),
    );
    frame.render_widget(filter, chunks[0]);

    let skills = app.filtered_skills();
    let items: Vec<ListItem> = if skills.is_empty() {
        vec![ListItem::new(
            "  No skills found. Add <dir>/SKILL.md under .conduit/skills/ or ~/.conduit/skills/",
        )
        .style(Style::default().fg(Color::DarkGray))]
    } else {
        skills
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let is_active = app
                    .active_skills
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(&s.name));
                let check = if is_active { "[x]" } else { "[ ]" };
                let prefix = if i == app.skills_selected { "> " } else { "  " };
                let style = if i == app.skills_selected {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if is_active {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default()
                };
                ListItem::new(format!(
                    "{prefix}{check} {} [{}] — {}",
                    s.name, s.source, s.description
                ))
                .style(style)
            })
            .collect()
    };

    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(" Skills "));
    frame.render_widget(list, chunks[1]);

    let hint = Paragraph::new(" Enter / Space: toggle skill  |  Type to filter  |  Esc: close ")
        .style(Style::default().fg(Color::DarkGray));
    frame.render_widget(hint, chunks[2]);
}

fn draw_mcp_manager(frame: &mut Frame, app: &App) {
    let area = centered_rect(78, 68, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(2)])
        .split(area);

    let items: Vec<ListItem> = if app.mcp_servers.is_empty() {
        vec![ListItem::new(
            "  No MCP servers configured. Use `/mcp add <name> <cmdOrUrl> [args...]`",
        )
        .style(Style::default().fg(Color::DarkGray))]
    } else {
        app.mcp_servers
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let prefix = if i == app.mcp_selected { "> " } else { "  " };
                let state = if s.enabled { "[on]" } else { "[off]" };
                let args_str = if s.args.is_empty() {
                    String::new()
                } else {
                    format!(" {}", s.args.join(" "))
                };
                let style = if i == app.mcp_selected {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if s.enabled {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                ListItem::new(format!(
                    "{prefix}{state} {} [{}] — {}{args_str}",
                    s.name, s.source, s.command_or_url
                ))
                .style(style)
            })
            .collect()
    };

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" MCP Servers (~/.conduit/mcp.json + agy + codex) "),
    );
    frame.render_widget(list, chunks[0]);

    let hint = Paragraph::new(
        " Enter/Space: toggle Conduit server  |  s: sync to agy/codex/opencode  |  Esc: close ",
    )
    .style(Style::default().fg(Color::DarkGray));
    frame.render_widget(hint, chunks[1]);
}

fn draw_plugins_manager(frame: &mut Frame, app: &App) {
    let area = centered_rect(76, 65, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(2)])
        .split(area);

    let items: Vec<ListItem> = if app.plugins_list.is_empty() {
        vec![ListItem::new(
            "  No plugins found. Use `/plugin create <name> [description]`",
        )
        .style(Style::default().fg(Color::DarkGray))]
    } else {
        app.plugins_list
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let prefix = if i == app.plugins_selected { "> " } else { "  " };
                let state = if p.manifest.enabled { "[on]" } else { "[off]" };
                let style = if i == app.plugins_selected {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if p.manifest.enabled {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                ListItem::new(format!(
                    "{prefix}{state} {} v{} [{}] ({} skills, {} mcp) — {}",
                    p.manifest.name,
                    p.manifest.version,
                    p.source,
                    p.skill_count,
                    p.mcp_count,
                    p.manifest.description
                ))
                .style(style)
            })
            .collect()
    };

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Conduit Plugins (~/.conduit/plugins & .conduit/plugins) "),
    );
    frame.render_widget(list, chunks[0]);

    let hint = Paragraph::new(
        " Enter/Space: enable/disable plugin  |  /plugin create <name>  |  Esc: close ",
    )
    .style(Style::default().fg(Color::DarkGray));
    frame.render_widget(hint, chunks[1]);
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

fn draw_usage_dashboard(frame: &mut Frame, app: &App) {
    let area = centered_rect(76, 65, frame.area());
    frame.render_widget(Clear, area);

    let mut lines = vec![
        Line::from(Span::styled(
            format!(
                "Session Tokens: {} in / {} out ({} total)  |  Est. Cost: ${:.4}",
                app.session.usage.input_tokens,
                app.session.usage.output_tokens,
                app.session.usage.total_tokens,
                app.session.usage.cost_usd
            ),
            Style::default()
                .fg(Color::LightGreen)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    if app.quotas.is_empty() {
        lines.push(Line::from("Fetching live quota/usage..."));
    } else {
        for q in &app.quotas {
            lines.push(Line::from(Span::styled(
                format!(
                    "── {} ({}) [{}] ──",
                    q.provider.display_name(),
                    q.headline,
                    q.updated_at.format("%H:%M:%S")
                ),
                Style::default()
                    .fg(provider_color(q.provider))
                    .add_modifier(Modifier::BOLD),
            )));
            for d in &q.details {
                lines.push(Line::from(format!("  {d}")));
            }
            lines.push(Line::from(""));
        }
    }

    let modal = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Live Quota & Token Tracker (r: refresh | Esc: close) "),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(modal, area);
}

fn draw_diff_viewer(frame: &mut Frame, app: &App) {
    let area = centered_rect(86, 78, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(2)])
        .split(area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(32), Constraint::Percentage(68)])
        .split(chunks[0]);

    let items: Vec<ListItem> = if app.diff_entries.is_empty() {
        vec![ListItem::new("  Working tree clean.").style(Style::default().fg(Color::DarkGray))]
    } else {
        app.diff_entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let prefix = if i == app.diff_selected { "> " } else { "  " };
                let style = if i == app.diff_selected {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(format!("{prefix}[{}] {}", e.status, e.path)).style(style)
            })
            .collect()
    };
    frame.render_widget(
        List::new(items).block(Block::default().borders(Borders::ALL).title(" Changed Files ")),
        cols[0],
    );

    let diff_text = app
        .diff_entries
        .get(app.diff_selected)
        .map(|e| e.diff_text.as_str())
        .unwrap_or("No diff to display.");
    let diff_lines: Vec<Line> = diff_text
        .lines()
        .map(|l| {
            let st = if l.starts_with('+') && !l.starts_with("+++") {
                Style::default().fg(Color::Green)
            } else if l.starts_with('-') && !l.starts_with("---") {
                Style::default().fg(Color::Red)
            } else if l.starts_with("@@") {
                Style::default().fg(Color::Cyan)
            } else {
                Style::default()
            };
            Line::from(Span::styled(l, st))
        })
        .collect();
    frame.render_widget(
        Paragraph::new(diff_lines)
            .block(Block::default().borders(Borders::ALL).title(" Diff "))
            .wrap(Wrap { trim: false }),
        cols[1],
    );

    frame.render_widget(
        Paragraph::new(" Up/Down: select file  |  r: revert file (git checkout)  |  Esc: close ")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[1],
    );
}

fn draw_compare_arena(frame: &mut Frame, app: &App) {
    let area = centered_rect(94, 82, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(area);

    frame.render_widget(
        Paragraph::new(app.compare_prompt.as_str()).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Compare Arena Prompt "),
        ),
        chunks[0],
    );

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(33),
            Constraint::Percentage(33),
            Constraint::Percentage(34),
        ])
        .split(chunks[1]);

    for (idx, p) in ProviderKind::ALL.iter().enumerate() {
        let done = *app.compare_done.get(p).unwrap_or(&false);
        let text = app
            .compare_outputs
            .get(p)
            .map(String::as_str)
            .unwrap_or("");
        let title = format!(
            " [{}] {} ({}) ",
            idx + 1,
            p.display_name(),
            if done { "done" } else { "running..." }
        );
        frame.render_widget(
            Paragraph::new(text)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(provider_color(*p)))
                        .title(title),
                )
                .wrap(Wrap { trim: true }),
            cols[idx],
        );
    }

    frame.render_widget(
        Paragraph::new(" Press 1 (Antigravity), 2 (Codex), or 3 (OpenCode) to keep response | Esc: close ")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[2],
    );
}

fn draw_preset_picker(frame: &mut Frame, app: &App) {
    let area = centered_rect(72, 55, frame.area());
    frame.render_widget(Clear, area);

    let items: Vec<ListItem> = app
        .presets
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let prefix = if i == app.preset_selected { "> " } else { "  " };
            let style = if i == app.preset_selected {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(format!(
                "{prefix}{} [{} / {}] — {}",
                p.name,
                p.provider.display_name(),
                p.model.as_deref().unwrap_or("default"),
                p.description
            ))
            .style(style)
        })
        .collect();

    frame.render_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Presets (Enter: apply | Esc: close) "),
        ),
        area,
    );
}

fn draw_search_sessions(frame: &mut Frame, app: &App) {
    let area = centered_rect(78, 70, frame.area());
    frame.render_widget(Clear, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(2),
        ])
        .split(area);

    frame.render_widget(
        Paragraph::new(app.search_query.as_str()).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Cross-Session Search (type query) "),
        ),
        chunks[0],
    );

    let items: Vec<ListItem> = if app.search_hits.is_empty() {
        vec![ListItem::new("  No matching sessions.").style(Style::default().fg(Color::DarkGray))]
    } else {
        app.search_hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let prefix = if i == app.search_selected { "> " } else { "  " };
                let style = if i == app.search_selected {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(format!(
                    "{prefix}{} [{}] — {}",
                    h.title, h.workspace, h.snippet
                ))
                .style(style)
            })
            .collect()
    };

    frame.render_widget(
        List::new(items).block(Block::default().borders(Borders::ALL).title(" Results ")),
        chunks[1],
    );

    frame.render_widget(
        Paragraph::new(" Enter: open session | Type to search | Esc: close ")
            .style(Style::default().fg(Color::DarkGray)),
        chunks[2],
    );
}

fn draw_approval_gate(frame: &mut Frame, app: &App, prompt: &str) {
    let area = centered_rect(68, 40, frame.area());
    frame.render_widget(Clear, area);

    let preview: String = prompt.chars().take(240).collect();
    let lines = vec![
        Line::from(Span::styled(
            "Safe Mode Approval Required",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!(
            "Provider: {} ({})",
            app.session.active_provider.display_name(),
            app.session
                .active_model
                .as_deref()
                .unwrap_or("default")
        )),
        Line::from(format!("Prompt: {preview}")),
        Line::from(""),
        Line::from(Span::styled(
            "Press Enter or 'y' to approve & run, or Esc/'n' to cancel.",
            Style::default().fg(Color::Green),
        )),
    ];

    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Approval Gate (/safemode) "),
            )
            .wrap(Wrap { trim: true }),
        area,
    );
}
