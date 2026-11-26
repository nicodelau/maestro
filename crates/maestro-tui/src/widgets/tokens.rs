use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::app::TabEntry;
use crate::theme::ResolvedTheme;

fn fmt_k(tokens: u64) -> String {
    if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

pub fn render_tokens(f: &mut Frame, area: Rect, tab: Option<&TabEntry>, theme: &ResolvedTheme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(" TOKENS ");

    let lines = match tab {
        Some(t) => {
            let tp = &t.view.tokens;
            let quota_line = match &tp.quota {
                Some(q) => {
                    let pct = q
                        .five_hour
                        .map(|v| format!("{:.0}% 5h", v * 100.0))
                        .unwrap_or_else(|| q.status.clone());
                    format!("cupo  {pct} ({})", q.status)
                }
                None => "cupo  -".to_owned(),
            };
            vec![
                Line::from(format!("paso  {}", fmt_k(tp.step_tokens))),
                Line::from(format!("job   {}", fmt_k(tp.job_tokens))),
                Line::from(format!("cache {}", fmt_k(tp.total_usage.cache_read))),
                Line::from(Span::styled(quota_line, Style::default().fg(theme.muted))),
            ]
        }
        None => vec![Line::from(Span::styled(
            "sin datos",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}

pub fn render_tokens_live(
    f: &mut Frame,
    area: Rect,
    tab: Option<&TabEntry>,
    theme: &ResolvedTheme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.muted))
        .title(" TOKENS ");

    let lines = match tab {
        Some(t) => {
            let tp = &t.view.tokens;
            let today_line = match t.config.budget.as_ref().and_then(|b| b.tokens_per_day) {
                Some(limit) => format!("hoy   {}/{}", fmt_k(tp.today_tokens), fmt_k(limit)),
                None => format!("hoy   {}", fmt_k(tp.today_tokens)),
            };
            let quota_line = match &tp.quota {
                Some(q) => {
                    let h5 = q
                        .five_hour
                        .map(|v| format!("{:.0}%", v * 100.0))
                        .unwrap_or_else(|| "-".to_owned());
                    let d7 = q
                        .seven_day
                        .map(|v| format!("{:.0}%", v * 100.0))
                        .unwrap_or_else(|| "-".to_owned());
                    format!("cupo  5h:{h5} 7d:{d7} ({})", q.status)
                }
                None => "cupo  -".to_owned(),
            };
            vec![
                Line::from(format!("paso  {}", fmt_k(tp.step_tokens))),
                Line::from(format!("job   {}", fmt_k(tp.job_tokens))),
                Line::from(today_line),
                Line::from(format!("cache {}", fmt_k(tp.total_usage.cache_read))),
                Line::from(Span::styled(quota_line, Style::default().fg(theme.muted))),
            ]
        }
        None => vec![Line::from(Span::styled(
            "sin datos",
            Style::default().fg(theme.muted),
        ))],
    };

    f.render_widget(Paragraph::new(lines).block(block), area);
}
