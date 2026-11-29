//! 首页 = 实例列表。

use eframe::egui;

use super::super::GuiApp;
use super::super::theme;
use crate::core::instance::LoaderKind;

/// 向导里列出来的加载器，顺序按「越少干预越靠前」。
const LOADERS: [LoaderKind; 5] = [
    LoaderKind::None,
    LoaderKind::Fabric,
    LoaderKind::NeoForge,
    LoaderKind::Forge,
    LoaderKind::Quilt,
];

const CARD_MIN_WIDTH: f32 = 280.0;
const CARD_HEIGHT: f32 = 158.0;
const GRID_GAP: f32 = 16.0;

pub fn show(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("实例")
                .size(theme::FONT_HEADING)
                .strong()
                .color(palette.text),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::primary_button(ui, palette, "新建实例").clicked() {
                app.open_new_instance();
            }
            ui.add_space(theme::SPACE_2);
            if theme::secondary_button(ui, palette, "刷新").clicked() {
                app.refresh();
            }
        });
    });
    ui.add_space(theme::SPACE_5);

    if app.instances.is_empty() {
        empty_state(app, ui);
    } else {
        let columns = column_count(ui.available_width());
        let card_width = ((ui.available_width() - GRID_GAP * (columns - 1) as f32)
            / columns as f32)
            .max(CARD_MIN_WIDTH);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut row = 0usize;
                while row * columns < app.instances.len() {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GRID_GAP;
                        for column in 0..columns {
                            let index = row * columns + column;
                            if index >= app.instances.len() {
                                break;
                            }
                            card(app, ui, index, card_width);
                        }
                    });
                    ui.add_space(GRID_GAP);
                    row += 1;
                }
            });
    }

    new_instance_window(app, ui.ctx());
}

fn column_count(width: f32) -> usize {
    if width < 660.0 {
        1
    } else if width < 1000.0 {
        2
    } else {
        3
    }
}

fn empty_state(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    let height = (ui.available_height() - 80.0).max(160.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.add_space(height * 0.28);
            ui.label(
                egui::RichText::new("还没有实例")
                    .size(theme::FONT_TITLE)
                    .color(palette.text_dim),
            );
            ui.add_space(theme::SPACE_2);
            theme::hint(ui, palette, "建一个实例，之后每次启动都从卡片点进去");
            ui.add_space(theme::SPACE_5);
            if theme::primary_button(ui, palette, "新建实例").clicked() {
                app.open_new_instance();
            }
            ui.add_space(theme::SPACE_2);
            theme::hint(
                ui,
                palette,
                "也可以把 .mrpack / .zip 整合包直接拖进窗口，或在「新建实例」里从整合包导入",
            );
        },
    );
}

