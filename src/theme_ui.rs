//! Original G-Earth 1.5.4-beta-29 Bootstrap/JavaFX theme visuals, logos, icons, and layout primitives.
use eframe::egui;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppTheme {
    GEarth,
    GEarthDark,
    Fluxer,
    Tanji,
    Habbo,
}

pub const ACCENT_PRESETS: &[(&str, egui::Color32)] = &[
    ("Fluxer Indigo", egui::Color32::from_rgb(0x46, 0x41, 0xd9)),
    ("Habbo Steel", egui::Color32::from_rgb(0x37, 0x79, 0x98)),
    ("Habbo Green", egui::Color32::from_rgb(0x3f, 0x9b, 0x4c)),
    ("Habbo Blue", egui::Color32::from_rgb(0x33, 0x7a, 0xb7)),
    ("Emerald", egui::Color32::from_rgb(0x22, 0xa0, 0x6b)),
    ("Cyan", egui::Color32::from_rgb(0x0e, 0xa5, 0xe9)),
    ("Violet", egui::Color32::from_rgb(0x8b, 0x5c, 0xf6)),
    ("Rose", egui::Color32::from_rgb(0xe0, 0x4f, 0x7b)),
    ("Amber", egui::Color32::from_rgb(0xe5, 0x9a, 0x1a)),
];

// OpenClient / Habbo Classic Illumia chrome tokens (from habbolab/openclient).
pub const HABBO_TITLE_TOP: egui::Color32 = egui::Color32::from_rgb(0x4b, 0x93, 0xb8);
pub const HABBO_TITLE_BOT: egui::Color32 = egui::Color32::from_rgb(0x37, 0x79, 0x98);
pub const HABBO_BANNER_BORDER: egui::Color32 = egui::Color32::from_rgb(0x37, 0x62, 0x75);
pub const HABBO_BANNER_BG: egui::Color32 = egui::Color32::from_rgb(0x0e, 0x3f, 0x52);
pub const HABBO_BANNER_SUBTITLE: egui::Color32 = egui::Color32::from_rgb(0xc8, 0xe0, 0xec);
pub const HABBO_EDGE: egui::Color32 = egui::Color32::from_rgb(0x0b, 0x0b, 0x0b);
pub const HABBO_TAB_INACTIVE_BG: egui::Color32 = egui::Color32::from_rgb(0xd3, 0xd3, 0xc9);
pub const HABBO_PLAY_GREEN: egui::Color32 = egui::Color32::from_rgb(0x3f, 0x9b, 0x4c);
pub const HABBO_PLAY_GREEN_HOVER: egui::Color32 = egui::Color32::from_rgb(0x48, 0xad, 0x56);
pub const HABBO_CLOSE_RED: egui::Color32 = egui::Color32::from_rgb(0xde, 0x45, 0x37);
pub const HABBO_CLOSE_RED_HOVER: egui::Color32 = egui::Color32::from_rgb(0xef, 0x5a, 0x4c);
pub const HABBO_NAV_ACTIVE_INNER: egui::Color32 = egui::Color32::from_rgb(0x63, 0xc5, 0xe9);

pub fn parse_hex_color(raw: &str) -> Option<egui::Color32> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(egui::Color32::from_rgb(r, g, b))
}

