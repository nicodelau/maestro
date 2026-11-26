use maestro_core::JobStatus;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

pub fn render_agents(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    theme: &ResolvedTheme,
) {
    let title = match tab {
        Some(t) => format!(" AGENTES ({}) ", t.config.name),
        None => " AGENTES ".to_owned(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(title);

    let lines: Vec<Line> = match tab {
        Some(t) if !t.view.agents.is_empty() => t
            .view
            .agents
            .iter()
            .map(|agent| {
                let (icon, color) = match agent.status {
                    JobStatus::Running => (&theme.icons.running, theme.accent),
                    JobStatus::Done => (&theme.icons.done, theme.ok),
                    JobStatus::Blocked | JobStatus::Cancelled => (&theme.icons.failed, theme.err),
                    JobStatus::WaitingApproval => (&theme.icons.approval, theme.warn),
                    JobStatus::Queued | JobStatus::Verifying => (&theme.icons.idle, theme.muted),
                };
                let quota = agent
                    .quota_pct
                    .map(|p| format!(" {:.0}%", p * 100.0))
                    .unwrap_or_default();
                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::raw(format!("{} · {}{quota}", agent.agent, agent.model)),
                ])
            })
            .collect(),
        _ => vec![Line::from(Span::styled(
            "sin agentes activos",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}
