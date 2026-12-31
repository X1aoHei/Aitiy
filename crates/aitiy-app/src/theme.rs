//! Centralized UI design tokens synchronized with `DESIGN.md`.
//!
//! All Control Center panels, Settings Drawer controls, and History views should read
//! colors, typography, radii, and spacing from this module rather than inline literals.

use zui_backend_win32::D2DCanvas;
use zui_core::{Color, CornerRadius, Rect};
use zui_render::{CanvasBackend, TextAlign, TextStyle};

/// Approved font families (`DESIGN.md` — Fonts).
pub struct ThemeFonts;

impl ThemeFonts {
    /// Primary CJK + Latin UI font.
    pub const UI: &'static str = "Microsoft YaHei UI";
    /// Monospace font for hardware telemetry, filesystem paths, and counters.
    pub const MONO: &'static str = "Consolas";
}

/// Four-step type scale in logical DIPs (`DESIGN.md` — Type scale).
pub struct TypeScale;

impl TypeScale {
    /// Window brand title and drawer header.
    pub const TITLE: f32 = 15.0;
    /// Primary row labels, hero CTA, section actions.
    pub const BODY: f32 = 13.0;
    /// Tabs, option pills, card previews, standard buttons.
    pub const LABEL: f32 = 11.5;
    /// Metadata, status pills, tags, tooltips, secondary hints.
    pub const CAPTION: f32 = 10.5;
}

/// Three-step corner radius scale (`DESIGN.md` — Radii).
pub struct ThemeRadii;

impl ThemeRadii {
    /// Buttons, segmented pills, option chips, tooltips.
    pub const CONTROL: f32 = 8.0;
    /// Inner cards, history item cards, drawer group cards.
    pub const CARD: f32 = 12.0;
    /// Main window shell, left/right primary panels, slide-over drawer.
    pub const SURFACE: f32 = 14.0;
}

/// 4-DIP base spacing scale (`DESIGN.md` — Spacing).
#[allow(dead_code)]
pub struct ThemeSpace;

#[allow(dead_code)]
impl ThemeSpace {
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 20.0;
    pub const S6: f32 = 24.0;
}

/// Semantic color tokens for Light and Dark themes (`DESIGN.md` — Color).
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct ThemeTokens {
    pub dark: bool,
    pub canvas: Color,
    pub surface: Color,
    pub surface_subtle: Color,
    pub surface_hover: Color,
    pub border: Color,
    pub border_strong: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub accent_fill: Color,
    pub accent_fill_hover: Color,
    pub accent_text: Color,
    pub accent_tint: Color,
    pub accent_border: Color,
    pub status_ok_dot: Color,
    pub status_ok_text: Color,
    pub status_warn_dot: Color,
    pub status_warn_text: Color,
    pub danger_fill: Color,
    pub danger_fill_hover: Color,
    pub tooltip_bg: Color,
    pub tooltip_border: Color,
    pub tooltip_fg: Color,
}

