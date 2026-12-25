use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Layout, Margin, Rect, RichText,
    Shape, Stroke, TextStyle, Ui,
};

pub mod audio;
pub mod clips;
pub mod deck;
pub mod games;
pub mod keys;
pub mod mouse;
mod power;
pub mod scenes;
pub mod settings;
pub mod setup;
pub mod system;
pub mod widgets;

pub const BACKGROUND: Color32 = Color32::from_rgb(0x0b, 0x0d, 0x12);
pub const SURFACE: Color32 = Color32::from_rgb(0x1a, 0x1f, 0x2b);
pub const RAISED: Color32 = Color32::from_rgb(0x23, 0x2a, 0x3a);
pub const INSET: Color32 = BACKGROUND;
pub const BORDER: Color32 = Color32::from_rgb(0x39, 0x44, 0x5a);
pub const TEXT: Color32 = Color32::from_rgb(0xe9, 0xec, 0xf2);
pub const MUTED: Color32 = Color32::from_rgb(0x8a, 0x93, 0xa6);
pub const ACCENT: Color32 = Color32::from_rgb(0x2f, 0x6b, 0xff);
// The mock's deeper blue keeps light labels above 4.5:1.
pub const SELECTED: Color32 = Color32::from_rgb(0x24, 0x4f, 0xc4);
pub const MUTED_ON_TILE: Color32 = Color32::from_rgb(0xa8, 0xb3, 0xc9);
pub const SELECTED_TILE: Color32 = Color32::from_rgb(0x24, 0x2e, 0x47);
pub const ERROR: Color32 = Color32::from_rgb(0xff, 0x79, 0x80);
pub const WARNING: Color32 = Color32::from_rgb(0xff, 0xb0, 0x20);

const CONTROL_RADIUS: egui::CornerRadius = egui::CornerRadius::same(2);
const PLATE_CUT: f32 = 8.0;
const STRIP_TRAVEL: f32 = 18.0;

pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (name, data) in [
        (
            "Barlow",
            include_bytes!("../../assets/fonts/Barlow-Regular.ttf").as_slice(),
        ),
        (
            "Barlow Semibold",
            include_bytes!("../../assets/fonts/Barlow-SemiBold.ttf").as_slice(),
        ),
        (
            "Desk Label",
            include_bytes!("../../assets/fonts/BarlowSemiCondensed-SemiBold.ttf").as_slice(),
        ),
        (
            "Desk Display",
            include_bytes!("../../assets/fonts/BarlowSemiCondensed-Bold.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), egui::FontData::from_static(data).into());
        let mut family = fallback.clone();
        family.insert(0, name.to_owned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    fonts
        .families
        .get_mut(&FontFamily::Proportional)
        .unwrap()
        .insert(0, "Barlow".to_owned());
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    let mut style = (*ctx.style()).clone();
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = SURFACE;
    visuals.window_stroke = Stroke::NONE;
    visuals.window_shadow = egui::epaint::Shadow::NONE;
    visuals.popup_shadow = egui::epaint::Shadow::NONE;
    visuals.window_corner_radius = CONTROL_RADIUS;
    visuals.menu_corner_radius = CONTROL_RADIUS;
    visuals.extreme_bg_color = INSET;
    visuals.faint_bg_color = SURFACE;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = SELECTED;
    visuals.selection.stroke = Stroke::new(1.0_f32, TEXT);
    visuals.slider_trailing_fill = true;

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.corner_radius = CONTROL_RADIUS;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    widgets.noninteractive.fg_stroke.color = MUTED;
    for (widget, fill, border) in [
        (&mut widgets.inactive, RAISED, Stroke::NONE),
        (&mut widgets.hovered, RAISED, Stroke::new(1.0_f32, MUTED)),
        (&mut widgets.active, SELECTED, Stroke::new(1.0_f32, TEXT)),
        (&mut widgets.open, RAISED, Stroke::new(1.0_f32, MUTED)),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = border;
        widget.fg_stroke.color = TEXT;
        widget.corner_radius = CONTROL_RADIUS;
        widget.expansion = 0.0;
    }
    style.visuals = visuals;
    style.spacing.item_spacing = vec2(6.0, 7.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.button_padding = vec2(9.0, 4.0);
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

pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Desk Display".into()))
}

pub fn label_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Desk Label".into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Barlow Semibold".into()))
}

pub fn numeric(value: impl Into<String>, size: f32) -> RichText {
    RichText::new(value).font(label_font(size))
}

// egui does not apply Barlow's OpenType tabular-number feature. Center
// each digit in the same advance to keep readings and their units steady.
pub fn numeric_job(ui: &Ui, value: &str, font_id: FontId, color: Color32) -> egui::text::LayoutJob {
    let format = egui::TextFormat::simple(font_id.clone(), color);
    let mut job = egui::text::LayoutJob::default();
    let mut gap = 0.0;
    ui.fonts(|fonts| {
        let digit_width = ('0'..='9')
            .map(|c| fonts.glyph_width(&font_id, c))
            .fold(0.0, f32::max);
        for c in value.chars() {
            let padding = if c.is_ascii_digit() {
                (digit_width - fonts.glyph_width(&font_id, c)) * 0.5
            } else {
                0.0
            };
            job.append(c.encode_utf8(&mut [0; 4]), gap + padding, format.clone());
            gap = padding;
        }
    });
    if gap > 0.0 {
        job.append("​", gap, format);
    }
    job
}

pub fn selectable_button(
    label: impl Into<egui::WidgetText>,
    selected: bool,
) -> egui::Button<'static> {
    egui::Button::new(label)
        .selected(selected)
        .corner_radius(CONTROL_RADIUS)
}