pub fn format_hex_color(color: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

fn blend_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| ((x as f32) * (1.0 - t) + (y as f32) * t).round() as u8;
    egui::Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Pick crisp white or dark ink for maximum WCAG legibility on top of `bg`.
pub fn contrasting_fg(bg: egui::Color32) -> egui::Color32 {
    let luma = 0.2126 * (bg.r() as f32) + 0.7152 * (bg.g() as f32) + 0.0722 * (bg.b() as f32);
    if luma >= 158.0 {
        egui::Color32::from_rgb(0x14, 0x16, 0x1a)
    } else {
        egui::Color32::WHITE
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub titlebar_bg: egui::Color32,
    pub content_bg: egui::Color32,
    pub card_bg: egui::Color32,
    pub outer_border: egui::Color32,
    pub group_border: egui::Color32,
    pub divider: egui::Color32,
    pub tab_inactive_text: egui::Color32,
    pub tab_hover_bg: egui::Color32,
    pub tab_active_bg: egui::Color32,
    pub tab_active_text: egui::Color32,
    pub tab_active_border: egui::Color32,
    pub table_header_bg: egui::Color32,
    pub table_header_text: egui::Color32,
    pub table_row_alt_bg: egui::Color32,
    pub table_row_blue: egui::Color32,
    pub table_row_active: egui::Color32,
    pub table_row_inactive: egui::Color32,
    pub primary_accent: egui::Color32,
    pub cta_bg: egui::Color32,
    pub danger_accent: egui::Color32,
    pub success_accent: egui::Color32,
    pub warning_accent: egui::Color32,
    pub text_muted: egui::Color32,
    pub habbo_bevel: bool,
}

impl AppTheme {
    pub const ALL: [Self; 5] = [
        Self::GEarth,
        Self::GEarthDark,
        Self::Fluxer,
        Self::Tanji,
        Self::Habbo,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::GEarth => "G-Earth",
            Self::GEarthDark => "G-Earth Dark",
            Self::Fluxer => "Fluxer",
            Self::Tanji => "Tanji",
            Self::Habbo => "Habbo",
        }
    }

    /// Theme name reported to external beta-29 Java extensions via `HostInfo`.
    pub fn extension_theme_name(self) -> &'static str {
        match self {
            Self::Fluxer => "G-Earth Dark",
            Self::Habbo => "G-Earth",
            other => other.name(),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Tanji => "Tanji",
            Self::GEarth | Self::GEarthDark | Self::Fluxer | Self::Habbo => "G-Earth-Rust",
        }
    }

    pub fn from_settings(theme: Option<&str>, dark_mode: bool) -> Self {
        match theme {
            Some("G-Earth Dark") => Self::GEarthDark,
            Some("Fluxer") => Self::Fluxer,
            Some("Tanji") => Self::Tanji,
            Some("Habbo") => Self::Habbo,
            Some("G-Earth") => Self::GEarth,
            _ if dark_mode => Self::GEarthDark,
            _ => Self::GEarth,
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::GEarthDark | Self::Fluxer)
    }

    pub fn is_habbo(self) -> bool {
        matches!(self, Self::Habbo)
    }

    pub fn palette(self) -> ThemePalette {
        self.palette_with_accent(None)
    }

    pub fn palette_with_accent(self, custom_accent: Option<egui::Color32>) -> ThemePalette {
        let mut p = match self {
            Self::GEarth => ThemePalette {
                titlebar_bg: egui::Color32::from_rgb(0xf3, 0xf5, 0xf8),
                content_bg: egui::Color32::from_rgb(0xf8, 0xf9, 0xfb),
                card_bg: egui::Color32::WHITE,
                outer_border: egui::Color32::from_rgb(0xd4, 0xda, 0xe3),
                group_border: egui::Color32::from_rgb(0xd8, 0xde, 0xe6),
                divider: egui::Color32::from_rgb(0xe5, 0xe9, 0xf0),
                tab_inactive_text: egui::Color32::from_rgb(0x4b, 0x58, 0x6b),
                tab_hover_bg: egui::Color32::from_rgb(0xe8, 0xed, 0xf4),
                tab_active_bg: egui::Color32::from_rgb(0xf8, 0xf9, 0xfb),
                tab_active_text: egui::Color32::from_rgb(0x16, 0x1c, 0x24),
                tab_active_border: egui::Color32::from_rgb(0xd4, 0xda, 0xe3),
                table_header_bg: egui::Color32::from_rgb(0xf2, 0xf4, 0xf8),
                table_header_text: egui::Color32::from_rgb(0x4a, 0x55, 0x65),
                table_row_alt_bg: egui::Color32::from_rgb(0xf9, 0xfa, 0xfc),
                table_row_blue: egui::Color32::from_rgb(0xec, 0xf5, 0xfd),
                table_row_active: egui::Color32::WHITE,
                table_row_inactive: egui::Color32::from_rgb(0xf1, 0xf3, 0xf6),
                primary_accent: egui::Color32::from_rgb(0x25, 0x6d, 0xb0),
                cta_bg: egui::Color32::from_rgb(0x25, 0x6d, 0xb0),
                danger_accent: egui::Color32::from_rgb(0xd1, 0x3b, 0x38),
                success_accent: egui::Color32::from_rgb(0x1f, 0x8a, 0x4c),
                warning_accent: egui::Color32::from_rgb(0xc6, 0x73, 0x16),
                text_muted: egui::Color32::from_rgb(0x5c, 0x66, 0x75),
                habbo_bevel: false,
            },
            Self::GEarthDark => ThemePalette {
                titlebar_bg: egui::Color32::from_rgb(0x18, 0x1a, 0x1f),
                content_bg: egui::Color32::from_rgb(0x1e, 0x20, 0x26),
                card_bg: egui::Color32::from_rgb(0x25, 0x28, 0x30),
                outer_border: egui::Color32::from_rgb(0x31, 0x36, 0x41),
                group_border: egui::Color32::from_rgb(0x34, 0x39, 0x45),
                divider: egui::Color32::from_rgb(0x2f, 0x34, 0x3f),
                tab_inactive_text: egui::Color32::from_rgb(0x9a, 0xa5, 0xb6),
                tab_hover_bg: egui::Color32::from_rgb(0x26, 0x2a, 0x33),
                tab_active_bg: egui::Color32::from_rgb(0x1e, 0x20, 0x26),
                tab_active_text: egui::Color32::from_rgb(0xf2, 0xf4, 0xf8),
                tab_active_border: egui::Color32::from_rgb(0x31, 0x36, 0x41),
                table_header_bg: egui::Color32::from_rgb(0x1f, 0x22, 0x29),
                table_header_text: egui::Color32::from_rgb(0xb4, 0xbe, 0xcc),
                table_row_alt_bg: egui::Color32::from_rgb(0x28, 0x2c, 0x35),
                table_row_blue: egui::Color32::from_rgb(0x24, 0x36, 0x47),
                table_row_active: egui::Color32::from_rgb(0x2a, 0x2f, 0x3a),
                table_row_inactive: egui::Color32::from_rgb(0x22, 0x25, 0x2d),
                primary_accent: egui::Color32::from_rgb(0x4c, 0x89, 0xc8),
                cta_bg: egui::Color32::from_rgb(0x4c, 0x89, 0xc8),
                danger_accent: egui::Color32::from_rgb(0xd9, 0x4b, 0x4b),
                success_accent: egui::Color32::from_rgb(0x36, 0xb3, 0x6b),
                warning_accent: egui::Color32::from_rgb(0xe0, 0x91, 0x32),
                text_muted: egui::Color32::from_rgb(0x98, 0xa2, 0xb3),
                habbo_bevel: false,
            },
            Self::Fluxer => ThemePalette {
                titlebar_bg: egui::Color32::from_rgb(0x11, 0x10, 0x1a),
                content_bg: egui::Color32::from_rgb(0x16, 0x15, 0x22),
                card_bg: egui::Color32::from_rgb(0x1e, 0x1c, 0x2d),
                outer_border: egui::Color32::from_rgb(0x2c, 0x29, 0x44),
                group_border: egui::Color32::from_rgb(0x31, 0x2d, 0x4c),
                divider: egui::Color32::from_rgb(0x2a, 0x27, 0x42),
                tab_inactive_text: egui::Color32::from_rgb(0x9b, 0x97, 0xc2),
                tab_hover_bg: egui::Color32::from_rgb(0x21, 0x1f, 0x34),
                tab_active_bg: egui::Color32::from_rgb(0x16, 0x15, 0x22),
                tab_active_text: egui::Color32::from_rgb(0xf3, 0xf2, 0xff),
                tab_active_border: egui::Color32::from_rgb(0x35, 0x31, 0x54),
                table_header_bg: egui::Color32::from_rgb(0x18, 0x16, 0x26),
                table_header_text: egui::Color32::from_rgb(0xb8, 0xb4, 0xdc),
                table_row_alt_bg: egui::Color32::from_rgb(0x22, 0x20, 0x34),
                table_row_blue: egui::Color32::from_rgb(0x26, 0x23, 0x4c),
                table_row_active: egui::Color32::from_rgb(0x26, 0x23, 0x3b),
                table_row_inactive: egui::Color32::from_rgb(0x1d, 0x1b, 0x2c),
                primary_accent: egui::Color32::from_rgb(0x46, 0x41, 0xd9),
                cta_bg: egui::Color32::from_rgb(0x46, 0x41, 0xd9),
                danger_accent: egui::Color32::from_rgb(0xe0, 0x4f, 0x5f),
                success_accent: egui::Color32::from_rgb(0x34, 0xbe, 0x7b),
                warning_accent: egui::Color32::from_rgb(0xe5, 0x9a, 0x2b),
                text_muted: egui::Color32::from_rgb(0x97, 0x93, 0xb8),
                habbo_bevel: false,
            },
            Self::Tanji => ThemePalette {
                titlebar_bg: egui::Color32::from_rgb(0xf4, 0xf0, 0xe8),
                content_bg: egui::Color32::from_rgb(0xfa, 0xf7, 0xf2),
                card_bg: egui::Color32::from_rgb(0xff, 0xfe, 0xfc),
                outer_border: egui::Color32::from_rgb(0xe0, 0xd4, 0xc2),
                group_border: egui::Color32::from_rgb(0xe2, 0xd8, 0xc8),
                divider: egui::Color32::from_rgb(0xec, 0xe4, 0xd7),
                tab_inactive_text: egui::Color32::from_rgb(0x6e, 0x58, 0x3a),
                tab_hover_bg: egui::Color32::from_rgb(0xec, 0xe4, 0xd6),
                tab_active_bg: egui::Color32::from_rgb(0xfa, 0xf7, 0xf2),
                tab_active_text: egui::Color32::from_rgb(0x26, 0x1f, 0x16),
                tab_active_border: egui::Color32::from_rgb(0xe0, 0xd4, 0xc2),
                table_header_bg: egui::Color32::from_rgb(0xf5, 0xf0, 0xe7),
                table_header_text: egui::Color32::from_rgb(0x5d, 0x4d, 0x38),
                table_row_alt_bg: egui::Color32::from_rgb(0xfc, 0xf9, 0xf3),
                table_row_blue: egui::Color32::from_rgb(0xff, 0xf3, 0xe0),
                table_row_active: egui::Color32::WHITE,
                table_row_inactive: egui::Color32::from_rgb(0xf3, 0xee, 0xe5),
                primary_accent: egui::Color32::from_rgb(0xc0, 0x76, 0x12),
                cta_bg: egui::Color32::from_rgb(0xc0, 0x76, 0x12),
                danger_accent: egui::Color32::from_rgb(0xc9, 0x38, 0x32),
                success_accent: egui::Color32::from_rgb(0x24, 0x8a, 0x4e),
                warning_accent: egui::Color32::from_rgb(0xc6, 0x73, 0x16),
                text_muted: egui::Color32::from_rgb(0x6c, 0x62, 0x54),
                habbo_bevel: false,
            },
            Self::Habbo => ThemePalette {
                // Exact Habbo Classic / OpenClient tokens (habbolab/openclient).
                titlebar_bg: egui::Color32::from_rgb(0xe9, 0xe9, 0xe1),
                content_bg: egui::Color32::from_rgb(0xf4, 0xf4, 0xee),
                card_bg: egui::Color32::WHITE,
                outer_border: HABBO_EDGE,
                group_border: egui::Color32::from_rgb(0xcf, 0xcf, 0xc5),
                divider: egui::Color32::from_rgb(0xd6, 0xd6, 0xcc),
                tab_inactive_text: egui::Color32::from_rgb(0x4f, 0x54, 0x58),
                tab_hover_bg: egui::Color32::from_rgb(0xdc, 0xdc, 0xd2),
                tab_active_bg: egui::Color32::from_rgb(0xf4, 0xf4, 0xee),
                tab_active_text: egui::Color32::from_rgb(0x1b, 0x1d, 0x1f),
                tab_active_border: egui::Color32::from_rgb(0xa7, 0xa7, 0x9c),
                table_header_bg: egui::Color32::from_rgb(0xec, 0xec, 0xe4),
                table_header_text: egui::Color32::from_rgb(0x4f, 0x54, 0x58),
                table_row_alt_bg: egui::Color32::from_rgb(0xf8, 0xf8, 0xf3),
                table_row_blue: egui::Color32::from_rgb(0xd4, 0xe6, 0xef),
                table_row_active: egui::Color32::WHITE,
                table_row_inactive: egui::Color32::from_rgb(0xef, 0xef, 0xe9),
                primary_accent: HABBO_TITLE_BOT,
                cta_bg: HABBO_PLAY_GREEN,
                danger_accent: HABBO_CLOSE_RED,
                success_accent: HABBO_PLAY_GREEN,
                warning_accent: egui::Color32::from_rgb(0xc9, 0x7b, 0x18),
                text_muted: egui::Color32::from_rgb(0x5a, 0x5f, 0x63),
                habbo_bevel: true,
            },
        };
        if let Some(accent) = custom_accent {
            p.primary_accent = accent;
            p.cta_bg = accent;
            p.table_row_blue = if self.is_dark() {
                blend_color(p.card_bg, accent, 0.22)
            } else {
                blend_color(egui::Color32::WHITE, accent, 0.14)
            };
        }
        p
    }

    #[cfg(test)]
    pub fn visuals(self) -> egui::Visuals {
        self.visuals_with_accent(None)
    }

    pub fn visuals_with_accent(self, custom_accent: Option<egui::Color32>) -> egui::Visuals {
        let p = self.palette_with_accent(custom_accent);
        let accent = p.primary_accent;
        let is_dark = self.is_dark();
        let mut v = if is_dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };

        let focus = if is_dark {
            blend_color(accent, egui::Color32::WHITE, 0.25)
        } else {
            accent
        };
        let text = p.tab_active_text;
        let ctrl_border = if p.habbo_bevel {
            HABBO_EDGE
        } else {
            p.group_border
        };
        let ctrl_hover_border = if p.habbo_bevel {
            HABBO_EDGE
        } else if is_dark {
            blend_color(p.group_border, egui::Color32::WHITE, 0.22)
        } else {
            blend_color(p.group_border, egui::Color32::BLACK, 0.22)
        };
        let (btn_bg, hover_bg, active_bg, input_bg) = match self {
            Self::GEarth => (
                egui::Color32::WHITE,
                egui::Color32::from_rgb(0xef, 0xf2, 0xf7),
                egui::Color32::from_rgb(0xe3, 0xe8, 0xf0),
                egui::Color32::WHITE,
            ),
            Self::GEarthDark => (
                egui::Color32::from_rgb(0x2c, 0x30, 0x3a),
                egui::Color32::from_rgb(0x35, 0x3a, 0x46),
                egui::Color32::from_rgb(0x3e, 0x44, 0x52),
                egui::Color32::from_rgb(0x18, 0x1a, 0x20),
            ),
            Self::Fluxer => (
                egui::Color32::from_rgb(0x25, 0x22, 0x38),
                egui::Color32::from_rgb(0x2f, 0x2b, 0x48),
                blend_color(egui::Color32::from_rgb(0x2f, 0x2b, 0x48), accent, 0.35),
                egui::Color32::from_rgb(0x12, 0x11, 0x1c),
            ),
            Self::Tanji => (
                egui::Color32::WHITE,
                egui::Color32::from_rgb(0xf2, 0xec, 0xe2),
                egui::Color32::from_rgb(0xe8, 0xdf, 0xd0),
                egui::Color32::WHITE,
            ),
            Self::Habbo => (
                egui::Color32::from_rgb(0xf3, 0xf3, 0xf3),
                egui::Color32::WHITE,
                egui::Color32::from_rgb(0xd6, 0xd6, 0xd0),
                egui::Color32::WHITE,
            ),
        };

        v.window_fill = p.card_bg;
        v.panel_fill = p.content_bg;
        v.extreme_bg_color = input_bg;
        v.faint_bg_color = p.table_header_bg;
        v.override_text_color = Some(text);
        v.hyperlink_color = if is_dark {
            blend_color(accent, egui::Color32::WHITE, 0.32)
        } else {
            accent
        };
        v.window_rounding = egui::Rounding::same(if p.habbo_bevel { 7.0 } else { 8.0 });
        v.window_stroke = egui::Stroke::new(1.0_f32, p.outer_border);
        v.window_shadow = egui::epaint::Shadow {
            offset: egui::vec2(0.0, if p.habbo_bevel { 2.0 } else { 4.0 }),
            blur: if p.habbo_bevel { 10.0 } else { 14.0 },
            spread: 0.0,
            color: egui::Color32::from_black_alpha(if is_dark {
                90
            } else if p.habbo_bevel {
                64
            } else {
                32
            }),
        };
        v.popup_shadow = egui::epaint::Shadow {
            offset: egui::vec2(0.0, 3.0),
            blur: 10.0,
            spread: 0.0,
            color: egui::Color32::from_black_alpha(if is_dark { 84 } else { 36 }),
        };
        v.selection.bg_fill = if p.habbo_bevel {
            if custom_accent.is_some() {
                blend_color(egui::Color32::WHITE, accent, 0.28)
            } else {
                blend_color(egui::Color32::WHITE, HABBO_NAV_ACTIVE_INNER, 0.42)
            }
        } else if is_dark {
            blend_color(p.card_bg, accent, 0.45)
        } else {
            blend_color(egui::Color32::WHITE, accent, 0.20)
        };
        v.selection.stroke = egui::Stroke::new(1.0_f32, focus);

        let ctrl_rounding = egui::Rounding::same(if p.habbo_bevel { 5.0 } else { 4.0 });
        v.widgets.noninteractive.bg_fill = p.content_bg;
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, p.divider);
        v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, text);
        v.widgets.noninteractive.rounding = ctrl_rounding;

        v.widgets.inactive.bg_fill = btn_bg;
        v.widgets.inactive.weak_bg_fill = btn_bg;
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, ctrl_border);
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, text);
        v.widgets.inactive.rounding = ctrl_rounding;

        v.widgets.hovered.bg_fill = hover_bg;
        v.widgets.hovered.weak_bg_fill = hover_bg;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, ctrl_hover_border);
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, text);
        v.widgets.hovered.rounding = ctrl_rounding;
        v.widgets.hovered.expansion = 0.0;

        v.widgets.active.bg_fill = active_bg;
        v.widgets.active.weak_bg_fill = active_bg;
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, focus);
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, text);
        v.widgets.active.rounding = ctrl_rounding;
        v.widgets.active.expansion = 0.0;

        v.widgets.open.bg_fill = hover_bg;
        v.widgets.open.weak_bg_fill = hover_bg;
        v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, focus);
        v.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, text);
        v.widgets.open.rounding = ctrl_rounding;

        v
    }
}

