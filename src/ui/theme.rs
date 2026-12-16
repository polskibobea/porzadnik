use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, Theme, Ui,
    Vec2, WidgetInfo, WidgetType, vec2,
};
use std::{fs, path::PathBuf};

pub struct Palette {
    pub background: Color32,
    surface: Color32,
    pub sidebar: Color32,
    border: Color32,
    text: Color32,
    muted: Color32,
    control: Color32,
    hover: Color32,
    pressed: Color32,
    pub accent: Color32,
    pub accent_tint: Color32,
    pub danger: Color32,
    pub danger_tint: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const ACCENT_BUTTON: Color32 = rgb(0x1c65bf);
const DANGER_BUTTON: Color32 = rgb(0xc02336);

const LIGHT: Palette = Palette {
    background: rgb(0xfafafa),
    surface: Color32::WHITE,
    sidebar: rgb(0xebebed),
    border: rgb(0xdcdce0),
    text: rgb(0x242428),
    muted: rgb(0x5d5d66),
    control: rgb(0xececef),
    hover: rgb(0xe1e1e6),
    pressed: rgb(0xd5d5dc),
    accent: rgb(0x1a5fb4),
    accent_tint: rgb(0xe1edfc),
    danger: rgb(0xa51d2d),
    danger_tint: rgb(0xfbe4e6),
};

const DARK: Palette = Palette {
    background: rgb(0x222226),
    surface: rgb(0x303036),
    sidebar: rgb(0x2a2a2f),
    border: rgb(0x45454e),
    text: rgb(0xf4f4f6),
    muted: rgb(0xb7b7c1),
    control: rgb(0x3c3c44),
    hover: rgb(0x484852),
    pressed: rgb(0x555560),
    accent: rgb(0x99c1f1),
    accent_tint: rgb(0x294363),
    danger: rgb(0xffa4ac),
    danger_tint: rgb(0x562b34),
};

pub fn palette(ctx: &egui::Context) -> &'static Palette {
    match ctx.theme() {
        Theme::Light => &LIGHT,
        Theme::Dark => &DARK,
    }
}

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

    ctx.set_theme(egui::ThemePreference::System);
    ctx.options_mut(|options| options.fallback_theme = Theme::Light);
    for (theme, colors) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals(theme, colors);
            style.spacing.item_spacing = vec2(8.0, 8.0);
            style.spacing.button_padding = vec2(12.0, 6.0);
            style.spacing.interact_size = vec2(36.0, 34.0);
            style.spacing.text_edit_width = 170.0;
        });
    }
}

fn visuals(theme: Theme, colors: &Palette) -> egui::Visuals {
    let mut visuals = theme.default_visuals();
    visuals.weak_text_color = Some(colors.muted);
    visuals.panel_fill = colors.background;
    visuals.window_fill = colors.surface;
    visuals.window_corner_radius = 16.into();
    visuals.window_stroke = Stroke::new(1.0_f32, colors.border);
    visuals.menu_corner_radius = 12.into();
    visuals.error_fg_color = colors.danger;
    visuals.hyperlink_color = colors.accent;
    visuals.selection.bg_fill = colors.accent_tint;
    visuals.selection.stroke = Stroke::new(1.5_f32, colors.accent);
    visuals.text_edit_bg_color = Some(colors.background);
    visuals.extreme_bg_color = colors.background;
    visuals.faint_bg_color = colors.sidebar;
    for (state, fill) in [
        (&mut visuals.widgets.noninteractive, colors.surface),
        (&mut visuals.widgets.inactive, colors.control),
        (&mut visuals.widgets.hovered, colors.hover),
        (&mut visuals.widgets.active, colors.pressed),
        (&mut visuals.widgets.open, colors.pressed),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = 9.into();
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.3_f32, colors.text);
        state.expansion = 0.0;
    }
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, colors.accent);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, colors.border);
    visuals
}

pub fn card(ctx: &egui::Context) -> Frame {
    let colors = palette(ctx);
    Frame::new()
        .fill(colors.surface)
        .stroke(Stroke::new(1.0_f32, colors.border))
        .corner_radius(14)
        .inner_margin(16)
}

pub fn chrome(ctx: &egui::Context, margin: Margin) -> Frame {
    let colors = palette(ctx);
    Frame::new()
        .fill(colors.sidebar)
        .stroke(Stroke::new(1.0_f32, colors.border))
        .inner_margin(margin)
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).weak()
}

fn semibold() -> FontFamily {
    FontFamily::Name("Semibold".into())
}

pub fn emphasis(text: impl Into<String>) -> RichText {
    RichText::new(text).family(semibold())
}

pub fn accent(ui: &mut Ui, label: &str, enabled: bool, destructive: bool) -> Response {
    let fill = if destructive {
        DANGER_BUTTON
    } else {
        ACCENT_BUTTON
    };
    ui.scope(|ui| {
        let visuals = &mut ui.style_mut().visuals;
        visuals.widgets.inactive.weak_bg_fill = fill;
        visuals.widgets.hovered.weak_bg_fill = fill.lerp_to_gamma(Color32::BLACK, 0.10);
        visuals.widgets.active.weak_bg_fill = fill.lerp_to_gamma(Color32::BLACK, 0.20);
        visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
        ui.add_enabled(
            enabled,
            egui::Button::new(emphasis(label).color(Color32::WHITE)),
        )
    })
    .inner
}

pub fn checkbox(ui: &mut Ui, checked: &mut bool, label: RichText) -> Response {
    let colors = palette(ui.ctx());
    ui.scope(|ui| {
        let widgets = &mut ui.style_mut().visuals.widgets;
        for state in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
        ] {
            state.corner_radius = 4.into();
            state.bg_stroke = Stroke::new(
                1.0_f32,
                if *checked {
                    colors.accent
                } else {
                    colors.muted
                },
            );
            if *checked {
                state.bg_fill = colors.accent_tint;
                state.fg_stroke = Stroke::new(1.5_f32, colors.accent);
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
    Categorize,
    Files,
    Storage,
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
            Self::Categorize => {
                line(vec![p(4.0, 6.0), p(9.0, 6.0), p(12.0, 12.0), p(20.0, 12.0)]);
                line(vec![p(4.0, 18.0), p(9.0, 18.0), p(12.0, 12.0)]);
                line(vec![p(16.0, 8.0), p(20.0, 12.0), p(16.0, 16.0)]);
            }
            Self::Files => {
                line(vec![p(5.0, 16.0), p(5.0, 4.0), p(15.0, 4.0)]);
                painter.rect_stroke(
                    Rect::from_min_max(p(9.0, 8.0), p(19.0, 21.0)),
                    1,
                    stroke,
                    StrokeKind::Inside,
                );
            }
            Self::Storage => {
                painter.rect_stroke(
                    Rect::from_min_max(p(3.0, 6.0), p(21.0, 18.0)),
                    2,
                    stroke,
                    StrokeKind::Inside,
                );
                painter.circle_filled(p(16.5, 12.0), stroke.width, color);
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
    let colors = palette(ui.ctx());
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
        colors.accent_tint
    } else if response.hovered() {
        colors.hover
    } else {
        Color32::TRANSPARENT
    };
    let color = if selected { colors.accent } else { colors.text };
    ui.painter().rect_filled(rect, 9, fill);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            9,
            Stroke::new(1.5_f32, colors.accent),
            StrokeKind::Inside,
        );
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
        FontId::new(
            14.5,
            if selected {
                semibold()
            } else {
                FontFamily::Proportional
            },
        ),
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