pub fn panel(fill: Color32, margin: Margin) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(margin)
}

pub struct Card {
    fill: Color32,
    margin: Margin,
}

pub fn card() -> Card {
    Card {
        fill: SURFACE,
        margin: Margin::same(10),
    }
}

impl Card {
    pub fn fill(mut self, fill: Color32) -> Self {
        self.fill = fill;
        self
    }

    pub fn total_margin(&self) -> Margin {
        self.margin
    }

    pub fn show<R>(
        &self,
        ui: &mut Ui,
        content: impl FnOnce(&mut Ui) -> R,
    ) -> egui::InnerResponse<R> {
        let painter = ui.painter().clone();
        let background = painter.add(Shape::Noop);
        let response = egui::Frame::new()
            .inner_margin(self.margin)
            .show(ui, content);
        painter.set(
            background,
            plate_shape(response.response.rect, self.fill, Stroke::NONE),
        );
        response
    }
}

fn plate_shape(rect: Rect, fill: Color32, stroke: Stroke) -> Shape {
    let cut = PLATE_CUT.min(rect.width() / 3.0).min(rect.height() / 2.0);
    Shape::convex_polygon(
        vec![
            rect.left_top(),
            pos2(rect.right() - cut, rect.top()),
            pos2(rect.right(), rect.top() + cut),
            rect.right_bottom(),
            rect.left_bottom(),
        ],
        fill,
        stroke,
    )
}

pub fn plate(painter: &egui::Painter, rect: Rect, fill: Color32, stroke: Stroke) {
    painter.add(plate_shape(rect, fill, stroke));
}

pub fn temperature_color(value: Option<f32>) -> Color32 {
    match value {
        Some(value) if value >= 90.0 => ERROR,
        Some(value) if value >= 80.0 => WARNING,
        _ => ACCENT,
    }
}

fn strip_animation() -> egui::Id {
    egui::Id::new("section_strip_slide")
}

pub fn restart_strips(ctx: &egui::Context) {
    ctx.animate_value_with_time(strip_animation(), 0.0, 0.0);
}

pub fn section_heading(ui: &mut Ui, title: &str) {
    section_strip(ui, title, |_| {});
}

pub fn section_strip(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) {
    section_strip_tinted(ui, title, TEXT, right);
}

pub fn section_strip_tinted(ui: &mut Ui, title: &str, color: Color32, right: impl FnOnce(&mut Ui)) {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 31.0), egui::Sense::hover());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), title));
    let progress = ui
        .ctx()
        .animate_value_with_time(strip_animation(), 1.0, 0.15);
    let offset = STRIP_TRAVEL * (1.0 - progress).powi(3);
    let strip = rect.translate(vec2(-offset, 0.0));
    let painter = ui.painter_at(rect);
    plate(&painter, strip, RAISED, Stroke::NONE);
    painter.text(
        strip.left_center() + vec2(10.0, 0.0),
        Align2::LEFT_CENTER,
        title.to_ascii_uppercase(),
        display(17.0),
        color,
    );
    let controls = Rect::from_min_max(
        pos2(rect.center().x, rect.top()),
        rect.max - vec2(10.0, 0.0),
    );
    let mut right_ui = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("strip", title))
            .max_rect(controls)
            .layout(Layout::right_to_left(Align::Center)),
    );
    right(&mut right_ui);
}
