use maestro_core::{JobId, StepStatus};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::preview::ArtifactPreview;
use crate::theme::ResolvedTheme;

pub fn render_log(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    zoomed: bool,
    theme: &ResolvedTheme,
) {
    let title = if zoomed { " LOG [ZOOM] " } else { " LOG " };
    let border_color = if zoomed { theme.accent } else { theme.muted };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(border_color))
        .title(title);

    let inner_height = usize::from(area.height.saturating_sub(2));
    let lines: Vec<Line> = match tab {
        Some(t) if !t.view.log.is_empty() => {
            let len = t.view.log.len();
            let skip = if inner_height > 0 && len > inner_height {
                len - inner_height
            } else {
                0
            };
            t.view
                .log
                .iter()
                .skip(skip)
                .map(|entry| Line::from(entry.as_str()))
                .collect()
        }
        _ => vec![Line::from(Span::styled(
            "sin eventos de log",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}

pub fn render_log_and_artifact(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    zoomed: bool,
    preview: Option<&dyn ArtifactPreview>,
    theme: &ResolvedTheme,
) {
    if !zoomed && area.height >= 8 {
        if let (Some(t), Some(prov)) = (tab, preview) {
            if let Some((job_id, rel_path)) = latest_step_artifact(t) {
                let preview_h = (area.height / 2).max(4);
                let log_h = area.height.saturating_sub(preview_h);
                if log_h >= 4 {
                    let max_lines = usize::from(preview_h.saturating_sub(2)).max(1);
                    if let Some(preview_lines) = prov.preview(job_id, rel_path, max_lines) {
                        let chunks = Layout::default()
                            .direction(Direction::Vertical)
                            .constraints([Constraint::Length(log_h), Constraint::Length(preview_h)])
                            .split(area);
                        render_log(f, chunks[0], Some(t), false, theme);
                        render_artifact_box(f, chunks[1], rel_path, &preview_lines, theme);
                        return;
                    }
                }
            }
        }
    }
    render_log(f, area, tab, zoomed, theme);
}

fn render_artifact_box(
    f: &mut Frame,
    area: Rect,
    rel_path: &str,
    preview_lines: &[String],
    theme: &ResolvedTheme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(format!(" ARTEFACTO: {rel_path} "));

    let lines: Vec<Line> = if preview_lines.is_empty() {
        vec![Line::from(Span::styled(
            "(artefacto vacío)",
            Style::default().fg(theme.muted),
        ))]
    } else {
        preview_lines
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect()
    };

    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

fn latest_step_artifact(tab: &TabEntry) -> Option<(&JobId, &str)> {
    let current_job = tab.view.workflow.as_ref().and_then(|w| w.job_id.as_ref());

    for art in tab.view.artifacts.iter().rev() {
        if art.rel_path.starts_with("checkpoints/") {
            continue;
        }
        if matches!(
            art.rel_path.as_str(),
            "plan.md" | "handoff.md" | "review.md"
        ) {
            let job_id = art.job.as_ref().or(current_job)?;
            return Some((job_id, art.rel_path.as_str()));
        }
    }

    for art in tab.view.artifacts.iter().rev() {
        if art.rel_path.starts_with("checkpoints/") {
            continue;
        }
        let step_done = art
            .step
            .as_ref()
            .and_then(|s| tab.view.step_row(s))
            .is_some_and(|r| r.status == StepStatus::Done);
        if step_done {
            let job_id = art.job.as_ref().or(current_job)?;
            return Some((job_id, art.rel_path.as_str()));
        }
    }

    None
}