fn card(app: &mut GuiApp, ui: &mut egui::Ui, index: usize, width: f32) {
    let palette = app.palette;
    let (name, version, loader, loader_version, legacy, broken) = {
        let row = &app.instances[index];
        (
            row.name.clone(),
            row.version.clone(),
            row.loader.clone(),
            row.loader_version.clone(),
            row.legacy,
            row.broken,
        )
    };
    let playtime = super::playtime_text(app.instances[index].playtime_secs);
    let last_played = app.instances[index]
        .last_played
        .map(|ts| super::last_played_text(Some(ts)));
    let selected = app
        .selected
        .as_deref()
        .is_some_and(|selected| selected == name);
    let running = app.tasks.iter().any(|task| {
        task.kind == crate::gui::events::TaskKind::Run && task.title == name && task.is_active()
    });

    let loader_label = match loader.as_str() {
        "" | "vanilla" => "原版".to_owned(),
        other => match &loader_version {
            Some(version) => format!("{other} {version}"),
            None => other.to_owned(),
        },
    };

    let frame = theme::card(palette).stroke(if selected {
        egui::Stroke::new(1.0, palette.accent)
    } else {
        egui::Stroke::new(1.0, palette.border)
    });
    let inner_width = width - theme::SPACE_4 * 2.0;
    frame.show(ui, |ui| {
        ui.set_width(inner_width);
        ui.allocate_ui_with_layout(
            egui::vec2(inner_width, CARD_HEIGHT),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_min_height(CARD_HEIGHT);
                let title = ui.add(
                    egui::Label::new(
                        egui::RichText::new(&name)
                            .size(theme::FONT_TITLE)
                            .strong()
                            .color(palette.text),
                    )
                    .sense(egui::Sense::click()),
                );
                if title.clicked() {
                    app.selected = Some(name.clone());
                    app.open_instance(&name);
                }
                if title.double_clicked() {
                    app.selected = Some(name.clone());
                    app.launch(&name);
                }
                ui.add_space(theme::SPACE_1);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&version)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                    ui.label(
                        egui::RichText::new("·")
                            .size(theme::FONT_SMALL)
                            .color(palette.text_disabled),
                    );
                    ui.label(
                        egui::RichText::new(loader_label)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                    if running {
                        ui.label(
                            egui::RichText::new("运行中")
                                .size(theme::FONT_SMALL)
                                .color(palette.accent),
                        );
                    }
                });
                ui.add_space(theme::SPACE_2);
                ui.label(
                    egui::RichText::new(playtime)
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                if let Some(last_played) = &last_played {
                    ui.label(
                        egui::RichText::new(last_played)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_disabled),
                    );
                }
                if legacy || broken {
                    ui.label(
                        egui::RichText::new(if broken {
                            "版本文件缺失，启动时会重新下载"
                        } else {
                            "旧目录，首次启动会自动接管"
                        })
                        .size(theme::FONT_SMALL)
                        .color(palette.warn),
                    );
                }

                let buttons = theme::CONTROL_HEIGHT_EMPHASIS + theme::SPACE_1;
                let gap = (ui.available_height() - buttons).max(0.0);
                ui.add_space(gap);
                ui.horizontal(|ui| {
                    if theme::primary_button_wide(ui, palette, "启动", 0.2).clicked() {
                        app.selected = Some(name.clone());
                        app.launch(&name);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::text_button(ui, palette, "删除").clicked() {
                            app.ask_delete(&name);
                        }
                    });
                });
            },
        );
    });
}

fn new_instance_window(app: &mut GuiApp, ctx: &egui::Context) {
    if !app.show_new {
        return;
    }
    let palette = app.palette;
    let mut close = false;
    let mut submit = false;
    let mut import = false;

    let modal = egui::Modal::new(egui::Id::unique("new_instance_dialog")).frame(
        egui::Frame::new()
            .fill(palette.elevated)
            .stroke(egui::Stroke::new(1.0, palette.border))
            .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
            .inner_margin(theme::SPACE_5 as i8),
    );
    modal.show(ctx, |ui| {
        ui.set_width(420.0);

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("新建实例")
                    .size(theme::FONT_TITLE)
                    .strong()
                    .color(palette.text),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::text_button(ui, palette, "×").clicked() {
                    close = true;
                }
            });
        });
        ui.add_space(theme::SPACE_4);

        // ① 名字
        field_label(ui, palette, "名字");
        let response = ui.add(
            egui::TextEdit::singleline(&mut app.new_name)
                .hint_text("例如 Survival")
                .desired_width(f32::INFINITY),
        );
        if response.changed() {
            app.new_name_edited = true;
        }
        if response.lost_focus() {
            app.check_new_name();
        }
        if app.new_name_collides() {
            theme::hint(ui, palette, "已存在同名实例，换个名字（大小写也算重名）");
        }
        ui.add_space(theme::SPACE_3);

        // ② MC 版本
        field_label(ui, palette, "MC 版本");
        mc_version_selector(app, ui);
        ui.add_space(theme::SPACE_3);

        // ③ 加载器
        field_label(ui, palette, "加载器");
        ui.horizontal_wrapped(|ui| {
            for kind in LOADERS {
                let selected = app.new_loader == kind;
                if loader_chip(ui, palette, selected, loader_name(kind)).clicked() && !selected {
                    app.set_new_loader(kind);
                }
            }
        });
        ui.add_space(theme::SPACE_3);

        // ④ 加载器版本（原版不需要）
        if app.new_loader != LoaderKind::None {
            field_label(ui, palette, "加载器版本");
            loader_version_selector(app, ui);
            ui.add_space(theme::SPACE_3);
        }

        if let Some(error) = &app.new_error {
            ui.label(
                egui::RichText::new(error)
                    .size(theme::FONT_SMALL)
                    .color(palette.danger),
            );
            ui.add_space(theme::SPACE_2);
        }

        let can_submit = app.can_create_instance();
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let primary = ui.add_enabled(
                    can_submit,
                    egui::Button::new(egui::RichText::new("创建").size(theme::FONT_BODY).color(
                        if can_submit {
                            palette.on_accent
                        } else {
                            palette.text_disabled
                        },
                    ))
                    .fill(if can_submit {
                        palette.accent
                    } else {
                        palette.panel
                    })
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
                    .min_size(egui::vec2(72.0, theme::CONTROL_HEIGHT_EMPHASIS)),
                );
                if (primary.clicked() || enter) && can_submit {
                    submit = true;
                }
                if theme::secondary_button(ui, palette, "取消").clicked() {
                    close = true;
                }
                if theme::text_button(ui, palette, "从整合包导入…").clicked() {
                    import = true;
                }
            });
        });
    });

    if close {
        app.show_new = false;
        app.new_error = None;
    }
    if import {
        app.show_new = false;
        app.pick_modpack_file();
    }
    if submit {
        app.submit_new_instance();
    }
}

