//! 实例详情页的 mods 部分（从 instance.rs 拆出）。
use super::market::market_page;
use super::*;

/// 模组页：已安装 / 下载 两个页签；从实例首页进来默认停在「已安装」。
pub(super) fn mods_page(app: &mut GuiApp, ui: &mut egui::Ui, instance: &Instance) {
    let palette = app.palette;
    ui.horizontal(|ui| {
        if tab_button(ui, palette, "已安装", app.mods_tab == ModsTab::Installed).clicked() {
            app.mods_tab = ModsTab::Installed;
        }
        ui.add_space(theme::SPACE_2);
        if tab_button(ui, palette, "下载", app.mods_tab == ModsTab::Download).clicked() {
            app.mods_tab = ModsTab::Download;
        }
    });
    ui.add_space(theme::SPACE_2);
    match app.mods_tab {
        ModsTab::Installed => installed_mods_page(app, ui),
        ModsTab::Download => market_page(app, ui, instance),
    }
}

/// 已安装模组的一行：从 `modscan` 快照出来，避免画画的时候还借 `app.scan`。
pub(super) struct ModRow {
    pub(super) key: String,
    pub(super) name: String,
    pub(super) enabled: bool,
    pub(super) title: String,
    /// 有中文主标题时额外显示英文原名（灰色小字）。
    pub(super) english: Option<String>,
    pub(super) subtitle: String,
    /// 版本号（可能缺）。
    pub(super) version: Option<String>,
    /// mod id（只用来归组重复项，不显示）。
    pub(super) mod_id: Option<String>,
    /// 识别出的平台项目 id（Modrinth 是 slug 样的串、CurseForge 是数字），
    /// 用来判断「同一模组从两个平台各装了一份」。
    pub(super) project_id: Option<String>,
    /// 识别出的项目来自哪个平台：`modrinth` / `curseforge`；没识别出来就是 `None`。
    pub(super) source_platform: Option<String>,
    /// `platform:project_id`，用于识别后再查一次跨平台对应。
    pub(super) project_key: Option<String>,
    /// 平台名，排在最后一列；带 `url` 的可点击。
    pub(super) links: Vec<RowPart>,
    pub(super) icon: Option<egui::TextureHandle>,
}

/// 副标题里的一段。
pub(super) struct RowPart {
    text: String,
    url: Option<String>,
}

/// 用系统浏览器打开一个地址。
pub(super) fn open_url(url: &str) {
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// 平台键 → 展示名。
pub(super) fn platform_label(platform: &str) -> &'static str {
    if platform == "modrinth" {
        "Modrinth"
    } else {
        "CurseForge"
    }
}

/// 量一段文字在指定字体下的渲染宽度（用于把控件宽度对齐）。
fn measure_text_width(ui: &egui::Ui, text: &str, font: egui::FontId) -> f32 {
    ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
            .size()
            .x
    })
}

/// 表头：左边「已选 N 项 / 全选」，右边批量操作（启用 / 禁用 / 删除）。
///
/// 高度固定，选中与否、按钮出现都不改变这一行占位；窗口窄时拆成两行。
fn header(ui: &mut egui::Ui, app: &mut GuiApp, palette: &theme::Palette, visible: &[&ModRow]) {
    let visible_keys: HashSet<&str> = visible.iter().map(|row| row.key.as_str()).collect();
    let gap = ui.spacing().item_spacing.x;
    let small_font = egui::FontId::proportional(theme::FONT_SMALL);
    let measure =
        |ui: &egui::Ui, text: &str, font: egui::FontId| measure_text_width(ui, text, font);
    let selected = app.mods_selected.len();
    let hidden = app
        .mods_selected
        .iter()
        .filter(|key| !visible_keys.contains(key.as_str()))
        .count();
    // 固定高度：选中/未选中、按钮出现与否都不改变这一行占位。
    // 窗口窄时把「已选 N 项」和批量按钮拆成两行，避免压字。
    let header_text = if selected > 0 {
        let mut text = format!("已选 {selected} 项");
        if hidden > 0 {
            text.push_str(&format!("（其中 {hidden} 项被筛选隐藏）"));
        }
        text
    } else {
        String::new()
    };
    let buttons_width = 3.0
        * (2.0 * ui.spacing().button_padding.x + measure(ui, "禁用", small_font.clone()))
        + 3.0 * gap;
    // 表头左侧常驻「全选 / 取消全选」，省得整页一行行勾。
    let all_selected = visible
        .iter()
        .all(|row| app.mods_selected.contains(&row.key));
    let select_all_text = if all_selected {
        "取消全选"
    } else {
        "全选"
    };
    let select_all_width = theme::SPACE_3
        + measure(ui, select_all_text, small_font.clone())
        + 2.0 * ui.spacing().button_padding.x;
    let label_width = select_all_width
        + if selected > 0 {
            gap + measure(ui, &header_text, small_font.clone())
        } else {
            0.0
        };
    let header_narrow =
        selected > 0 && ui.available_width() < label_width + buttons_width + 2.0 * gap;
    let draw_header_label = |ui: &mut egui::Ui, app: &mut GuiApp| {
        ui.set_min_height(theme::CONTROL_HEIGHT_EMPHASIS);
        if theme::text_button(ui, palette, select_all_text).clicked() {
            if all_selected {
                app.mods_selected
                    .retain(|key| !visible_keys.contains(key.as_str()));
            } else {
                app.mods_selected
                    .extend(visible_keys.iter().map(|key| (*key).to_owned()));
            }
            app.mods_anchor = None;
        }
        if selected > 0 {
            ui.add_space(gap);
            ui.label(
                egui::RichText::new(&header_text)
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
            );
        }
    };
    let draw_header_buttons = |ui: &mut egui::Ui, app: &mut GuiApp| {
        ui.set_min_height(theme::CONTROL_HEIGHT_EMPHASIS);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if selected == 0 {
                return;
            }
            if theme::danger_button_small(ui, palette, "删除").clicked() {
                app.request_mods_delete();
            }
            let keys: Vec<String> = app.mods_selected.iter().cloned().collect();
            if theme::secondary_button(ui, palette, "禁用").clicked() {
                app.set_mods_enabled(&keys, false);
            }
            if theme::secondary_button(ui, palette, "启用").clicked() {
                app.set_mods_enabled(&keys, true);
            }
        });
    };
    if header_narrow {
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(width, theme::CONTROL_HEIGHT_EMPHASIS),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| draw_header_label(ui, app),
        );
        ui.allocate_ui_with_layout(
            egui::vec2(width, theme::CONTROL_HEIGHT_EMPHASIS),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| draw_header_buttons(ui, app),
        );
    } else {
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(width, theme::CONTROL_HEIGHT_EMPHASIS),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                draw_header_label(ui, app);
                draw_header_buttons(ui, app);
            },
        );
    }
}

