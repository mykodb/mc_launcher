//! 实例详情：概览（内容入口）/ 设置（启动参数）。
//!
//! 入口在首页卡片上；进来之后 `← 实例` 回列表，不占左侧导航。

use eframe::egui;

use std::collections::HashSet;

use crate::core::instance::{self, Instance};
use crate::gui::app::{GuiApp, Page};
use crate::gui::components::{
    self, CONTROL_WIDTH, field_label, menu_item, setting_row, source_pill,
};
use crate::gui::theme;

/// 概览里的五个内容入口。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Mods,
    Saves,
    Shaderpacks,
    Resourcepacks,
    Schematics,
}

impl ContentKind {
    pub const ALL: [Self; 5] = [
        Self::Mods,
        Self::Saves,
        Self::Shaderpacks,
        Self::Resourcepacks,
        Self::Schematics,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mods => "模组",
            Self::Saves => "地图",
            Self::Shaderpacks => "光影",
            Self::Resourcepacks => "资源包",
            Self::Schematics => "投影",
        }
    }

    pub fn dir(self) -> &'static str {
        match self {
            Self::Mods => "mods",
            Self::Saves => "saves",
            Self::Shaderpacks => "shaderpacks",
            Self::Resourcepacks => "resourcepacks",
            Self::Schematics => "schematics",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Mods => "▣",
            Self::Saves => "▥",
            Self::Shaderpacks => "◑",
            Self::Resourcepacks => "▨",
            Self::Schematics => "◇",
        }
    }

    /// 只数这些后缀；空数组表示都数。
    pub fn exts(self) -> &'static [&'static str] {
        match self {
            Self::Mods => &[".jar", ".zip", ".jar.disabled", ".zip.disabled"],
            Self::Shaderpacks | Self::Resourcepacks => {
                &[".zip", ".jar", ".zip.disabled", ".jar.disabled"]
            }
            Self::Schematics => &[".litematic", ".schematic", ".nbt", ".schem"],
            Self::Saves => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailTab {
    /// 实例首页：入口列表（概览 / 模组 / 地图 / …）。
    #[default]
    List,
    /// 二级页：设置。
    Settings,
}

/// 模组页的两个页签：本机文件管理和在线市场分开放。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum ModsTab {
    /// 已装在本地的模组（默认页）。
    #[default]
    Installed,
    /// 下载市场。
    Download,
}

/// 已安装模组的状态筛选。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum ModsFilter {
    /// 全部（默认）。
    #[default]
    All,
    /// 只看启用中。
    Enabled,
    /// 只看已禁用。
    Disabled,
}

impl ModsFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Enabled, Self::Disabled];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Enabled => "启用",
            Self::Disabled => "禁用",
        }
    }

    /// 这一行能不能通过筛选。
    fn accepts(self, row: &ModRow) -> bool {
        match self {
            Self::All => true,
            Self::Enabled => row.enabled,
            Self::Disabled => !row.enabled,
        }
    }
}

/// 内存的三种模式。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryMode {
    /// 不传 -Xmx/-Xms，交给 JVM 默认。
    Unset,
    /// 用全局配置的内存（默认）。
    #[default]
    Auto,
    /// 手动指定最小/最大。
    Manual,
}

impl MemoryMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unset => "不指定分配",
            Self::Auto => "自动",
            Self::Manual => "手动",
        }
    }
}

/// 设置表单的缓冲：每个字段一个「实例覆盖」开关，false = 继承全局。
#[derive(Default)]
pub struct DetailEdit {
    pub memory_on: bool,
    pub memory_mode: MemoryMode,
    pub memory_min: u32,
    pub memory_max: u32,
    pub java_path_on: bool,
    pub java_path: String,
    pub java_major_on: bool,
    pub java_major: u32,
    pub game_args_on: bool,
    pub game_args: String,
    pub resolution_on: bool,
    pub width: u32,
    pub height: u32,
    pub fullscreen_on: bool,
    pub fullscreen: bool,
    pub wrapper_on: bool,
    pub wrapper: String,
    pub jvm_on: bool,
    pub jvm: String,
    pub env_on: bool,
    pub env: String,
}

impl DetailEdit {
    pub fn from_instance(instance: &Instance, config: &crate::core::config::Config) -> Self {
        let memory_auto = instance.memory_auto == Some(true);
        let memory_mode = if memory_auto {
            MemoryMode::Auto
        } else {
            match instance.memory_mb {
                Some(0) => MemoryMode::Unset,
                Some(_) => MemoryMode::Manual,
                None => MemoryMode::Auto,
            }
        };
        Self {
            memory_on: memory_auto || instance.memory_mb.is_some(),
            memory_mode,
            memory_min: instance
                .memory_min_mb
                .unwrap_or_else(|| config.memory_min().unwrap_or(1024)),
            memory_max: instance
                .memory_mb
                .filter(|mb| *mb > 0)
                .unwrap_or_else(|| config.memory_max().unwrap_or(4096)),
            java_path_on: instance.java_path.is_some(),
            java_path: instance
                .java_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            java_major_on: instance.java_major.is_some(),
            java_major: instance.java_major.unwrap_or(0),
            game_args_on: instance.extra_game_args.is_some(),
            game_args: instance
                .extra_game_args
                .as_ref()
                .map(|v| v.join(" "))
                .unwrap_or_default(),
            resolution_on: instance.width.is_some() || instance.height.is_some(),
            width: instance.width.unwrap_or(1280),
            height: instance.height.unwrap_or(720),
            fullscreen_on: instance.fullscreen.is_some(),
            fullscreen: instance.fullscreen.unwrap_or(false),
            wrapper_on: instance.wrapper.is_some(),
            wrapper: instance
                .wrapper
                .as_ref()
                .map(|v| v.join(" "))
                .unwrap_or_default(),
            jvm_on: instance.extra_jvm_args.is_some(),
            jvm: instance
                .extra_jvm_args
                .as_ref()
                .map(|v| v.join(" "))
                .unwrap_or_default(),
            env_on: instance.env.is_some(),
            env: instance
                .env
                .as_ref()
                .map(|v| v.join(" "))
                .unwrap_or_default(),
        }
    }

