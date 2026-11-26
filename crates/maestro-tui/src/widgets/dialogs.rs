use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::app::ModalState;
use crate::theme::ResolvedTheme;

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(10);
    let h = height.min(area.height.saturating_sub(2)).max(5);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub fn render_modal(f: &mut Frame, area: Rect, modal: &ModalState, theme: &ResolvedTheme) {
    let (popup, title, lines) = match modal {
        ModalState::Picker(picker) => {
            let popup = centered_rect(area, 64, 14);
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("buscar: ", Style::default().fg(theme.accent)),
                    Span::raw(&picker.query),
                ]),
                Line::from(""),
            ];
            let filtered = picker.filtered();
            if filtered.is_empty() {
                lines.push(Line::from(Span::styled(
                    "sin coincidencias",
                    Style::default().fg(theme.muted),
                )));
            } else {
                for (row_idx, (_orig_idx, item)) in filtered.iter().take(8).enumerate() {
                    let marker = if row_idx == picker.selected { ">" } else { " " };
                    let badge = item.badge.symbol(&theme.icons);
                    let style = if row_idx == picker.selected {
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    lines.push(Line::from(Span::styled(
                        format!(
                            "{marker} {} {badge}  {}  ({} tok)",
                            item.name, item.repo, item.tokens
                        ),
                        style,
                    )));
                }
            }
            (popup, " SELECTOR DE PROYECTOS ", lines)
        }
        ModalState::ConfirmClose { project } => {
            let popup = centered_rect(area, 58, 7);
            let lines = vec![
                Line::from(format!("El proyecto '{project}' tiene jobs vivos.")),
                Line::from(""),
                Line::from("  [a] Dejar corriendo en segundo plano"),
                Line::from(Span::styled(
                    "  [Esc] Volver",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " CERRAR PROYECTO ", lines)
        }
        ModalState::CreateProject { .. } => {
            let popup = centered_rect(area, 62, 7);
            let lines = vec![
                Line::from("Crear proyectos desde la TUI no disponible en Fase 1."),
                Line::from("Usar: maestro --profile <p> project new <id> --repo <path>"),
                Line::from(""),
                Line::from(Span::styled(
                    "[Esc] cerrar",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " NUEVO PROYECTO ", lines)
        }
        ModalState::Rename { project, input } => {
            let popup = centered_rect(area, 50, 7);
            let lines = vec![
                Line::from(format!("proyecto: {project}")),
                Line::from(format!("nombre:   {input}")),
                Line::from(""),
                Line::from(Span::styled(
                    "[Enter] guardar  [Esc] cancelar",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " RENOMBRAR PROYECTO ", lines)
        }
        ModalState::ConfirmApprove {
            approval_id,
            summary,
        } => {
            let popup = centered_rect(area, 56, 7);
            let lines = vec![
                Line::from(format!("¿Aprobar {approval_id}?")),
                Line::from(summary.as_str()),
                Line::from(""),
                Line::from(Span::styled(
                    "[y] confirmar  [n/Esc] cancelar",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " CONFIRMAR APROBACION ", lines)
        }
        ModalState::ConfirmReject {
            approval_id,
            summary,
        } => {
            let popup = centered_rect(area, 56, 7);
            let lines = vec![
                Line::from(format!("¿Rechazar {approval_id}?")),
                Line::from(summary.as_str()),
                Line::from(""),
                Line::from(Span::styled(
                    "[y] confirmar  [n/Esc] cancelar",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " CONFIRMAR RECHAZO ", lines)
        }
        ModalState::ConfirmCancelJob { job_id } => {
            let popup = centered_rect(area, 50, 6);
            let lines = vec![
                Line::from(format!("¿Cancelar job {job_id}?")),
                Line::from(""),
                Line::from(Span::styled(
                    "[y] confirmar  [n/Esc] cancelar",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " CANCELAR JOB ", lines)
        }
        ModalState::ConfirmQuit => {
            let popup = centered_rect(area, 36, 5);
            let lines = vec![
                Line::from("¿Salir de maestro? [s/N]"),
                Line::from(""),
                Line::from(Span::styled(
                    "[s/y] salir  [otra] cancelar",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " SALIR ", lines)
        }
    };

    f.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            title,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    f.render_widget(Paragraph::new(lines).block(block), popup);
}
