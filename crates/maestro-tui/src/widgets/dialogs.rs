use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{CreateProjectField, ModalState};
use crate::preview::strip_ansi;
use crate::theme::ResolvedTheme;

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(10);
    let h = height.min(area.height.saturating_sub(2)).max(5);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub fn render_modal(f: &mut Frame, area: Rect, modal: &ModalState, theme: &ResolvedTheme) {
    let wrap_modal = matches!(
        modal,
        ModalState::CreateProject { .. }
            | ModalState::ConfirmApprove { .. }
            | ModalState::ConfirmReject { .. }
            | ModalState::Help
    );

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
        ModalState::CreateProject {
            id,
            repo,
            check,
            focus,
            error,
        } => {
            let inner_w = usize::from(area.width.saturating_sub(4).min(66)).max(20);
            let err_lines = error
                .as_deref()
                .map_or(1, |m| (m.chars().count() + 7).div_ceil(inner_w).max(1) + 1);
            let height = u16::try_from(8 + err_lines).unwrap_or(14);
            let popup = centered_rect(area, 68, height);

            let id_focused = *focus == CreateProjectField::Id;
            let repo_focused = *focus == CreateProjectField::Repo;
            let check_focused = *focus == CreateProjectField::Check;

            let id_line = field_line("id:             ", id, id_focused, theme);
            let repo_line = field_line("ruta del repo:  ", repo, repo_focused, theme);
            let check_line = field_line("check (opc.):   ", check, check_focused, theme);

            let mut lines = vec![id_line, repo_line, check_line, Line::from("")];
            if let Some(msg) = error {
                lines.push(Line::from(Span::styled(
                    format!("error: {msg}"),
                    Style::default().fg(theme.err),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    "ej: id = mi-app · ruta = ~/Projects/mi-app · check = cargo test",
                    Style::default().fg(theme.muted),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "[Tab] campo  [Enter] crear  [Esc] cancelar",
                Style::default().fg(theme.muted),
            )));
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
            let clean = strip_ansi(summary);
            let inner_w = usize::from(area.width.saturating_sub(4).min(66)).max(20);
            let summary_lines = clean.chars().count().div_ceil(inner_w).max(1);
            let height = u16::try_from(6 + summary_lines).unwrap_or(12);
            let popup = centered_rect(area, 68, height);
            let lines = vec![
                Line::from(format!("¿Aprobar {approval_id}?")),
                Line::from(clean),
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
            let clean = strip_ansi(summary);
            let inner_w = usize::from(area.width.saturating_sub(4).min(66)).max(20);
            let summary_lines = clean.chars().count().div_ceil(inner_w).max(1);
            let height = u16::try_from(6 + summary_lines).unwrap_or(12);
            let popup = centered_rect(area, 68, height);
            let lines = vec![
                Line::from(format!("¿Rechazar {approval_id}?")),
                Line::from(clean),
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
        ModalState::Help => {
            let popup = centered_rect(area, 68, 22);
            let section_style = Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD);
            let lines = vec![
                Line::from(Span::styled(
                    "Navegación (prefijo Ctrl-a · nunca consume Ctrl-b):",
                    section_style,
                )),
                Line::from("  Ctrl-a 1..9   ir a la pestaña 1..9"),
                Line::from("  Ctrl-a n / p  pestaña siguiente / anterior"),
                Line::from("  Ctrl-a Tab    volver a la última pestaña"),
                Line::from("  Ctrl-a w      selector difuso de proyectos"),
                Line::from("  Ctrl-a c      crear nuevo proyecto (id + repo + check)"),
                Line::from("  Ctrl-a ,      renombrar pestaña actual"),
                Line::from("  Ctrl-a x      cerrar pestaña actual"),
                Line::from("  Ctrl-a z      alternar zoom del panel de log"),
                Line::from("  Ctrl-a a      enviar Ctrl-a literal"),
                Line::from("  Ctrl-a q      salir directo y guardar sesión"),
                Line::from(""),
                Line::from(Span::styled(
                    "Proyecto, pedidos y aprobaciones:",
                    section_style,
                )),
                Line::from("  i / Enter     enfocar PEDIDO (Enter envía, Esc cancela)"),
                Line::from("  ↑ / ↓         mover foco entre aprobaciones"),
                Line::from("  a / r         aprobar / rechazar (confirma y/n)"),
                Line::from("  c             cancelar job activo (confirma y/n)"),
                Line::from("  R             reintentar job bloqueado"),
                Line::from("  q             salir con confirmación (s/y)"),
                Line::from(Span::styled(
                    "  ? / Esc       abrir / cerrar esta ayuda",
                    Style::default().fg(theme.muted),
                )),
            ];
            (popup, " AYUDA · TECLAS ", lines)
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
    let paragraph = if wrap_modal {
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block)
    } else {
        Paragraph::new(lines).block(block)
    };
    f.render_widget(paragraph, popup);
}

fn field_line<'a>(
    label: &'a str,
    value: &'a str,
    focused: bool,
    theme: &ResolvedTheme,
) -> Line<'a> {
    if focused {
        Line::from(vec![
            Span::styled(
                format!("> {label}"),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(value),
            Span::styled("█", Style::default().fg(theme.accent)),
        ])
    } else {
        Line::from(vec![
            Span::styled(format!("  {label}"), Style::default().fg(theme.muted)),
            Span::raw(value),
        ])
    }
}
