//! 页面之间共用的积木：卡片、行标签、继承气泡、选项胶囊、下拉条目。
//!
//! 设置页（全局默认值）和实例设置页用同一套尺寸与样式，两边的行才会对齐。

use eframe::egui;

use super::theme;

/// 行首标签的固定宽度（用 painter 画，宽度不会被文字撑开）。
pub const LABEL_WIDTH: f32 = 108.0;
/// 「跟随全局 / 自定义」气泡的固定宽度。
pub const SOURCE_WIDTH: f32 = 76.0;
/// 输入框、下拉框的统一宽度。
pub const CONTROL_WIDTH: f32 = 320.0;

/// 一张卡片：标题 + 内容。
pub fn card(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    title: &str,
    body: impl FnOnce(&mut egui::Ui),
) {
    theme::card(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            egui::RichText::new(title)
                .size(theme::FONT_TITLE)
                .color(palette.text),
        );
        ui.add_space(theme::SPACE_3);
        body(ui);
    });
    ui.add_space(theme::SPACE_3);
}

/// 可折叠的卡片：标题行可以点，页面顶部的导航气泡也能控制展开。
///
/// 和 [`card`] 同一套外观；`open` 为假时只画标题行。
pub fn collapsible_card(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    title: &str,
    open: &mut bool,
    body: impl FnOnce(&mut egui::Ui),
) {
    theme::card(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let label = egui::Label::new(
            egui::RichText::new(title)
                .size(theme::FONT_TITLE)
                .color(palette.text),
        )
        .sense(egui::Sense::click());
        if ui.add(label).clicked() {
            *open = !*open;
        }
        if *open {
            ui.add_space(theme::SPACE_3);
            body(ui);
        }
    });
    ui.add_space(theme::SPACE_3);
}

/// 行首的固定宽度标签。
pub fn field_label(ui: &mut egui::Ui, palette: &theme::Palette, text: &str) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(LABEL_WIDTH, theme::CONTROL_HEIGHT - 6.0),
        egui::Sense::hover(),
    );
    ui.painter().text(
        rect.left_center(),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(theme::FONT_BODY),
        palette.text,
    );
}

/// 选项胶囊：选中 = accent 浅底 + 绿字；未选中 = 灰字，悬停浅底。
pub fn chip(ui: &mut egui::Ui, palette: &theme::Palette, text: &str, selected: bool) -> bool {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(theme::FONT_SMALL),
        palette.text,
    );
    let size = egui::vec2(
        galley.size().x + 2.0 * theme::SPACE_2,
        theme::CONTROL_HEIGHT - 4.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = response.hovered();
    let (fill, text_color) = if selected {
        (
            theme::blend(palette.elevated, palette.accent, 0.16),
            palette.accent,
        )
    } else if hovered {
        (theme::hover_bg(palette, palette.elevated), palette.text)
    } else {
        (egui::Color32::TRANSPARENT, palette.text_dim)
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_CARD), fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(theme::FONT_SMALL),
        text_color,
    );
    response.clicked()
}

/// 继承气泡：显示「跟随全局 / 自定义」，点一下切换。
pub fn source_pill(ui: &mut egui::Ui, palette: &theme::Palette, on: &mut bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(SOURCE_WIDTH, theme::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    let hovered = response.hovered();
    let accent = palette.accent;
    let (fill, stroke, text_color) = if *on {
        (
            theme::blend(palette.elevated, accent, if hovered { 0.26 } else { 0.16 }),
            egui::Stroke::new(1.0, theme::blend(palette.border, accent, 0.5)),
            accent,
        )
    } else {
        (
            if hovered {
                theme::hover_bg(palette, palette.bg)
            } else {
                egui::Color32::TRANSPARENT
            },
            egui::Stroke::new(1.0, palette.border),
            palette.text_dim,
        )
    };
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CARD),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    let label = if *on { "自定义" } else { "跟随全局" };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(theme::FONT_SMALL),
        text_color,
    );
    let response = response.on_hover_text("点一下切换：跟随全局 ↔ 自定义");
    if response.clicked() {
        *on = !*on;
        return true;
    }
    false
}

/// 下拉菜单里的一项：选中态用 accent 浅底 + 绿字，不用 ✓。
pub fn menu_item(ui: &mut egui::Ui, palette: &theme::Palette, text: &str, selected: bool) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, theme::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    let hovered = response.hovered();
    let (fill, text_color) = if selected {
        (
            theme::blend(palette.elevated, palette.accent, 0.16),
            palette.accent,
        )
    } else if hovered {
        (theme::hover_bg(palette, palette.elevated), palette.text)
    } else {
        (egui::Color32::TRANSPARENT, palette.text_dim)
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_BUTTON), fill);
    ui.painter().text(
        rect.left_center() + egui::vec2(theme::SPACE_2, 0.0),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(theme::FONT_BODY),
        text_color,
    );
    response.clicked()
}

/// 一行设置：气泡 → 标签 → 值。
///
/// 气泡关着（跟随全局）时值变灰、显示 `global_hint`；打开（自定义）时才画控件。
pub fn setting_row(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    label: &str,
    global_hint: &str,
    on: &mut bool,
    body: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    let changed = ui
        .horizontal(|ui| {
            let mut toggled = source_pill(ui, palette, on);
            field_label(ui, palette, label);
            if *on {
                toggled |= body(ui);
            } else if !global_hint.is_empty() {
                ui.label(
                    egui::RichText::new(global_hint)
                        .size(theme::FONT_BODY)
                        .color(palette.text_dim),
                );
            }
            toggled
        })
        .inner;
    ui.add_space(theme::SPACE_2);
    changed
}

/// 顶部气泡导航：普通点击 = 只展开这一组（单选），Shift+点击 = 只切换这一组。
///
/// `jump` 会被设成被点开那组的下标，由调用方在渲染该组前用 [`section_anchor`] 消费。
pub fn section_nav(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    labels: &[&str],
    open: &mut [bool],
    jump: &mut Option<usize>,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SPACE_2;
        let shift = ui.input(|input| input.modifiers.shift);
        for (index, label) in labels.iter().enumerate() {
            if !chip(ui, palette, label, open[index]) {
                continue;
            }
            if shift {
                open[index] = !open[index];
            } else {
                for flag in open.iter_mut() {
                    *flag = false;
                }
                open[index] = true;
                *jump = Some(index);
            }
        }
    });
}

/// 渲染某一组之前调用：如果这组刚被点开，就把它滚到可视区顶部。
pub fn section_anchor(ui: &mut egui::Ui, jump: &mut Option<usize>, index: usize) {
    if *jump == Some(index) {
        ui.scroll_to_cursor(Some(egui::Align::Min));
        *jump = None;
    }
}
