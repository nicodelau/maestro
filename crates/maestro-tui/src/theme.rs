use maestro_core::{ErrorCode, MaestroError, Profile, Result, Theme, ThemeIcons};
use ratatui::style::Color;
use ratatui::widgets::BorderType;

/// Parses a `#RRGGBB` hex color string into a Ratatui `Color::Rgb`.
pub fn parse_hex_color(raw: &str) -> Result<Color> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').ok_or_else(|| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid color '{raw}': expected #RRGGBB"),
        )
    })?;
    if hex.len() != 6 {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid color '{raw}': expected 6 hex digits"),
        ));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid red channel in color '{raw}'"),
        )
    })?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid green channel in color '{raw}'"),
        )
    })?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid blue channel in color '{raw}'"),
        )
    })?;
    Ok(Color::Rgb(r, g, b))
}

/// Theme with parsed Ratatui colors and border type.
#[derive(Debug, Clone)]
pub struct ResolvedTheme {
    pub accent: Color,
    pub frame_border: BorderType,
    pub muted: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub icons: ThemeIcons,
    pub raw: Theme,
}

impl ResolvedTheme {
    pub fn from_theme(theme: &Theme) -> Result<Self> {
        let frame_border = match theme.frame.trim().to_ascii_lowercase().as_str() {
            "rounded" => BorderType::Rounded,
            "plain" => BorderType::Plain,
            "double" => BorderType::Double,
            "thick" => BorderType::Thick,
            other => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("unsupported frame style '{other}'"),
                ));
            }
        };

        Ok(Self {
            accent: parse_hex_color(&theme.accent)?,
            frame_border,
            muted: parse_hex_color(&theme.muted)?,
            ok: parse_hex_color(&theme.ok)?,
            warn: parse_hex_color(&theme.warn)?,
            err: parse_hex_color(&theme.err)?,
            icons: theme.icons.clone(),
            raw: theme.clone(),
        })
    }

    pub fn for_profile_default(profile: Profile) -> Self {
        let accent_hex = match profile {
            Profile::Work => "#F5A623",
            Profile::Personal => "#2EC4B6",
        };
        let accent = match profile {
            Profile::Work => Color::Rgb(0xF5, 0xA6, 0x23),
            Profile::Personal => Color::Rgb(0x2E, 0xC4, 0xB6),
        };
        let raw = Theme {
            accent: accent_hex.to_owned(),
            frame: "rounded".to_owned(),
            muted: "#7A7A7A".to_owned(),
            ok: "#5FD787".to_owned(),
            warn: "#F5A623".to_owned(),
            err: "#FF5F5F".to_owned(),
            icons: ThemeIcons::default(),
        };
        Self {
            accent,
            frame_border: BorderType::Rounded,
            muted: Color::Rgb(0x7A, 0x7A, 0x7A),
            ok: Color::Rgb(0x5F, 0xD7, 0x87),
            warn: Color::Rgb(0xF5, 0xA6, 0x23),
            err: Color::Rgb(0xFF, 0x5F, 0x5F),
            icons: raw.icons.clone(),
            raw,
        }
    }
}
