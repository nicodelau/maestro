use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::preview::strip_ansi;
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
        let clean_summary = strip_ansi(&apr.summary);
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
            Span::raw(format!("{clean_summary}  [a]probar [r]echazar")),
        ])
    } else if let Some((idx, tab, apr)) = bg_approval {
        let tab_num = idx + 1;
        let clean_summary = strip_ansi(&apr.summary);
        Line::from(vec![
            Span::styled(
                format!(
                    " {} {tab_num}:{} espera aprobacion: ",
                    theme.icons.approval, tab.config.name
                ),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("{clean_summary}  [Ctrl-a {tab_num}] para ir")),
        ])
    } else {
        Line::from(Span::styled(
            " APROBACIONES (0)  sin pendientes",
            Style::default().fg(theme.muted),
        ))
    };

    f.render_widget(
        Paragraph::new(line).wrap(Wrap { trim: false }).block(block),
        area,
    );
}

pub fn render_approvals_live(
    f: &mut Frame,
    area: Rect,
    tabs: &[TabEntry],
    active: usize,
    preview: Option<&dyn crate::preview::ArtifactPreview>,
    theme: &ResolvedTheme,
) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme.muted));

    let active_tab = tabs.get(active);
    let active_approval = active_tab.and_then(|t| {
        if t.view.approvals.is_empty() {
            None
        } else {
            let idx = t.approval_focus.min(t.view.approvals.len() - 1);
            t.view.approvals.get(idx).map(|a| (idx, t, a))
        }
    });

    if let Some((idx, tab, apr)) = active_approval {
        let total = tab.view.approvals.len();
        let clean_summary = strip_ansi(&apr.summary);
        let prefix = format!(
            " {} {} [{}/{}] ",
            theme.icons.approval,
            tab.config.name,
            idx + 1,
            total
        );
        let body = format!("{}: {}  [a]probar [r]echazar", apr.id, clean_summary);
        let avail_w = usize::from(area.width.max(1));
        let mut used_lines = (prefix.chars().count() + body.chars().count())
            .div_ceil(avail_w)
            .max(1);

        let mut lines = vec![Line::from(vec![
            Span::styled(
                prefix,
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::raw(body),
        ])];

        if !apr.denied_tools.is_empty() {
            let denied = format!("   tools denegados: {}", apr.denied_tools.join(", "));
            used_lines += denied.chars().count().div_ceil(avail_w).max(1);
            lines.push(Line::from(Span::styled(
                denied,
                Style::default().fg(theme.err),
            )));
        }

        let inner_lines = usize::from(area.height.saturating_sub(1));
        let remaining = inner_lines.saturating_sub(used_lines);
        if remaining > 0 {
            if let (Some(prov), Some(job_id)) = (
                preview,
                apr.job
                    .as_ref()
                    .or_else(|| tab.view.workflow.as_ref().and_then(|w| w.job_id.as_ref())),
            ) {
                if let Some(rel_path) = find_preview_artifact(tab, apr) {
                    if let Some(preview_lines) = prov.preview(job_id, rel_path, remaining) {
                        for pl in preview_lines.into_iter().take(remaining) {
                            lines.push(Line::from(Span::styled(
                                format!("   | {pl}"),
                                Style::default().fg(theme.muted),
                            )));
                        }
                    }
                }
            }
        }

        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(block),
            area,
        );
        return;
    }

    render_approvals(f, area, tabs, active, theme);
}

fn find_preview_artifact<'a>(
    tab: &'a TabEntry,
    apr: &crate::projection::ApprovalRow,
) -> Option<&'a str> {
    if let Some(hit) = tab
        .view
        .artifacts
        .iter()
        .rev()
        .find(|a| apr.summary.contains(&a.rel_path))
    {
        return Some(hit.rel_path.as_str());
    }
    if let Some(step) = &apr.step {
        if let Some(hit) = tab
            .view
            .artifacts
            .iter()
            .rev()
            .find(|a| a.step.as_ref() == Some(step))
        {
            return Some(hit.rel_path.as_str());
        }
    }
    tab.view
        .artifacts
        .iter()
        .rev()
        .find(|a| !a.rel_path.starts_with("checkpoints/"))
        .map(|a| a.rel_path.as_str())
}