    /// 「显示」这一行的开关：分辨率或全屏任一被覆盖，就算打开。
    pub fn display_on(&self) -> bool {
        self.resolution_on || self.fullscreen_on
    }

    /// 勾了「覆盖」才写值；没勾的一律 `Some(None)` 清回继承。
    pub fn to_edits(&self) -> instance::Edits {
        let display_on = self.display_on();
        let words = |text: &str| text.split_whitespace().map(str::to_owned).collect();
        // 气泡关着 = 整行清回继承；打开时再按下面的档位写具体值。
        let (auto, min, max) = if !self.memory_on {
            (None, None, None)
        } else {
            match self.memory_mode {
                // 实例显式选「自动分配」：core 会按本实例的加载器情况现算。
                MemoryMode::Auto => (Some(true), None, None),
                // 0 是 core 里「不设置」的哨兵。
                MemoryMode::Unset => (None, None, Some(0)),
                MemoryMode::Manual => (None, Some(self.memory_min), Some(self.memory_max)),
            }
        };
        instance::Edits {
            memory_auto: Some(auto),
            memory_mb: Some(max),
            memory_min_mb: Some(min),
            // 开关开着但没指定具体 JRE = 显式选了「自动选择」：写空路径当哨兵，
            // 这样重开页面开关仍然是打开的；关掉开关才真正清回继承。
            java_path: Some(
                self.java_path_on
                    .then(|| std::path::PathBuf::from(self.java_path.trim())),
            ),
            java_major: Some(
                self.java_major_on
                    .then_some(self.java_major)
                    .filter(|m| *m > 0),
            ),
            extra_game_args: Some(
                self.game_args_on
                    .then(|| words(&self.game_args))
                    .filter(|args: &Vec<String>| !args.is_empty()),
            ),
            // 显示是一个整体：开就同时写分辨率+全屏，关就一起清掉。
            width: Some(display_on.then_some(self.width)),
            height: Some(display_on.then_some(self.height)),
            fullscreen: Some(display_on.then_some(self.fullscreen)),
            wrapper: Some(
                self.wrapper_on
                    .then(|| words(&self.wrapper))
                    .filter(|args: &Vec<String>| !args.is_empty()),
            ),
            env: Some(
                self.env_on
                    .then(|| words(&self.env))
                    .filter(|entries: &Vec<String>| !entries.is_empty()),
            ),
            extra_jvm_args: Some(
                self.jvm_on
                    .then(|| words(&self.jvm))
                    .filter(|args: &Vec<String>| !args.is_empty()),
            ),
            ..instance::Edits::default()
        }
    }
}

pub fn show(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    let Some(instance) = app.detail.clone() else {
        app.page = Page::Home;
        return;
    };

    // 二级页的标题（模组 / 地图 / 设置 …）直接跟实例名同一行，不再单独占一行。
    let section = match app.detail_content {
        Some(kind) => Some(kind.label()),
        None => match app.detail_tab {
            DetailTab::Settings => Some("设置"),
            DetailTab::List => None,
        },
    };

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SPACE_2;
        // 二级页时标题就是面包屑：点名字或分类名都回到实例首页。
        let on_section = section.is_some();
        let name = ui.add(
            egui::Label::new(
                egui::RichText::new(&instance.name)
                    .size(theme::FONT_DISPLAY)
                    .strong()
                    .color(palette.text),
            )
            .sense(egui::Sense::click()),
        );
        let mut back = name.clicked();
        if on_section {
            let section_response = ui.add(
                egui::Label::new(
                    egui::RichText::new(section.expect("section"))
                        .size(theme::FONT_DISPLAY)
                        .color(palette.text_dim),
                )
                .sense(egui::Sense::click()),
            );
            if section_response.hovered() || name.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            back |= section_response.clicked();
        }
        if back && on_section {
            app.detail_tab = DetailTab::List;
            app.detail_content = None;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::primary_button_wide(ui, palette, "启动", 0.2).clicked() {
                app.launch(&instance.name);
            }
            // 只有一个「目录」：在哪个子级就打开哪个的目录，实例首页打开实例目录。
            if theme::secondary_button(ui, palette, "目录").clicked() {
                let mut dir = instance.dir(&app.paths);
                if let Some(kind) = app.detail_content {
                    dir = dir.join(kind.dir());
                }
                // 分类目录可能还没建（实例从没装过模组），先建出来再打开。
                match std::fs::create_dir_all(&dir) {
                    Ok(()) => {
                        if let Err(err) = opener::open(&dir) {
                            app.notify(format!("打不开目录：{err}"));
                        }
                    }
                    Err(err) => app.notify(format!("建不了目录 {}：{err}", dir.display())),
                }
            }
            // 设置只在实例首页出现，子页（模组/地图/…）不重复放它。
            let on_home = app.detail_tab == DetailTab::List && app.detail_content.is_none();
            if on_home && theme::secondary_button(ui, palette, "设置").clicked() {
                app.detail_tab = DetailTab::Settings;
                app.detail_content = None;
            }
        });
    });
    ui.add_space(theme::SPACE_1);
    let loader = match instance.loader {
        instance::LoaderKind::None => "原版".to_owned(),
        kind => format!(
            "{} {}",
            kind.label(),
            instance.loader_version.clone().unwrap_or_default()
        ),
    };
    ui.label(
        egui::RichText::new(format!("{} · {}", instance.version, loader))
            .size(theme::FONT_SMALL)
            .color(palette.text_dim),
    );
    ui.add_space(theme::SPACE_4);

    if let Some(kind) = app.detail_content {
        if kind == ContentKind::Mods {
            mods_page(app, ui, &instance);
        } else {
            content_list(app, ui, &instance, kind);
        }
        return;
    }

    match app.detail_tab {
        DetailTab::List => section_list(app, ui, &instance),
        DetailTab::Settings => settings(app, ui, &instance),
    }
}

