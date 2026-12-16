//! Dark colour scheme in the spirit of the original's default dark UI.

use egui::{Color32, CornerRadius, Stroke, Visuals};

pub const WINDOW_BG: Color32 = Color32::from_rgb(0x2B, 0x2D, 0x30);
pub const PANEL_BG: Color32 = Color32::from_rgb(0x2B, 0x2D, 0x30);
pub const EDITOR_BG: Color32 = Color32::from_rgb(0x1E, 0x1F, 0x22);
pub const TOOLBAR_BG: Color32 = Color32::from_rgb(0x2B, 0x2D, 0x30);
pub const BORDER: Color32 = Color32::from_rgb(0x1E, 0x1F, 0x22);
pub const GRID_LINE: Color32 = Color32::from_rgb(0x2F, 0x31, 0x35);
pub const TEXT: Color32 = Color32::from_rgb(0xBC, 0xBE, 0xC4);
pub const TEXT_BRIGHT: Color32 = Color32::from_rgb(0xDF, 0xE1, 0xE5);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x6F, 0x73, 0x7A);
pub const ACCENT: Color32 = Color32::from_rgb(0x35, 0x74, 0xF0);
pub const ROW_SELECTED: Color32 = Color32::from_rgb(0x2E, 0x43, 0x6E);
pub const HOVER: Color32 = Color32::from_rgb(0x39, 0x3B, 0x40);
pub const RUN_GREEN: Color32 = Color32::from_rgb(0x5F, 0xB8, 0x65);
pub const ERROR: Color32 = Color32::from_rgb(0xF7, 0x54, 0x64);
pub const ICON_TABLE: Color32 = Color32::from_rgb(0x54, 0x8A, 0xF7);
pub const ICON_VIEW: Color32 = Color32::from_rgb(0x9A, 0x7E, 0xC8);
pub const ICON_COLUMN: Color32 = Color32::from_rgb(0xD5, 0x9F, 0x4E);
pub const ICON_KEY: Color32 = Color32::from_rgb(0xE0, 0xC0, 0x46);
pub const ICON_DB: Color32 = Color32::from_rgb(0x4F, 0xA3, 0xC4);
pub const ICON_PG: Color32 = Color32::from_rgb(0x5B, 0x8F, 0xD9);
pub const ICON_CH: Color32 = Color32::from_rgb(0xF2, 0xC9, 0x4C);
pub const ICON_MS: Color32 = Color32::from_rgb(0xE0, 0x6C, 0x5E);

pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = PANEL_BG;
    v.window_fill = WINDOW_BG;
    v.extreme_bg_color = EDITOR_BG;
    v.faint_bg_color = Color32::from_rgb(0x26, 0x28, 0x2B);
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ROW_SELECTED;
    v.selection.stroke = Stroke::new(1.0, TEXT_BRIGHT);
    v.hyperlink_color = ACCENT;
    v.window_stroke = Stroke::new(1.0, Color32::from_rgb(0x39, 0x3B, 0x40));
    v.window_corner_radius = CornerRadius::same(8);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.bg_fill = Color32::from_rgb(0x39, 0x3B, 0x40);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x39, 0x3B, 0x40);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x4E, 0x51, 0x57));
    v.widgets.inactive.corner_radius = CornerRadius::same(4);
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x43, 0x45, 0x4A);
    v.widgets.hovered.weak_bg_fill = HOVER;
    v.widgets.hovered.corner_radius = CornerRadius::same(4);
    v.widgets.active.corner_radius = CornerRadius::same(4);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x43, 0x45, 0x4A);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.global_style_mut(|s| {
        use egui::{FontFamily, FontId, TextStyle};
        s.text_styles.insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Button, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
        s.text_styles.insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(6.0, 3.0);
    });
}

/// A flat toolbar button with a symbol, dimmed when disabled.
pub fn icon_button(ui: &mut egui::Ui, symbol: &str, enabled: bool, tip: &str) -> egui::Response {
    let color = if enabled { TEXT_BRIGHT } else { TEXT_DIM };
    ui.add_enabled(enabled, egui::Button::new(egui::RichText::new(symbol).color(color).size(13.0)).frame(false).min_size(egui::vec2(24.0, 22.0)))
        .on_hover_text(tip)
}

/// A small coloured glyph used for tree icons.
pub fn glyph(ui: &mut egui::Ui, symbol: &str, color: Color32) {
    ui.label(egui::RichText::new(symbol).color(color).size(12.0));
}
