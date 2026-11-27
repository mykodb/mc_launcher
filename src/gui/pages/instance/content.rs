//! 实例详情页的 content 部分（从 instance.rs 拆出）。
use super::*;

/// 实例首页：一张入口列表，各个内容分类在同一级。
pub(super) fn section_list(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    let mut open_content = None;

    for kind in ContentKind::ALL {
        let count = app
            .detail_counts
            .iter()
            .find(|(cached, _)| *cached == kind)
            .map(|(_, count)| *count)
            .unwrap_or(0);
        let hint = if count == 0 {
            "空".to_owned()
        } else {
            format!("{count} 项")
        };
        if section_row(ui, palette, kind.icon(), kind.label(), &hint).clicked() {
            open_content = Some(kind);
        }
        ui.add_space(theme::SPACE_2);
    }

    if let Some(kind) = open_content {
        app.open_content(kind);
    }
}

/// 入口列表里的一行：图标 + 标题 + 灰色说明 + 右侧箭头。
pub(super) fn section_row(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    icon: &str,
    title: &str,
    hint: &str,
) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, theme::CONTROL_HEIGHT + theme::SPACE_3),
        egui::Sense::click(),
    );
    let hovered = response.hovered();
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CARD),
        if hovered {
            theme::hover_bg(palette, palette.panel)
        } else {
            palette.panel
        },
    );
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CARD),
        egui::Stroke::new(1.0, palette.border),
        egui::StrokeKind::Inside,
    );
    let center_y = rect.center().y;
    ui.painter().text(
        egui::pos2(rect.min.x + theme::SPACE_4, center_y),
        egui::Align2::LEFT_CENTER,
        icon,
        egui::FontId::proportional(theme::FONT_BODY),
        palette.text_dim,
    );
    ui.painter().text(
        egui::pos2(rect.min.x + theme::SPACE_4 + 24.0, center_y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(theme::FONT_TITLE),
        palette.text,
    );
    ui.painter().text(
        egui::pos2(rect.max.x - theme::SPACE_4 - 16.0, center_y),
        egui::Align2::RIGHT_CENTER,
        hint,
        egui::FontId::proportional(theme::FONT_SMALL),
        palette.text_dim,
    );
    ui.painter().text(
        egui::pos2(rect.max.x - theme::SPACE_4, center_y),
        egui::Align2::RIGHT_CENTER,
        "›",
        egui::FontId::proportional(theme::FONT_TITLE),
        palette.text_disabled,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

pub(super) fn content_list(
    app: &mut GuiApp,
    ui: &mut egui::Ui,
    _instance: &Instance,
    _kind: ContentKind,
) {
    let palette = app.palette;
    ui.add_space(theme::SPACE_1);

    let Some(scan) = app.scan.as_ref() else {
        theme::hint(ui, palette, "这个目录还是空的");
        return;
    };
    if scan.entries.is_empty() {
        theme::hint(ui, palette, "这个目录还是空的");
        return;
    }

    // 搜索框：匹配 mod 名、mod id、文件名，都不区分大小写。
    let mut query = app.content_filter.clone();
    ui.horizontal(|ui| {
        ui.add_sized(
            [CONTROL_WIDTH, theme::CONTROL_HEIGHT],
            egui::TextEdit::singleline(&mut query).hint_text("搜索名称、id 或文件名"),
        );
        if !query.is_empty() && theme::text_button(ui, palette, "清除").clicked() {
            query.clear();
        }
    });
    if query != app.content_filter {
        app.content_filter = query.clone();
    }
    ui.add_space(theme::SPACE_2);

    let needle = query.trim().to_lowercase();
    let matches = |name: &str| -> bool {
        if needle.is_empty() {
            return true;
        }
        if name.to_lowercase().contains(&needle) {
            return true;
        }
        if let Some((id, title, _, english)) = scan.meta.get(name)
            && (id.to_lowercase().contains(&needle)
                || title.to_lowercase().contains(&needle)
                || english
                    .as_deref()
                    .is_some_and(|e| e.to_lowercase().contains(&needle)))
        {
            return true;
        }
        scan.source
            .get(name)
            .is_some_and(|identity| identity.name.to_lowercase().contains(&needle))
    };
    let visible: Vec<&crate::gui::modscan::Entry> = scan
        .entries
        .iter()
        .filter(|entry| matches(&entry.name))
        .collect();
    if visible.is_empty() {
        theme::hint(ui, palette, "没有匹配的条目");
        return;
    }

    if scan.pending_icons() > 0 {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(32));
    }
    egui::ScrollArea::vertical().show(ui, |ui| {
        // 横向列表：一张卡占满整行、两行文字——名字 + 大小在上，版本 · 文件名在下。
        const CARD_HEIGHT: f32 = 2.0 * theme::CONTROL_HEIGHT - theme::SPACE_1;
        const GAP: f32 = theme::SPACE_1;
        let width = ui.available_width();
        for entry in visible {
            let meta = scan.meta.get(&entry.name);
            let source = scan.source.get(&entry.name);
            let icon = scan.icons.get(&entry.name).and_then(|icon| icon.as_ref());
            content_card(ui, palette, entry, meta, source, icon, width, CARD_HEIGHT);
            ui.add_space(GAP);
        }
    });
}

/// 内容列表里的一张横向卡片：名字、大小、版本 · 文件名；悬停描边。
#[allow(clippy::too_many_arguments)]
pub(super) fn content_card(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    entry: &crate::gui::modscan::Entry,
    meta: Option<&(String, String, String, Option<String>)>,
    source: Option<&crate::core::identify::Identity>,
    icon: Option<&egui::TextureHandle>,
    width: f32,
    height: f32,
) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let hovered = response.hovered();
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CARD),
        if hovered {
            theme::hover_bg(palette, palette.elevated)
        } else {
            palette.elevated
        },
    );
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CARD),
        egui::Stroke::new(1.0, palette.border),
        egui::StrokeKind::Inside,
    );

    let mut left = rect.min.x + theme::SPACE_3;
    let top = rect.min.y + theme::SPACE_2;
    // 图标槽位：没有图标也占位，保证所有卡片文字左边缘对齐。
    const ICON: f32 = 32.0;
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(left, rect.center().y - ICON / 2.0),
        egui::vec2(ICON, ICON),
    );
    match icon {
        Some(icon) => {
            // 带圆角的贴图：rect 里填 UV 0..1，角跟着圆角裁掉。
            let mut shape = egui::epaint::RectShape::filled(
                icon_rect,
                egui::CornerRadius::same(6),
                egui::Color32::WHITE,
            );
            shape.brush = Some(std::sync::Arc::new(egui::epaint::Brush {
                fill_texture_id: icon.id(),
                uv: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            }));
            ui.painter().add(shape);
        }
        None => {
            ui.painter()
                .rect_filled(icon_rect, egui::CornerRadius::same(6), palette.panel);
        }
    }
    left += ICON + theme::SPACE_2;
    let title = meta
        .map(|(_, name, _, _)| name.as_str())
        .unwrap_or(&entry.name);
    ui.painter().text(
        egui::pos2(left, top),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(theme::FONT_BODY),
        palette.text,
    );
    let size_text = if entry.is_dir {
        "文件夹".to_owned()
    } else {
        crate::gui::pages::format_size(entry.size)
    };
    ui.painter().text(
        egui::pos2(rect.max.x - theme::SPACE_3, top),
        egui::Align2::RIGHT_TOP,
        &size_text,
        egui::FontId::proportional(theme::FONT_SMALL),
        palette.text_disabled,
    );

    let version = match meta {
        Some((_, _, version, _)) if version.contains("${") => String::new(),
        Some((_, _, version, _)) => version.clone(),
        None => String::new(),
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some((id, _, _, _)) = meta {
        parts.push(version.clone());
        parts.push(id.clone());
        parts.push(entry.name.clone());
    }
    if let Some(identity) = source {
        if meta.is_none() {
            parts.push(identity.version.clone());
        }
        parts.push(identity.source_label().to_owned());
    }
    let subtitle = parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if !subtitle.is_empty() {
        let available = rect.width() - 2.0 * theme::SPACE_3;
        let galley = ui.painter().layout(
            subtitle,
            egui::FontId::proportional(theme::FONT_SMALL),
            palette.text_dim,
            available,
        );
        ui.painter().galley(
            egui::pos2(left, top + theme::CONTROL_HEIGHT - theme::SPACE_1),
            galley,
            palette.text_dim,
        );
    }
}

pub(crate) fn count_entries(dir: &std::path::Path, kind: ContentKind) -> usize {
    let Ok(read) = std::fs::read_dir(dir) else {
        return 0;
    };
    read.flatten()
        .filter(|entry| {
            if entry.path().is_dir() {
                return true;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let exts = kind.exts();
            exts.is_empty() || exts.iter().any(|ext| name.ends_with(ext))
        })
        .count()
}