/// 工具栏：搜索框 + 状态筛选胶囊 + 右边的刷新 / 重复 / 更新。
///
/// 窗口窄时拆成多行，避免控件互相压字；每行高度固定，切换筛选时工具栏不上下跳。
fn toolbar(ui: &mut egui::Ui, app: &mut GuiApp, palette: &theme::Palette) {
    let mut query = app.content_filter.clone();
    let gap = ui.spacing().item_spacing.x;
    let small_font = egui::FontId::proportional(theme::FONT_SMALL);
    let measure = |ui: &egui::Ui, text: &str, font: egui::FontId| -> f32 {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
                .size()
                .x
        })
    };
    let chips_width: f32 = ModsFilter::ALL
        .iter()
        .map(|filter| measure(ui, filter.label(), small_font.clone()) + 2.0 * theme::SPACE_2)
        .sum::<f32>()
        + gap * (ModsFilter::ALL.len() as f32 - 1.0);
    // 三个文字按钮各有自己的左右内边距，宽度要按「文字 + 2×padding」逐个算。
    let button_pad = 2.0 * ui.spacing().button_padding.x;
    let right_width = measure(ui, "刷新", small_font.clone())
        + gap
        + measure(ui, "重复", small_font.clone())
        + gap
        + measure(ui, "更新", small_font.clone())
        + 3.0 * button_pad;
    let clear_width = if query.is_empty() {
        0.0
    } else {
        measure(ui, "清除", small_font.clone()) + 2.0 * ui.spacing().button_padding.x + gap
    };
    // 窗口窄（侧栏/任务抽屉都开着）时一行放不下，拆成两行，别让控件互相压字。
    const SEARCH_MIN: f32 = 160.0;
    let single_need = chips_width + right_width + clear_width + 3.0 * gap + SEARCH_MIN;
    let narrow = ui.available_width() < single_need;
    let draw_filters = |ui: &mut egui::Ui, app: &mut GuiApp| {
        for filter in ModsFilter::ALL {
            if components::chip(ui, palette, filter.label(), app.mods_filter == filter) {
                app.mods_filter = filter;
            }
        }
    };
    let draw_refresh = |ui: &mut egui::Ui, app: &mut GuiApp| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::text_button(ui, palette, "刷新").clicked() {
                app.rescan_mods();
            }
            if theme::text_button(ui, palette, "重复").clicked() {
                app.mods_duplicates_open = true;
            }
            let update_label = if app.mods_updates_loading {
                "更新中…"
            } else {
                "更新"
            };
            let update_hint = if app.mods_updates_loading {
                "正在检查更新，进度在任务栏里".to_owned()
            } else if !app.mods_updates.is_empty() {
                format!("{} 个模组可更新", app.mods_updates.len())
            } else {
                match app.mods_updates_age() {
                    Some(age) => format!(
                        "上次检查 {}，再点会复用结果",
                        crate::gui::tasks::format_duration_ago(age)
                    ),
                    None => "检查已安装模组有没有新版本".to_owned(),
                }
            };
            let update_clicked = theme::text_button(ui, palette, update_label)
                .on_hover_text(update_hint)
                .clicked();
            if update_clicked && !app.mods_updates_loading {
                // 开弹窗 + 按需起检查任务（5 分钟内复用上次结果，不重复联网）。
                app.open_mod_updates();
            }
        });
    };

    // 固定每行高度：切换筛选/出现「清除」时工具栏不上下跳。
    // 单行放不下时拆成多行：先搜索 + 清除，再筛选胶囊，计数/刷新放最后一行。
    let toolbar_row = egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT_EMPHASIS);
    if narrow {
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(width, theme::CONTROL_HEIGHT_EMPHASIS),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let search_width = (ui.available_width() - clear_width).max(120.0);
                ui.add_sized(
                    [search_width, theme::CONTROL_HEIGHT],
                    egui::TextEdit::singleline(&mut query).hint_text("搜索名称、id 或文件名"),
                );
                if !query.is_empty() && theme::text_button(ui, palette, "清除").clicked() {
                    query.clear();
                }
            },
        );
        let chips_and_refresh = ui.available_width() >= chips_width + right_width + 2.0 * gap;
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(width, theme::CONTROL_HEIGHT_EMPHASIS),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                draw_filters(ui, app);
                if chips_and_refresh {
                    draw_refresh(ui, app);
                }
            },
        );
        if !chips_and_refresh {
            let width = ui.available_width();
            ui.allocate_ui_with_layout(
                egui::vec2(width, theme::CONTROL_HEIGHT_EMPHASIS),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| draw_refresh(ui, app),
            );
        }
    } else {
        ui.allocate_ui_with_layout(
            toolbar_row,
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let search_width =
                    (ui.available_width() - chips_width - right_width - clear_width - 3.0 * gap)
                        .max(SEARCH_MIN);
                ui.add_sized(
                    [search_width, theme::CONTROL_HEIGHT],
                    egui::TextEdit::singleline(&mut query).hint_text("搜索名称、id 或文件名"),
                );
                if !query.is_empty() && theme::text_button(ui, palette, "清除").clicked() {
                    query.clear();
                }
                draw_filters(ui, app);
                draw_refresh(ui, app);
            },
        );
    }
    if query != app.content_filter {
        app.content_filter = query.clone();
    }
}