impl ThemeTokens {
    /// Returns the WCAG 2.2 AA verified Fluent Tech Blue palette for the active light/dark mode.
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                canvas: Color::from_hex(0x0F172A).with_alpha(0.97),
                surface: Color::from_hex(0x131C2E).with_alpha(0.95),
                surface_subtle: Color::from_hex(0x1E293B).with_alpha(0.78),
                surface_hover: Color::from_hex(0x263449),
                border: Color::from_hex(0x334155).with_alpha(0.65),
                border_strong: Color::from_hex(0x475569),
                text_primary: Color::from_hex(0xF1F5F9),
                text_muted: Color::from_hex(0x94A3B8),
                accent_fill: Color::from_hex(0x2563EB),
                accent_fill_hover: Color::from_hex(0x3B82F6),
                accent_text: Color::from_hex(0x60A5FA),
                accent_tint: Color::from_hex(0x2563EB).with_alpha(0.22),
                accent_border: Color::from_hex(0x60A5FA).with_alpha(0.55),
                status_ok_dot: Color::from_hex(0x10B981),
                status_ok_text: Color::from_hex(0x34D399),
                status_warn_dot: Color::from_hex(0xF59E0B),
                status_warn_text: Color::from_hex(0xFBBF24),
                danger_fill: Color::from_hex(0xDC2626),
                danger_fill_hover: Color::from_hex(0xB91C1C),
                tooltip_bg: Color::from_hex(0x0F172A).with_alpha(0.95),
                tooltip_border: Color::from_hex(0x475569).with_alpha(0.70),
                tooltip_fg: Color::from_hex(0xF8FAFC),
            }
        } else {
            Self {
                dark: false,
                canvas: Color::from_hex(0xF8FAFC).with_alpha(0.98),
                surface: Color::from_hex(0xFFFFFF).with_alpha(0.98),
                surface_subtle: Color::from_hex(0xF1F5F9),
                surface_hover: Color::from_hex(0xE2E8F0),
                border: Color::from_hex(0xCBD5E1).with_alpha(0.80),
                border_strong: Color::from_hex(0x94A3B8),
                text_primary: Color::from_hex(0x0F172A),
                text_muted: Color::from_hex(0x475569),
                accent_fill: Color::from_hex(0x2563EB),
                accent_fill_hover: Color::from_hex(0x1D4ED8),
                accent_text: Color::from_hex(0x1D4ED8),
                accent_tint: Color::from_hex(0x2563EB).with_alpha(0.10),
                accent_border: Color::from_hex(0x2563EB).with_alpha(0.55),
                status_ok_dot: Color::from_hex(0x10B981),
                status_ok_text: Color::from_hex(0x047857),
                status_warn_dot: Color::from_hex(0xF59E0B),
                status_warn_text: Color::from_hex(0x92400E),
                danger_fill: Color::from_hex(0xDC2626),
                danger_fill_hover: Color::from_hex(0xB91C1C),
                tooltip_bg: Color::from_hex(0x0F172A).with_alpha(0.95),
                tooltip_border: Color::from_hex(0x475569).with_alpha(0.70),
                tooltip_fg: Color::from_hex(0xF8FAFC),
            }
        }
    }
}

/// Renders a high-contrast floating tooltip anchored above (or below if near the top edge) `anchor`.
pub fn paint_tooltip(
    canvas: &mut D2DCanvas<'_>,
    tokens: &ThemeTokens,
    bounds: Rect,
    anchor: Rect,
    text: &str,
) {
    let tip_w = (text.chars().count() as f32 * 11.2 + 16.0).max(46.0);
    let tip_h = 24.0;
    let tip_x = (anchor.x + (anchor.width - tip_w) * 0.5)
        .clamp(bounds.x + ThemeSpace::S2, bounds.right() - tip_w - ThemeSpace::S2);
    let mut tip_y = anchor.y - tip_h - 6.0;
    if tip_y < bounds.y + 46.0 {
        tip_y = anchor.bottom() + 6.0;
    }
    let tip_r = Rect::new(tip_x, tip_y, tip_w, tip_h);
    canvas.fill_rounded_rect(tip_r, CornerRadius::uniform(ThemeRadii::CONTROL), tokens.tooltip_bg);
    canvas.stroke_rounded_rect(
        tip_r,
        CornerRadius::uniform(ThemeRadii::CONTROL),
        tokens.tooltip_border,
        0.9,
    );
    canvas.draw_text(
        text,
        tip_r,
        &TextStyle {
            font_family: ThemeFonts::UI.into(),
            font_size: TypeScale::CAPTION,
            color: tokens.tooltip_fg,
            align: TextAlign::Center,
            ..Default::default()
        },
    );
}

/// Renders a high-contrast 2 DIP keyboard focus ring (`>= 7:1` contrast) outside `rect`.
pub fn paint_focus_ring(
    canvas: &mut D2DCanvas<'_>,
    tokens: &ThemeTokens,
    rect: Rect,
    radius: f32,
) {
    let ring = Rect::new(
        rect.x - 2.0,
        rect.y - 2.0,
        rect.width + 4.0,
        rect.height + 4.0,
    );
    canvas.stroke_rounded_rect(
        ring,
        CornerRadius::uniform(radius + 2.0),
        tokens.accent_text,
        2.0,
    );
}
