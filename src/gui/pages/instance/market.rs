//! 实例详情页的 market 部分（从 instance.rs 拆出）。
use super::mods::ellipsize;
use super::*;

/// 下载市场：按当前实例的版本和加载器找模组。市场还没接上，先占住位置。
/// 筛选面板里的分区标题。
pub(super) fn filter_section(ui: &mut egui::Ui, palette: &theme::Palette, title: &str) {
    ui.add_space(theme::SPACE_2);
    ui.label(
        egui::RichText::new(title)
            .size(theme::FONT_SMALL)
            .color(palette.text_dim)
            .strong(),
    );
    ui.add_space(theme::SPACE_1);
}

/// 小号黄色三角形警告标（egui 默认字体没有 ⚠，只能自己画）。
/// 生效中的筛选气泡：正常是绿色强调色，和实例不一致时变成黄色并带三角。
pub(super) fn filter_chip(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    text: &str,
    warn: bool,
) -> bool {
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
    let (fill, text_color) = if warn {
        (
            theme::blend(palette.elevated, palette.warn, 0.22),
            palette.warn,
        )
    } else {
        (
            theme::blend(palette.elevated, palette.accent, 0.16),
            palette.accent,
        )
    };
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_CARD), fill);
    painter.galley(
        egui::pos2(
            rect.left() + theme::SPACE_2,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        text_color,
    );
    response.clicked()
}