/// 归并「重复的模组」，返回每组在 `rows` 里的下标（组内按出现顺序，组间按首项排序）。
///
/// 两种重复都要算：
///
/// - **同一个 mod id 多份**：典型是更新时旧文件没删。
/// - **同一模组来自两个不同平台**：两个平台的项目 id 完全不像（`AANobbMI` vs
///   `394468`），只能按归一化文件名（去掉版本号/加载器后缀）认出来。这两份在
///   启动时会互相冲突，所以要标出来。
///
/// 只统计启用中的文件——`.jar.disabled` 不会被游戏加载，留着不算冲突。
fn duplicate_groups(rows: &[ModRow]) -> Vec<Vec<usize>> {
    let mut duplicate_map: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        if !row.enabled {
            continue;
        }
        if let Some(id) = row.mod_id.as_deref().filter(|id| !id.is_empty()) {
            duplicate_map.entry(id.to_owned()).or_default().push(index);
        }
    }
    let mut groups: Vec<Vec<usize>> = duplicate_map
        .into_values()
        .filter(|members| members.len() > 1)
        .collect();

    let mut by_file_stem: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        if !row.enabled || row.project_id.is_none() {
            continue;
        }
        by_file_stem
            .entry(crate::core::relations::file_stem_key(&row.name))
            .or_default()
            .push(index);
    }
    let already: HashSet<usize> = groups.iter().flatten().copied().collect();
    for members in by_file_stem.into_values() {
        if members.len() < 2 {
            continue;
        }
        // 必须真的来自两个**不同的平台**：同一个平台的两个版本（旧版没删）是
        // 常规的「重复」，而不同平台的同名文件才是跨平台撞车。
        let platforms: HashSet<&str> = members
            .iter()
            .filter_map(|index| rows[*index].source_platform.as_deref())
            .collect();
        if platforms.len() < 2 {
            continue;
        }
        let fresh: Vec<usize> = members
            .iter()
            .copied()
            .filter(|index| !already.contains(index))
            .collect();
        if fresh.len() > 1 {
            groups.push(fresh);
        }
    }
    groups.sort_by_key(|members| members[0]);
    groups
}

/// 按状态筛选 + 搜索词挑出这一帧要显示的行。
///
/// 搜索词先 `trim` 再转小写，空串表示不按文字过滤；命中范围是中文标题、文件名、
/// 英文原名、副标题四处。
fn visible_rows<'a>(rows: &'a [ModRow], filter: ModsFilter, query: &str) -> Vec<&'a ModRow> {
    let needle = query.trim().to_lowercase();
    rows.iter()
        .filter(|row| filter.accepts(row))
        .filter(|row| {
            needle.is_empty()
                || row.title.to_lowercase().contains(&needle)
                || row.name.to_lowercase().contains(&needle)
                || row
                    .english
                    .as_deref()
                    .is_some_and(|english| english.to_lowercase().contains(&needle))
                || row.subtitle.to_lowercase().contains(&needle)
        })
        .collect()
}