/// Apply the unified application typography, spacing, and visual tokens to an `egui::Context`.
pub fn apply_app_style(ctx: &egui::Context, theme: AppTheme, custom_accent: Option<egui::Color32>) {
    let mut style = (*ctx.style()).clone();
    style.visuals = theme.visuals_with_accent(custom_accent);
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 4.5);
    style.spacing.interact_size = egui::vec2(36.0, 24.0);
    style.spacing.window_margin = egui::Margin::same(10.0);
    style.spacing.menu_margin = egui::Margin::same(6.0);
    style.spacing.indent = 16.0;
    style.spacing.scroll = egui::style::ScrollStyle {
        floating: true,
        bar_width: 7.0,
        handle_min_length: 24.0,
        bar_inner_margin: 3.0,
        bar_outer_margin: 2.0,
        ..Default::default()
    };
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(17.0));
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(12.5));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(11.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, egui::FontId::monospace(12.0));
    ctx.set_style(style);
}

pub struct ThemeLogos {
    pub gearth_large: Option<egui::TextureHandle>,
    pub gearth_small: Option<egui::TextureHandle>,
    pub tanji_large: Option<egui::TextureHandle>,
    pub tanji_small: Option<egui::TextureHandle>,
    pub btn_fire: Option<egui::TextureHandle>,
    pub btn_exit: Option<egui::TextureHandle>,
    pub btn_delete: Option<egui::TextureHandle>,
    pub btn_reload: Option<egui::TextureHandle>,
    pub btn_edit: Option<egui::TextureHandle>,
    pub btn_pause: Option<egui::TextureHandle>,
    pub btn_resume: Option<egui::TextureHandle>,
    pub fluxer: Option<egui::TextureHandle>,
    pub flags: HashMap<&'static str, egui::TextureHandle>,
}

