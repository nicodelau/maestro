use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::ModalState;
use crate::jira::{sanitize_inline, sanitize_multiline, JiraPanelState, JiraView};
use crate::pathcomplete::{PathStatus, MAX_VISIBLE_CANDIDATES};
use crate::picker::ProjectPicker;
use crate::preview::strip_ansi;
use crate::project_modal::{ProjectModalFocus, ProjectModalMode, ProjectModalState, RepoField};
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
            | ModalState::EditProjectRepos { .. }
            | ModalState::Jira(_)
            | ModalState::ConfirmApprove { .. }
            | ModalState::ConfirmReject { .. }
            | ModalState::Help
    );

    let (popup, title, lines) = match modal {
        ModalState::Picker(picker) => {
            let popup = centered_rect(area, 64, 14);
            let lines = render_picker_lines(picker, theme);
            (popup, " SELECTOR DE PROYECTOS ".to_owned(), lines)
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
            (popup, " CERRAR PROYECTO ".to_owned(), lines)
        }
        ModalState::CreateProject { modal: pm } | ModalState::EditProjectRepos { modal: pm } => {
            render_project_modal(area, pm, theme)
        }
        ModalState::Jira(panel) => render_jira_modal(area, panel, theme),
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
            (popup, " RENOMBRAR PROYECTO ".to_owned(), lines)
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
            (popup, " CONFIRMAR APROBACION ".to_owned(), lines)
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
            (popup, " CONFIRMAR RECHAZO ".to_owned(), lines)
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
            (popup, " CANCELAR JOB ".to_owned(), lines)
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
            (popup, " SALIR ".to_owned(), lines)
        }
        ModalState::Help => render_help_modal(area, theme),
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

fn render_picker_lines<'a>(picker: &'a ProjectPicker, theme: &ResolvedTheme) -> Vec<Line<'a>> {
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
    lines
}

fn render_project_modal<'a>(
    area: Rect,
    pm: &'a ProjectModalState,
    theme: &ResolvedTheme,
) -> (Rect, String, Vec<Line<'a>>) {
    let title = match &pm.mode {
        ProjectModalMode::Create => match &pm.from_jira_ticket {
            Some(key) => format!(" NUEVO PROYECTO ({}) ", sanitize_inline(key)),
            None => " NUEVO PROYECTO ".to_owned(),
        },
        ProjectModalMode::EditRepos(proj) => format!(" EDITAR REPOS ({proj}) "),
    };

    let mut lines: Vec<Line<'a>> = Vec::new();
    match &pm.mode {
        ProjectModalMode::Create => {
            lines.push(field_line(
                "id:        ",
                &pm.id,
                pm.focus == ProjectModalFocus::Id,
                theme,
            ));
            lines.push(field_line(
                "name (opc):",
                &pm.name,
                pm.focus == ProjectModalFocus::Name,
                theme,
            ));
        }
        ProjectModalMode::EditRepos(proj) => {
            lines.push(Line::from(Span::styled(
                format!("  proyecto: {proj} ({})", sanitize_inline(&pm.name)),
                Style::default().fg(theme.muted),
            )));
        }
    }

    for (idx, repo) in pm.repos.iter().enumerate() {
        let primary_tag = if repo.primary { " ★ primary" } else { "" };
        lines.push(Line::from(Span::styled(
            format!("── repo #{}{primary_tag}", idx + 1),
            Style::default()
                .fg(if repo.primary {
                    theme.accent
                } else {
                    theme.muted
                })
                .add_modifier(Modifier::BOLD),
        )));
        lines.push(field_line(
            "name:      ",
            &repo.name,
            pm.focus
                == ProjectModalFocus::Repo {
                    row: idx,
                    field: RepoField::Name,
                },
            theme,
        ));
        let path_focused = pm.focus
            == ProjectModalFocus::Repo {
                row: idx,
                field: RepoField::Path,
            };
        lines.push(field_line("path:      ", &repo.path, path_focused, theme));

        if let Some(status_label) = repo.path_status.label() {
            let color = match repo.path_status {
                PathStatus::GitRoot { .. } => theme.ok,
                PathStatus::Sensitive | PathStatus::NotFound | PathStatus::InsideGitRepo { .. } => {
                    theme.warn
                }
                PathStatus::Empty | PathStatus::NotGitRepo => theme.muted,
            };
            lines.push(Line::from(Span::styled(
                format!("             {status_label}"),
                Style::default().fg(color),
            )));
        }

        if path_focused {
            if let Some(comp) = &pm.completion {
                if let Some(msg) = &comp.message {
                    lines.push(Line::from(Span::styled(
                        format!("             {msg}"),
                        Style::default().fg(theme.warn),
                    )));
                }
                let total = comp.candidates.len();
                if total > 0 {
                    let start = comp
                        .selected
                        .map_or(0, |s| s.saturating_sub(MAX_VISIBLE_CANDIDATES / 2))
                        .min(total.saturating_sub(MAX_VISIBLE_CANDIDATES));
                    let end = (start + MAX_VISIBLE_CANDIDATES).min(total);
                    for (c_idx, cand) in comp.candidates[start..end].iter().enumerate() {
                        let abs_idx = start + c_idx;
                        let is_sel = comp.selected == Some(abs_idx);
                        let marker = if is_sel { ">" } else { " " };
                        let mut spans = vec![Span::styled(
                            format!("           {marker} {}", cand.display_path),
                            if is_sel {
                                Style::default()
                                    .fg(theme.accent)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                Style::default()
                            },
                        )];
                        if cand.is_git_root {
                            spans.push(Span::styled(" ● git", Style::default().fg(theme.ok)));
                        }
                        if !cand.in_allowlist {
                            spans.push(Span::styled(
                                " fuera de allowlist",
                                Style::default().fg(theme.muted),
                            ));
                        }
                        lines.push(Line::from(spans));
                    }
                    if total > MAX_VISIBLE_CANDIDATES {
                        let extra = total - MAX_VISIBLE_CANDIDATES;
                        lines.push(Line::from(Span::styled(
                            format!("             +{extra}"),
                            Style::default().fg(theme.muted),
                        )));
                    }
                }
            }
        }

        lines.push(field_line(
            "check:     ",
            &repo.check,
            pm.focus
                == ProjectModalFocus::Repo {
                    row: idx,
                    field: RepoField::Check,
                },
            theme,
        ));
        if let Some(err) = &repo.error {
            lines.push(Line::from(Span::styled(
                format!("  error: {}", sanitize_inline(err)),
                Style::default().fg(theme.err),
            )));
        }
    }

    if let Some(row) = pm.confirm_remove_row {
        let label = pm
            .repos
            .get(row)
            .map(|r| {
                if !r.name.trim().is_empty() {
                    r.name.trim().to_owned()
                } else if !r.path.trim().is_empty() {
                    r.path.trim().to_owned()
                } else {
                    format!("#{}", row + 1)
                }
            })
            .unwrap_or_else(|| format!("#{}", row + 1));
        lines.push(Line::from(Span::styled(
            format!("¿Quitar repo '{label}'? [y/s] confirmar · [n/Esc] cancelar"),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        )));
    }

    if let Some(msg) = &pm.error {
        lines.push(Line::from(Span::styled(
            format!("error: {}", sanitize_inline(msg)),
            Style::default().fg(theme.err),
        )));
    }

    lines.push(Line::from(Span::styled(
        "[↑/↓] campo  [Tab/S-Tab] completar  [Ctrl-n] +repo  [Ctrl-d] -repo",
        Style::default().fg(theme.muted),
    )));
    lines.push(Line::from(Span::styled(
        "[Ctrl-p/Alt-p] primary  [Enter] guardar  [Esc] cancelar",
        Style::default().fg(theme.muted),
    )));

    let desired_h = u16::try_from(lines.len() + 2).unwrap_or(28);
    let popup = centered_rect(area, 82, desired_h);
    (popup, title, lines)
}