fn field_label(ui: &mut egui::Ui, palette: &theme::Palette, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(theme::FONT_SMALL)
            .color(palette.text_dim),
    );
}

/// 一行选择器：整行是一个按钮，右侧箭头表示展开方向。
pub(crate) fn selector_row(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    text: &str,
    open: bool,
) -> egui::Response {
    // 自绘而不是用 `Button`：按钮会把文字居中，而这里要和下面的列表左对齐。
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT_EMPHASIS),
        egui::Sense::click(),
    );
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(theme::RADIUS_BUTTON),
        palette.bg,
        egui::Stroke::new(1.0, palette.border),
        egui::StrokeKind::Inside,
    );
    // 文字限在箭头左侧，太长就截断。
    let text_max = rect.width() - theme::SPACE_4 * 2.0 - theme::SPACE_3;
    let shown = crate::gui::pages::tasks::fit_text(
        ui,
        text,
        egui::FontId::proportional(theme::FONT_BODY),
        palette.text,
        text_max,
    );
    ui.painter().text(
        egui::pos2(rect.left() + theme::SPACE_3, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &shown,
        egui::FontId::proportional(theme::FONT_BODY),
        palette.text,
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    // 字体子集里没有 ▾，直接画个小三角，保证任何字体下都在。
    let rect = response.rect;
    let center = egui::pos2(rect.right() - theme::SPACE_4, rect.center().y);
    let (points, color) = if open {
        (
            vec![
                egui::pos2(center.x - 4.0, center.y + 2.0),
                egui::pos2(center.x + 4.0, center.y + 2.0),
                egui::pos2(center.x, center.y - 3.0),
            ],
            palette.text,
        )
    } else {
        (
            vec![
                egui::pos2(center.x - 4.0, center.y - 2.0),
                egui::pos2(center.x + 4.0, center.y - 2.0),
                egui::pos2(center.x, center.y + 3.0),
            ],
            palette.text_dim,
        )
    };
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        color,
        egui::Stroke::NONE,
    ));
    response
}

