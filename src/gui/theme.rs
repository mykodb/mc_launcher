//! 主题：颜色的唯一来源。
//!
//! 规矩（见 `docs/GUI规划.md` 第七节）：
//!
//! - 全项目只有这个文件能出现色值；`src/gui/` 里别的地方一律用 [`Palette`] 的字段。
//! - 主题只换颜色，**不换布局**：间距、圆角、控件高度、字号都是本文件的常量，
//!   不属于主题。
//! - 两套主题的 token 名字完全一样，切换时布局不会跳动。
//! - accent 全应用只有一个；一屏上暖色/亮色的面积别超过 10%。

use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke, TextStyle};

/// 一套主题的全部颜色 token。
///
/// 深色靠 `bg → panel → elevated` 三档底色分层；浅色靠白色卡片 + 边框分层
/// （浅色不是深色的反色）。`on_accent` 是 accent 上面的文字颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub elevated: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_disabled: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub danger: Color32,
}

/// 深色主题。
pub const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x14, 0x15, 0x18),
    panel: Color32::from_rgb(0x1b, 0x1d, 0x21),
    elevated: Color32::from_rgb(0x23, 0x26, 0x2b),
    border: Color32::from_rgb(0x2e, 0x32, 0x38),
    text: Color32::from_rgb(0xe8, 0xea, 0xed),
    text_dim: Color32::from_rgb(0x9a, 0xa0, 0xa6),
    text_disabled: Color32::from_rgb(0x5f, 0x63, 0x68),
    accent: Color32::from_rgb(0x3f, 0xb9, 0x50),
    on_accent: Color32::from_rgb(0x08, 0x14, 0x0b),
    ok: Color32::from_rgb(0x3f, 0xb9, 0x50),
    warn: Color32::from_rgb(0xd2, 0x99, 0x22),
    danger: Color32::from_rgb(0xf8, 0x51, 0x49),
};

/// 浅色主题。
pub const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xf6, 0xf7, 0xf9),
    panel: Color32::from_rgb(0xff, 0xff, 0xff),
    elevated: Color32::from_rgb(0xff, 0xff, 0xff),
    border: Color32::from_rgb(0xe2, 0xe5, 0xea),
    text: Color32::from_rgb(0x1f, 0x23, 0x29),
    text_dim: Color32::from_rgb(0x6b, 0x72, 0x80),
    text_disabled: Color32::from_rgb(0xa8, 0xae, 0xb6),
    accent: Color32::from_rgb(0x1f, 0x88, 0x3d),
    on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
    ok: Color32::from_rgb(0x1f, 0x88, 0x3d),
    warn: Color32::from_rgb(0xb7, 0x61, 0x00),
    danger: Color32::from_rgb(0xcf, 0x22, 0x2e),
};

/// 间距：全用 4 的倍数。
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;
pub const SPACE_5: f32 = 24.0;

/// 圆角。
pub const RADIUS_CARD: u8 = 8;
pub const RADIUS_BUTTON: u8 = 6;
pub const RADIUS_PILL: u8 = 255;

/// 控件高度。
pub const CONTROL_HEIGHT: f32 = 28.0;
pub const CONTROL_HEIGHT_EMPHASIS: f32 = 32.0;

/// 字号阶梯：正文 14、小字 12、标题 16/20、大字 28；等宽日志 13。
pub const FONT_SMALL: f32 = 12.0;
pub const FONT_BODY: f32 = 14.0;
pub const FONT_TITLE: f32 = 16.0;
pub const FONT_HEADING: f32 = 20.0;
pub const FONT_DISPLAY: f32 = 28.0;
pub const FONT_MONO: f32 = 13.0;

/// 主题偏好，落盘在 `config.toml` 的 `theme`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn parse(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    /// 跟随系统时先按深色（界面在自己的窗口里，系统主题查询跨桌面不可靠）。
    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Light => &LIGHT,
            Self::System | Self::Dark => &DARK,
        }
    }
}