/// 实例首页：一张入口列表，各个内容分类在同一级。
fn section_list(app: &mut GuiApp, ui: &mut egui::Ui, instance: &Instance) {
    let palette = app.palette;
    let dir = instance.dir(&app.paths);
    let mut open_content = None;

    for kind in ContentKind::ALL {
        let count = count_entries(&dir.join(kind.dir()), kind);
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
fn section_row(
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

/// 模组页：已安装 / 下载 两个页签；从实例首页进来默认停在「已安装」。
fn mods_page(app: &mut GuiApp, ui: &mut egui::Ui, instance: &Instance) {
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

/// Shift 按住拖拽：按下那张卡的状态决定模式（已选=取消，未选=选中），
/// 按下即作用于该卡；拖出去后整段按同一模式设置，段外恢复按下前的快照。
pub struct ModsPaint {
    pub start: usize,
    pub select: bool,
    pub baseline: HashSet<String>,
}

/// 已安装模组的一行：从 `modscan` 快照出来，避免画画的时候还借 `app.scan`。
struct ModRow {
    key: String,
    name: String,
    enabled: bool,
    title: String,
    subtitle: String,
    /// 版本号（可能缺）。
    version: Option<String>,
    /// mod id（可能缺）。
    mod_id: Option<String>,
    /// 文件大小，总是有。
    size: String,
    /// 平台名，排在最后一列；带 `url` 的可点击。
    links: Vec<RowPart>,
    icon: Option<egui::TextureHandle>,
}

/// 副标题里的一段。
struct RowPart {
    text: String,
    url: Option<String>,
}

/// 用系统浏览器打开一个地址。
fn open_url(url: &str) {
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// 平台键 → 展示名。
fn platform_label(platform: &str) -> &'static str {
    if platform == "modrinth" {
        "Modrinth"
    } else {
        "CurseForge"
    }
}

/// 把文字截到 `max` 宽以内，末尾补省略号；用于行里的单行标题。
fn ellipsize(ui: &egui::Ui, text: &str, font: egui::FontId, max: f32) -> String {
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

/// 已安装页：工具栏（搜索 / 筛选 / 计数 / 刷新）+ 批量条 + 行列表。
/// Shift 拖拽预览：起点到 end 这一段按模式设置，段外恢复按下前的快照。
fn apply_mods_paint(app: &mut GuiApp, row_rects: &[(String, egui::Rect)], end: usize) {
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
    for (key, _) in &row_rects[from..=to.min(row_rects.len() - 1)] {
        if select {
            selected.insert(key.clone());
        } else {
            selected.remove(key);
        }
    }
    app.mods_selected = selected;
}

fn installed_mods_page(app: &mut GuiApp, ui: &mut egui::Ui) {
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
                    .map(|(_, name, _)| name.clone())
                    .unwrap_or_else(|| entry.name.clone());
                let mut links: Vec<RowPart> = Vec::new();
                let mut version_text: Option<String> = None;
                let mut mod_id: Option<String> = None;
                if let Some((id, _, version)) = meta {
                    if !version.contains("${") {
                        version_text = Some(version.clone());
                    }
                    mod_id = Some(id.clone());
                }
                let size = super::format_size(entry.size);
                if let Some(identity) = source {
                    let key =
                        format!("{}:{}", identity.source, identity.project_id);
                    let installed = app.market_installed.get(&key);
                    links.push(RowPart {
                        text: platform_label(&identity.source).to_owned(),
                        url: installed
                            .and_then(|entry| entry.url.clone())
                            .or_else(|| {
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
                    subtitle,
                    version: version_text,
                    mod_id,
                    size,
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
    let enabled = rows.iter().filter(|row| row.enabled).count();
    let counts = format!("{} 项 · 启用 {enabled} · 禁用 {}", rows.len(), rows.len() - enabled);
    let right_width = measure(ui, &counts, small_font.clone())
        + gap
        + measure(ui, "刷新", small_font.clone())
        + 2.0 * ui.spacing().button_padding.x;
    let clear_width = if query.is_empty() {
        0.0
    } else {
        measure(ui, "清除", small_font.clone()) + 2.0 * ui.spacing().button_padding.x + gap
    };
    // 固定高度：切换筛选/出现「清除」时工具栏不上下跳。
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT_EMPHASIS),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let search_width = (ui.available_width()
                - chips_width
                - right_width
                - clear_width
                - 3.0 * gap)
                .max(160.0);
            ui.add_sized(
                [search_width, theme::CONTROL_HEIGHT],
                egui::TextEdit::singleline(&mut query).hint_text("搜索名称、id 或文件名"),
            );
            if !query.is_empty() && theme::text_button(ui, palette, "清除").clicked() {
                query.clear();
            }
            for filter in ModsFilter::ALL {
                if components::chip(ui, palette, filter.label(), app.mods_filter == filter) {
                    app.mods_filter = filter;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::text_button(ui, palette, "刷新").clicked() {
                    app.rescan_mods();
                }
                ui.label(
                    egui::RichText::new(&counts)
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
            });
        },
    );
    if query != app.content_filter {
        app.content_filter = query.clone();
    }

    // 4. 筛选 + 搜索：都只影响可见行，不动选择集合。
    let needle = app.content_filter.trim().to_lowercase();
    let visible: Vec<&ModRow> = rows
        .iter()
        .filter(|row| app.mods_filter.accepts(row))
        .filter(|row| {
            needle.is_empty()
                || row.title.to_lowercase().contains(&needle)
                || row.name.to_lowercase().contains(&needle)
                || row.subtitle.to_lowercase().contains(&needle)
        })
        .collect();
    if visible.is_empty() {
        theme::hint(ui, palette, "没有匹配的模组");
        return;
    }
    let visible_keys: HashSet<&str> = visible.iter().map(|row| row.key.as_str()).collect();

    // 副标题按列对齐：版本 / mod id / 大小 / 平台，宽度取当前可见行的最大值。
    let column_font = egui::FontId::proportional(theme::FONT_SMALL);
    let measure_text = |text: &str| -> f32 {
        ui.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(text.to_owned(), column_font.clone(), egui::Color32::WHITE)
                .size()
                .x
        })
    };
    // 每列留个上限：神人 mod 的 id 能长到没法看，超出的省略并悬停显示全文。
    const VERSION_COL_MAX: f32 = 142.0;
    const MOD_ID_COL_MAX: f32 = 220.0;
    const SIZE_COL_MAX: f32 = 80.0;
    let version_width = visible
        .iter()
        .filter_map(|row| row.version.as_deref())
        .map(measure_text)
        .fold(0.0_f32, f32::max)
        .min(VERSION_COL_MAX);
    let mod_id_width = visible
        .iter()
        .filter_map(|row| row.mod_id.as_deref())
        .map(measure_text)
        .fold(0.0_f32, f32::max)
        .min(MOD_ID_COL_MAX);
    let size_width = visible
        .iter()
        .map(|row| measure_text(&row.size))
        .fold(0.0_f32, f32::max)
        .min(SIZE_COL_MAX);

    // 5. 表头：选中计数 + 批量操作共用一行。
    let selected = app.mods_selected.len();
    let hidden = app
        .mods_selected
        .iter()
        .filter(|key| !visible_keys.contains(key.as_str()))
        .count();
    // 固定高度：选中/未选中、按钮出现与否都不改变这一行占位。
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT_EMPHASIS),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            // 空内容时 scope 的实际高度是 0，会让列表上下跳；强制占满这一行高度。
            ui.set_min_height(theme::CONTROL_HEIGHT_EMPHASIS);
            if selected > 0 {
                ui.add_space(theme::SPACE_3);
                let mut text = format!("已选 {selected} 项");
                if hidden > 0 {
                    text.push_str(&format!("（其中 {hidden} 项被筛选隐藏）"));
                }
                ui.label(
                    egui::RichText::new(text)
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
            }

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
        },
    );
    // 6. 行列表：自绘，行内有点击 / 复选框 / 开关三个热区。
    let mut clicks: Vec<(usize, bool)> = Vec::new(); // (可见下标, shift)
    let mut toggles: Vec<(String, bool)> = Vec::new();
    let list_viewport = ui.available_rect_before_wrap();
    let mut row_rects: Vec<(String, egui::Rect)> = Vec::new();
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
    egui::ScrollArea::vertical().show(ui, |ui| {
        if auto_scroll != 0.0 {
            // 正 Y 是内容下移（往上滚），往下滚列表要传负值；拖选时不加平滑动画。
            ui.scroll_with_delta_animation(
                egui::vec2(0.0, -auto_scroll),
                egui::style::ScrollAnimation::none(),
            );
        }
        // 行是自绘的卡片，行与行之间不留布局间距，列表是连续的一整块。
        ui.spacing_mut().item_spacing.y = 0.0;
        const ROW_HEIGHT: f32 = 52.0;
        let width = ui.available_width();
        for (index, row) in visible.iter().enumerate() {
            let selected = app.mods_selected.contains(&row.key);
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), egui::Sense::click());
            row_rects.push((row.key.clone(), rect));
            let hovered = response.hovered();
            if ui.is_rect_visible(rect) {
                let fill = if selected {
                    theme::selection_bg(palette)
                } else if hovered {
                    theme::hover_bg(palette, palette.elevated)
                } else {
                    palette.elevated
                };
                ui.painter().rect_filled(
                    rect,
                    egui::CornerRadius::same(theme::RADIUS_CARD),
                    fill,
                );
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

                // 标题 + 副标题：副标题按列对齐（版本 / mod id / 大小 / 平台）。
                let text_left = left;
                let title_color = if row.enabled {
                    palette.text
                } else {
                    palette.text_dim
                };
                let subtitle_font = egui::FontId::proportional(theme::FONT_SMALL);
                let column_gap = theme::SPACE_4;
                let version_x = text_left;
                let mod_id_x = version_x + version_width + column_gap;
                let size_x = mod_id_x + mod_id_width + column_gap;
                let links_x = size_x + size_width + column_gap;
                let available = (status_right - theme::SPACE_4) - text_left;
                let title_font = egui::FontId::proportional(theme::FONT_BODY);
                let title_text = ellipsize(ui, &row.title, title_font.clone(), available);
                let title_galley = ui.painter().layout_no_wrap(
                    title_text,
                    title_font,
                    title_color,
                );
                ui.painter().galley(
                    egui::pos2(text_left, rect.center().y - 20.0),
                    title_galley,
                    title_color,
                );
                let subtitle_top = rect.center().y + 2.0;
                let mut link_hovered = false;
                let columns = [
                    (version_x, version_width, row.version.as_deref()),
                    (mod_id_x, mod_id_width, row.mod_id.as_deref()),
                    (size_x, size_width, Some(row.size.as_str())),
                ];
                for (column_index, (column_x, column_max, text)) in columns.into_iter().enumerate() {
                    let Some(text) = text else {
                        continue;
                    };
                    let shown = ellipsize(ui, text, subtitle_font.clone(), column_max);
                    let truncated = shown.len() != text.len();
                    let galley = ui.painter().layout_no_wrap(
                        shown,
                        subtitle_font.clone(),
                        palette.text_dim,
                    );
                    if column_x + galley.size().x > status_right {
                        continue;
                    }
                    let cell_rect = egui::Rect::from_min_size(
                        egui::pos2(column_x, subtitle_top),
                        galley.size(),
                    );
                    ui.painter()
                        .galley(cell_rect.min, galley, palette.text_dim);
                    if truncated {
                        let cell = ui.interact(
                            cell_rect,
                            ui.scope_id().with(("mod_column", &row.key, column_index)),
                            egui::Sense::hover(),
                        );
                        cell.on_hover_text(text);
                    }
                }
                // 平台列：和上面的列同一行，链接之间用 · 分隔。
                let mut x = links_x;
                for (link_index, link) in row.links.iter().enumerate() {
                    if link_index > 0 {
                        let sep = ui.painter().layout_no_wrap(
                            " · ".to_owned(),
                            subtitle_font.clone(),
                            palette.text_dim,
                        );
                        let sep_width = sep.size().x;
                        if x + sep_width > status_right {
                            break;
                        }
                        ui.painter()
                            .galley(egui::pos2(x, subtitle_top), sep, palette.text_dim);
                        x += sep_width;
                    }
                    let galley = ui.painter().layout_no_wrap(
                        link.text.clone(),
                        subtitle_font.clone(),
                        palette.text_dim,
                    );
                    if x + galley.size().x > status_right {
                        break;
                    }
                    let link_rect =
                        egui::Rect::from_min_size(egui::pos2(x, subtitle_top), galley.size());
                    match &link.url {
                        Some(url) => {
                            let response_link = ui.interact(
                                link_rect,
                                ui.scope_id().with(("mod_platform", &row.key, link_index)),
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
                            ui.painter()
                                .galley(link_rect.min, galley, palette.text_dim);
                        }
                    }
                    x = link_rect.right();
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
                && let Some(start) = row_rects.iter().position(|(_, rect)| rect.contains(pos))
            {
                let key = row_rects[start].0.clone();
                let select = !app.mods_selected.contains(&key);
                app.mods_paint = Some(ModsPaint {
                    start,
                    select,
                    baseline: app.mods_selected.clone(),
                });
                // 响应从按下这一下开始：点击即时切换，拖出去再按同一模式扩展范围。
                apply_mods_paint(app, &row_rects, start);
            }
        }
        if app.mods_paint.is_some() {
            if !shift || pointer.primary_released() || !pointer.primary_down() {
                app.mods_paint = None;
            } else if let Some(pos) = pointer.interact_pos() {
                // 指针落在行间空隙时按最近的一行算，保证范围连续、不会跳到最后。
                let end = row_rects
                    .iter()
                    .position(|(_, rect)| pos.y <= rect.bottom())
                    .unwrap_or_else(|| row_rects.len().saturating_sub(1));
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
        if !shift
            && let Some(row) = visible.get(index)
        {
            app.mods_selected.clear();
            app.mods_selected.insert(row.key.clone());
        }
    }
}

/// 下载市场：按当前实例的版本和加载器找模组。市场还没接上，先占住位置。
/// 筛选面板里的分区标题。
fn filter_section(ui: &mut egui::Ui, palette: &theme::Palette, title: &str) {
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
fn filter_chip(ui: &mut egui::Ui, palette: &theme::Palette, text: &str, warn: bool) -> bool {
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
        (theme::blend(palette.elevated, palette.warn, 0.22), palette.warn)
    } else {
        (theme::blend(palette.elevated, palette.accent, 0.16), palette.accent)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_CARD), fill);
    painter.galley(
        egui::pos2(rect.left() + theme::SPACE_2, rect.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    response.clicked()
}


fn market_page(app: &mut GuiApp, ui: &mut egui::Ui, instance: &Instance) {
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
            let search_width = (ui.available_width()
                - sort_width
                - filter_width
                - 3.0 * theme::SPACE_2)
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
    let instance_loader = if matches!(
        instance.loader,
        crate::core::instance::LoaderKind::None
    ) {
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
                                            egui::TextEdit::singleline(
                                                &mut app.market.version_search,
                                            )
                                            .hint_text(effective.clone())
                                            .desired_width(theme::CONTROL_HEIGHT * 5.0),
                                        );
                                        let submitted = field.lost_focus()
                                            && ui.input(|input| {
                                                input.key_pressed(egui::Key::Enter)
                                            });
                                        if submitted {
                                            let typed =
                                                app.market.version_search.trim().to_owned();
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
                                    let query =
                                        app.market.version_search.trim().to_ascii_lowercase();
                                    if !query.is_empty() {
                                        let versions = app
                                            .market
                                            .versions_ready
                                            .clone()
                                            .unwrap_or_default();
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
                                                if ui
                                                    .selectable_label(selected, &version)
                                                    .clicked()
                                                {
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
                                            if components::chip(
                                                ui,
                                                palette,
                                                loader.label(),
                                                selected,
                                            ) {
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
                                                        app.market
                                                            .categories
                                                            .push(category.id.clone());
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
                    theme::hint(ui, palette, "没有找到匹配的模组，换个关键词或放宽筛选试试。");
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
                            let installed = app
                                .market_installed
                                .get(&crate::core::relations::project_key(
                                    item.platform,
                                    &item.project_id,
                                ));
                            // 两个按钮同宽：「安装」和灰色的「已安装」按更长的那个对齐。
                            let button_width = ui.fonts_mut(|fonts| {
                                fonts
                                    .layout_no_wrap(
                                        "已安装".to_owned(),
                                        egui::FontId::proportional(theme::FONT_BODY),
                                        palette.text,
                                    )
                                    .size()
                                    .x
                            }) + 2.0 * ui.spacing().button_padding.x;
                            if let Some(entry) = installed {
                                let button = egui::Button::new(
                                    egui::RichText::new("已安装")
                                        .size(theme::FONT_BODY)
                                        .color(palette.text_dim),
                                )
                                .fill(palette.elevated)
                                .stroke(egui::Stroke::new(1.0, palette.border))
                                .corner_radius(egui::CornerRadius::same(
                                    theme::RADIUS_BUTTON,
                                ))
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
                                .corner_radius(egui::CornerRadius::same(
                                    theme::RADIUS_BUTTON,
                                ))
                                .min_size(egui::vec2(button_width, theme::CONTROL_HEIGHT));
                                if ui.add(button).clicked() {
                                    clicked_install = Some(index);
                                }
                            }
                        });
                    });
                });
                inner.response.on_hover_cursor(egui::CursorIcon::PointingHand);
            }

            if let Some(item) = clicked_install.and_then(|index| items.get(index)) {
                app.open_market_install(item);
            }

            if app.market.has_more {
                ui.add_space(theme::SPACE_2);
                let more = if app.market.loading { "加载中…" } else { "加载更多" };
                if theme::secondary_button(ui, palette, more).clicked() && !app.market.loading {
                    app.load_more_market();
                }
            }
        });

}

/// 下载量之类的数字缩写：1234 → 1.2K，1234567 → 1.2M。
fn format_count(value: u64) -> String {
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

/// 一个页签：和筛选胶囊一样的气泡样式，选中时 accent 描字 + 浅底。
fn tab_button(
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
        egui::vec2(text_width + 2.0 * theme::SPACE_4, theme::CONTROL_HEIGHT_EMPHASIS),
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

fn content_list(app: &mut GuiApp, ui: &mut egui::Ui, _instance: &Instance, _kind: ContentKind) {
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
        if let Some((id, title, _)) = scan.meta.get(name)
            && (id.to_lowercase().contains(&needle) || title.to_lowercase().contains(&needle))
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
fn content_card(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    entry: &crate::gui::modscan::Entry,
    meta: Option<&(String, String, String)>,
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
        .map(|(_, name, _)| name.as_str())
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
        super::format_size(entry.size)
    };
    ui.painter().text(
        egui::pos2(rect.max.x - theme::SPACE_3, top),
        egui::Align2::RIGHT_TOP,
        &size_text,
        egui::FontId::proportional(theme::FONT_SMALL),
        palette.text_disabled,
    );

    let version = match meta {
        Some((_, _, version)) if version.contains("${") => String::new(),
        Some((_, _, version)) => version.clone(),
        None => String::new(),
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some((id, _, _)) = meta {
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

fn settings(app: &mut GuiApp, ui: &mut egui::Ui, _instance: &Instance) {
    let palette = app.palette;
    let memory_demand = if _instance.loader.is_none() {
        crate::core::config::MemoryDemand::Vanilla
    } else {
        crate::core::config::MemoryDemand::Modded
    };
    let (memory_global_min, memory_global_max) = app.config.resolve_memory(memory_demand);
    let memory_global_max = memory_global_max.unwrap_or(0);
    let auto_min = app.config.memory_min_for(memory_demand);
    let auto_max = app.config.memory_max_for(memory_demand).unwrap_or(0);
    let java_global = app.config.java_path.clone();
    let wrapper_global = app.config.wrapper.join(" ");
    let jvm_global = app.config.extra_jvm_args.join(" ");
    let env_global = app.config.env.join(" ");
    let game_global = app.config.extra_game_args.join(" ");
    let display_global = if app.config.width == 0 || app.config.height == 0 {
        "跟随系统".to_owned()
    } else if app.config.fullscreen {
        "全屏".to_owned()
    } else {
        format!("{} × {}", app.config.width, app.config.height)
    };
    let installs = app.java_installs.clone();
    let DetailEdit {
        memory_on,
        memory_mode,
        memory_min,
        memory_max,
        java_path_on,
        java_path,
        java_major_on,
        java_major,
        game_args_on,
        game_args,
        resolution_on,
        width,
        height,
        fullscreen_on,
        fullscreen,
        wrapper_on,
        wrapper,
        jvm_on,
        jvm,
        env_on,
        env,
    } = &mut app.detail_edit;

    let mut changed = false;

    components::section_nav(
        ui,
        palette,
        &["运行环境", "Minecraft 选项"],
        &mut app.instance_open,
        &mut app.instance_jump,
    );
    ui.add_space(theme::SPACE_4);

    components::section_anchor(ui, &mut app.instance_jump, 0);
    let mut open = app.instance_open[0];
    components::collapsible_card(ui, palette, "运行环境", &mut open, |ui| {
        // Java 版本：开关 = 用实例自己的 JRE；关掉 = 跟随全局（全局锁定「自动选择」）。
        let mut java_open = app.java_open;
        let current = match java_path.trim() {
            "" => "自动选择".to_owned(),
            path => installs
                .iter()
                .find(|install| install.home.display().to_string() == path)
                .map(|install| format!("Java {} · {}", install.major, install.version))
                .unwrap_or_else(|| format!("Java {major}", major = *java_major)),
        };
        let global_text = match &java_global {
            None => "自动选择".to_owned(),
            Some(path) => installs
                .iter()
                .find(|install| &install.home == path)
                .map(|install| format!("Java {} · {}", install.major, install.version))
                .unwrap_or_else(|| "自动选择".to_owned()),
        };
        let mut java_response: Option<egui::Response> = None;
        ui.horizontal(|ui| {
            // 开关只表示「允许这个实例覆盖全局」：选了和全局一样的值也不会被自动关掉。
            if source_pill(ui, palette, java_path_on) {
                if !*java_path_on {
                    java_open = false;
                }
                changed = true;
            }
            let override_java = *java_path_on;
            field_label(ui, palette, "Java 版本");
            if override_java {
                let response =
                    theme::selector_sized(ui, palette, &current, java_open, CONTROL_WIDTH);
                if response.clicked() {
                    java_open = !java_open;
                }
                java_response = Some(response);
            } else {
                ui.label(
                    egui::RichText::new(global_text)
                        .size(theme::FONT_BODY)
                        .color(palette.text_dim),
                );
            }
        });
        // 真下拉：浮在控件下面，点外面自动收起；「自动选择」= 跟随全局。
        if let Some(response) = java_response {
            let mut popup_open = java_open;
            let mut picked = false;
            egui::Popup::from_response(&response)
                .frame(egui::Frame::NONE)
                .open_bool(&mut popup_open)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .gap(4.0)
                .show(|ui| {
                    egui::Frame::new()
                        .fill(palette.elevated)
                        .stroke(egui::Stroke::new(1.0, palette.border))
                        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                        .inner_margin(egui::Margin::same(theme::SPACE_2 as i8))
                        .show(ui, |ui| {
                            ui.set_width(CONTROL_WIDTH - 2.0 * theme::SPACE_2);
                            let auto_selected = java_path.trim().is_empty();
                            if menu_item(ui, palette, "自动选择", auto_selected) && !auto_selected
                            {
                                java_path.clear();
                                *java_major = 0;
                                *java_major_on = false;
                                // 「自动选择」也是一次显式覆盖，开关保持打开。
                                *java_path_on = true;
                                picked = true;
                                changed = true;
                            }
                            for install in &installs {
                                let home = install.home.display().to_string();
                                let selected = java_path.trim() == home;
                                let text = format!("Java {} · {}", install.major, install.version);
                                if menu_item(ui, palette, &text, selected) {
                                    *java_major = install.major;
                                    *java_major_on = true;
                                    *java_path = home;
                                    *java_path_on = true;
                                    picked = true;
                                    changed = true;
                                }
                            }
                        });
                });
            java_open = popup_open && !picked;
        }
        app.java_open = java_open;

        // 内存：气泡关着 = 跟随全局；打开后自己选「自动 / 不指定分配 / 手动」。
        ui.horizontal(|ui| {
            if source_pill(ui, palette, memory_on) {
                if !*memory_on {
                    *memory_mode = MemoryMode::Auto;
                }
                changed = true;
            }
            field_label(ui, palette, "分配内存");
            if !*memory_on {
                // 跟随全局：把全局现在算出来的值直接摆出来。
                let text = match memory_global_min {
                    Some(min) => format!("{min} – {memory_global_max} MB"),
                    None => format!("{memory_global_max} MB"),
                };
                ui.label(
                    egui::RichText::new(text)
                        .size(theme::FONT_BODY)
                        .color(palette.text_dim),
                );
                return;
            }
            for mode in [MemoryMode::Unset, MemoryMode::Auto, MemoryMode::Manual] {
                let selected = *memory_mode == mode;
                if ui
                    .selectable_label(
                        selected,
                        egui::RichText::new(mode.label()).size(theme::FONT_SMALL),
                    )
                    .clicked()
                    && !selected
                {
                    *memory_mode = mode;
                    changed = true;
                }
            }
            match *memory_mode {
                // 实例自己的「自动」：按这个实例的加载器情况现算。
                MemoryMode::Auto => {
                    let text = match auto_min {
                        Some(min) => format!("{min} – {auto_max} MB"),
                        None => format!("{auto_max} MB"),
                    };
                    ui.label(
                        egui::RichText::new(text)
                            .size(theme::FONT_BODY)
                            .color(palette.text_dim),
                    );
                }
                MemoryMode::Unset => {}
                MemoryMode::Manual => {
                    ui.add_space(theme::SPACE_2);
                    changed |= ui
                        .add(
                            egui::DragValue::new(memory_min)
                                .range(256..=32768)
                                .suffix(" MB"),
                        )
                        .changed();
                    ui.label("–");
                    changed |= ui
                        .add(
                            egui::DragValue::new(memory_max)
                                .range(256..=32768)
                                .suffix(" MB"),
                        )
                        .changed();
                }
            }
        });
        ui.add_space(theme::SPACE_2);
        changed |= setting_row(
            ui,
            palette,
            "前置命令",
            &wrapper_global,
            wrapper_on,
            |ui| {
                ui.add(
                    egui::TextEdit::singleline(wrapper)
                        .hint_text("gamemoderun / mangohud")
                        .desired_width(CONTROL_WIDTH),
                )
                .changed()
            },
        );
        changed |= setting_row(ui, palette, "JVM 启动选项", &jvm_global, jvm_on, |ui| {
            ui.add(
                egui::TextEdit::singleline(jvm)
                    .hint_text("-XX:+UseG1GC")
                    .desired_width(CONTROL_WIDTH),
            )
            .changed()
        });
        changed |= setting_row(ui, palette, "环境变量", &env_global, env_on, |ui| {
            ui.add(
                egui::TextEdit::singleline(env)
                    .hint_text("JAVA_TOOL_OPTIONS=-Dfile.encoding=UTF-8")
                    .desired_width(CONTROL_WIDTH),
            )
            .changed()
        });
    });
    app.instance_open[0] = open;

    components::section_anchor(ui, &mut app.instance_jump, 1);
    let mut open = app.instance_open[1];
    components::collapsible_card(ui, palette, "Minecraft 选项", &mut open, |ui| {
        changed |= setting_row(
            ui,
            palette,
            "游戏参数",
            &game_global,
            game_args_on,
            |ui| {
                ui.add(
                    egui::TextEdit::singleline(game_args)
                        .hint_text("--width 1280 --height 720")
                        .desired_width(320.0),
                )
                .changed()
            },
        );
        // 显示：窗口/全屏 + 分辨率。全屏会覆盖分辨率，所以全屏时分辨率输入框置灰。
        ui.horizontal(|ui| {
            let mut on = *resolution_on || *fullscreen_on;
            if source_pill(ui, palette, &mut on) {
                *resolution_on = on;
                *fullscreen_on = on;
                changed = true;
            }
            field_label(ui, palette, "显示模式");
            if !on {
                ui.label(
                    egui::RichText::new(&display_global)
                        .size(theme::FONT_BODY)
                        .color(palette.text_dim),
                );
            }
            if on {
                for (mode, label) in [(false, "窗口化"), (true, "全屏")] {
                    let selected = *fullscreen == mode;
                    if ui
                        .selectable_label(
                            selected,
                            egui::RichText::new(label).size(theme::FONT_SMALL),
                        )
                        .clicked()
                        && !selected
                    {
                        *fullscreen = mode;
                        changed = true;
                    }
                }
                ui.add_space(theme::SPACE_2);
                let resolution_enabled = !*fullscreen;
                ui.add_enabled_ui(resolution_enabled, |ui| {
                    changed |= ui
                        .add(egui::DragValue::new(width).range(320..=7680))
                        .changed();
                    ui.label("×");
                    changed |= ui
                        .add(egui::DragValue::new(height).range(240..=4320))
                        .changed();
                });
                if std::env::var("MC_GUI_DEBUG_SAVE").is_ok() && changed {
                    eprintln!(
                        "changed display: w={} h={} fs={} on={}",
                        *width, *height, *fullscreen, on
                    );
                }
            }
        });
    });
    app.instance_open[1] = open;

    if changed {
        app.save_detail();
    }
    if let Some(error) = &app.detail_error {
        ui.add_space(theme::SPACE_2);
        ui.label(
            egui::RichText::new(error)
                .size(theme::FONT_SMALL)
                .color(palette.danger),
        );
    }
}

fn count_entries(dir: &std::path::Path, kind: ContentKind) -> usize {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_fields_become_none() {
        let edit = DetailEdit::default();
        let edits = edit.to_edits();
        assert_eq!(edits.memory_mb, Some(None));
        assert_eq!(edits.memory_min_mb, Some(None));
        assert_eq!(edits.java_path, Some(None));
        assert_eq!(edits.java_major, Some(None));
        assert_eq!(edits.extra_jvm_args, Some(None));
        assert_eq!(edits.width, Some(None));
        assert_eq!(edits.fullscreen, Some(None));
    }

    #[test]
    fn overrides_carry_their_values() {
        let edit = DetailEdit {
            memory_on: true,
            memory_mode: MemoryMode::Manual,
            memory_min: 4096,
            memory_max: 8192,
            jvm_on: true,
            jvm: "-XX:+UseG1GC  -Xss1M".to_owned(),
            resolution_on: true,
            width: 1920,
            height: 1080,
            fullscreen_on: true,
            fullscreen: true,
            ..DetailEdit::default()
        };
        let edits = edit.to_edits();
        assert_eq!(edits.memory_mb, Some(Some(8192)));
        assert_eq!(edits.memory_min_mb, Some(Some(4096)));
        assert_eq!(
            edits.extra_jvm_args,
            Some(Some(vec!["-XX:+UseG1GC".to_owned(), "-Xss1M".to_owned()]))
        );
        assert_eq!(edits.width, Some(Some(1920)));
        assert_eq!(edits.height, Some(Some(1080)));
        assert_eq!(edits.fullscreen, Some(Some(true)));
        // 没开覆盖的字段仍然是 None（继承）。
        assert_eq!(edits.java_path, Some(None));
    }

    #[test]
    fn java_path_and_major_travel_together() {
        let edit = DetailEdit {
            java_path_on: true,
            java_path: "/usr/lib/jvm/java-25-openjdk".to_owned(),
            java_major_on: true,
            java_major: 25,
            ..DetailEdit::default()
        };
        let edits = edit.to_edits();
        assert_eq!(
            edits.java_path,
            Some(Some(std::path::PathBuf::from(
                "/usr/lib/jvm/java-25-openjdk"
            )))
        );
        assert_eq!(edits.java_major, Some(Some(25)));
    }

    #[test]
    fn auto_memory_marks_the_instance_for_the_strategy() {
        let edit = DetailEdit {
            memory_on: true,
            memory_mode: MemoryMode::Auto,
            ..DetailEdit::default()
        };
        assert_eq!(edit.to_edits().memory_auto, Some(Some(true)));
        assert_eq!(edit.to_edits().memory_mb, Some(None));
        assert_eq!(edit.to_edits().memory_min_mb, Some(None));
    }

    #[test]
    fn memory_pill_off_clears_everything() {
        let edit = DetailEdit {
            memory_on: false,
            memory_mode: MemoryMode::Manual,
            memory_min: 4096,
            memory_max: 8192,
            ..DetailEdit::default()
        };
        assert_eq!(edit.to_edits().memory_auto, Some(None));
        assert_eq!(edit.to_edits().memory_mb, Some(None));
        assert_eq!(edit.to_edits().memory_min_mb, Some(None));
    }

    #[test]
    fn unset_memory_is_the_zero_sentinel() {
        let edit = DetailEdit {
            memory_on: true,
            memory_mode: MemoryMode::Unset,
            ..DetailEdit::default()
        };
        assert_eq!(edit.to_edits().memory_mb, Some(Some(0)));
        assert_eq!(edit.to_edits().memory_min_mb, Some(None));
    }

    #[test]
    fn switch_off_clears_java_but_on_with_blank_keeps_auto() {
        let off = DetailEdit {
            java_path_on: false,
            java_path: "/usr/lib/jvm/java-25-openjdk".to_owned(),
            ..DetailEdit::default()
        };
        assert_eq!(off.to_edits().java_path, Some(None));

        // 开关开着 + 选「自动选择」：写空路径哨兵，重开页面开关还在打开状态。
        let auto = DetailEdit {
            java_path_on: true,
            java_path: "   ".to_owned(),
            ..DetailEdit::default()
        };
        assert_eq!(
            auto.to_edits().java_path,
            Some(Some(std::path::PathBuf::new()))
        );
    }
}