/// 把文字截到 `max` 宽以内，末尾补省略号；用于行里的单行标题。
pub(super) fn ellipsize(ui: &egui::Ui, text: &str, font: egui::FontId, max: f32) -> String {
    let width = |text: String| {
        ui.painter()
            .layout_no_wrap(text, font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    if width(text.to_owned()) <= max {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = chars.len();
    while keep > 0 {
        keep -= 1;
        let candidate = format!("{}…", chars[..keep].iter().collect::<String>());
        if width(candidate.clone()) <= max {
            return candidate;
        }
    }
    "…".to_owned()
}

/// 列表行高、行距（行与行之间只留 `SPACE_1`）；虚拟化按行距跳行，和逐行绘制的位置一致。
pub(super) const MODS_ROW_HEIGHT: f32 = 52.0;

pub(super) const MODS_ROW_STRIDE: f32 = MODS_ROW_HEIGHT + theme::SPACE_1;

/// 这一帧真正画出来的一行：(完整可见列表里的下标, key, 行矩形)。
/// 虚拟化帧只画可视区那几行，所以下标要单独记，不能拿它在 `Vec` 里的位置当行号。
pub(super) type ModsRowRect = (usize, String, egui::Rect);

/// Shift 拖拽预览：起点到 end 这一段按模式设置，段外恢复按下前的快照。
pub(super) fn apply_mods_paint(app: &mut GuiApp, row_rects: &[ModsRowRect], end: usize) {
    let Some(paint) = app.mods_paint.as_ref() else {
        return;
    };
    let (start, select, baseline) = (paint.start, paint.select, paint.baseline.clone());
    let (from, to) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let mut selected = baseline;
    // 普通帧的 row_rects 只含可视区那几行，所以按每行自己的下标筛，不能用切片位置当行号。
    for (index, key, _) in row_rects {
        if *index < from || *index > to {
            continue;
        }
        if select {
            selected.insert(key.clone());
        } else {
            selected.remove(key);
        }
    }
    app.mods_selected = selected;
}

/// 已安装页：工具栏（搜索 / 筛选 / 计数 / 刷新）+ 批量条 + 行列表。
pub(super) fn installed_mods_page(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;

    // 1. 快照：把这一帧要显示的数据克隆出来，后面改选择状态不再借 scan。
    let rows: Vec<ModRow> = match app.scan.as_ref() {
        Some(scan) => scan
            .entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| {
                let meta = scan.meta.get(&entry.name);
                let source = scan.source.get(&entry.name);
                let title = meta
                    .map(|(_, name, _, _)| name.clone())
                    .unwrap_or_else(|| entry.name.clone());
                let english = meta.and_then(|(_, _, _, english)| english.clone());
                let mut links: Vec<RowPart> = Vec::new();
                let mut version_text: Option<String> = None;
                let mut mod_id: Option<String> = None;
                if let Some((id, _, version, _)) = meta {
                    if !version.contains("${") {
                        version_text = Some(version.clone());
                    }
                    if !id.is_empty() {
                        mod_id = Some(id.clone());
                    }
                }
                let size = crate::gui::pages::format_size(entry.size);
                if let Some(identity) = source {
                    let key = format!("{}:{}", identity.source, identity.project_id);
                    let installed = app.market_installed.get(&key);
                    links.push(RowPart {
                        text: platform_label(&identity.source).to_owned(),
                        url: installed.and_then(|entry| entry.url.clone()).or_else(|| {
                            crate::core::market::project_page_url(
                                &identity.source,
                                &identity.project_id,
                                None,
                            )
                        }),
                    });
                    if let Some(linked) = app
                        .market_installed
                        .get(&key)
                        .and_then(|linked| linked.cross.as_ref())
                    {
                        links.push(RowPart {
                            text: platform_label(&linked.platform).to_owned(),
                            url: crate::core::market::project_page_url(
                                &linked.platform,
                                &linked.project_id,
                                linked.slug.as_deref(),
                            ),
                        });
                    }
                }
                let mod_id_map = mod_id.clone();
                let mut subtitle_parts = Vec::new();
                if let Some(version) = &version_text {
                    subtitle_parts.push(version.as_str());
                }
                if let Some(mod_id) = &mod_id {
                    subtitle_parts.push(mod_id.as_str());
                }
                subtitle_parts.push(size.as_str());
                for link in &links {
                    subtitle_parts.push(link.text.as_str());
                }
                let subtitle = subtitle_parts.join(" · ");
                ModRow {
                    key: entry.key.clone(),
                    name: entry.name.clone(),
                    enabled: entry.enabled,
                    title,
                    english,
                    subtitle,
                    version: version_text,
                    mod_id: mod_id_map,
                    project_id: source.map(|identity| identity.project_id.clone()),
                    source_platform: source.map(|identity| identity.source.clone()),
                    project_key: source
                        .map(|identity| format!("{}:{}", identity.source, identity.project_id)),
                    links,
                    icon: scan.icons.get(&entry.name).and_then(|icon| icon.clone()),
                }
            })
            .collect(),
        None => Vec::new(),
    };

    if rows.is_empty() {
        ui.add_space(theme::SPACE_5);
        theme::hint(ui, palette, "这个目录还是空的");
        ui.add_space(theme::SPACE_1);
        theme::hint(
            ui,
            palette,
            "把 .jar / .zip 拖进来就能安装；也可以去「下载」页找。",
        );
        return;
    }

    // 工具栏、表头、列表之间贴紧一点。
    ui.spacing_mut().item_spacing.y = theme::SPACE_1;

    // 2. 一行工具栏：搜索 + 状态筛选 + 计数 / 刷新。
    toolbar(ui, app, palette);
    // 重复检查：同一个 mod id 多份、或同一模组从两个平台各装了一份。
    let duplicate_groups = duplicate_groups(&rows);
    // 跨平台归组依赖 `entry.cross`，而它是逐条异步查的、还可能因为早期「只比首位作者」
    // 被错误地标成 cross_checked=true。这里把「还没交叉核对过的项目」重新排进队列，
    // 让后台按新规则再查一遍（`market_cross_pending` 去重，不会刷屏）。
    for row in &rows {
        let (Some(key), Some(platform)) = (row.project_key.as_ref(), row.source_platform.as_ref())
        else {
            continue;
        };
        // 只挑「已经查过、但没查到对应」的：可能是旧规则（只比首位作者）漏判。
        // 没查过的交给 `request_cross_links` 正常排队；查到了的不用再查。
        let needs_recheck = app
            .market_installed
            .get(key)
            .is_some_and(|entry| entry.cross_checked && entry.cross.is_none())
            && !app.market_cross_pending.contains(key)
            && !app.cross_recheck_sent.contains_key(key);
        if !needs_recheck {
            continue;
        }
        app.cross_recheck_sent.insert(key.clone(), true);
        app.market_cross_pending.insert(key.clone());
        app.market_cross_request = app.market_cross_request.wrapping_add(1);
        if let Some(platform) = crate::core::market::MarketPlatform::parse(platform) {
            app.bridge
                .send(crate::gui::events::Command::MarketCrossLink {
                    request: app.market_cross_request,
                    key: key.clone(),
                    platform,
                    project_id: row.project_id.clone().unwrap_or_default(),
                    title: row.title.clone(),
                });
        }
    }
    app.mods_duplicates = duplicate_groups
        .iter()
        .map(|members| {
            let first = &rows[members[0]];
            super::DuplicateGroup {
                title: first.title.clone(),
                mod_id: first.mod_id.clone().unwrap_or_default(),
                members: members
                    .iter()
                    .map(|index| {
                        let row = &rows[*index];
                        super::DuplicateMember {
                            key: row.key.clone(),
                            file_name: row.name.clone(),
                            version: row.version.clone(),
                            enabled: row.enabled,
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    // 4. 筛选 + 搜索：都只影响可见行，不动选择集合。
    let visible = visible_rows(&rows, app.mods_filter, &app.content_filter);
    if visible.is_empty() {
        theme::hint(ui, palette, "没有匹配的模组");
        return;
    }
    // 副标题按列对齐：版本 / mod id / 平台，宽度取当前可见行的最大值。
    let column_font = egui::FontId::proportional(theme::FONT_SMALL);
    let measure_text = |text: &str| -> f32 {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), column_font.clone(), egui::Color32::WHITE)
                .size()
                .x
        })
    };
    // 版本列留个上限：超出的省略并悬停显示全文。mod id 不显示（搜索仍然能匹配），
    // 行内只留「版本 / 平台」，界面干净一些。
    const VERSION_COL_MAX: f32 = 142.0;
    let version_width = visible
        .iter()
        .filter_map(|row| row.version.as_deref())
        .map(measure_text)
        .fold(0.0_f32, f32::max)
        .min(VERSION_COL_MAX);
    // 平台列固定顺序（Modrinth / CurseForge / MC百科）：整块按「三个槽位都放下」的宽度
    // 靠右对齐，块内文字从左开头；没有的平台不留空槽，后面的往前顶。
    const PLATFORM_SLOTS: [&str; 3] = ["Modrinth", "CurseForge", "MC百科"];
    let slots_gap = theme::SPACE_3;
    let slot_font = egui::FontId::proportional(theme::FONT_SMALL);
    let slots_total: f32 = PLATFORM_SLOTS
        .iter()
        .map(|label| {
            ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap((*label).to_owned(), slot_font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
            })
        })
        .sum::<f32>()
        + slots_gap * (PLATFORM_SLOTS.len() as f32 - 1.0);
    // 5. 表头：选中计数 + 批量操作共用一行。
    header(ui, app, palette, &visible);
    // 6. 行列表：自绘，行内有点击 / 复选框 / 开关三个热区。
    let mut clicks: Vec<(usize, bool)> = Vec::new(); // (可见下标, shift)
    let mut toggles: Vec<(String, bool)> = Vec::new();
    let list_viewport = ui.available_rect_before_wrap();
    let mut row_rects: Vec<ModsRowRect> = Vec::new();
    let mut toggle_rects: Vec<egui::Rect> = Vec::new();
    // Shift 按住拖选时，指针靠近列表底部就自动往下滚，越近越快。
    // 正数是往下滚，负数是往上滚。
    let mut auto_scroll = 0.0;
    if app.mods_paint.is_some()
        && let Some(pos) = ui.input(|input| input.pointer.interact_pos())
    {
        // 加速带大约一行卡片高；速度从 0 平滑起步，越靠近边缘越快，渐变不跳变。
        let zone = 56.0;
        let dt = ui.input(|input| input.stable_dt).clamp(0.001, 0.1);
        let speed = |t: f32| 25.0 * t.powf(1.5) * dt * 60.0;
        let top = list_viewport.top() + 4.0;
        let bottom = list_viewport.bottom() - 4.0;
        if pos.y > bottom - zone {
            let t = ((pos.y - (bottom - zone)) / zone).clamp(0.0, 1.0);
            auto_scroll = speed(t);
        } else if pos.y < top + zone {
            let t = ((top + zone - pos.y) / zone).clamp(0.0, 1.0);
            auto_scroll = -speed(t);
        }
    }
    egui::ScrollArea::vertical().show_viewport(ui, |ui, viewport| {
        if auto_scroll != 0.0 {
            // 正 Y 是内容下移（往上滚），往下滚列表要传负值；拖选时不加平滑动画。
            ui.scroll_with_delta_animation(
                egui::vec2(0.0, -auto_scroll),
                egui::style::ScrollAnimation::none(),
            );
        }
        // 行是自绘的卡片，行与行之间不留布局间距，列表是连续的一整块。
        ui.spacing_mut().item_spacing.y = 0.0;
        let total = visible.len();
        // 普通帧只画视口内的行；Shift 拖选期间退回全量绘制，
        // 保证 row_rects 覆盖整段范围、范围计算不会漏行。
        let (first, last) = if app.mods_paint.is_some() {
            (0, total)
        } else {
            // 范围算法和 `ScrollArea::show_rows` 一致：按行距换算首尾行，多画一行兜住视口边缘；
            // 内容比视口矮（或回弹越界）时收回到列表末尾，保证整屏都有行可画。
            let mut first = (viewport.min.y / MODS_ROW_STRIDE).floor().max(0.0) as usize;
            let mut last = ((viewport.max.y / MODS_ROW_STRIDE).ceil() as usize) + 1;
            if last > total {
                let drawn = last.saturating_sub(first);
                last = total;
                first = total.saturating_sub(drawn);
            }
            (first, last)
        };
        // 内容总高按全部行撑开，滚动条才反映整个列表；再把视口上方的高度垫掉。
        ui.set_height(MODS_ROW_STRIDE * total as f32);
        ui.add_space(first as f32 * MODS_ROW_STRIDE);
        // 让每行的自动 id 和全量绘制时一致，点击/悬停状态不随滚动抖动。
        ui.skip_ahead_auto_ids(first);
        let width = ui.available_width();
        // 只遍历视口对应的那一段行（虚拟化），`index` 是完整可见列表里的下标。
        for (index, row) in visible.iter().enumerate().take(last).skip(first) {
            let selected = app.mods_selected.contains(&row.key);
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(width, MODS_ROW_HEIGHT), egui::Sense::click());
            row_rects.push((index, row.key.clone(), rect));
            let hovered = response.hovered();
            if ui.is_rect_visible(rect) {
                let fill = if selected {
                    theme::selection_bg(palette)
                } else if hovered {
                    theme::hover_bg(palette, palette.elevated)
                } else {
                    palette.elevated
                };
                ui.painter()
                    .rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_CARD), fill);
                ui.painter().rect_stroke(
                    rect,
                    egui::CornerRadius::same(theme::RADIUS_CARD),
                    egui::Stroke::new(1.0, palette.border),
                    egui::StrokeKind::Inside,
                );
                if selected {
                    let bar = egui::Rect::from_min_max(
                        rect.min,
                        egui::pos2(rect.min.x + 3.0, rect.max.y),
                    );
                    ui.painter()
                        .rect_filled(bar, egui::CornerRadius::same(2), palette.accent);
                }
                if hovered {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }

                // 图标。选中状态靠整行高亮 + 左侧竖条，不再画复选框。
                let mut left = rect.min.x + theme::SPACE_3;
                const ICON: f32 = 32.0;
                let icon_rect = egui::Rect::from_min_size(
                    egui::pos2(left, rect.center().y - ICON / 2.0),
                    egui::vec2(ICON, ICON),
                );
                match &row.icon {
                    Some(icon) => {
                        let mut shape = egui::epaint::RectShape::filled(
                            icon_rect,
                            egui::CornerRadius::same(6),
                            egui::Color32::WHITE,
                        );
                        shape.brush = Some(std::sync::Arc::new(egui::epaint::Brush {
                            fill_texture_id: icon.id(),
                            uv: egui::Rect::from_min_max(
                                egui::pos2(0.0, 0.0),
                                egui::pos2(1.0, 1.0),
                            ),
                        }));
                        ui.painter().add(shape);
                    }
                    None => {
                        ui.painter().rect_filled(
                            icon_rect,
                            egui::CornerRadius::same(6),
                            palette.panel,
                        );
                    }
                }
                left += ICON + theme::SPACE_3;

                // 右侧开关 + 状态文字，文字和开关从右往左排。
                let toggle_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.max.x - theme::SPACE_3 - 20.0, rect.center().y),
                    egui::vec2(40.0, 22.0),
                );
                let toggle = ui.interact(
                    toggle_rect,
                    ui.scope_id().with(("mod_toggle", &row.key)),
                    egui::Sense::click(),
                );
                toggle_rects.push(toggle_rect);
                if toggle.clicked() {
                    toggles.push((row.key.clone(), !row.enabled));
                }
                let t = ui.ctx().animate_bool_responsive(toggle.id, row.enabled);
                ui.painter().rect_filled(
                    toggle_rect,
                    egui::CornerRadius::same(11),
                    theme::blend(palette.border, palette.accent, t),
                );
                let knob_x = egui::lerp(
                    (toggle_rect.left() + 11.0)..=(toggle_rect.right() - 11.0),
                    t,
                );
                ui.painter().circle_filled(
                    egui::pos2(knob_x, toggle_rect.center().y),
                    9.0,
                    egui::Color32::WHITE,
                );
                if toggle.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                // 卡片上不写「启用/禁用」，状态只看右侧开关。
                let status_right = toggle_rect.left() - theme::SPACE_2;

                // 标题 + 副标题：副标题按列对齐（版本 / mod id / 平台）。
                let text_left = left;
                let title_color = if row.enabled {
                    palette.text
                } else {
                    palette.text_dim
                };
                let subtitle_font = egui::FontId::proportional(theme::FONT_SMALL);
                let column_gap = theme::SPACE_4;
                let version_x = text_left;
                let links_x = version_x + version_width + column_gap;
                let available = (status_right - theme::SPACE_4) - text_left;
                let title_font = egui::FontId::proportional(theme::FONT_BODY);
                // 有中文主标题时，英文原名用灰色小字跟在后面（没有就不占位置）。
                let english_font = egui::FontId::proportional(theme::FONT_SMALL);
                let english = row.english.clone().filter(|name| !name.is_empty());
                let english_reserve = english
                    .as_ref()
                    .map(|name| {
                        let width = ui
                            .painter()
                            .layout_no_wrap(name.clone(), english_font.clone(), palette.text_dim)
                            .size()
                            .x
                            + theme::SPACE_2;
                        width.min(available * 0.5)
                    })
                    .unwrap_or(0.0);
                let title_text = ellipsize(
                    ui,
                    &row.title,
                    title_font.clone(),
                    (available - english_reserve).max(40.0),
                );
                let title_galley = ui
                    .painter()
                    .layout_no_wrap(title_text, title_font, title_color);
                let text_clip = egui::Rect::from_min_max(
                    egui::pos2(text_left, rect.top()),
                    egui::pos2(status_right, rect.bottom()),
                );
                let title_y = rect.center().y - 20.0;
                ui.painter().with_clip_rect(text_clip).galley(
                    egui::pos2(text_left, title_y),
                    title_galley.clone(),
                    title_color,
                );
                if let Some(english) = english {
                    let english_x = text_left + title_galley.size().x + theme::SPACE_2;
                    let english_avail = (status_right - english_x).max(0.0);
                    let english_text = ellipsize(ui, &english, english_font.clone(), english_avail);
                    let english_galley =
                        ui.painter()
                            .layout_no_wrap(english_text, english_font, palette.text_dim);
                    let english_y =
                        title_y + (title_galley.size().y - english_galley.size().y) / 2.0;
                    ui.painter().with_clip_rect(text_clip).galley(
                        egui::pos2(english_x, english_y),
                        english_galley,
                        palette.text_dim,
                    );
                }
                let subtitle_top = rect.center().y + 2.0;
                let mut link_hovered = false;
                let columns = [(version_x, version_width, row.version.as_deref())];
                for (column_index, (column_x, column_max, text)) in columns.into_iter().enumerate()
                {
                    let Some(text) = text else {
                        continue;
                    };
                    let shown = ellipsize(ui, text, subtitle_font.clone(), column_max);
                    let truncated = shown.len() != text.len();
                    let galley =
                        ui.painter()
                            .layout_no_wrap(shown, subtitle_font.clone(), palette.text_dim);
                    if column_x + galley.size().x > status_right {
                        continue;
                    }
                    let cell_rect = egui::Rect::from_min_size(
                        egui::pos2(column_x, subtitle_top),
                        galley.size(),
                    );
                    ui.painter().galley(cell_rect.min, galley, palette.text_dim);
                    if truncated {
                        let cell = ui.interact(
                            cell_rect,
                            ui.scope_id().with(("mod_column", &row.key, column_index)),
                            egui::Sense::hover(),
                        );
                        cell.on_hover_text(text);
                    }
                }
                // 平台列：整块靠右，块内从左开头；没有的平台不留空槽，后面的往前顶。
                let mut slot_x = (status_right - slots_total).max(links_x);
                for (slot_index, label) in PLATFORM_SLOTS.iter().enumerate() {
                    let Some(link) = row.links.iter().find(|link| link.text == *label) else {
                        continue;
                    };
                    let galley = ui.painter().layout_no_wrap(
                        link.text.clone(),
                        subtitle_font.clone(),
                        palette.text_dim,
                    );
                    if slot_x + galley.size().x > status_right {
                        break;
                    }
                    let link_rect =
                        egui::Rect::from_min_size(egui::pos2(slot_x, subtitle_top), galley.size());
                    match &link.url {
                        Some(url) => {
                            let response_link = ui.interact(
                                link_rect,
                                ui.scope_id().with(("mod_platform", &row.key, slot_index)),
                                egui::Sense::click(),
                            );
                            let hovered = response_link.hovered();
                            let color = if hovered {
                                palette.accent
                            } else {
                                palette.text_dim
                            };
                            ui.painter().galley(link_rect.min, galley, color);
                            if hovered {
                                ui.painter().line_segment(
                                    [
                                        egui::pos2(link_rect.left(), link_rect.bottom() - 1.0),
                                        egui::pos2(link_rect.right(), link_rect.bottom() - 1.0),
                                    ],
                                    egui::Stroke::new(1.0, palette.accent),
                                );
                                link_hovered = true;
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if response_link.clicked() {
                                open_url(url);
                                link_hovered = true;
                            }
                        }
                        None => {
                            ui.painter().galley(link_rect.min, galley, palette.text_dim);
                        }
                    }
                    slot_x = link_rect.right() + slots_gap;
                }
                // 普通点击留给之后的详情页；Shift+点击切换选中；范围选择用框选。
                if response.clicked() && !toggle.hovered() && !link_hovered {
                    let shift = ui.input(|input| input.modifiers.shift);
                    clicks.push((index, shift));
                }
            }
            ui.add_space(theme::SPACE_1);
        }
    });

    // 7. Shift+按住拖动：起点到当前指针所在行一律选中；没拖动就退化成切换单击的那一行。
    {
        let pointer = ui.input(|input| input.pointer.clone());
        let shift = ui.input(|input| input.modifiers.shift);
        if pointer.primary_pressed()
            && shift
            && !app.confirm_mods_delete
            && let Some(pos) = pointer.interact_pos()
        {
            let on_toggle = toggle_rects.iter().any(|rect| rect.contains(pos));
            if list_viewport.contains(pos)
                && !on_toggle
                && let Some((hit, key)) = row_rects
                    .iter()
                    .find(|(_, _, rect)| rect.contains(pos))
                    .map(|(index, key, _)| (*index, key.clone()))
            {
                let select = !app.mods_selected.contains(&key);
                app.mods_paint = Some(ModsPaint {
                    start: hit,
                    select,
                    baseline: app.mods_selected.clone(),
                });
                // 响应从按下这一下开始：点击即时切换，拖出去再按同一模式扩展范围。
                apply_mods_paint(app, &row_rects, hit);
            }
        }
        if app.mods_paint.is_some() {
            if !shift || pointer.primary_released() || !pointer.primary_down() {
                app.mods_paint = None;
            } else if let Some(pos) = pointer.interact_pos() {
                // 指针落在行间空隙时按最近的一行算，保证范围连续、不会跳到最后。
                // row_rects 在虚拟化帧里只含可视行，终点要取行自己的完整列表下标。
                let end = row_rects
                    .iter()
                    .find(|(_, _, rect)| pos.y <= rect.bottom())
                    .map_or(visible.len().saturating_sub(1), |(index, _, _)| *index);
                apply_mods_paint(app, &row_rects, end);
            }
        }
    }

    // 8. 回放这一帧的交互。
    for (key, enabled) in toggles {
        app.set_mods_enabled(&[key], enabled);
    }
    for (index, shift) in clicks {
        app.mods_anchor = Some(index);
        // 普通单击：清掉多选，只留这一项；Shift+单击的切换已经在按下的画选逻辑里做过。
        if !shift && let Some(row) = visible.get(index) {
            app.mods_selected.clear();
            app.mods_selected.insert(row.key.clone());
        }
    }
}

