use maestro_core::JobStatus;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

pub fn render_workflow(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    theme: &ResolvedTheme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(" WORKFLOW ");

    let lines = match tab.and_then(|t| t.view.workflow.as_ref()) {
        Some(wf) => {
            let (icon, color) = match wf.status {
                JobStatus::Running | JobStatus::Verifying => (&theme.icons.running, theme.accent),
                JobStatus::WaitingApproval => (&theme.icons.approval, theme.warn),
                JobStatus::Done => (&theme.icons.done, theme.ok),
                JobStatus::Blocked | JobStatus::Cancelled => (&theme.icons.failed, theme.err),
                JobStatus::Queued => (&theme.icons.idle, theme.muted),
            };
            let job_str = wf
                .job_id
                .as_ref()
                .map(|j| format!(" · {j}"))
                .unwrap_or_default();
            let step_str = wf
                .current_step
                .as_ref()
                .map(|s| format!("step: {s}"))
                .unwrap_or_else(|| "step: -".to_owned());
            vec![
                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::raw(format!("{}{job_str} [{}]", wf.name, wf.status)),
                ]),
                Line::from(Span::styled(step_str, Style::default().fg(theme.muted))),
            ]
        }
        None => vec![Line::from(Span::styled(
            "sin workflow en curso",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}
