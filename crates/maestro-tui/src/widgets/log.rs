use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

pub fn render_log(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    zoomed: bool,
    theme: &ResolvedTheme,
) {
    let title = if zoomed {
        " LOG [ZOOM] "
    } else {
        " LOG "
    };
    let border_color = if zoomed { theme.accent } else { theme.muted };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(border_color))
        .title(title);

    let lines: Vec<Line> = match tab {
        Some(t) if !t.view.log.is_empty() => t
            .view
            .log
            .iter()
            .map(|entry| Line::from(entry.as_str()))
            .collect(),
        _ => vec![Line::from(Span::styled(
            "sin eventos de log",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}