/// 把颜色 `top` 以 `alpha`（0..=1）盖在 `base` 上。
pub fn blend(base: Color32, top: Color32, alpha: f32) -> Color32 {
    let a = alpha.clamp(0.0, 1.0);
    let mix = |b: u8, t: u8| (b as f32 * (1.0 - a) + t as f32 * a).round() as u8;
    Color32::from_rgb(
        mix(base.r(), top.r()),
        mix(base.g(), top.g()),
        mix(base.b(), top.b()),
    )
}

/// 选中底色：accent 12% 透明。
pub fn selection_bg(palette: &Palette) -> Color32 {
    blend(palette.panel, palette.accent, 0.12)
}

/// hover 底色：叠加 6% 的 text（浅色下 panel 和 elevated 都是白，只换底色看不见）。
pub fn hover_bg(palette: &Palette, base: Color32) -> Color32 {
    blend(base, palette.text, 0.06)
}

/// 滑动开关：宽 40、高 22，右侧圆钮 18。开 = accent 底，关 = border 底。
pub fn toggle(ui: &mut egui::Ui, palette: &Palette, on: &mut bool) -> egui::Response {
    let size = egui::vec2(40.0, 22.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(response.id, *on);
        let track = blend(palette.border, palette.accent, t);
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(11), track);
        let knob_x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
        ui.painter()
            .circle_filled(egui::pos2(knob_x, rect.center().y), 9.0, Color32::WHITE);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 加载中文字体：优先用内嵌子集，再挂系统 CJK 字体兜底（内嵌子集只有 GB2312 那么多字）。
pub fn install_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};

    // 内嵌子集：Noto Sans CJK SC 的 GB2312 范围，3MB 左右。
    let embedded = FontData::from_static(include_bytes!(
        "../../assets/fonts/NotoSansSC-Regular-subset.otf"
    ));
    ctx.add_font(FontInsert::new(
        "noto-sans-sc",
        embedded,
        vec![
            InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Highest,
            },
            InsertFontFamily {
                family: FontFamily::Monospace,
                priority: FontPriority::Lowest,
            },
        ],
    ));

    // 系统里更大的 CJK 字体当兜底（生僻字、用户起的名字）。
    for path in [
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    ] {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let data = FontData::from_blob(std::sync::Arc::new(bytes), 2);
        ctx.add_font(FontInsert::new(
            "system-cjk",
            data,
            vec![InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Lowest,
            }],
        ));
        break;
    }
}

/// 按调色板设置 egui 的全局样式。
pub fn apply(ctx: &egui::Context, palette: &'static Palette) {
    let dark = std::ptr::eq(palette, &DARK);
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.panel_fill = palette.bg;
    visuals.window_fill = palette.panel;
    visuals.extreme_bg_color = palette.elevated;
    visuals.faint_bg_color = palette.elevated;
    visuals.window_stroke = Stroke::new(1.0, palette.border);
    visuals.window_corner_radius = CornerRadius::same(RADIUS_CARD);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_BUTTON);
    visuals.override_text_color = Some(palette.text);
    visuals.hyperlink_color = palette.accent;
    visuals.selection.bg_fill = selection_bg(palette);
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);

    let w = &mut visuals.widgets;
    w.noninteractive.bg_fill = palette.panel;
    w.noninteractive.weak_bg_fill = palette.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);
    w.noninteractive.corner_radius = CornerRadius::same(RADIUS_CARD);

    w.inactive.bg_fill = palette.elevated;
    w.inactive.weak_bg_fill = palette.elevated;
    w.inactive.bg_stroke = Stroke::new(1.0, palette.border);
    w.inactive.fg_stroke = Stroke::new(1.0, palette.text);
    w.inactive.corner_radius = CornerRadius::same(RADIUS_BUTTON);

    w.hovered.bg_fill = hover_bg(palette, palette.elevated);
    w.hovered.weak_bg_fill = hover_bg(palette, palette.elevated);
    w.hovered.bg_stroke = Stroke::new(1.0, palette.border);
    w.hovered.fg_stroke = Stroke::new(1.0, palette.text);
    w.hovered.corner_radius = CornerRadius::same(RADIUS_BUTTON);

    w.active.bg_fill = hover_bg(palette, palette.elevated);
    w.active.weak_bg_fill = hover_bg(palette, palette.elevated);
    w.active.bg_stroke = Stroke::new(1.0, palette.accent);
    w.active.fg_stroke = Stroke::new(1.0, palette.text);
    w.active.corner_radius = CornerRadius::same(RADIUS_BUTTON);

    w.open.bg_fill = palette.elevated;
    w.open.bg_stroke = Stroke::new(1.0, palette.border);
    w.open.fg_stroke = Stroke::new(1.0, palette.text);
    w.open.corner_radius = CornerRadius::same(RADIUS_BUTTON);

    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(SPACE_2, SPACE_2);
        style.spacing.button_padding = egui::vec2(SPACE_3, SPACE_1);
        style.spacing.menu_margin = egui::Margin::same(SPACE_1 as i8);
        style.spacing.window_margin = egui::Margin::same(SPACE_4 as i8);
        // 滚动条默认又粗又黑，改成悬停才浮出来的细条。
        style.spacing.scroll = egui::style::ScrollStyle::floating();
        style.spacing.scroll.floating_width = 4.0;
        style.spacing.scroll.floating_allocated_width = 0.0;
        style.spacing.scroll.bar_inner_margin = 2.0;
        style.spacing.scroll.content_margin = egui::Margin::same(0);
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(FONT_SMALL));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(FONT_BODY));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(FONT_BODY));
        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(FONT_HEADING));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(FONT_MONO));
    });
}

