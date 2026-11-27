use maestro_core::JobStatus;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::jira::sanitize_inline;
use crate::theme::ResolvedTheme;

fn status_icon_color(status: JobStatus, theme: &ResolvedTheme) -> (&str, ratatui::style::Color) {
    match status {
        JobStatus::Running | JobStatus::Verifying => (&theme.icons.running, theme.accent),
        JobStatus::WaitingApproval => (&theme.icons.approval, theme.warn),
        JobStatus::Done => (&theme.icons.done, theme.ok),
        JobStatus::Blocked | JobStatus::Cancelled => (&theme.icons.failed, theme.err),
        JobStatus::Queued => (&theme.icons.idle, theme.muted),
    }
}

fn workflow_title(tab: Option<&TabEntry>) -> String {
    match tab
        .and_then(|t| t.view.workflow.as_ref())
        .and_then(|wf| wf.ticket.as_deref())
        .map(sanitize_inline)
        .filter(|k| !k.is_empty())
    {
        Some(key) => format!(" WORKFLOW · {key} "),
        None => " WORKFLOW ".to_owned(),
    }
}

fn push_other_jobs(tab: &TabEntry, out: &mut Vec<Line<'static>>, theme: &ResolvedTheme) {
    if tab.view.jobs.len() <= 1 {
        return;
    }
    let primary_job = tab.view.workflow.as_ref().and_then(|w| w.job_id.as_ref());
    for job in tab.view.jobs.iter().rev() {
        if primary_job == Some(&job.job_id) {
            continue;
        }
        let (j_icon, j_color) = status_icon_color(job.status, theme);
        let j_ticket = job
            .ticket
            .as_deref()
            .map(sanitize_inline)
            .filter(|k| !k.is_empty())
            .map(|k| format!("{k} · "))
            .unwrap_or_default();
        out.push(Line::from(vec![
            Span::styled(format!(" {j_icon} "), Style::default().fg(j_color)),
            Span::raw(format!(
                "{j_ticket}{} · {} [{}]",
                job.workflow, job.job_id, job.status
            )),
        ]));
    }
}

pub fn render_workflow(f: &mut Frame, area: Rect, tab: Option<&TabEntry>, theme: &ResolvedTheme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(workflow_title(tab));

    let lines = match tab.and_then(|t| t.view.workflow.as_ref().map(|wf| (t, wf))) {
        Some((t, wf)) => {
            let (icon, color) = status_icon_color(wf.status, theme);
            let job_str = wf
                .job_id
                .as_ref()
                .map(|j| format!(" · {j}"))
                .unwrap_or_default();
            let ticket_prefix = wf
                .ticket
                .as_deref()
                .map(sanitize_inline)
                .filter(|k| !k.is_empty())
                .map(|k| format!("{k} · "))
                .unwrap_or_default();
            let step_str = wf
                .current_step
                .as_ref()
                .map(|s| format!("step: {s}"))
                .unwrap_or_else(|| "step: -".to_owned());
            let mut out = vec![
                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::raw(format!(
                        "{ticket_prefix}{}{job_str} [{}]",
                        wf.name, wf.status
                    )),
                ]),
                Line::from(Span::styled(step_str, Style::default().fg(theme.muted))),
            ];
            push_other_jobs(t, &mut out, theme);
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
        .title(workflow_title(tab));

    let lines = match tab.and_then(|t| t.view.workflow.as_ref().map(|wf| (t, wf))) {
        Some((t, wf)) => {
            let (icon, color) = status_icon_color(wf.status, theme);
            let job_str = wf
                .job_id
                .as_ref()
                .map(|j| format!(" · {j}"))
                .unwrap_or_default();
            let ticket_prefix = wf
                .ticket
                .as_deref()
                .map(sanitize_inline)
                .filter(|k| !k.is_empty())
                .map(|k| format!("{k} · "))
                .unwrap_or_default();
            let mut out = vec![Line::from(vec![
                Span::styled(format!("{icon} "), Style::default().fg(color)),
                Span::raw(format!(
                    "{ticket_prefix}{}{job_str} [{}]",
                    wf.name, wf.status
                )),
            ])];

            if t.view.steps.is_empty() {
                if t.view.jobs.len() > 1 {
                    push_other_jobs(t, &mut out, theme);
                } else {
                    let step_str = wf
                        .current_step
                        .as_ref()
                        .map(|s| format!("step: {s}"))
                        .unwrap_or_else(|| "step: -".to_owned());
                    out.push(Line::from(Span::styled(
                        step_str,
                        Style::default().fg(theme.muted),
                    )));
                }
            } else {
                let max_steps = usize::from(area.height.saturating_sub(3));
                for step in t.view.steps.iter().take(max_steps) {
                    let (s_icon, s_color) = status_icon_color(step.status, theme);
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
                if t.view.jobs.len() > 1 {
                    push_other_jobs(t, &mut out, theme);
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
