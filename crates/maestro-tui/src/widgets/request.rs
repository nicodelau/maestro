use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::app::{RepoSelectorState, TabEntry};
use crate::jira::sanitize_inline;
use crate::theme::ResolvedTheme;

/// Bundled state for rendering the PEDIDO box without exceeding argument limits.
pub struct RequestViewState<'a> {
    pub tab: Option<&'a TabEntry>,
    pub focused: bool,
    pub input: &'a str,
    pub ticket: &'a str,
    pub ticket_focused: bool,
    pub selected_repos: &'a [String],
    pub error: Option<&'a str>,
    pub status_notice: Option<&'a str>,
}

pub fn render_request(
    f: &mut Frame,
    area: Rect,
    state: &RequestViewState<'_>,
    theme: &ResolvedTheme,
) {
    let line = if state.focused {
        let inner_w = usize::from(
            area.width
                .saturating_sub(if area.height >= 3 { 2 } else { 0 }),
        );
        if state.ticket_focused {
            let mut spans = vec![
                Span::styled(
                    "ticket: ",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(sanitize_inline(state.ticket)),
                Span::styled("█", Style::default().fg(theme.accent)),
            ];
            if let Some(err) = state.error {
                spans.push(Span::styled(
                    format!("  ({err})"),
                    Style::default().fg(theme.err),
                ));
            }
            Line::from(spans)
        } else {
            let mut prefix_spans: Vec<Span<'_>> = Vec::new();
            let mut prefix_len = 3usize;
            if !state.ticket.trim().is_empty() {
                let badge = format!("[{}] ", sanitize_inline(state.ticket.trim()));
                prefix_len += badge.chars().count();
                prefix_spans.push(Span::styled(badge, Style::default().fg(theme.warn)));
            }
            if !state.selected_repos.is_empty() {
                let repos_badge = format!("[repos:{}] ", state.selected_repos.join(","));
                prefix_len += repos_badge.chars().count();
                prefix_spans.push(Span::styled(repos_badge, Style::default().fg(theme.muted)));
            }
            let max_chars = inner_w.saturating_sub(prefix_len);
            let visible = tail_chars(state.input, max_chars);
            prefix_spans.push(Span::styled(
                "> ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            prefix_spans.push(Span::raw(visible));
            prefix_spans.push(Span::styled("█", Style::default().fg(theme.accent)));
            if let Some(err) = state.error {
                prefix_spans.push(Span::styled(
                    format!("  ({err})"),
                    Style::default().fg(theme.err),
                ));
            }
            Line::from(prefix_spans)
        }
    } else if let Some(notice) = state.status_notice {
        let color = if notice.starts_with("error")
            || notice.starts_with("WARN")
            || notice.starts_with("falló")
        {
            theme.err
        } else if notice.starts_with("ya hay un pedido")
            || notice.starts_with("ya hay un job")
            || notice.starts_with("Jira solo")
        {
            theme.warn
        } else {
            theme.ok
        };
        let suffix = if state.tab.is_some() {
            "  [i] nuevo pedido"
        } else {
            "  [Ctrl-a c] nuevo proyecto"
        };
        Line::from(vec![
            Span::styled(notice, Style::default().fg(color)),
            Span::styled(suffix, Style::default().fg(theme.muted)),
        ])
    } else if state.tab.is_none() {
        Line::from(Span::styled(
            "sin proyecto activo (Ctrl-a c para crear)",
            Style::default().fg(theme.muted),
        ))
    } else {
        Line::from(Span::styled(
            "[i] escribir pedido para este proyecto",
            Style::default().fg(theme.muted),
        ))
    };

    if area.height >= 3 {
        let (title, border_color) = if state.focused && state.ticket_focused {
            (" PEDIDO · TICKET [Enter:ok · Esc:volver] ", theme.accent)
        } else if state.focused {
            if area.width >= 66 {
                (
                    " PEDIDO [Enter:enviar · Ctrl-t:ticket · Ctrl-r:repos · Esc:cancelar] ",
                    theme.accent,
                )
            } else {
                (" PEDIDO [Ctrl-t · Ctrl-r · Enter] ", theme.accent)
            }
        } else {
            (" PEDIDO ", theme.muted)
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(theme.frame_border)
            .border_style(Style::default().fg(border_color))
            .title(title);
        f.render_widget(Paragraph::new(line).block(block), area);
    } else {
        let compact = if state.focused {
            line
        } else {
            let mut spans = vec![Span::styled(" PEDIDO: ", Style::default().fg(theme.accent))];
            spans.extend(line.spans);
            Line::from(spans)
        };
        f.render_widget(Paragraph::new(compact), area);
    }
}

/// Renders the `Ctrl-r` repository selector popup over the main TUI area.
pub fn render_repo_selector(
    f: &mut Frame,
    area: Rect,
    selector: &RepoSelectorState,
    theme: &ResolvedTheme,
) {
    let h = u16::try_from(selector.items.len() + 6)
        .unwrap_or(14)
        .min(area.height.saturating_sub(2))
        .max(6);
    let w = 52u16.min(area.width.saturating_sub(2)).max(24);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut lines = Vec::new();
    for (idx, (name, selected)) in selector.items.iter().enumerate() {
        let cursor = if idx == selector.cursor { ">" } else { " " };
        let mark = if *selected { "[x]" } else { "[ ]" };
        let style = if idx == selector.cursor {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(
            format!("{cursor} {mark} {}", sanitize_inline(name)),
            style,
        )));
    }
    if let Some(err) = &selector.error {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("error: {}", sanitize_inline(err)),
            Style::default().fg(theme.err),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "[Espacio] marcar  [Enter] confirmar  [Esc] cancelar",
        Style::default().fg(theme.muted),
    )));

    f.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            " REPOS DEL JOB ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    f.render_widget(Paragraph::new(lines).block(block), popup);
}

fn tail_chars(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    let total = s.chars().count();
    if total <= max_chars {
        return s;
    }
    let skip = total - max_chars;
    match s.char_indices().nth(skip) {
        Some((byte_idx, _)) => &s[byte_idx..],
        None => s,
    }
}