/// MC 版本选择器：展开成面板，里面带搜索和类型筛选。
fn mc_version_selector(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    let text = app
        .new_version
        .clone()
        .unwrap_or_else(|| "选择版本".to_owned());
    if selector_row(ui, palette, &text, app.new_version_open).clicked() {
        app.new_version_open = !app.new_version_open;
    }
    if !app.new_version_open {
        return;
    }

    let mut picked = None;
    egui::Frame::new()
        .fill(palette.bg)
        .stroke(egui::Stroke::new(1.0, palette.border))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
        .inner_margin(theme::SPACE_2 as i8)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut app.new_search)
                    .hint_text("搜索版本")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(theme::SPACE_1);
            ui.horizontal_wrapped(|ui| {
                for filter in super::super::app::VersionFilter::ALL {
                    let selected = app.new_filter == filter;
                    if loader_chip(ui, palette, selected, filter.label()).clicked() {
                        app.new_filter = filter;
                    }
                }
            });
            ui.add_space(theme::SPACE_1);
            if app.new_versions_loading {
                theme::hint(ui, palette, "正在读取版本清单…");
                return;
            }
            if let Some(error) = &app.new_versions_error {
                ui.label(
                    egui::RichText::new(format!("版本清单读取失败：{error}"))
                        .size(theme::FONT_SMALL)
                        .color(palette.danger),
                );
                return;
            }
            let search = app.new_search.trim().to_lowercase();
            let rows: Vec<usize> = app
                .new_versions
                .iter()
                .enumerate()
                .filter(|(_, row)| app.new_filter.accepts(row))
                .filter(|(_, row)| search.is_empty() || row.id.to_lowercase().contains(&search))
                .map(|(index, _)| index)
                .collect();
            if rows.is_empty() {
                theme::hint(ui, palette, "没有匹配的版本");
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt("mc_version_panel")
                .max_height(220.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for index in rows {
                        let row = &app.new_versions[index];
                        let is_selected = app.new_version.as_deref() == Some(row.id.as_str());
                        if version_row(ui, *palette, row, is_selected).clicked() {
                            picked = Some(row.id.clone());
                        }
                    }
                });
        });
    if let Some(id) = picked {
        app.select_new_version(id);
    }
}

fn loader_version_selector(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    let text = app
        .new_loader_version
        .clone()
        .unwrap_or_else(|| "选择加载器版本".to_owned());
    if selector_row(ui, palette, &text, app.new_loader_open).clicked() {
        app.new_loader_open = !app.new_loader_open;
    }
    if !app.new_loader_open {
        return;
    }

    if app.new_loader_versions_loading {
        theme::hint(ui, palette, "正在查询…");
        return;
    }
    if let Some(error) = &app.new_loader_error {
        ui.label(
            egui::RichText::new(format!("查询失败：{error}"))
                .size(theme::FONT_SMALL)
                .color(palette.danger),
        );
        if theme::text_button(ui, palette, "重试").clicked() {
            app.refresh_loader_versions();
        }
        return;
    }
    if app.new_loader_versions.is_empty() {
        let version = app.new_version.clone().unwrap_or_default();
        theme::hint(
            ui,
            palette,
            &format!("{} 没有为 {version} 发布版本", loader_name(app.new_loader)),
        );
        let snapshot = app
            .new_versions
            .iter()
            .find(|row| row.id == version)
            .is_some_and(|row| row.snapshot);
        if snapshot {
            theme::hint(ui, palette, "快照几乎没有加载器支持，换一个正式版试试");
        }
        if theme::text_button(ui, palette, "重新查询").clicked() {
            app.refresh_loader_versions();
        }
        return;
    }
    if let Some(age) = app.new_loader_cache_age {
        theme::hint(ui, palette, &age_text(age));
    }

    let show_stable = app.new_loader_versions.iter().any(|row| !row.stable);
    let mut picked = None;
    egui::Frame::new()
        .fill(palette.bg)
        .stroke(egui::Stroke::new(1.0, palette.border))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
        .inner_margin(theme::SPACE_2 as i8)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("loader_version_panel")
                .max_height(200.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for row in &app.new_loader_versions {
                        let is_selected =
                            app.new_loader_version.as_deref() == Some(row.version.as_str());
                        let tag = (row.stable && show_stable).then_some("稳定版");
                        if three_column_row(
                            ui,
                            *palette,
                            &row.version,
                            tag,
                            row.installed.then_some("已安装"),
                            is_selected,
                        )
                        .clicked()
                        {
                            picked = Some(row.version.clone());
                        }
                    }
                });
        });
    if let Some(version) = picked {
        app.new_loader_version = Some(version);
        app.new_loader_open = false;
    }
}

fn loader_name(kind: LoaderKind) -> &'static str {
    match kind {
        LoaderKind::None => "原版",
        other => other.label(),
    }
}

fn kind_name(kind: &str) -> &str {
    match kind {
        "release" => "正式版",
        "snapshot" => "快照版",
        "old_alpha" => "远古α",
        "old_beta" => "远古β",
        other => other,
    }
}

