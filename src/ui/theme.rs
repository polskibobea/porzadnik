use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
    WidgetInfo, WidgetType, vec2,
};
use std::{fs, path::PathBuf};

pub const PAPER: Color32 = Color32::from_rgb(250, 249, 248);
pub const SURFACE: Color32 = Color32::WHITE;
pub const SIDEBAR: Color32 = Color32::from_rgb(239, 238, 236);
pub const BORDER: Color32 = Color32::from_rgb(224, 222, 219);
pub const TEXT: Color32 = Color32::from_rgb(36, 36, 36);
pub const MUTED: Color32 = Color32::from_rgb(96, 95, 92);
pub const BLUE: Color32 = Color32::from_rgb(26, 95, 180);
pub const BLUE_WASH: Color32 = Color32::from_rgb(220, 234, 252);
pub const DANGER: Color32 = Color32::from_rgb(173, 35, 40);

pub fn apply(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.families.insert(
        semibold(),
        fonts.families[&FontFamily::Proportional].clone(),
    );
    if let Some(directory) =
        std::env::var_os("WINDIR").map(|path| PathBuf::from(path).join("Fonts"))
    {
        for (file, family) in [
            ("segoeui.ttf", FontFamily::Proportional),
            ("seguisb.ttf", semibold()),
        ] {
            if let Ok(bytes) = fs::read(directory.join(file)) {
                fonts
                    .font_data
                    .insert(file.into(), FontData::from_owned(bytes).into());
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .insert(0, file.into());
            }
        }
    }
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::light();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = PAPER;
    visuals.window_fill = SURFACE;
    visuals.window_corner_radius = 16.into();
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.error_fg_color = DANGER;
    visuals.selection.bg_fill = BLUE_WASH;
    visuals.selection.stroke = Stroke::new(1.5_f32, BLUE);
    visuals.text_edit_bg_color = Some(PAPER);
    for (state, fill) in [
        (&mut visuals.widgets.inactive, Color32::from_gray(241)),
        (&mut visuals.widgets.hovered, Color32::from_gray(231)),
        (&mut visuals.widgets.active, Color32::from_gray(221)),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = 8.into();
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.3_f32, TEXT);
        state.expansion = 0.0;
    }
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, BLUE);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.open.corner_radius = 8.into();
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.interact_size = vec2(36.0, 34.0);
        style.spacing.text_edit_width = 170.0;
    });
}

pub fn card() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(12)
        .inner_margin(16)
}

pub fn strip(fill: Color32, margin: Margin) -> Frame {
    Frame::new().fill(fill).inner_margin(margin)
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

fn semibold() -> FontFamily {
    FontFamily::Name("Semibold".into())
}

pub fn emphasis(text: impl Into<String>) -> RichText {
    RichText::new(text).family(semibold())
}

pub fn accent(ui: &mut Ui, label: &str, enabled: bool, destructive: bool) -> Response {
    let fill = if destructive { DANGER } else { BLUE };
    ui.scope(|ui| {
        let visuals = &mut ui.style_mut().visuals;
        visuals.widgets.inactive.weak_bg_fill = fill;
        visuals.widgets.hovered.weak_bg_fill = fill.gamma_multiply(0.90);
        visuals.widgets.active.weak_bg_fill = fill.gamma_multiply(0.80);
        visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, TEXT);
        ui.add_enabled(
            enabled,
            egui::Button::new(emphasis(label).color(Color32::WHITE)),
        )
    })
    .inner
}

pub fn checkbox(ui: &mut Ui, checked: &mut bool, label: RichText) -> Response {
    ui.scope(|ui| {
        let widgets = &mut ui.style_mut().visuals.widgets;
        for state in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
        ] {
            state.corner_radius = 4.into();
            state.bg_stroke = Stroke::new(1.0_f32, if *checked { BLUE } else { MUTED });
            if *checked {
                state.bg_fill = BLUE_WASH;
                state.fg_stroke = Stroke::new(1.5_f32, BLUE);
            }
        }
        ui.checkbox(checked, label)
    })
    .inner
}

#[derive(Clone, Copy)]
pub enum Icon {
    Folder,
    Rules,
    Trash,
}

impl Icon {
    pub fn draw(self, painter: &Painter, rect: Rect, color: Color32) {
        let p = |x: f32, y: f32| {
            Pos2::new(
                rect.left() + x * rect.width() / 24.0,
                rect.top() + y * rect.height() / 24.0,
            )
        };
        let stroke = Stroke::new((rect.width() / 13.0).max(1.25), color);
        let line = |points| painter.add(Shape::line(points, stroke));
        match self {
            Self::Folder => {
                line(vec![
                    p(3.0, 7.0),
                    p(3.0, 18.0),
                    p(4.5, 19.5),
                    p(19.5, 19.5),
                    p(21.0, 18.0),
                    p(21.0, 8.5),
                    p(19.5, 7.0),
                    p(12.0, 7.0),
                    p(9.5, 4.5),
                    p(4.5, 4.5),
                    p(3.0, 6.0),
                    p(3.0, 7.0),
                ]);
            }
            Self::Rules => {
                for (y, x) in [(6.0, 8.0), (12.0, 16.0), (18.0, 11.0)] {
                    painter.line_segment([p(4.0, y), p(20.0, y)], stroke);
                    painter.line_segment([p(x, y - 2.0), p(x, y + 2.0)], stroke);
                }
            }
            Self::Trash => {
                painter.line_segment([p(4.0, 7.0), p(20.0, 7.0)], stroke);
                line(vec![p(9.0, 7.0), p(9.0, 4.0), p(15.0, 4.0), p(15.0, 7.0)]);
                line(vec![p(6.0, 7.0), p(7.5, 20.0), p(16.5, 20.0), p(18.0, 7.0)]);
                for x in [10.0, 14.0] {
                    painter.line_segment([p(x, 10.0), p(x, 17.0)], stroke);
                }
            }
        }
    }
}

pub fn icon_tile(ui: &mut Ui, icon: Icon, width: f32, fill: Color32, ink: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(width), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same((width / 4.0) as u8), fill);
    icon.draw(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(width * 0.55)),
        ink,
    );
}

pub fn navigation(ui: &mut Ui, label: &str, icon: Icon, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let fill = if selected {
        BLUE_WASH
    } else if response.hovered() {
        Color32::from_gray(227)
    } else {
        Color32::TRANSPARENT
    };
    let color = if selected { BLUE } else { TEXT };
    ui.painter().rect_filled(rect, 9, fill);
    if response.has_focus() {
        ui.painter()
            .rect_stroke(rect, 9, Stroke::new(1.5_f32, BLUE), StrokeKind::Inside);
    }
    let icon_center = Pos2::new(rect.left() + 22.0, rect.center().y);
    icon.draw(
        ui.painter(),
        Rect::from_center_size(icon_center, Vec2::splat(18.0)),
        color,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 41.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.5),
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
