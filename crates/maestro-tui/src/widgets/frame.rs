use maestro_core::Profile;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

use crate::theme::ResolvedTheme;

pub fn render_outer_frame(
    f: &mut Frame,
    area: Rect,
    profile: Profile,
    theme: &ResolvedTheme,
) -> Rect {
    let profile_label = match profile {
        Profile::Work => "WORK",
        Profile::Personal => "PERSONAL",
    };
    let title = Line::from(vec![Span::styled(
        format!(" MAESTRO · {profile_label} "),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.frame_border)
        .border_style(Style::default().fg(theme.accent))
        .title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);
    inner
}

pub fn render_footer(f: &mut Frame, area: Rect, zoom: bool, theme: &ResolvedTheme) {
    let zoom_label = if zoom { "unzoom" } else { "zoom" };
    let rest = if area.width >= 90 {
        format!("1-9:tab n/p Tab w:picker c:nuevo z:{zoom_label} x:close q:quit · i:pedido ?:ayuda")
    } else {
        format!("1-9 n/p w c z:{zoom_label} x q · i:pedido ?:ayuda")
    };
    let line = Line::from(vec![
        Span::styled(" [Ctrl-a] ", Style::default().fg(theme.accent)),
        Span::styled(rest, Style::default().fg(theme.muted)),
    ]);
    f.render_widget(Paragraph::new(line), area);
}
