//! 实例详情：概览（内容入口）/ 设置（启动参数）。
//!
//! 入口在首页卡片上；进来之后 `← 实例` 回列表，不占左侧导航。
mod content;
mod market;
mod mods;
mod settings;

use self::content::{content_list, section_list};
use self::mods::{ModRow, mods_page};
use self::settings::settings;

pub(crate) use self::content::count_entries;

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

/// 一组重复的模组：同一 mod id 有多份文件（jar / jar.disabled / 不同版本）。
#[derive(Clone)]
pub struct DuplicateGroup {
    pub title: String,
    pub mod_id: String,
    pub members: Vec<DuplicateMember>,
}

/// 重复组里的一个文件。
#[derive(Clone)]
pub struct DuplicateMember {
    pub key: String,
    pub file_name: String,
    pub version: Option<String>,
    pub enabled: bool,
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
        DetailTab::List => section_list(app, ui),
        DetailTab::Settings => settings(app, ui, &instance),
    }
}

/// Shift 按住拖拽：按下那张卡的状态决定模式（已选=取消，未选=选中），
/// 按下即作用于该卡；拖出去后整段按同一模式设置，段外恢复按下前的快照。
pub struct ModsPaint {
    pub start: usize,
    pub select: bool,
    pub baseline: HashSet<String>,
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
