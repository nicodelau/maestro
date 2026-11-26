use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

pub fn render_approvals(
    f: &mut Frame,
    area: Rect,
    tabs: &[TabEntry],
    active: usize,
    theme: &ResolvedTheme,
) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme.muted));

    let active_approval = tabs
        .get(active)
        .and_then(|t| t.view.approvals.first().map(|a| (active, t, a)));

    let bg_approval = tabs.iter().enumerate().find_map(|(idx, t)| {
        if idx == active {
            None
        } else {
            t.view.approvals.first().map(|a| (idx, t, a))
        }
    });

    let line = if let Some((_idx, tab, apr)) = active_approval {
        Line::from(vec![
            Span::styled(
                format!(
                    " {} {} ({}): ",
                    theme.icons.approval,
                    tab.config.name,
                    tab.view.approvals.len()
                ),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{}  [a]probar [r]echazar", apr.summary)),
        ])
    } else if let Some((idx, tab, apr)) = bg_approval {
        let tab_num = idx + 1;
        Line::from(vec![
            Span::styled(
                format!(
                    " {} {tab_num}:{} espera aprobacion: ",
                    theme.icons.approval, tab.config.name
                ),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{}  [Ctrl-a {tab_num}] para ir", apr.summary)),
        ])
    } else {
        Line::from(Span::styled(
            " APROBACIONES (0)  sin pendientes",
            Style::default().fg(theme.muted),
        ))
    };

    f.render_widget(Paragraph::new(line).block(block), area);
}