fn render_jira_modal<'a>(
    area: Rect,
    panel: &'a JiraPanelState,
    theme: &ResolvedTheme,
) -> (Rect, String, Vec<Line<'a>>) {
    match &panel.view {
        JiraView::List => {
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("buscar: ", Style::default().fg(theme.accent)),
                    Span::raw(sanitize_inline(&panel.query)),
                    Span::styled("█", Style::default().fg(theme.accent)),
                ]),
                Line::from(""),
            ];

            if panel.loading {
                lines.push(Line::from(Span::styled(
                    "cargando tickets de Jira...",
                    Style::default().fg(theme.muted),
                )));
            } else if let Some(err) = &panel.error {
                lines.push(Line::from(Span::styled(
                    format!("error: {}", sanitize_inline(err)),
                    Style::default().fg(theme.err),
                )));
            } else {
                let filtered = panel.filtered();
                if filtered.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "sin tickets coincidentes",
                        Style::default().fg(theme.muted),
                    )));
                } else {
                    let max_rows = 10usize;
                    let start = panel
                        .selected
                        .saturating_sub(max_rows / 2)
                        .min(filtered.len().saturating_sub(max_rows));
                    let end = (start + max_rows).min(filtered.len());
                    for (offset, (_orig, item)) in filtered[start..end].iter().enumerate() {
                        let idx = start + offset;
                        let marker = if idx == panel.selected { ">" } else { " " };
                        let style = if idx == panel.selected {
                            Style::default()
                                .fg(theme.accent)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        lines.push(Line::from(Span::styled(
                            format!(
                                "{marker} {} · {} · {} · {} · {} · {}",
                                sanitize_inline(&item.key),
                                sanitize_inline(&item.kind),
                                sanitize_inline(&item.status),
                                sanitize_inline(&item.priority),
                                sanitize_inline(&item.summary),
                                sanitize_inline(&item.updated),
                            ),
                            style,
                        )));
                    }
                }
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "[texto] filtrar  [↑/↓] mover  [r/Ctrl-r] refrescar  [Enter] ver  [Esc] cerrar",
                Style::default().fg(theme.muted),
            )));
            let popup = centered_rect(area, 92, 18);
            (popup, " JIRA · TICKETS ".to_owned(), lines)
        }
        JiraView::Preview {
            key,
            fallback_summary,
            issue,
            loading,
            error,
            scroll,
        } => {
            let clean_key = sanitize_inline(key);
            let mut body_lines: Vec<Line<'a>> = Vec::new();
            if *loading {
                body_lines.push(Line::from(Span::styled(
                    format!("cargando {clean_key}..."),
                    Style::default().fg(theme.muted),
                )));
            } else if let Some(err) = error {
                body_lines.push(Line::from(Span::styled(
                    format!("error: {}", sanitize_inline(err)),
                    Style::default().fg(theme.err),
                )));
            } else if let Some(detail) = issue {
                body_lines.push(Line::from(Span::styled(
                    format!(
                        "{} — {}",
                        sanitize_inline(&detail.key),
                        sanitize_inline(&detail.summary)
                    ),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )));
                body_lines.push(Line::from(""));
                for l in sanitize_multiline(&detail.description_md).lines() {
                    body_lines.push(Line::from(l.to_owned()));
                }
                if let Some(acc) = &detail.acceptance_md {
                    body_lines.push(Line::from(""));
                    body_lines.push(Line::from(Span::styled(
                        "Criterios de aceptación:",
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    )));
                    for l in sanitize_multiline(acc).lines() {
                        body_lines.push(Line::from(l.to_owned()));
                    }
                }
            } else {
                body_lines.push(Line::from(format!(
                    "{clean_key} — {}",
                    sanitize_inline(fallback_summary)
                )));
            }

            let skip = (*scroll).min(body_lines.len().saturating_sub(1));
            let mut lines: Vec<Line<'a>> = body_lines.into_iter().skip(skip).take(14).collect();
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "[n] proyecto nuevo  [p] proyecto existente  [↑/↓] scroll  [r] recargar  [Esc] volver",
                Style::default().fg(theme.muted),
            )));

            let popup = centered_rect(area, 88, 20);
            (popup, format!(" JIRA · {clean_key} "), lines)
        }
        JiraView::PickProject { ticket_key, picker } => {
            let popup = centered_rect(area, 64, 15);
            let mut lines = render_picker_lines(picker, theme);
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "[Enter] elegir proyecto  [Esc] volver",
                Style::default().fg(theme.muted),
            )));
            (
                popup,
                format!(" PROYECTO PARA {} ", sanitize_inline(ticket_key)),
                lines,
            )
        }
    }
}