/// 一个页签：和筛选胶囊一样的气泡样式，选中时 accent 描字 + 浅底。
pub(super) fn tab_button(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    label: &str,
    selected: bool,
) -> egui::Response {
    let text_width = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(
                label.to_owned(),
                egui::FontId::proportional(theme::FONT_BODY),
                palette.text,
            )
            .size()
            .x
    });
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(
            text_width + 2.0 * theme::SPACE_4,
            theme::CONTROL_HEIGHT_EMPHASIS,
        ),
        egui::Sense::click(),
    );
    if ui.is_rect_visible(rect) {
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
            label,
            egui::FontId::proportional(theme::FONT_BODY),
            text_color,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一行；只填归组/筛选用得到的字段，其余留空。
    fn row(name: &str, mod_id: Option<&str>) -> ModRow {
        ModRow {
            key: name.to_owned(),
            name: name.to_owned(),
            enabled: true,
            title: name.trim_end_matches(".jar").to_owned(),
            english: None,
            subtitle: String::new(),
            version: None,
            mod_id: mod_id.map(str::to_owned),
            project_id: None,
            source_platform: None,
            project_key: None,
            links: Vec::new(),
            icon: None,
        }
    }

    fn with_platform(mut row: ModRow, project: &str, platform: &str) -> ModRow {
        row.project_id = Some(project.to_owned());
        row.source_platform = Some(platform.to_owned());
        row
    }

    #[test]
    fn same_mod_id_groups_as_duplicate() {
        // 同一个 mod id 装了两份（更新时旧文件没删）——必须归成一组。
        let rows = vec![
            row("jei-1.21-19.2.0.jar", Some("jei")),
            row("sodium-0.6.jar", Some("sodium")),
            row("jei-1.21-19.2.20.jar", Some("jei")),
        ];
        let groups = duplicate_groups(&rows);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], vec![0, 2]);
    }

    #[test]
    fn disabled_files_are_not_duplicates() {
        // 禁用文件不会被游戏加载，留着不算冲突。
        let mut disabled = row("jei-old.jar", Some("jei"));
        disabled.enabled = false;
        let rows = vec![row("jei-new.jar", Some("jei")), disabled];
        assert!(
            duplicate_groups(&rows).is_empty(),
            "只有一个启用文件时不该成组"
        );
    }

    #[test]
    fn same_platform_versions_are_not_cross_platform_duplicates() {
        // 同一平台的两个版本（旧版没删）不算「跨平台撞车」。
        let rows = vec![
            with_platform(row("sodium-0.6.13.jar", None), "AANobbMI", "modrinth"),
            with_platform(row("sodium-0.6.12.jar", None), "AANobbMI", "modrinth"),
        ];
        assert!(duplicate_groups(&rows).is_empty());
    }

    #[test]
    fn two_platforms_with_same_mod_name_group_together() {
        // 同一模组从 Modrinth 和 CurseForge 各装一份：项目 id 完全不同，
        // 只能靠归一化文件名认出来——这两份会互相冲突。
        let rows = vec![
            with_platform(row("sodium-0.6.13.jar", None), "AANobbMI", "modrinth"),
            with_platform(row("sodium-0.6.12.jar", None), "394468", "curseforge"),
        ];
        let groups = duplicate_groups(&rows);
        assert_eq!(groups.len(), 1, "跨平台同名应当归成一组");
        assert_eq!(groups[0], vec![0, 1]);
    }

    #[test]
    fn cross_platform_group_does_not_swallow_seen_rows() {
        // 已经在 mod-id 组里的行不能再被跨平台组重复收录。
        let rows = vec![
            with_platform(row("sodium-a.jar", Some("sodium")), "AANobbMI", "modrinth"),
            with_platform(row("sodium-b.jar", Some("sodium")), "394468", "curseforge"),
        ];
        let groups = duplicate_groups(&rows);
        let total: usize = groups.iter().map(|g| g.len()).sum();
        assert_eq!(total, 2, "两行各归属一次，不应重复收录");
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn filter_and_search_narrow_visible_rows() {
        let mut disabled = row("iris.jar", None);
        disabled.enabled = false;
        let rows = vec![row("sodium.jar", None), row("iris.jar", None), disabled];

        // 筛选：只看启用 / 只看禁用 / 全部。
        assert_eq!(visible_rows(&rows, ModsFilter::All, "").len(), 3);
        assert_eq!(visible_rows(&rows, ModsFilter::Enabled, "").len(), 2);
        let only_disabled = visible_rows(&rows, ModsFilter::Disabled, "");
        assert_eq!(only_disabled.len(), 1);
        assert_eq!(only_disabled[0].name, "iris.jar");

        // 搜索：大小写不敏感，能匹配文件名。
        assert_eq!(visible_rows(&rows, ModsFilter::All, "SODIUM").len(), 1);
        // 搜索与筛选叠加。
        assert_eq!(visible_rows(&rows, ModsFilter::Disabled, "sodium").len(), 0);
        // 空串与纯空白都等于不过滤。
        assert_eq!(visible_rows(&rows, ModsFilter::All, "   ").len(), 3);
    }

    #[test]
    fn search_matches_english_name_and_subtitle() {
        let mut with_english = row("模组.jar", None);
        with_english.title = "钠".to_owned();
        with_english.english = Some("Sodium".to_owned());
        let mut with_subtitle = row("other.jar", None);
        with_subtitle.subtitle = "Fabric API".to_owned();
        let rows = vec![with_english, with_subtitle];

        assert_eq!(visible_rows(&rows, ModsFilter::All, "sodium").len(), 1);
        assert_eq!(visible_rows(&rows, ModsFilter::All, "fabric").len(), 1);
    }
}