/// 一张卡片。
pub fn card(palette: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(egui::Margin::same(SPACE_4 as i8))
}

/// 主按钮：一屏只应该有一个。
pub fn primary_button(ui: &mut egui::Ui, palette: &Palette, label: &str) -> egui::Response {
    primary_button_wide(ui, palette, label, 0.0)
}

/// 主按钮，右侧多留 `extra` 比例的宽度（`0.2` = 宽 20%），用于「启动」这类主操作。
pub fn primary_button_wide(
    ui: &mut egui::Ui,
    palette: &Palette,
    label: &str,
    extra: f32,
) -> egui::Response {
    let mut button = egui::Button::new(
        egui::RichText::new(label)
            .size(FONT_BODY)
            .color(palette.on_accent),
    )
    .fill(palette.accent)
    .corner_radius(CornerRadius::same(RADIUS_BUTTON))
    .min_size(egui::vec2(0.0, CONTROL_HEIGHT_EMPHASIS));
    if extra > 0.0 {
        let width = ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(
                    label.to_owned(),
                    egui::FontId::proportional(FONT_BODY),
                    palette.on_accent,
                )
                .size()
                .x
        }) + 2.0 * ui.spacing().button_padding.x;
        button = button.min_size(egui::vec2(width * (1.0 + extra), CONTROL_HEIGHT_EMPHASIS));
    }
    ui.add(button)
}

/// 危险按钮：删除之类不可逆的操作。
pub fn danger_button(ui: &mut egui::Ui, palette: &Palette, label: &str) -> egui::Response {
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(FONT_BODY)
            .color(palette.on_accent),
    )
    .fill(palette.danger)
    .corner_radius(CornerRadius::same(RADIUS_BUTTON))
    .min_size(egui::vec2(0.0, CONTROL_HEIGHT_EMPHASIS));
    ui.add(button)
}

/// 和小号次要按钮同高的危险按钮：批量操作行这类地方用，别把行撑高。
pub fn danger_button_small(ui: &mut egui::Ui, palette: &Palette, label: &str) -> egui::Response {
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(FONT_BODY)
            .color(palette.on_accent),
    )
    .fill(palette.danger)
    .corner_radius(CornerRadius::same(RADIUS_BUTTON))
    .min_size(egui::vec2(0.0, CONTROL_HEIGHT));
    ui.add(button)
}