/// 一行三栏：左边 id、中间可选标签、右边"已安装"。
///
/// 三栏都是固定矩形，版本号长短不影响后面两栏的位置。
pub(crate) fn three_column_row(
    ui: &mut egui::Ui,
    palette: theme::Palette,
    id: &str,
    tag: Option<&str>,
    // 右栏备注（原版列表用「已安装」，市场版本列表用发布日期）。
    note: Option<&str>,
    selected: bool,
) -> egui::Response {
    let width = ui.available_width();
    let height = 28.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if selected {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(theme::RADIUS_BUTTON),
            theme::selection_bg(&palette),
        );
    } else if response.hovered() {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(theme::RADIUS_BUTTON),
            theme::hover_bg(&palette, palette.bg),
        );
    }

    const ID_W: f32 = 138.0;
    const TAG_W: f32 = 64.0;
    const NOTE_W: f32 = 52.0;
    let left = rect.left() + theme::SPACE_2;

    let mut id_cell = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_size(
                egui::pos2(left, rect.top()),
                egui::vec2(ID_W, rect.height()),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    // 版本号可以很长（`1.8.14-beta.1+1.21.1-neoforge`），列宽是固定的：按可用宽度
    // 补省略号，别让文字压到后面的类型标签上。折叠了才挂悬浮全名。
    let id_max = ID_W - theme::SPACE_2;
    let shown = crate::gui::pages::tasks::fit_text(
        &id_cell,
        id,
        egui::FontId::proportional(theme::FONT_BODY),
        palette.text,
        id_max,
    );
    // 真正把（可能已折叠的）版本号画出来。
    id_cell.add(
        egui::Label::new(
            egui::RichText::new(&shown)
                .size(theme::FONT_BODY)
                .color(palette.text),
        )
        .truncate()
        .sense(egui::Sense::hover()),
    );

    // 折叠了就挂悬浮全名，但**只有指针落在文字那一段上**才弹：停在行内空白处
    // （类型标签、日期那边）不该出提示。
    //
    // 提示仍然挂在整行响应上——文字标签自己收不到悬停（被行响应的层级压住），
    // 而给文字单独 `interact` 又会把点击从行上抢走，所以这里用「指针位置」当条件。
    let truncated = shown != id;
    let text_width = id_cell
        .painter()
        .layout_no_wrap(
            shown.clone(),
            egui::FontId::proportional(theme::FONT_BODY),
            palette.text,
        )
        .size()
        .x;
    let text_rect = egui::Rect::from_min_size(
        egui::pos2(left, rect.top()),
        egui::vec2(text_width.max(1.0), rect.height()),
    );
    let over_text = truncated && ui.rect_contains_pointer(text_rect);

    if let Some(tag) = tag {
        let mut tag_cell = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_size(
                    egui::pos2(left + ID_W, rect.top()),
                    egui::vec2(TAG_W, rect.height()),
                ))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        kind_tag(&mut tag_cell, &palette, tag);
    }

    if let Some(note) = note {
        let mut note_cell = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_size(
                    egui::pos2(rect.right() - theme::SPACE_2 - NOTE_W, rect.top()),
                    egui::vec2(NOTE_W, rect.height()),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        theme::hint(&mut note_cell, &palette, note);
    }
    if over_text {
        response.on_hover_text(id)
    } else {
        response
    }
}

/// MC 版本行：id + 类型标签 + 已安装。
fn version_row(
    ui: &mut egui::Ui,
    palette: theme::Palette,
    row: &crate::gui::events::VersionRow,
    selected: bool,
) -> egui::Response {
    three_column_row(
        ui,
        palette,
        &row.id,
        Some(kind_name(row.kind)),
        row.installed.then_some("已安装"),
        selected,
    )
}

/// 类型小标签：浅底、圆角，不带强调色。
pub(crate) fn kind_tag(ui: &mut egui::Ui, palette: &theme::Palette, text: &str) {
    // 6% 文字色叠在面板底色上：两套主题都有可见的胶囊，但不抢戏。
    // 三字标签统一宽度，四种类型看起来一样大。
    const TAG_INNER: f32 = 46.0;
    let fill = theme::blend(palette.panel, palette.text, 0.06);
    egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(0, 1))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(TAG_INNER, 16.0),
                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    ui.label(
                        egui::RichText::new(text)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                },
            );
        });
}

