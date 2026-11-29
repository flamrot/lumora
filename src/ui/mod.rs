use eframe::egui::{self, Color32, FontId, Margin, RichText, Stroke, TextStyle, Ui};

pub mod audio;
mod power;
pub mod scenes;
pub mod settings;
pub mod setup;
pub mod system;
pub mod widgets;

pub const BACKGROUND: Color32 = Color32::from_rgb(16, 20, 22);
pub const SURFACE: Color32 = Color32::from_rgb(24, 30, 32);
pub const INSET: Color32 = Color32::from_rgb(18, 23, 25);
pub const BORDER: Color32 = Color32::from_rgb(48, 59, 62);
pub const TEXT: Color32 = Color32::from_rgb(236, 242, 241);
pub const MUTED: Color32 = Color32::from_rgb(163, 179, 179);
pub const ACCENT: Color32 = Color32::from_rgb(130, 224, 193);
pub const SELECTED: Color32 = Color32::from_rgb(36, 62, 55);
pub const ERROR: Color32 = Color32::from_rgb(255, 160, 147);
pub const WARNING: Color32 = Color32::from_rgb(242, 204, 135);

const BUTTON_CORNER_RADIUS: egui::CornerRadius = egui::CornerRadius::same(6);

pub fn install(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    let mut style = (*ctx.style()).clone();
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = SURFACE;
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.window_corner_radius = 10.into();
    visuals.menu_corner_radius = BUTTON_CORNER_RADIUS;
    visuals.extreme_bg_color = INSET;
    visuals.faint_bg_color = SURFACE;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = SELECTED;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.slider_trailing_fill = true;

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.corner_radius = BUTTON_CORNER_RADIUS;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    widgets.noninteractive.fg_stroke.color = MUTED;
    for (widget, fill, border, ink) in [
        (&mut widgets.inactive, SURFACE, BORDER, TEXT),
        (
            &mut widgets.hovered,
            Color32::from_rgb(35, 46, 48),
            MUTED,
            TEXT,
        ),
        (&mut widgets.active, SELECTED, ACCENT, TEXT),
        (&mut widgets.open, SELECTED, ACCENT, TEXT),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0_f32, border);
        widget.fg_stroke.color = ink;
        widget.corner_radius = BUTTON_CORNER_RADIUS;
        widget.expansion = 0.0;
    }
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.button_padding = egui::vec2(10.0, 4.0);
    style.spacing.slider_rail_height = 4.0;
    style.spacing.scroll = egui::style::ScrollStyle::thin();
    style.spacing.window_margin = Margin::same(12);
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    ctx.set_style(style);
}

pub fn selectable_button(
    label: impl Into<egui::WidgetText>,
    selected: bool,
) -> egui::Button<'static> {
    // egui 0.31's selected Button ignores the theme radius without an explicit override.
    egui::Button::new(label)
        .selected(selected)
        .corner_radius(BUTTON_CORNER_RADIUS)
}

pub fn panel(fill: Color32, margin: Margin) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(margin)
}

pub fn card() -> egui::Frame {
    panel(SURFACE, Margin::same(12))
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(10)
}

pub fn section_heading(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).size(16.0).strong());
}