/// 次要按钮。
pub fn secondary_button(ui: &mut egui::Ui, palette: &Palette, label: &str) -> egui::Response {
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(FONT_BODY)
            .color(palette.text),
    )
    .fill(palette.elevated)
    .stroke(Stroke::new(1.0, palette.border))
    .corner_radius(CornerRadius::same(RADIUS_BUTTON))
    .min_size(egui::vec2(0.0, CONTROL_HEIGHT));
    ui.add(button)
}

/// 选择器：一行按钮，左边当前值，右边小三角；点一下展开下面的列表。
pub fn selector(ui: &mut egui::Ui, palette: &Palette, text: &str, open: bool) -> egui::Response {
    let width = ui.available_width().clamp(160.0, 320.0);
    selector_sized(ui, palette, text, open, width)
}

/// 定宽选择器：同一列里的选择器和输入框要一样长时用这个。
pub fn selector_sized(
    ui: &mut egui::Ui,
    palette: &Palette,
    text: &str,
    open: bool,
    width: f32,
) -> egui::Response {
    let width = width.clamp(160.0, 320.0);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, CONTROL_HEIGHT_EMPHASIS),
        egui::Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        ui.painter().rect(
            rect,
            CornerRadius::same(RADIUS_BUTTON),
            if hovered {
                hover_bg(palette, palette.elevated)
            } else {
                palette.elevated
            },
            Stroke::new(1.0, palette.border),
            egui::StrokeKind::Inside,
        );
        let text_rect = rect.shrink2(egui::vec2(SPACE_3, 0.0));
        ui.painter().text(
            text_rect.left_center(),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::proportional(FONT_BODY),
            palette.text,
        );
        // 小三角：字体里没有 ▾，自己画。
        let cx = rect.right() - SPACE_3 - 4.0;
        let cy = rect.center().y;
        let points = if open {
            vec![
                egui::pos2(cx - 4.0, cy + 2.0),
                egui::pos2(cx + 4.0, cy + 2.0),
                egui::pos2(cx, cy - 3.0),
            ]
        } else {
            vec![
                egui::pos2(cx - 4.0, cy - 2.0),
                egui::pos2(cx + 4.0, cy - 2.0),
                egui::pos2(cx, cy + 3.0),
            ]
        };
        ui.painter().add(egui::Shape::convex_polygon(
            points,
            palette.text_dim,
            Stroke::NONE,
        ));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 小号文字按钮（工具栏用）。
pub fn text_button(ui: &mut egui::Ui, palette: &Palette, label: &str) -> egui::Response {
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(FONT_SMALL)
            .color(palette.text_dim),
    )
    .fill(Color32::TRANSPARENT)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(RADIUS_BUTTON))
    .min_size(egui::vec2(0.0, CONTROL_HEIGHT));
    ui.add(button)
}

/// 分组标题。
pub fn section_title(ui: &mut egui::Ui, palette: &Palette, label: &str) {
    ui.label(
        egui::RichText::new(label)
            .size(FONT_DISPLAY)
            .color(palette.text)
            .strong(),
    );
}

/// 一行说明文字。
pub fn hint(ui: &mut egui::Ui, palette: &Palette, label: &str) {
    ui.label(
        egui::RichText::new(label)
            .size(FONT_SMALL)
            .color(palette.text_dim),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_palettes_have_the_same_tokens_filled() {
        // 只是防呆：两套主题都不许出现完全相同的背景色（说明复制粘贴漏改了）。
        assert_ne!(DARK.bg, LIGHT.bg);
        assert_ne!(DARK.panel, LIGHT.panel);
        assert_ne!(DARK.text, LIGHT.text);
    }

    #[test]
    fn blend_endpoints_and_middle() {
        let black = Color32::BLACK;
        let white = Color32::WHITE;
        assert_eq!(blend(black, white, 0.0), black);
        assert_eq!(blend(black, white, 1.0), white);
        assert_eq!(blend(black, white, 0.5), Color32::from_rgb(128, 128, 128));
    }

    #[test]
    fn theme_preference_round_trips_through_strings() {
        for pref in ThemePreference::ALL {
            assert_eq!(ThemePreference::parse(pref.key()), pref);
        }
        assert_eq!(ThemePreference::parse("nonsense"), ThemePreference::System);
    }
}