/// 把秒数说成人话，用于"离线缓存 · 3 小时前"。
fn age_text(secs: u64) -> String {
    match secs {
        0..=59 => "刚刚".to_owned(),
        60..=3599 => format!("{} 分钟前", secs / 60),
        3600..=86399 => format!("{} 小时前", secs / 3600),
        _ => format!("{} 天前", secs / 86400),
    }
}

pub(crate) fn loader_chip(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    selected: bool,
    text: &str,
) -> egui::Response {
    let (fill, color) = if selected {
        (theme::selection_bg(palette), palette.text)
    } else {
        (palette.panel, palette.text_dim)
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(text)
                .size(theme::FONT_SMALL)
                .color(color),
        )
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, palette.border))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_PILL))
        .min_size(egui::vec2(0.0, theme::CONTROL_HEIGHT)),
    )
}

#[cfg(test)]
mod three_column_row_tooltip {
    use crate::gui::pages::home::three_column_row;
    use crate::gui::theme;
    use eframe::egui;
    use egui_kittest::Harness;
    use egui_kittest::kittest::NodeT;

    const LONG: &str = "1.8.14-beta.1+1.21.1-neoforge";

    /// 悬停在 `at` 时，树里「标签等于完整版本名」的节点数。
    ///
    /// 文字本身显示的是省略版，所以完整名只可能来自 tooltip：>0 就是弹了。
    fn tooltip_count(id: &str, at: egui::Pos2) -> usize {
        let mut harness = Harness::new_ui_state(
            |ui, _: &mut ()| {
                theme::install_fonts(ui.ctx());
                theme::apply(ui.ctx(), &theme::DARK);
                three_column_row(
                    ui,
                    theme::DARK,
                    LONG,
                    Some("正式版"),
                    Some("2026-06-13"),
                    false,
                );
            },
            (),
        );
        harness.set_size(egui::vec2(420.0, 60.0));
        harness.run();
        harness.hover_at(at);
        harness.run();
        harness.run();
        harness
            .root()
            .children_recursive()
            .filter(|node| node.accesskit_node().label().as_deref() == Some(id))
            .count()
    }

    #[test]
    fn truncated_text_reveals_full_id() {
        // x=90 落在版本号那一段文字上。
        assert!(
            tooltip_count(LONG, egui::pos2(90.0, 14.0)) > 0,
            "折叠的文字悬停时应显示完整版本名"
        );
    }

    #[test]
    fn hovering_empty_part_of_row_shows_nothing() {
        // x=300 已经是右侧日期那一带了：那里不是文字，不该弹。
        assert_eq!(
            tooltip_count(LONG, egui::pos2(300.0, 14.0)),
            0,
            "行内空白处不该弹提示"
        );
    }

    /// 版本号本身必须画出来——上一轮重写这段时把渲染弄丢过，只剩截断算法，
    /// 列表里整列空白。
    ///
    /// 判据用 accesskit 的 `value`：egui 的 `Label` 把文本放在 `value` 里，
    /// `label()` 是空的（踩过这个坑）。
    #[test]
    fn version_text_is_actually_rendered() {
        let mut harness = Harness::new_ui_state(
            |ui, _: &mut ()| {
                theme::install_fonts(ui.ctx());
                theme::apply(ui.ctx(), &theme::DARK);
                three_column_row(
                    ui,
                    theme::DARK,
                    "1.21.1",
                    Some("正式版"),
                    Some("2026-06-13"),
                    false,
                );
            },
            (),
        );
        harness.set_size(egui::vec2(420.0, 60.0));
        harness.run();

        let texts: Vec<String> = harness
            .root()
            .children_recursive()
            .filter_map(|node| node.accesskit_node().value())
            .collect();
        assert!(
            texts.iter().any(|text| text == "1.21.1"),
            "版本号要真的渲染出来：{texts:?}"
        );
    }

    #[test]
    fn short_id_has_no_tooltip() {
        assert_eq!(
            tooltip_count("1.21.1", egui::pos2(90.0, 14.0)),
            0,
            "没折叠就不该有 tooltip"
        );
    }
}
