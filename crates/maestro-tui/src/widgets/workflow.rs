use maestro_core::JobStatus;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::projection::WorkflowRow;
use crate::theme::ResolvedTheme;

fn workflow_header_lines(
    wf: &WorkflowRow,
    icon: &str,
    color: Color,
    inner_width: usize,
    theme: &ResolvedTheme,
) -> Vec<Line<'static>> {
    let job_str = wf
        .job_id
        .as_ref()
        .map(|j| format!(" · {j}"))
        .unwrap_or_default();
    let status_text = match (wf.status, wf.block_reason.as_deref()) {
        (JobStatus::Blocked, Some(reason)) => format!("{} · {reason}", wf.status),
        _ => wf.status.to_string(),
    };
    let inline = format!("{}{job_str} [{status_text}]", wf.name);
    let prefix_w = icon.chars().count() + 1;
    if wf.status == JobStatus::Blocked
        && wf.block_reason.is_some()
        && inner_width > 0
        && prefix_w + inline.chars().count() > inner_width
    {
        vec![
            Line::from(vec![
                Span::styled(format!("{icon} "), Style::default().fg(color)),
                Span::raw(format!("{}{job_str}", wf.name)),
            ]),
            Line::from(Span::styled(
                format!("  [{status_text}]"),
                Style::default().fg(theme.err),
            )),
        ]
    } else {
        vec![Line::from(vec![
            Span::styled(format!("{icon} "), Style::default().fg(color)),
            Span::raw(inline),
        ])]
    }
}

pub fn render_workflow(f: &mut Frame, area: Rect, tab: Option<&TabEntry>, theme: &ResolvedTheme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(" WORKFLOW ");

    let inner_width = usize::from(area.width.saturating_sub(2));
    let lines = match tab.and_then(|t| t.view.workflow.as_ref()) {
        Some(wf) => {
            let (icon, color) = match wf.status {
                JobStatus::Running | JobStatus::Verifying => (&theme.icons.running, theme.accent),
                JobStatus::WaitingApproval => (&theme.icons.approval, theme.warn),
                JobStatus::Done => (&theme.icons.done, theme.ok),
                JobStatus::Blocked | JobStatus::Cancelled => (&theme.icons.failed, theme.err),
                JobStatus::Queued => (&theme.icons.idle, theme.muted),
            };
            let step_str = wf
                .current_step
                .as_ref()
                .map(|s| format!("step: {s}"))
                .unwrap_or_else(|| "step: -".to_owned());
            let mut out = workflow_header_lines(wf, icon, color, inner_width, theme);
            out.push(Line::from(Span::styled(
                step_str,
                Style::default().fg(theme.muted),
            )));
            out
        }
        None => vec![Line::from(Span::styled(
            "sin workflow en curso",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn fmt_step_tokens(tokens: u64) -> String {
    if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

pub fn render_workflow_live(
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

    let inner_width = usize::from(area.width.saturating_sub(2));
    let lines = match tab.and_then(|t| t.view.workflow.as_ref().map(|wf| (t, wf))) {
        Some((t, wf)) => {
            let (icon, color) = match wf.status {
                JobStatus::Running | JobStatus::Verifying => (&theme.icons.running, theme.accent),
                JobStatus::WaitingApproval => (&theme.icons.approval, theme.warn),
                JobStatus::Done => (&theme.icons.done, theme.ok),
                JobStatus::Blocked | JobStatus::Cancelled => (&theme.icons.failed, theme.err),
                JobStatus::Queued => (&theme.icons.idle, theme.muted),
            };
            let mut out = workflow_header_lines(wf, icon, color, inner_width, theme);

            if t.view.steps.is_empty() {
                let step_str = wf
                    .current_step
                    .as_ref()
                    .map(|s| format!("step: {s}"))
                    .unwrap_or_else(|| "step: -".to_owned());
                out.push(Line::from(Span::styled(
                    step_str,
                    Style::default().fg(theme.muted),
                )));
            } else {
                let max_steps =
                    usize::from(area.height.saturating_sub(2)).saturating_sub(out.len());
                for step in t.view.steps.iter().take(max_steps) {
                    let (s_icon, s_color) = match step.status {
                        maestro_core::StepStatus::Running | maestro_core::StepStatus::Verifying => {
                            (&theme.icons.running, theme.accent)
                        }
                        maestro_core::StepStatus::WaitingApproval => {
                            (&theme.icons.approval, theme.warn)
                        }
                        maestro_core::StepStatus::Done => (&theme.icons.done, theme.ok),
                        maestro_core::StepStatus::Blocked | maestro_core::StepStatus::Cancelled => {
                            (&theme.icons.failed, theme.err)
                        }
                        maestro_core::StepStatus::Queued => (&theme.icons.idle, theme.muted),
                    };
                    let skip_str = if step.skipped { " [skip]" } else { "" };
                    let attempt_str = if step.attempt > 1 {
                        format!(" x{}", step.attempt)
                    } else {
                        String::new()
                    };
                    let agent_str = step.agent.map(|a| format!(" {a}")).unwrap_or_default();
                    let tok_str = if step.tokens > 0 {
                        format!(" {}", fmt_step_tokens(step.tokens))
                    } else {
                        String::new()
                    };
                    out.push(Line::from(vec![
                        Span::styled(format!(" {s_icon} "), Style::default().fg(s_color)),
                        Span::raw(format!(
                            "{} [{}]{skip_str}{attempt_str}{agent_str}{tok_str}",
                            step.step, step.status
                        )),
                    ]));
                }
            }
            out
        }
        None => vec![Line::from(Span::styled(
            "sin workflow en curso",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}
