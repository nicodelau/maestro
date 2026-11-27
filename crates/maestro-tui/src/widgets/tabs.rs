use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::app::TabEntry;
use crate::jira::sanitize_inline;
use crate::projection::TabBadge;
use crate::theme::ResolvedTheme;

fn badge_color(badge: TabBadge, theme: &ResolvedTheme) -> ratatui::style::Color {
    match badge {
        TabBadge::Running => theme.accent,
        TabBadge::Approvals(_) => theme.warn,
        TabBadge::Failed => theme.err,
        TabBadge::Done => theme.ok,
        TabBadge::Idle => theme.muted,
    }
}

pub fn render_tabs(
    f: &mut Frame,
    area: Rect,
    tabs: &[TabEntry],
    active: usize,
    theme: &ResolvedTheme,
) {
    if tabs.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            " (sin proyectos; Ctrl-a c para crear)",
            Style::default().fg(theme.muted),
        )));
        f.render_widget(empty, area);
        return;
    }

    let mut spans = Vec::with_capacity(tabs.len() * 3 + 2);
    spans.push(Span::raw(" "));
    for (idx, tab) in tabs.iter().enumerate() {
        let num = idx + 1;
        let badge = tab.view.badge.symbol(&theme.icons);
        let ticket_suffix = tab
            .view
            .workflow
            .as_ref()
            .and_then(|wf| wf.ticket.as_deref())
            .map(sanitize_inline)
            .filter(|k| !k.is_empty())
            .map(|k| format!(" [{k}]"))
            .unwrap_or_default();
        let label = format!("{num}:{}{ticket_suffix} ", tab.config.name);
        let is_active = idx == active;

        let name_style = if is_active {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        };

        spans.push(Span::styled(label, name_style));
        spans.push(Span::styled(
            badge,
            Style::default().fg(badge_color(tab.view.badge, theme)),
        ));
        spans.push(Span::raw("  "));
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