impl ThemeLogos {
    pub fn load(ctx: &egui::Context) -> Self {
        let mut flags = HashMap::new();
        for (code, bytes) in [
            (
                "de",
                include_bytes!("../resources/ui/flags/DE.png").as_slice(),
            ),
            (
                "en",
                include_bytes!("../resources/ui/flags/EN.png").as_slice(),
            ),
            (
                "es",
                include_bytes!("../resources/ui/flags/ES.png").as_slice(),
            ),
            (
                "fi",
                include_bytes!("../resources/ui/flags/FI.png").as_slice(),
            ),
            (
                "fr",
                include_bytes!("../resources/ui/flags/FR.png").as_slice(),
            ),
            (
                "it",
                include_bytes!("../resources/ui/flags/IT.png").as_slice(),
            ),
            (
                "nl",
                include_bytes!("../resources/ui/flags/NL.png").as_slice(),
            ),
            (
                "pt",
                include_bytes!("../resources/ui/flags/PT.png").as_slice(),
            ),
            (
                "tr",
                include_bytes!("../resources/ui/flags/TR.png").as_slice(),
            ),
        ] {
            if let Some(tex) = load_png_texture(ctx, &format!("flag_{code}"), bytes) {
                flags.insert(code, tex);
            }
        }
        Self {
            gearth_large: load_png_texture(
                ctx,
                "gearth_logo_large",
                include_bytes!("../resources/themes/gearth_logo.png"),
            ),
            gearth_small: load_png_texture(
                ctx,
                "gearth_logo_small",
                include_bytes!("../resources/themes/gearth_small.png"),
            ),
            tanji_large: load_png_texture(
                ctx,
                "tanji_logo_large",
                include_bytes!("../resources/themes/tanji_logo.png"),
            ),
            tanji_small: load_png_texture(
                ctx,
                "tanji_logo_small",
                include_bytes!("../resources/themes/tanji_small.png"),
            ),
            btn_fire: load_png_texture(
                ctx,
                "btn_fire",
                include_bytes!("../resources/ui/ButtonFire.png"),
            ),
            btn_exit: load_png_texture(
                ctx,
                "btn_exit",
                include_bytes!("../resources/ui/ButtonExit.png"),
            ),
            btn_delete: load_png_texture(
                ctx,
                "btn_delete",
                include_bytes!("../resources/ui/ButtonDelete.png"),
            ),
            btn_reload: load_png_texture(
                ctx,
                "btn_reload",
                include_bytes!("../resources/ui/ButtonReload.png"),
            ),
            btn_edit: load_png_texture(
                ctx,
                "btn_edit",
                include_bytes!("../resources/ui/ButtonEdit.png"),
            ),
            btn_pause: load_png_texture(
                ctx,
                "btn_pause",
                include_bytes!("../resources/ui/ButtonPause.png"),
            ),
            btn_resume: load_png_texture(
                ctx,
                "btn_resume",
                include_bytes!("../resources/ui/ButtonResume.png"),
            ),
            fluxer: load_png_texture(
                ctx,
                "fluxer_logo",
                include_bytes!("../docs/assets/fluxer-logo.png"),
            ),
            flags,
        }
    }

    pub fn large(&self, theme: AppTheme) -> Option<&egui::TextureHandle> {
        match theme {
            AppTheme::Tanji => self.tanji_large.as_ref(),
            AppTheme::GEarth | AppTheme::GEarthDark | AppTheme::Fluxer | AppTheme::Habbo => {
                self.gearth_large.as_ref()
            }
        }
    }

    #[allow(dead_code)]
    pub fn small(&self, theme: AppTheme) -> Option<&egui::TextureHandle> {
        match theme {
            AppTheme::Tanji => self.tanji_small.as_ref(),
            AppTheme::GEarth | AppTheme::GEarthDark | AppTheme::Fluxer | AppTheme::Habbo => {
                self.gearth_small.as_ref()
            }
        }
    }

    pub fn flag(&self, code: &str) -> Option<&egui::TextureHandle> {
        self.flags.get(code).or_else(|| self.flags.get("en"))
    }
}

