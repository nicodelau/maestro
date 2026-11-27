use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

pub fn render_request(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    focused: bool,
    input: &str,
    status_notice: Option<&str>,
    theme: &ResolvedTheme,
) {
    let line = if focused {
        let inner_w = usize::from(
            area.width
                .saturating_sub(if area.height >= 3 { 2 } else { 0 }),
        );
        let max_chars = inner_w.saturating_sub(3);
        let visible = tail_chars(input, max_chars);
        Line::from(vec![
            Span::styled(
                "> ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(visible),
            Span::styled("█", Style::default().fg(theme.accent)),
        ])
    } else if let Some(notice) = status_notice {
        let color = if notice.starts_with("error")
            || notice.starts_with("WARN")
            || notice.starts_with("falló")
            || notice.starts_with("el pedido original")
        {
            theme.err
        } else if notice.starts_with("ya hay un pedido") {
            theme.warn
        } else {
            theme.ok
        };
        let suffix = if tab.is_some() {
            "  [i] nuevo pedido"
        } else {
            "  [Ctrl-a c] nuevo proyecto"
        };
        Line::from(vec![
            Span::styled(notice, Style::default().fg(color)),
            Span::styled(suffix, Style::default().fg(theme.muted)),
        ])
    } else if tab.is_none() {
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
        let (title, border_color) = if focused {
            (" PEDIDO [Enter:enviar · Esc:cancelar] ", theme.accent)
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
        let compact = if focused {
            line
        } else {
            let mut spans = vec![Span::styled(" PEDIDO: ", Style::default().fg(theme.accent))];
            spans.extend(line.spans);
            Line::from(spans)
        };
        f.render_widget(Paragraph::new(compact), area);
    }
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