pub(super) fn market_page(app: &mut GuiApp, ui: &mut egui::Ui, instance: &Instance) {
    let palette = app.palette;
    app.tick_market();
    app.open_market();

    if instance.loader.is_none() {
        ui.add_space(theme::SPACE_5);
        ui.label(
            egui::RichText::new("下载模组")
                .size(theme::FONT_HEADING)
                .strong()
                .color(palette.text),
        );
        ui.add_space(theme::SPACE_2);
        theme::hint(
            ui,
            palette,
            "这个实例是原版，没有加载器，装不了模组。先去实例设置里选一个加载器。",
        );
        return;
    }

    // 平台切换 + 右侧总数。
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT_EMPHASIS),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            for platform in crate::core::market::MarketPlatform::ALL {
                let selected = app.market.platform == platform;
                if components::chip(ui, palette, platform.label(), selected) {
                    app.set_market_platform(platform);
                }
                ui.add_space(theme::SPACE_2);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::text_button(ui, palette, "刷新").clicked() {
                    app.reload_market();
                }
                if let Some(total) = app.market.total {
                    ui.label(
                        egui::RichText::new(format!("共 {} 个", format_count(total)))
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }
            });
        },
    );

    // 工具栏：搜索 + 排序 + 筛选，固定高度。
    let mut filter_button: Option<egui::Response> = None;
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT_EMPHASIS),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_height(theme::CONTROL_HEIGHT_EMPHASIS);
            let sort_width = 96.0;
            let filter_width = 56.0;
            let search_width =
                (ui.available_width() - sort_width - filter_width - 3.0 * theme::SPACE_2)
                    .max(160.0);
            let response = ui.add_sized(
                [search_width, theme::CONTROL_HEIGHT],
                egui::TextEdit::singleline(&mut app.market.search)
                    .hint_text("搜索模组名称")
                    .margin(egui::vec2(theme::SPACE_3, theme::SPACE_1)),
            );
            if response.changed() {
                app.mark_market_dirty();
            }
            if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                app.reload_market();
            }
            ui.add_space(theme::SPACE_2);
            let mut sort = app.market.sort;
            egui::ComboBox::from_id_salt("market_sort")
                .selected_text(sort.label())
                .width(sort_width)
                .show_ui(ui, |ui| {
                    for option in crate::core::market::MarketSort::ALL {
                        ui.selectable_value(&mut sort, option, option.label());
                    }
                });
            if sort != app.market.sort {
                app.market.sort = sort;
                app.reload_market();
            }
            ui.add_space(theme::SPACE_2);
            let response = theme::text_button(ui, palette, "筛选");
            if response.clicked() {
                app.market.filter_open = !app.market.filter_open;
                if app.market.filter_open {
                    app.ensure_market_categories();
                }
            }
            filter_button = Some(response);
        },
    );

    // 生效中的筛选：版本 / 加载器 / 分类，点分类可以单独去掉。
    let categories_ready = app
        .market
        .categories_ready
        .as_ref()
        .filter(|(platform, _)| *platform == app.market.platform)
        .map(|(_, categories)| categories.clone())
        .unwrap_or_default();
    let category_platform = app.market.platform;
    let label_of = |id: &str| {
        crate::core::market::category_label(category_platform, id)
            .map(str::to_owned)
            .unwrap_or_else(|| id.to_owned())
    };
    let active_version = app
        .market
        .game_version
        .clone()
        .unwrap_or_else(|| instance.version.clone());
    let instance_loader = if matches!(instance.loader, crate::core::instance::LoaderKind::None) {
        None
    } else {
        Some(instance.loader)
    };
    let loader_label = app
        .market
        .loader
        .map_or("不限加载器", crate::core::instance::LoaderKind::label);
    let loader_mismatch = instance_loader != app.market.loader;
    // 版本被改过（且和实例不同）也算不一致。
    let version_mismatch = app
        .market
        .game_version
        .as_ref()
        .is_some_and(|version| version != &instance.version);
    ui.horizontal(|ui| {
        let version_text = if version_mismatch {
            format!("{active_version} ×")
        } else {
            active_version.clone()
        };
        if filter_chip(ui, palette, &version_text, version_mismatch) && version_mismatch {
            app.market.game_version = None;
            app.reload_market();
        }
        ui.add_space(theme::SPACE_1);
        let loader_text = if loader_mismatch {
            format!("{loader_label} ×")
        } else {
            loader_label.to_owned()
        };
        if filter_chip(ui, palette, &loader_text, loader_mismatch) && loader_mismatch {
            app.market.loader = instance_loader;
            app.reload_market();
        }
        // 类别只用一个气泡概括：选一个时能点 × 去掉，多个时收成「A、B +N」，
        // 点它打开筛选面板再逐项调整，避免十几个气泡把这一行塞爆。
        if app.market.categories.len() == 1 {
            let id = app.market.categories[0].clone();
            ui.add_space(theme::SPACE_1);
            let label = format!("{} ×", label_of(&id));
            if components::chip(ui, palette, &label, true) {
                app.market.categories.clear();
                app.reload_market();
            }
        } else if app.market.categories.len() > 1 {
            ui.add_space(theme::SPACE_1);
            let mut names: Vec<String> = app
                .market
                .categories
                .iter()
                .map(|id| label_of(id))
                .collect();
            // 5 个以内全列出来，超过 5 个才收成「A、B…+N」。
            let hidden = names.len().saturating_sub(5);
            names.truncate(5);
            let label = if hidden > 0 {
                format!("{} +{}", names.join("、"), hidden)
            } else {
                names.join("、")
            };
            if components::chip(ui, palette, &label, true) && !app.market.filter_open {
                app.market.filter_open = true;
                app.ensure_market_categories();
            }
        }
        let has_filters = app.market.game_version.is_some()
            || app.market.loader != instance_loader
            || !app.market.categories.is_empty()
            || app.market.client_side
            || app.market.server_side;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(format!("{} 项", app.market.items.len()))
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
            );
            if has_filters {
                ui.add_space(theme::SPACE_2);
                if theme::text_button(ui, palette, "清除筛选").clicked() {
                    app.market.game_version = None;
                    app.market.loader = instance_loader;
                    app.market.categories.clear();
                    app.market.client_side = false;
                    app.market.server_side = false;
                    app.reload_market();
                }
            }
        });
    });

    // 筛选面板放在窗口里，关掉就是收起。
    if app.market.filter_open {
        if let Some(button) = filter_button.clone() {
            let screen = ui.ctx().content_rect();
            let width = 320.0;
            let margin = theme::SPACE_3;
            let mut pos = button.rect.left_bottom() + egui::vec2(0.0, theme::SPACE_1);
            if pos.x + width > screen.right() - theme::SPACE_2 {
                pos.x = screen.right() - width - theme::SPACE_2;
            }
            pos.x = pos.x.max(screen.left() + theme::SPACE_2);
            app.ensure_market_versions();
            let inner = egui::Area::new(egui::Id::unique("market_filter_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(palette.elevated)
                        .stroke(egui::Stroke::new(1.0, palette.border))
                        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                        .inner_margin(egui::Margin::same(margin as i8))
                        .show(ui, |ui| {
                            ui.set_width(width - 2.0 * margin);
                            ui.scope(|ui| {
                                filter_section(ui, palette, "版本");
                                let instance_version = instance.version.clone();
                                let effective = app
                                    .market
                                    .game_version
                                    .clone()
                                    .unwrap_or_else(|| instance_version.clone());
                                let mut chosen: Option<Option<String>> = None;
                                ui.horizontal(|ui| {
                                    let field = ui.add(
                                        egui::TextEdit::singleline(&mut app.market.version_search)
                                            .hint_text(effective.clone())
                                            .desired_width(theme::CONTROL_HEIGHT * 5.0),
                                    );
                                    let submitted = field.lost_focus()
                                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                                    if submitted {
                                        let typed = app.market.version_search.trim().to_owned();
                                        if typed.is_empty() || typed == instance_version {
                                            chosen = Some(None);
                                        } else if app
                                            .market
                                            .versions_ready
                                            .as_ref()
                                            .is_some_and(|versions| versions.contains(&typed))
                                        {
                                            chosen = Some(Some(typed));
                                        } else {
                                            app.notify(format!("没有找到版本 {typed}"));
                                        }
                                    }
                                    let following = app.market.game_version.is_none();
                                    if ui
                                        .add_enabled(
                                            !following,
                                            egui::Button::new(
                                                egui::RichText::new("跟随实例")
                                                    .size(theme::FONT_SMALL)
                                                    .color(palette.text_dim),
                                            )
                                            .fill(egui::Color32::TRANSPARENT)
                                            .stroke(egui::Stroke::NONE),
                                        )
                                        .clicked()
                                    {
                                        chosen = Some(None);
                                    }
                                });
                                // 输了一半就开始列候选，点一条直接生效。
                                let query = app.market.version_search.trim().to_ascii_lowercase();
                                if !query.is_empty() {
                                    let versions =
                                        app.market.versions_ready.clone().unwrap_or_default();
                                    let matches: Vec<String> = versions
                                        .into_iter()
                                        .filter(|version| {
                                            version.to_ascii_lowercase().contains(&query)
                                        })
                                        .take(6)
                                        .collect();
                                    ui.horizontal_wrapped(|ui| {
                                        if matches.is_empty() {
                                            ui.label(
                                                egui::RichText::new("没有匹配的版本")
                                                    .size(theme::FONT_SMALL)
                                                    .color(palette.text_dim),
                                            );
                                        }
                                        for version in matches {
                                            let selected = effective == version;
                                            if ui.selectable_label(selected, &version).clicked() {
                                                chosen = if version == instance_version {
                                                    Some(None)
                                                } else {
                                                    Some(Some(version.clone()))
                                                };
                                            }
                                        }
                                    });
                                }
                                if let Some(choice) = chosen {
                                    app.market.game_version = choice;
                                    app.market.version_search.clear();
                                    app.reload_market();
                                }

                                filter_section(ui, palette, "加载器");
                                ui.horizontal_wrapped(|ui| {
                                    for loader in [
                                        crate::core::instance::LoaderKind::Fabric,
                                        crate::core::instance::LoaderKind::Forge,
                                        crate::core::instance::LoaderKind::NeoForge,
                                        crate::core::instance::LoaderKind::Quilt,
                                    ] {
                                        let selected = app.market.loader == Some(loader);
                                        if components::chip(ui, palette, loader.label(), selected) {
                                            app.market.loader = Some(loader);
                                            app.reload_market();
                                        }
                                    }
                                    let unlimited = app.market.loader.is_none();
                                    if components::chip(ui, palette, "不限", unlimited) {
                                        app.market.loader = None;
                                        app.reload_market();
                                    }
                                });

                                filter_section(ui, palette, "类别");
                                if categories_ready.is_empty() {
                                    theme::hint(ui, palette, "分类加载中…");
                                } else {
                                    let single = app.market.platform
                                        == crate::core::market::MarketPlatform::CurseForge;
                                    ui.horizontal_wrapped(|ui| {
                                        for category in &categories_ready {
                                            let selected =
                                                app.market.categories.contains(&category.id);
                                            if components::chip(
                                                ui,
                                                palette,
                                                &category.label,
                                                selected,
                                            ) {
                                                if single {
                                                    app.market.categories =
                                                        vec![category.id.clone()];
                                                } else if selected {
                                                    app.market
                                                        .categories
                                                        .retain(|id| id != &category.id);
                                                } else {
                                                    app.market.categories.push(category.id.clone());
                                                }
                                                app.reload_market();
                                            }
                                        }
                                    });
                                }

                                filter_section(ui, palette, "运行环境");
                                if app.market.platform
                                    == crate::core::market::MarketPlatform::CurseForge
                                {
                                    theme::hint(ui, palette, "CurseForge 不支持这项筛选。");
                                } else {
                                    // 单选，点已选中的可以取消；两边都不选就是不筛运行环境。
                                    ui.horizontal_wrapped(|ui| {
                                        if components::chip(
                                            ui,
                                            palette,
                                            "客户端",
                                            app.market.client_side,
                                        ) {
                                            app.market.client_side = !app.market.client_side;
                                            if app.market.client_side {
                                                app.market.server_side = false;
                                            }
                                            app.reload_market();
                                        }
                                        if components::chip(
                                            ui,
                                            palette,
                                            "服务端",
                                            app.market.server_side,
                                        ) {
                                            app.market.server_side = !app.market.server_side;
                                            if app.market.server_side {
                                                app.market.client_side = false;
                                            }
                                            app.reload_market();
                                        }
                                    });
                                }
                            });
                        });
                });

            // 指针离开「筛选按钮 + 面板」这一整块（外扩一点）就收起；
            // 面板内部滚动、按钮与面板之间的空隙都算在范围内。
            let keep = button
                .rect
                .union(inner.response.rect)
                .expand(theme::SPACE_2);
            let pointer = ui.input(|input| input.pointer.interact_pos());
            let away = pointer.is_some_and(|pos| !keep.contains(pos));
            if away || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                app.market.filter_open = false;
            }
        } else {
            app.market.filter_open = false;
        }
    }

    ui.add_space(theme::SPACE_2);

    // 结果列表。
    let mut clicked_install: Option<usize> = None;
    egui::ScrollArea::vertical()
        .id_salt("market_results")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = theme::SPACE_2;
            if app.market.items.is_empty() {
                ui.add_space(theme::SPACE_5);
                if app.market.loading {
                    ui.label(
                        egui::RichText::new("正在搜索…")
                            .size(theme::FONT_BODY)
                            .color(palette.text_dim),
                    );
                } else if let Some(error) = &app.market.error {
                    ui.label(
                        egui::RichText::new(format!("搜索失败：{error}"))
                            .size(theme::FONT_BODY)
                            .color(palette.danger),
                    );
                    if theme::secondary_button(ui, palette, "重试").clicked() {
                        app.reload_market();
                    }
                } else {
                    theme::hint(
                        ui,
                        palette,
                        "没有找到匹配的模组，换个关键词或放宽筛选试试。",
                    );
                }
                return;
            }

            let width = ui.available_width();
            let items = app.market.items.clone();
            for (index, item) in items.iter().enumerate() {
                let key = item.platform.icon_key(&item.project_id);
                if let Some(url) = item.icon_url.as_deref() {
                    app.ensure_market_icon(&key, Some(url));
                }
                let texture = app.market_icons.get(&key).cloned();
                let frame = egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(egui::Margin::same(theme::SPACE_2 as i8));
                let inner = frame.show(ui, |ui| {
                    ui.set_width(width - 2.0 * theme::SPACE_2);
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
                        match &texture {
                            Some(texture) => {
                                ui.painter().image(
                                    texture.id(),
                                    rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                            None => {
                                ui.painter().rect_filled(
                                    rect,
                                    egui::CornerRadius::same(6),
                                    theme::blend(palette.elevated, palette.accent, 0.12),
                                );
                            }
                        }
                        ui.add_space(theme::SPACE_2);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                egui::RichText::new(&item.title)
                                    .size(theme::FONT_BODY)
                                    .color(palette.text)
                                    .strong(),
                            );
                            ui.label(
                                egui::RichText::new(ellipsize(
                                    ui,
                                    &item.description,
                                    egui::FontId::proportional(theme::FONT_SMALL),
                                    width - 220.0,
                                ))
                                .size(theme::FONT_SMALL)
                                .color(palette.text_dim),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let installed =
                                app.market_installed
                                    .get(&crate::core::relations::project_key(
                                        item.platform,
                                        &item.project_id,
                                    ));
                            // 这个项目正在装（作为主件或依赖）：按钮换成不可点的「正在安装」，
                            // 免得安装途中还能再点一次，也让人看得出后台在干活。
                            let installing =
                                app.market_is_installing(&crate::core::relations::project_key(
                                    item.platform,
                                    &item.project_id,
                                ));
                            // 两个按钮同宽：「安装」和灰色的「已安装」按更长的那个对齐。
                            let button_width = ui.fonts_mut(|fonts| {
                                fonts
                                    .layout_no_wrap(
                                        "正在安装".to_owned(),
                                        egui::FontId::proportional(theme::FONT_BODY),
                                        palette.text,
                                    )
                                    .size()
                                    .x
                            }) + 2.0 * ui.spacing().button_padding.x;
                            if installing {
                                let button = egui::Button::new(
                                    egui::RichText::new("正在安装")
                                        .size(theme::FONT_BODY)
                                        .color(palette.text_dim),
                                )
                                .fill(palette.elevated)
                                .stroke(egui::Stroke::new(1.0, palette.border))
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
                                .min_size(egui::vec2(button_width, theme::CONTROL_HEIGHT));
                                ui.add_enabled(false, button)
                                    .on_hover_text("正在下载安装，进度见任务面板");
                            } else if let Some(entry) = installed {
                                let button = egui::Button::new(
                                    egui::RichText::new("已安装")
                                        .size(theme::FONT_BODY)
                                        .color(palette.text_dim),
                                )
                                .fill(palette.elevated)
                                .stroke(egui::Stroke::new(1.0, palette.border))
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
                                .min_size(egui::vec2(button_width, theme::CONTROL_HEIGHT));
                                ui.add_enabled(false, button).on_hover_text(format!(
                                    "已安装 {}（{}）",
                                    entry.title, entry.version_name
                                ));
                            } else {
                                let button = egui::Button::new(
                                    egui::RichText::new("安装")
                                        .size(theme::FONT_BODY)
                                        .color(palette.text),
                                )
                                .fill(palette.elevated)
                                .stroke(egui::Stroke::new(1.0, palette.border))
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
                                .min_size(egui::vec2(button_width, theme::CONTROL_HEIGHT));
                                if ui.add(button).clicked() {
                                    clicked_install = Some(index);
                                }
                            }
                        });
                    });
                });
                inner
                    .response
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
            }

            if let Some(item) = clicked_install.and_then(|index| items.get(index)) {
                app.open_market_install(item);
            }

            if app.market.has_more {
                ui.add_space(theme::SPACE_2);
                let more = if app.market.loading {
                    "加载中…"
                } else {
                    "加载更多"
                };
                if theme::secondary_button(ui, palette, more).clicked() && !app.market.loading {
                    app.load_more_market();
                }
            }
        });
}

/// 下载量之类的数字缩写：1234 → 1.2K，1234567 → 1.2M。
pub(super) fn format_count(value: u64) -> String {
    if value >= 1_000_000_000 {
        format!("{:.1}B", value as f64 / 1_000_000_000.0)
    } else if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}K", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}