fn load_png_texture(ctx: &egui::Context, name: &str, bytes: &[u8]) -> Option<egui::TextureHandle> {
    let icon = eframe::icon_data::from_png_bytes(bytes).ok()?;
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

/// Elevated 2-level surface card container with a subtle hairline border (6px radius).
pub fn group_box<R>(
    ui: &mut egui::Ui,
    theme: AppTheme,
    inner_margin: egui::Margin,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let p = theme.palette();
    egui::Frame::none()
        .fill(p.card_bg)
        .stroke(egui::Stroke::new(1.0_f32, p.group_border))
        .rounding(egui::Rounding::same(6.0))
        .inner_margin(inner_margin)
        .show(ui, add_contents)
}

/// Clean section heading label (consistent typography, no italic clutter).
pub fn section_heading(ui: &mut egui::Ui, label: &str, palette: ThemePalette) {
    ui.label(
        egui::RichText::new(label)
            .size(11.5)
            .strong()
            .color(palette.text_muted),
    );
}

fn paint_habbo_bevel_button(
    ui: &mut egui::Ui,
    label: &str,
    base_fill: egui::Color32,
    hover_fill: egui::Color32,
    min_size: egui::Vec2,
    enabled: bool,
) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let fg = if enabled {
        contrasting_fg(base_fill)
    } else {
        egui::Color32::from_rgb(0x5a, 0x5f, 0x63)
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let desired = egui::vec2(
        (galley.size().x + 24.0).max(min_size.x),
        (galley.size().y + 10.0).max(min_size.y),
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    if ui.is_rect_visible(rect) {
        let fill = if !enabled {
            egui::Color32::from_rgb(0xd6, 0xd6, 0xd0)
        } else if response.is_pointer_button_down_on() {
            blend_color(base_fill, egui::Color32::BLACK, 0.14)
        } else if response.hovered() {
            hover_fill
        } else {
            base_fill
        };
        let rounding = egui::Rounding::same(5.0);
        ui.painter()
            .rect(rect, rounding, fill, egui::Stroke::new(1.0_f32, HABBO_EDGE));
        // Classic Habbo / OpenClient inset top sheen + bottom 2px bevel shade
        let inner = rect.shrink(1.0);
        if enabled && !response.is_pointer_button_down_on() {
            ui.painter().line_segment(
                [
                    egui::pos2(inner.left() + 3.0, inner.top() + 0.5),
                    egui::pos2(inner.right() - 3.0, inner.top() + 0.5),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(64)),
            );
            let shade = egui::Rect::from_min_max(
                egui::pos2(inner.left() + 1.0, inner.bottom() - 2.5),
                egui::pos2(inner.right() - 1.0, inner.bottom()),
            );
            ui.painter().rect_filled(
                shade,
                egui::Rounding {
                    nw: 0.0,
                    ne: 0.0,
                    sw: 3.5,
                    se: 3.5,
                },
                egui::Color32::from_black_alpha(46),
            );
        }
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5 - 0.5,
        );
        if enabled && fg == egui::Color32::WHITE {
            let shadow = ui.painter().layout_no_wrap(
                label.to_owned(),
                egui::FontId::proportional(13.0),
                egui::Color32::from_black_alpha(80),
            );
            ui.painter().galley(
                text_pos + egui::vec2(0.0, 1.0),
                shadow,
                egui::Color32::from_black_alpha(80),
            );
        }
        ui.painter().galley(text_pos, galley, fg);
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Filled primary call-to-action button using the active theme accent and auto-contrasted ink.
pub fn primary_button(
    ui: &mut egui::Ui,
    label: &str,
    palette: ThemePalette,
    min_size: egui::Vec2,
    enabled: bool,
) -> egui::Response {
    if palette.habbo_bevel {
        let base = palette.cta_bg;
        let hover = if base == HABBO_PLAY_GREEN {
            HABBO_PLAY_GREEN_HOVER
        } else {
            blend_color(base, egui::Color32::WHITE, 0.12)
        };
        return paint_habbo_bevel_button(ui, label, base, hover, min_size, enabled);
    }
    let fill = palette.cta_bg;
    let fg = contrasting_fg(fill);
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(label).color(fg).strong())
            .fill(fill)
            .stroke(egui::Stroke::new(
                1.0_f32,
                blend_color(fill, egui::Color32::WHITE, 0.14),
            ))
            .rounding(egui::Rounding::same(4.0))
            .min_size(min_size),
    )
}

/// Filled destructive call-to-action button (e.g., Abort / Stop) with crisp contrast.
pub fn danger_button(
    ui: &mut egui::Ui,
    label: &str,
    palette: ThemePalette,
    min_size: egui::Vec2,
) -> egui::Response {
    if palette.habbo_bevel {
        return paint_habbo_bevel_button(
            ui,
            label,
            palette.danger_accent,
            HABBO_CLOSE_RED_HOVER,
            min_size,
            true,
        );
    }
    let fill = palette.danger_accent;
    let fg = contrasting_fg(fill);
    ui.add(
        egui::Button::new(egui::RichText::new(label).color(fg).strong())
            .fill(fill)
            .stroke(egui::Stroke::new(
                1.0_f32,
                blend_color(fill, egui::Color32::WHITE, 0.14),
            ))
            .rounding(egui::Rounding::same(4.0))
            .min_size(min_size),
    )
}

/// Compact selectable segmented chip (used for Client mode selection and Store quick navigation).
pub fn mode_chip(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    palette: ThemePalette,
) -> egui::Response {
    let font = egui::FontId::proportional(12.0);
    let fg = if selected {
        contrasting_fg(palette.primary_accent)
    } else {
        palette.tab_active_text
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let desired = egui::vec2(galley.size().x + 16.0, 24.0);
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let is_dark = ui.visuals().dark_mode;
        if palette.habbo_bevel {
            let fill = if selected {
                palette.primary_accent
            } else if response.hovered() {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_rgb(0xf3, 0xf3, 0xf3)
            };
            ui.painter().rect(
                rect,
                egui::Rounding::same(5.0),
                fill,
                egui::Stroke::new(1.0_f32, HABBO_EDGE),
            );
            let inner = rect.shrink(1.0);
            let shade = egui::Rect::from_min_max(
                egui::pos2(inner.left() + 1.0, inner.bottom() - 2.0),
                egui::pos2(inner.right() - 1.0, inner.bottom()),
            );
            ui.painter().rect_filled(
                shade,
                egui::Rounding {
                    nw: 0.0,
                    ne: 0.0,
                    sw: 3.0,
                    se: 3.0,
                },
                egui::Color32::from_black_alpha(if selected { 40 } else { 28 }),
            );
        } else {
            let fill = if selected {
                palette.primary_accent
            } else if response.hovered() {
                palette.tab_hover_bg
            } else if is_dark {
                blend_color(palette.card_bg, egui::Color32::WHITE, 0.04)
            } else {
                palette.content_bg
            };
            let stroke = if selected {
                egui::Stroke::new(1.0_f32, palette.primary_accent)
            } else if response.hovered() {
                egui::Stroke::new(1.0_f32, palette.outer_border)
            } else {
                egui::Stroke::new(1.0_f32, palette.divider)
            };
            ui.painter()
                .rect(rect, egui::Rounding::same(4.0), fill, stroke);
        }
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Borderless icon action button (e.g., green Play triangle / red Exit door from beta-29).
pub fn icon_action(
    ui: &mut egui::Ui,
    tex: Option<&egui::TextureHandle>,
    fallback: &str,
    size: f32,
) -> egui::Response {
    if let Some(tex) = tex {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(size + 6.0, size + 6.0), egui::Sense::click());
        if ui.is_rect_visible(rect) {
            if response.hovered() {
                let hover_fill = if ui.visuals().dark_mode {
                    egui::Color32::from_white_alpha(28)
                } else {
                    egui::Color32::from_black_alpha(18)
                };
                ui.painter()
                    .rect_filled(rect, egui::Rounding::same(4.0), hover_fill);
            }
            let img_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(size, size));
            ui.painter().image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        ui.small_button(fallback)
    }
}

/// Titlebar pill switch: left-click toggles Light/Dark, right-click cycles Fluxer/Tanji/Habbo.
pub fn dark_mode_pill_switch(
    ui: &mut egui::Ui,
    theme: &mut AppTheme,
    custom_accent: Option<egui::Color32>,
) -> egui::Response {
    let desired = egui::vec2(38.0, 20.0);
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if response.clicked() {
        *theme = if theme.is_dark() {
            AppTheme::GEarth
        } else {
            AppTheme::GEarthDark
        };
    } else if response.secondary_clicked() {
        *theme = match *theme {
            AppTheme::Fluxer => AppTheme::Tanji,
            AppTheme::Tanji => AppTheme::Habbo,
            _ => AppTheme::Fluxer,
        };
    }
    if ui.is_rect_visible(rect) {
        let radius = rect.height() * 0.5;
        let is_dark = theme.is_dark();
        let is_habbo = theme.is_habbo();
        let bg = if *theme == AppTheme::Fluxer {
            custom_accent.unwrap_or(egui::Color32::from_rgb(0x55, 0x50, 0xe6))
        } else if is_habbo {
            custom_accent.unwrap_or(HABBO_PLAY_GREEN)
        } else if is_dark {
            custom_accent
                .map(|c| blend_color(egui::Color32::from_rgb(0x32, 0x36, 0x42), c, 0.50))
                .unwrap_or(egui::Color32::from_rgb(0x4c, 0x89, 0xc8))
        } else if *theme == AppTheme::Tanji {
            egui::Color32::from_rgb(0xd4, 0x94, 0x3c)
        } else {
            egui::Color32::from_rgb(0xc8, 0xd0, 0xdc)
        };
        let border = if is_habbo {
            HABBO_EDGE
        } else if is_dark {
            blend_color(bg, egui::Color32::WHITE, 0.25)
        } else {
            blend_color(bg, egui::Color32::BLACK, 0.16)
        };
        ui.painter()
            .rect(rect, radius, bg, egui::Stroke::new(1.0_f32, border));
        let knob_x = if is_dark || is_habbo {
            rect.right() - radius
        } else {
            rect.left() + radius
        };
        ui.painter().circle_filled(
            egui::pos2(knob_x, rect.center().y),
            radius - 3.5,
            egui::Color32::WHITE,
        );
        if is_habbo {
            ui.painter().circle_stroke(
                egui::pos2(knob_x, rect.center().y),
                radius - 3.5,
                egui::Stroke::new(1.0_f32, HABBO_EDGE),
            );
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Clean top navigation tab with crisp accent indicator and smooth hover fill.
pub fn tab_button(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    palette: ThemePalette,
) -> egui::Response {
    let p = palette;
    let font = egui::FontId::proportional(12.5);
    let text_color = if selected {
        p.tab_active_text
    } else {
        p.tab_inactive_text
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, text_color);
    let desired = egui::vec2(galley.size().x + 16.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let rounding = egui::Rounding {
            nw: if p.habbo_bevel { 6.0 } else { 5.0 },
            ne: if p.habbo_bevel { 6.0 } else { 5.0 },
            sw: 0.0,
            se: 0.0,
        };
        let fill = if selected {
            p.tab_active_bg
        } else if response.hovered() {
            p.tab_hover_bg
        } else if p.habbo_bevel {
            HABBO_TAB_INACTIVE_BG
        } else {
            egui::Color32::TRANSPARENT
        };
        if fill != egui::Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, rounding, fill);
        }
        if selected || p.habbo_bevel {
            let stroke = egui::Stroke::new(1.0_f32, p.tab_active_border);
            ui.painter().rect_stroke(rect, rounding, stroke);
        }
        if selected {
            // Crisp 2px accent indicator across the top edge of the active tab
            let accent_bar = egui::Rect::from_min_max(
                egui::pos2(rect.left() + 4.0, rect.top() + 0.5),
                egui::pos2(rect.right() - 4.0, rect.top() + 2.5),
            );
            ui.painter()
                .rect_filled(accent_bar, egui::Rounding::same(1.0), p.primary_accent);
        }
        let text_pos = egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5 + 0.5,
        );
        ui.painter().galley(text_pos, galley, text_color);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Draw the crisp isometric Habbo cube emblem (from openclient `.oc-mark`).
pub fn draw_habbo_cube_mark(painter: &egui::Painter, rect: egui::Rect) {
    let cx = rect.center().x;
    let cy = rect.center().y;
    let rx = rect.width() * 0.44;
    let ry = rect.height() * 0.25;
    let h = rect.height() * 0.44;

    let top = egui::pos2(cx, cy - h * 0.5 - ry * 0.65);
    let left = egui::pos2(cx - rx, cy - h * 0.15);
    let right = egui::pos2(cx + rx, cy - h * 0.15);
    let mid = egui::pos2(cx, cy + ry * 0.45);
    let bot_left = egui::pos2(cx - rx, cy + h * 0.55);
    let bot_right = egui::pos2(cx + rx, cy + h * 0.55);
    let bot = egui::pos2(cx, cy + h * 0.55 + ry * 0.85);

    let outline = egui::Stroke::new(1.0_f32, HABBO_EDGE);
    // Top face (#f3f3ee)
    painter.add(egui::Shape::convex_polygon(
        vec![top, right, mid, left],
        egui::Color32::from_rgb(0xf3, 0xf3, 0xee),
        outline,
    ));
    // Left face (#9fc2d6)
    painter.add(egui::Shape::convex_polygon(
        vec![left, mid, bot, bot_left],
        egui::Color32::from_rgb(0x9f, 0xc2, 0xd6),
        outline,
    ));
    // Right face (#377998)
    painter.add(egui::Shape::convex_polygon(
        vec![mid, right, bot_right, bot],
        HABBO_TITLE_BOT,
        outline,
    ));
}

/// Render the two-tier Habbo Classic / OpenClient window chrome:
/// 1. Steel-blue gradient top bar (`#4b93b8` -> `#377998`) with isometric cube mark & status pill.
/// 2. Deep-teal Habbo header banner (`#0e3f52` inside `#376275` bevel) with title & subtitle.
pub fn draw_habbo_banner(
    ui: &mut egui::Ui,
    window_label: &str,
    section_title: &str,
    section_subtitle: &str,
    badge_icon: Option<VectorIcon>,
    status_pill: Option<(&str, egui::Color32)>,
) {
    let full_w = ui.available_width();
    // 1. Steel-blue Habbo window bar (24px)
    let (bar_rect, _) = ui.allocate_exact_size(egui::vec2(full_w, 24.0), egui::Sense::hover());
    if ui.is_rect_visible(bar_rect) {
        let painter = ui.painter();
        // Smooth 6-band vertical gradient from #4b93b8 to #377998
        let steps = 6usize;
        let band_h = bar_rect.height() / steps as f32;
        for i in 0..steps {
            let t = i as f32 / (steps - 1) as f32;
            let c = blend_color(HABBO_TITLE_TOP, HABBO_TITLE_BOT, t);
            let y0 = bar_rect.top() + i as f32 * band_h;
            let y1 = if i + 1 == steps {
                bar_rect.bottom()
            } else {
                y0 + band_h + 0.5
            };
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(bar_rect.left(), y0),
                    egui::pos2(bar_rect.right(), y1),
                ),
                egui::Rounding::ZERO,
                c,
            );
        }
        // Subtle top white sheen + crisp 1px #0b0b0b bottom border
        painter.line_segment(
            [
                egui::pos2(bar_rect.left(), bar_rect.top() + 0.5),
                egui::pos2(bar_rect.right(), bar_rect.top() + 0.5),
            ],
            egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(58)),
        );
        painter.line_segment(
            [
                egui::pos2(bar_rect.left(), bar_rect.bottom() - 0.5),
                egui::pos2(bar_rect.right(), bar_rect.bottom() - 0.5),
            ],
            egui::Stroke::new(1.0_f32, HABBO_EDGE),
        );
        // Centered bold white window title with 1px dark drop shadow
        let title_font = egui::FontId::proportional(12.5);
        let shadow = painter.layout_no_wrap(
            window_label.to_owned(),
            title_font.clone(),
            egui::Color32::from_black_alpha(110),
        );
        let galley =
            painter.layout_no_wrap(window_label.to_owned(), title_font, egui::Color32::WHITE);
        let pos = egui::pos2(
            bar_rect.center().x - galley.size().x * 0.5,
            bar_rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(
            pos + egui::vec2(0.0, 1.0),
            shadow,
            egui::Color32::from_black_alpha(110),
        );
        painter.galley(pos, galley, egui::Color32::WHITE);

        // Optional right-aligned Habbo status pill
        if let Some((pill_text, pill_color)) = status_pill {
            let pfont = egui::FontId::proportional(10.5);
            let pfg = contrasting_fg(pill_color);
            let pgalley = painter.layout_no_wrap(pill_text.to_owned(), pfont, pfg);
            let pw = pgalley.size().x + 14.0;
            let ph = 16.0;
            let prect = egui::Rect::from_min_size(
                egui::pos2(bar_rect.right() - pw - 8.0, bar_rect.center().y - ph * 0.5),
                egui::vec2(pw, ph),
            );
            painter.rect(
                prect,
                egui::Rounding::same(4.0),
                pill_color,
                egui::Stroke::new(1.0_f32, HABBO_EDGE),
            );
            painter.galley(
                egui::pos2(
                    prect.center().x - pgalley.size().x * 0.5,
                    prect.center().y - pgalley.size().y * 0.5,
                ),
                pgalley,
                pfg,
            );
        }
    }

    // 2. Deep-teal Habbo header banner (#376275 2px outer bevel + #0e3f52 inner fill)
    let (ban_rect, _) = ui.allocate_exact_size(egui::vec2(full_w, 46.0), egui::Sense::hover());
    if ui.is_rect_visible(ban_rect) {
        let painter = ui.painter();
        painter.rect_filled(ban_rect, egui::Rounding::ZERO, HABBO_BANNER_BORDER);
        let inner = ban_rect.shrink2(egui::vec2(2.0, 2.0));
        painter.rect_filled(inner, egui::Rounding::ZERO, HABBO_BANNER_BG);
        // Subtle architectural diagonal stripes (openclient wired_box_lines accent)
        let stripe_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(14));
        let mut sx = inner.left() - 24.0;
        while sx < inner.right() + 24.0 {
            painter.line_segment(
                [
                    egui::pos2(sx, inner.bottom()),
                    egui::pos2(sx + 28.0, inner.top()),
                ],
                stripe_stroke,
            );
            sx += 48.0;
        }
        painter.line_segment(
            [
                egui::pos2(ban_rect.left(), ban_rect.bottom() - 0.5),
                egui::pos2(ban_rect.right(), ban_rect.bottom() - 0.5),
            ],
            egui::Stroke::new(1.0_f32, HABBO_EDGE),
        );

        // Left icon emblem (isometric Habbo cube or framed badge)
        let icon_rect = egui::Rect::from_min_size(
            egui::pos2(inner.left() + 12.0, inner.center().y - 14.0),
            egui::vec2(28.0, 28.0),
        );
        if let Some(icon) = badge_icon {
            painter.rect(
                icon_rect,
                egui::Rounding::same(5.0),
                egui::Color32::from_rgb(0x1f, 0x55, 0x6b),
                egui::Stroke::new(1.0_f32, HABBO_EDGE),
            );
            draw_vector_icon(painter, icon_rect.shrink(6.0), icon, egui::Color32::WHITE);
        } else {
            draw_habbo_cube_mark(painter, icon_rect);
        }

        let text_x = icon_rect.right() + 12.0;
        let title_galley = painter.layout_no_wrap(
            section_title.to_owned(),
            egui::FontId::proportional(15.5),
            egui::Color32::WHITE,
        );
        let sub_galley = painter.layout_no_wrap(
            section_subtitle.to_owned(),
            egui::FontId::proportional(11.5),
            HABBO_BANNER_SUBTITLE,
        );
        let total_h = title_galley.size().y + sub_galley.size().y + 1.0;
        let top_y = inner.center().y - total_h * 0.5;
        painter.galley(
            egui::pos2(text_x, top_y),
            title_galley,
            egui::Color32::WHITE,
        );
        if !section_subtitle.is_empty() {
            painter.galley(
                egui::pos2(text_x, top_y + 18.0),
                sub_galley,
                HABBO_BANNER_SUBTITLE,
            );
        }
    }
}

/// Crisp DPI-independent vector icons drawn directly via `egui::Painter`
/// (never relies on missing Unicode/emoji font glyphs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorIcon {
    Check,
    UpdateArrow,
    Refresh,
    Search,
    Star,
    Warning,
    Gear,
    Close,
    Trash,
    Play,
    Pause,
    Block,
    Sparkle,
    ArrowRight,
    ArrowLeft,
}

