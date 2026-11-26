use maestro_core::JobStatus;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

pub fn render_agents(f: &mut Frame, area: Rect, tab: Option<&TabEntry>, theme: &ResolvedTheme) {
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

pub fn render_agents_live(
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

    let mut lines: Vec<Line> = match tab {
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
                let mut spans = vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::raw(format!("{} · {}{quota}", agent.agent, agent.model)),
                ];
                if agent.fell_back {
                    let fb = match agent.fallback_from {
                        Some(from) => format!(" [fb←{from}]"),
                        None => " [fb]".to_owned(),
                    };
                    spans.push(Span::styled(fb, Style::default().fg(theme.warn)));
                }
                Line::from(spans)
            })
            .collect(),
        _ => vec![Line::from(Span::styled(
            "sin agentes activos",
            Style::default().fg(theme.muted),
        ))],
    };

    if let Some(q) = tab.and_then(|t| t.view.quota_meter.as_ref()) {
        let h5 = q
            .five_hour
            .map(|v| format!("{:.0}%", v * 100.0))
            .unwrap_or_else(|| "-".to_owned());
        let d7 = q
            .seven_day
            .map(|v| format!("{:.0}%", v * 100.0))
            .unwrap_or_else(|| "-".to_owned());
        lines.push(Line::from(Span::styled(
            format!("cupo 5h:{h5} 7d:{d7}"),
            Style::default().fg(theme.muted),
        )));
        lines.push(Line::from(Span::styled(
            format!("estado: {}", q.status),
            Style::default().fg(theme.muted),
        )));
    }

    f.render_widget(Paragraph::new(lines).block(block), area);
}