fn render_help_modal(area: Rect, theme: &ResolvedTheme) -> (Rect, String, Vec<Line<'static>>) {
    let popup = centered_rect(area, 80, 28);
    let section_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let lines = vec![
        Line::from(Span::styled(
            "Navegación (prefijo Ctrl-a · nunca consume Ctrl-b):",
            section_style,
        )),
        Line::from("  Ctrl-a 1..9     ir a la pestaña 1..9"),
        Line::from("  Ctrl-a n / p    pestaña siguiente / anterior"),
        Line::from("  Ctrl-a Tab      volver a la última pestaña"),
        Line::from("  Ctrl-a w        selector difuso de proyectos"),
        Line::from("  Ctrl-a c        crear proyecto multi-repo"),
        Line::from("  Ctrl-a r        editar repos del proyecto actual"),
        Line::from("  Ctrl-a j        panel de tickets Jira (solo perfil work)"),
        Line::from("  Ctrl-a ,        renombrar pestaña · Ctrl-a x  cerrar pestaña"),
        Line::from("  Ctrl-a z        zoom log · Ctrl-a a  literal · Ctrl-a q  salir directo"),
        Line::from(""),
        Line::from(Span::styled(
            "Modal de proyecto (Ctrl-a c / Ctrl-a r):",
            section_style,
        )),
        Line::from("  ↑ / ↓           mover entre campos"),
        Line::from("  Tab / Shift-Tab autocompletar ruta (en path) / cambiar campo"),
        Line::from("  Ctrl-n / Ctrl-d agregar / quitar fila de repo"),
        Line::from("  Ctrl-p / Alt-p  marcar repo principal (primary)"),
        Line::from("  Enter / Esc     guardar / cancelar"),
        Line::from(""),
        Line::from(Span::styled("PEDIDO, Jira y aprobaciones:", section_style)),
        Line::from("  i / Enter       enfocar PEDIDO (Enter envía, Esc cancela)"),
        Line::from("  Ctrl-t / Ctrl-r editar ticket Jira / elegir repos del job"),
        Line::from("  Jira (Ctrl-a j) texto:filtrar · r:refrescar · Enter:ver · n/p:proyecto"),
        Line::from("  ↑ / ↓ · a / r   mover foco y aprobar / rechazar (confirma y/n)"),
        Line::from("  c               cancelar job activo"),
        Line::from("  q · ? / Esc     salir con confirmación · ayuda / cerrar"),
    ];
    (popup, " AYUDA · TECLAS ".to_owned(), lines)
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