pub fn draw_vector_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    icon: VectorIcon,
    color: egui::Color32,
) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let r = s * 0.44;
    let sw = (s * 0.125).clamp(1.2_f32, 2.4_f32);
    let stroke = egui::Stroke::new(sw, color);

    match icon {
        VectorIcon::Check => {
            let p1 = egui::pos2(c.x - r * 0.85, c.y + r * 0.05);
            let p2 = egui::pos2(c.x - r * 0.22, c.y + r * 0.68);
            let p3 = egui::pos2(c.x + r * 0.90, c.y - r * 0.62);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p2, p3], stroke);
        }
        VectorIcon::UpdateArrow => {
            let top = egui::pos2(c.x, c.y - r * 0.85);
            let bot = egui::pos2(c.x, c.y + r * 0.85);
            let left = egui::pos2(c.x - r * 0.68, c.y - r * 0.12);
            let right = egui::pos2(c.x + r * 0.68, c.y - r * 0.12);
            painter.line_segment([bot, top], stroke);
            painter.line_segment([left, top], stroke);
            painter.line_segment([right, top], stroke);
        }
        VectorIcon::Refresh => {
            // 270-degree circular arc + crisp arrowhead
            let arc_r = r * 0.78;
            let segments = 14usize;
            let start_deg = -45.0_f32;
            let sweep_deg = 275.0_f32;
            let pts: Vec<egui::Pos2> = (0..=segments)
                .map(|i| {
                    let deg = start_deg + sweep_deg * (i as f32 / segments as f32);
                    let rad = deg.to_radians();
                    egui::pos2(c.x + arc_r * rad.cos(), c.y + arc_r * rad.sin())
                })
                .collect();
            painter.add(egui::Shape::line(pts, stroke));
            let tip_rad = start_deg.to_radians();
            let tip = egui::pos2(c.x + arc_r * tip_rad.cos(), c.y + arc_r * tip_rad.sin());
            let head = r * 0.42;
            painter.line_segment([tip, egui::pos2(tip.x - head, tip.y - head * 0.15)], stroke);
            painter.line_segment([tip, egui::pos2(tip.x + head * 0.1, tip.y - head)], stroke);
        }
        VectorIcon::Search => {
            let lens_c = egui::pos2(c.x - r * 0.18, c.y - r * 0.18);
            let lens_r = r * 0.58;
            painter.circle_stroke(lens_c, lens_r, stroke);
            let h_start = egui::pos2(lens_c.x + lens_r * 0.70, lens_c.y + lens_r * 0.70);
            let h_end = egui::pos2(c.x + r * 0.88, c.y + r * 0.88);
            painter.line_segment([h_start, h_end], egui::Stroke::new(sw * 1.15, color));
        }
        VectorIcon::Star => {
            let inner_r = r * 0.42;
            let pts: Vec<egui::Pos2> = (0..10)
                .map(|i| {
                    let rad = (-90.0_f32 + i as f32 * 36.0_f32).to_radians();
                    let rad_len = if i % 2 == 0 { r * 0.95 } else { inner_r };
                    egui::pos2(c.x + rad_len * rad.cos(), c.y + rad_len * rad.sin())
                })
                .collect();
            for i in 0..10 {
                let next = (i + 1) % 10;
                painter.add(egui::Shape::convex_polygon(
                    vec![c, pts[i], pts[next]],
                    color,
                    egui::Stroke::NONE,
                ));
            }
        }
        VectorIcon::Warning => {
            let top = egui::pos2(c.x, c.y - r * 0.88);
            let bl = egui::pos2(c.x - r * 0.92, c.y + r * 0.76);
            let br = egui::pos2(c.x + r * 0.92, c.y + r * 0.76);
            painter.line_segment([top, br], stroke);
            painter.line_segment([br, bl], stroke);
            painter.line_segment([bl, top], stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - r * 0.30),
                    egui::pos2(c.x, c.y + r * 0.22),
                ],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x, c.y + r * 0.48), (sw * 0.55).max(1.0), color);
        }
        VectorIcon::Gear => {
            let ring_r = r * 0.54;
            painter.circle_stroke(c, ring_r, egui::Stroke::new(sw * 1.15, color));
            for i in 0..8 {
                let rad = (i as f32 * 45.0_f32).to_radians();
                let p0 = egui::pos2(
                    c.x + (ring_r * 1.05) * rad.cos(),
                    c.y + (ring_r * 1.05) * rad.sin(),
                );
                let p1 = egui::pos2(c.x + (r * 0.95) * rad.cos(), c.y + (r * 0.95) * rad.sin());
                painter.line_segment([p0, p1], egui::Stroke::new(sw * 1.1, color));
            }
        }
        VectorIcon::Close => {
            let d = r * 0.66;
            painter.line_segment(
                [egui::pos2(c.x - d, c.y - d), egui::pos2(c.x + d, c.y + d)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x + d, c.y - d), egui::pos2(c.x - d, c.y + d)],
                stroke,
            );
        }
        VectorIcon::Trash => {
            // Lid + handle
            painter.line_segment(
                [
                    egui::pos2(c.x - r * 0.78, c.y - r * 0.45),
                    egui::pos2(c.x + r * 0.78, c.y - r * 0.45),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - r * 0.30, c.y - r * 0.75),
                    egui::pos2(c.x + r * 0.30, c.y - r * 0.75),
                ],
                stroke,
            );
            // Bin body
            let body = egui::Rect::from_min_max(
                egui::pos2(c.x - r * 0.58, c.y - r * 0.42),
                egui::pos2(c.x + r * 0.58, c.y + r * 0.80),
            );
            painter.rect_stroke(body, egui::Rounding::same(1.5), stroke);
            let slat_s = egui::Stroke::new((sw * 0.85).max(1.0), color);
            painter.line_segment(
                [
                    egui::pos2(c.x - r * 0.18, c.y - r * 0.18),
                    egui::pos2(c.x - r * 0.18, c.y + r * 0.55),
                ],
                slat_s,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + r * 0.18, c.y - r * 0.18),
                    egui::pos2(c.x + r * 0.18, c.y + r * 0.55),
                ],
                slat_s,
            );
        }
        VectorIcon::Play => {
            let pts = vec![
                egui::pos2(c.x - r * 0.55, c.y - r * 0.78),
                egui::pos2(c.x + r * 0.82, c.y),
                egui::pos2(c.x - r * 0.55, c.y + r * 0.78),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
        }
        VectorIcon::Pause => {
            let bw = r * 0.42;
            let bh = r * 0.78;
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(c.x - r * 0.62, c.y - bh),
                    egui::pos2(c.x - r * 0.62 + bw, c.y + bh),
                ),
                egui::Rounding::same(1.0),
                color,
            );
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(c.x + r * 0.62 - bw, c.y - bh),
                    egui::pos2(c.x + r * 0.62, c.y + bh),
                ),
                egui::Rounding::same(1.0),
                color,
            );
        }
        VectorIcon::Block => {
            let cr = r * 0.78;
            painter.circle_stroke(c, cr, stroke);
            let d = cr * 0.68;
            painter.line_segment(
                [egui::pos2(c.x - d, c.y - d), egui::pos2(c.x + d, c.y + d)],
                stroke,
            );
        }
        VectorIcon::Sparkle => {
            let pts = [
                egui::pos2(c.x, c.y - r * 0.92),
                egui::pos2(c.x + r * 0.28, c.y - r * 0.28),
                egui::pos2(c.x + r * 0.92, c.y),
                egui::pos2(c.x + r * 0.28, c.y + r * 0.28),
                egui::pos2(c.x, c.y + r * 0.92),
                egui::pos2(c.x - r * 0.28, c.y + r * 0.28),
                egui::pos2(c.x - r * 0.92, c.y),
                egui::pos2(c.x - r * 0.28, c.y - r * 0.28),
            ];
            for i in 0..8 {
                let next = (i + 1) % 8;
                painter.add(egui::Shape::convex_polygon(
                    vec![c, pts[i], pts[next]],
                    color,
                    egui::Stroke::NONE,
                ));
            }
        }
        VectorIcon::ArrowRight => {
            let left = egui::pos2(c.x - r * 0.78, c.y);
            let right = egui::pos2(c.x + r * 0.78, c.y);
            painter.line_segment([left, right], stroke);
            painter.line_segment([egui::pos2(c.x + r * 0.14, c.y - r * 0.62), right], stroke);
            painter.line_segment([egui::pos2(c.x + r * 0.14, c.y + r * 0.62), right], stroke);
        }
        VectorIcon::ArrowLeft => {
            let left = egui::pos2(c.x - r * 0.78, c.y);
            let right = egui::pos2(c.x + r * 0.78, c.y);
            painter.line_segment([left, right], stroke);
            painter.line_segment([egui::pos2(c.x - r * 0.14, c.y - r * 0.62), left], stroke);
            painter.line_segment([egui::pos2(c.x - r * 0.14, c.y + r * 0.62), left], stroke);
        }
    }
}

/// Inline vector icon with no border.
pub fn vector_icon(
    ui: &mut egui::Ui,
    icon: VectorIcon,
    size: f32,
    color: egui::Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        draw_vector_icon(ui.painter(), rect, icon, color);
    }
    resp
}

/// Compact clickable button containing only a crisp vector icon.
pub fn vector_icon_button(
    ui: &mut egui::Ui,
    icon: VectorIcon,
    button_size: egui::Vec2,
    icon_size: f32,
    fill: Option<egui::Color32>,
    color: egui::Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(button_size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&resp);
        let bg = match fill {
            Some(base) if resp.hovered() => base.linear_multiply(1.12),
            Some(base) => base,
            None => visuals.bg_fill,
        };
        let stroke = if fill.is_some() {
            egui::Stroke::NONE
        } else {
            visuals.bg_stroke
        };
        ui.painter().rect(rect, visuals.rounding, bg, stroke);
        let icon_rect =
            egui::Rect::from_center_size(rect.center(), egui::vec2(icon_size, icon_size));
        draw_vector_icon(ui.painter(), icon_rect, icon, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Clickable button with a crisp vector icon on the left and a text label on the right.
pub fn vector_text_button(
    ui: &mut egui::Ui,
    icon: VectorIcon,
    icon_color: egui::Color32,
    label: &str,
    text_color: Option<egui::Color32>,
    fill: Option<egui::Color32>,
    small: bool,
) -> egui::Response {
    let font = if small {
        egui::FontId::proportional(11.5)
    } else {
        egui::FontId::proportional(12.5)
    };
    let fg = text_color.unwrap_or_else(|| ui.visuals().text_color());
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
    let icon_sz = if small { 11.5_f32 } else { 13.0_f32 };
    let pad_x = if small { 6.0_f32 } else { 8.0_f32 };
    let pad_y = if small { 3.0_f32 } else { 4.5_f32 };
    let gap = 4.5_f32;
    let desired = egui::vec2(
        pad_x * 2.0 + icon_sz + gap + galley.size().x,
        (galley.size().y.max(icon_sz) + pad_y * 2.0).max(if small { 20.0 } else { 24.0 }),
    );
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&resp);
        let bg = match fill {
            Some(base) if resp.hovered() => base.linear_multiply(1.08),
            Some(base) => base,
            None => visuals.bg_fill,
        };
        let stroke = if fill == Some(egui::Color32::TRANSPARENT) {
            egui::Stroke::new(1.0_f32, visuals.bg_stroke.color)
        } else if fill.is_some() {
            egui::Stroke::NONE
        } else {
            visuals.bg_stroke
        };
        ui.painter().rect(rect, visuals.rounding, bg, stroke);
        let icon_center = egui::pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y);
        draw_vector_icon(
            ui.painter(),
            egui::Rect::from_center_size(icon_center, egui::vec2(icon_sz, icon_sz)),
            icon,
            icon_color,
        );
        let text_pos = egui::pos2(
            rect.left() + pad_x + icon_sz + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Parse beta-29 `500+0` or `500` scheduler interval strings.
pub fn parse_interval_spec(input: &str) -> Result<(u64, Option<u64>), String> {
    let trimmed = input.trim();
    if let Some((delay_str, offset_str)) = trimmed.split_once('+') {
        let delay = delay_str
            .trim()
            .parse::<u64>()
            .map_err(|_| "Invalid interval".to_owned())?;
        let offset = offset_str
            .trim()
            .parse::<u64>()
            .map_err(|_| "Invalid offset".to_owned())?;
        if delay == 0 || delay > gearth_rust::scheduler::MAX_INTERVAL_MS {
            return Err("Interval out of range".into());
        }
        if offset > delay {
            return Err("Offset must not exceed the interval".into());
        }
        Ok((delay, Some(offset)))
    } else {
        let delay = trimmed
            .parse::<u64>()
            .map_err(|_| "Invalid interval".to_owned())?;
        if delay == 0 || delay > gearth_rust::scheduler::MAX_INTERVAL_MS {
            return Err("Interval out of range".into());
        }
        Ok((delay, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_theme_logos_decode_cleanly() {
        for (name, bytes) in [
            (
                "gearth_logo",
                include_bytes!("../resources/themes/gearth_logo.png").as_slice(),
            ),
            (
                "gearth_small",
                include_bytes!("../resources/themes/gearth_small.png").as_slice(),
            ),
            (
                "tanji_logo",
                include_bytes!("../resources/themes/tanji_logo.png").as_slice(),
            ),
            (
                "tanji_small",
                include_bytes!("../resources/themes/tanji_small.png").as_slice(),
            ),
            (
                "btn_fire",
                include_bytes!("../resources/ui/ButtonFire.png").as_slice(),
            ),
            (
                "btn_exit",
                include_bytes!("../resources/ui/ButtonExit.png").as_slice(),
            ),
            (
                "btn_edit",
                include_bytes!("../resources/ui/ButtonEdit.png").as_slice(),
            ),
            (
                "btn_pause",
                include_bytes!("../resources/ui/ButtonPause.png").as_slice(),
            ),
            (
                "btn_resume",
                include_bytes!("../resources/ui/ButtonResume.png").as_slice(),
            ),
            (
                "btn_delete",
                include_bytes!("../resources/ui/ButtonDelete.png").as_slice(),
            ),
            (
                "flag_fr",
                include_bytes!("../resources/ui/flags/FR.png").as_slice(),
            ),
            (
                "flag_en",
                include_bytes!("../resources/ui/flags/EN.png").as_slice(),
            ),
        ] {
            let icon = eframe::icon_data::from_png_bytes(bytes)
                .unwrap_or_else(|e| panic!("failed to decode {name}: {e}"));
            assert!(icon.width > 0 && icon.height > 0, "{name} empty");
        }
    }

    #[test]
    fn interval_spec_parses_beta29_delay_and_offset() {
        assert_eq!(parse_interval_spec("500+0").unwrap(), (500, Some(0)));
        assert_eq!(parse_interval_spec("1000+250").unwrap(), (1000, Some(250)));
        assert_eq!(parse_interval_spec("250").unwrap(), (250, None));
        assert!(parse_interval_spec("0+0").is_err());
        assert!(parse_interval_spec("500+501").is_err());
        assert!(parse_interval_spec("abc").is_err());
    }

    #[test]
    fn themes_expose_distinct_two_level_surfaces_and_legible_cta_contrast() {
        for theme in AppTheme::ALL {
            let p = theme.palette();
            assert_ne!(
                p.content_bg, p.card_bg,
                "{:?} should separate canvas from elevated cards",
                theme
            );
            assert_ne!(
                p.table_row_active, p.table_row_inactive,
                "{:?} should distinguish active and inactive rows",
                theme
            );
            // Primary and danger buttons must always choose high-contrast foreground ink.
            assert_eq!(
                contrasting_fg(egui::Color32::from_rgb(0x25, 0x6d, 0xb0)),
                egui::Color32::WHITE
            );
            assert_ne!(
                contrasting_fg(egui::Color32::from_rgb(0xf5, 0xd0, 0x33)),
                egui::Color32::WHITE
            );
        }
    }
}
