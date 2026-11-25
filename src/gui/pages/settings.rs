//! 设置页：全局默认值。
//!
//! 版式和实例设置一致——一张卡片一组；实例里没覆盖的项都从这里继承。

use eframe::egui;

use super::super::components::{self, CONTROL_WIDTH, field_label};
use super::super::theme::ThemePreference;
use super::super::{GuiApp, theme};

/// 设置页顶部的分组。
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    #[default]
    Appearance,
    Runtime,
    Minecraft,
    Data,
}

impl Section {
    pub const ALL: [Self; 4] = [Self::Appearance, Self::Runtime, Self::Minecraft, Self::Data];

    fn index(self) -> usize {
        match self {
            Self::Appearance => 0,
            Self::Runtime => 1,
            Self::Minecraft => 2,
            Self::Data => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::Runtime => "运行环境",
            Self::Minecraft => "Minecraft 选项",
            Self::Data => "数据",
        }
    }
}

pub fn show(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    ui.label(
        egui::RichText::new("设置")
            .size(theme::FONT_HEADING)
            .strong()
            .color(palette.text),
    );
    ui.add_space(theme::SPACE_4);

    let labels: Vec<&str> = Section::ALL.iter().map(|section| section.label()).collect();
    components::section_nav(
        ui,
        palette,
        &labels,
        &mut app.settings_open,
        &mut app.settings_jump,
    );
    ui.add_space(theme::SPACE_4);

    let mut config_changed = false;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let at = |ui: &mut egui::Ui, app: &mut GuiApp, section: Section| {
                components::section_anchor(ui, &mut app.settings_jump, section.index());
            };

            at(ui, app, Section::Appearance);
            let mut open = app.settings_open[0];
            components::collapsible_card(ui, palette, "外观", &mut open, |ui| {
                ui.horizontal(|ui| {
                    field_label(ui, palette, "主题");
                    let mut chosen = app.theme;
                    for preference in ThemePreference::ALL {
                        if components::chip(ui, palette, preference.label(), chosen == preference) {
                            chosen = preference;
                        }
                    }
                    if chosen != app.theme {
                        app.set_theme(ui.ctx(), chosen);
                    }
                });
            });
            app.settings_open[0] = open;

            at(ui, app, Section::Runtime);
            let mut open = app.settings_open[1];
            components::collapsible_card(ui, palette, "运行环境", &mut open, |ui| {
                config_changed |= java_row(app, ui, palette);
                ui.add_space(theme::SPACE_3);
                config_changed |= memory_row(app, ui, palette);
                ui.add_space(theme::SPACE_3);
                config_changed |= text_row(
                    app,
                    ui,
                    palette,
                    "前置命令",
                    "例如 gamemoderun / mangohud",
                    TextField::Wrapper,
                );
                ui.add_space(theme::SPACE_2);
                config_changed |= text_row(
                    app,
                    ui,
                    palette,
                    "JVM 启动选项",
                    "例如 -XX:+UseG1GC",
                    TextField::Jvm,
                );
                ui.add_space(theme::SPACE_2);
                config_changed |= text_row(
                    app,
                    ui,
                    palette,
                    "环境变量",
                    "例如 JAVA_TOOL_OPTIONS=-Dfile.encoding=UTF-8",
                    TextField::Env,
                );
            });
            app.settings_open[1] = open;

            at(ui, app, Section::Minecraft);
            let mut open = app.settings_open[2];
            components::collapsible_card(ui, palette, "Minecraft 选项", &mut open, |ui| {
                config_changed |= text_row(
                    app,
                    ui,
                    palette,
                    "游戏参数",
                    "例如 --width 1280 --height 720",
                    TextField::Game,
                );
                ui.add_space(theme::SPACE_3);
                config_changed |= display_row(app, ui, palette);
            });
            app.settings_open[2] = open;

            at(ui, app, Section::Data);
            let mut open = app.settings_open[3];
            components::collapsible_card(ui, palette, "数据", &mut open, |ui| {
                let data = app.paths.data_dir.clone();
                ui.label(
                    egui::RichText::new(data.display().to_string())
                        .size(theme::FONT_SMALL)
                        .monospace()
                        .color(palette.text_dim),
                );
                ui.add_space(theme::SPACE_2);
                ui.horizontal(|ui| {
                    if theme::secondary_button(ui, palette, "打开目录").clicked()
                        && let Err(err) = opener::open(&data)
                    {
                        app.notify(format!("打不开目录：{err}"));
                    }
                    if theme::secondary_button(ui, palette, "打开日志").clicked()
                        && let Err(err) = opener::open(app.paths.logs_dir())
                    {
                        app.notify(format!("打不开日志目录：{err}"));
                    }
                });
            });
            app.settings_open[3] = open;
        });

    // 不在这里直接写盘：拖 DragValue / 连续输入时每帧都会「变」，
    // 交给 GuiApp 的防抖，停手 500ms 后写一次。
    if config_changed {
        app.mark_config_dirty();
    }

    if app.java_add_open {
        java_add_modal(app, ui, palette);
    }
}

fn memory_row(app: &mut GuiApp, ui: &mut egui::Ui, palette: &theme::Palette) -> bool {
    use crate::core::config::MemoryMode;

    let suggested = crate::core::config::suggested_memory_mb();
    let mut changed = false;
    ui.horizontal(|ui| {
        field_label(ui, palette, "分配内存");
        for mode in [MemoryMode::Unset, MemoryMode::Auto, MemoryMode::Manual] {
            let selected = app.config.memory_mode() == mode;
            let text = match mode {
                MemoryMode::Auto => "自动",
                MemoryMode::Unset => "不指定分配",
                MemoryMode::Manual => "手动",
            };
            if components::chip(ui, palette, text, selected) && !selected {
                app.config.memory_mode = Some(mode);
                if mode == MemoryMode::Manual && app.config.memory_mb == 0 {
                    app.config.memory_mb = suggested;
                }
                changed = true;
            }
        }
        match app.config.memory_mode() {
            // 自动模式：具体分配多少由 core 的策略决定，界面不再重复展示。
            MemoryMode::Auto => {}
            MemoryMode::Unset => {}
            MemoryMode::Manual => {
                ui.add_space(theme::SPACE_2);
                let mut min = app.config.memory_min_mb.unwrap_or(0);
                if ui
                    .add(
                        egui::DragValue::new(&mut min)
                            .range(0..=32768)
                            .speed(64.0)
                            .suffix(" MB"),
                    )
                    .changed()
                {
                    app.config.memory_min_mb = (min > 0).then_some(min);
                    changed = true;
                }
                ui.label("–");
                let mut max = app.config.memory_mb;
                if ui
                    .add(
                        egui::DragValue::new(&mut max)
                            .range(256..=32768)
                            .speed(64.0)
                            .suffix(" MB"),
                    )
                    .changed()
                {
                    app.config.memory_mb = max;
                    changed = true;
                }
            }
        }
    });
    changed
}

fn java_row(app: &mut GuiApp, ui: &mut egui::Ui, palette: &theme::Palette) -> bool {
    app.refresh_java_installs(false);
    let mut changed = false;
    // 全局不钉死某个 JRE：每次启动按 MC 版本对 Java 的依赖自动挑。
    if app.config.java_path.is_some() || app.config.java_major.is_some() {
        app.config.java_path = None;
        app.config.java_major = None;
        changed = true;
    }

    ui.horizontal(|ui| {
        field_label(ui, palette, "Java 版本");
        ui.add_space(theme::SPACE_2);
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!("检测到的 Java · {}", app.java_installs.len()))
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
            )
            .truncate(),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::secondary_button(ui, palette, "添加目录…").clicked() {
                app.pick_java_dir();
            }
            if theme::secondary_button(ui, palette, "扫描").clicked() {
                app.scan_java();
            }
        });
    });

    ui.add_space(theme::SPACE_2);
    let platform = crate::Platform::current();
    if !app.java_installs.is_empty() {
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(egui::Stroke::new(1.0, palette.border))
            .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
            .inner_margin(theme::SPACE_2 as i8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("settings-java-list")
                    .max_height(5.0 * theme::CONTROL_HEIGHT + 4.0 * 4.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for install in &app.java_installs {
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(10.0, theme::CONTROL_HEIGHT),
                                    egui::Sense::hover(),
                                );
                                ui.painter().circle_filled(
                                    rect.center(),
                                    3.0,
                                    if install.is_usable(platform) {
                                        palette.ok
                                    } else {
                                        palette.danger
                                    },
                                );
                                ui.add_sized(
                                    [44.0, theme::CONTROL_HEIGHT],
                                    egui::Label::new(
                                        egui::RichText::new(format!("Java {}", install.major))
                                            .size(theme::FONT_SMALL)
                                            .strong()
                                            .color(palette.text),
                                    ),
                                );
                                ui.add_sized(
                                    [92.0, theme::CONTROL_HEIGHT],
                                    egui::Label::new(
                                        egui::RichText::new(&install.version)
                                            .size(theme::FONT_SMALL)
                                            .color(palette.text_dim),
                                    ),
                                );
                                let full = install.home.display().to_string();
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&full)
                                            .size(theme::FONT_SMALL)
                                            .monospace()
                                            .color(palette.text_dim),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(full);
                            });
                        }
                    });
            });
    }
    changed
}

/// 「添加 Java 路径」弹窗：先检查再添加。
fn java_add_modal(app: &mut GuiApp, ui: &mut egui::Ui, palette: &theme::Palette) {
    let mut close = false;
    egui::Modal::new(egui::Id::unique("java_add_dialog"))
        .frame(
            egui::Frame::new()
                .fill(palette.elevated)
                .stroke(egui::Stroke::new(1.0, palette.border))
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                .inner_margin(theme::SPACE_5 as i8),
        )
        .show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("添加 Java 路径")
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
            ui.add_space(theme::SPACE_2);
            theme::hint(
                ui,
                palette,
                "填 JRE/JDK 的根目录（里面要有 bin/java），检查通过才会加进扫描列表。",
            );
            ui.add_space(theme::SPACE_3);
            ui.horizontal(|ui| {
                let width = ui.available_width();
                ui.add_sized(
                    [width - 84.0, theme::CONTROL_HEIGHT],
                    egui::TextEdit::singleline(&mut app.java_add_path)
                        .hint_text("/usr/lib/jvm/java-21-openjdk"),
                );
                if theme::secondary_button(ui, palette, "检查").clicked() {
                    app.check_java_add();
                }
            });
            ui.add_space(theme::SPACE_3);
            ui.horizontal(|ui| match &app.java_add_check {
                None => {}
                Some(Ok(install)) => {
                    ui.label(
                        egui::RichText::new(format!(
                            "✓ 找到 Java {} · {}",
                            install.major, install.version
                        ))
                        .size(theme::FONT_SMALL)
                        .color(palette.ok),
                    );
                }
                Some(Err(reason)) => {
                    ui.label(
                        egui::RichText::new(reason)
                            .size(theme::FONT_SMALL)
                            .color(palette.danger),
                    );
                }
            });
            ui.add_space(theme::SPACE_4);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = matches!(app.java_add_check, Some(Ok(_)));
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(egui::RichText::new("添加").size(theme::FONT_BODY))
                                .min_size(egui::vec2(72.0, theme::CONTROL_HEIGHT)),
                        )
                        .clicked()
                    {
                        app.add_java();
                        close = true;
                    }
                    if theme::secondary_button(ui, palette, "取消").clicked() {
                        close = true;
                    }
                });
            });
        });
    if close {
        app.close_java_add();
    }
}

#[derive(Clone, Copy)]
enum TextField {
    Wrapper,
    Jvm,
    Game,
    Env,
}

fn text_row(
    app: &mut GuiApp,
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    title: &str,
    hint: &str,
    field: TextField,
) -> bool {
    let mut text = match field {
        TextField::Wrapper => app.global_wrapper.clone(),
        TextField::Jvm => app.global_jvm.clone(),
        TextField::Game => app.global_game.clone(),
        TextField::Env => app.global_env.clone(),
    };
    let mut changed = false;
    ui.horizontal(|ui| {
        field_label(ui, palette, title);
        if ui
            .add(
                egui::TextEdit::singleline(&mut text)
                    .hint_text(hint)
                    .desired_width(CONTROL_WIDTH),
            )
            .changed()
        {
            changed = true;
        }
    });
    if changed {
        let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        match field {
            TextField::Wrapper => {
                app.global_wrapper = text;
                app.config.wrapper = words;
            }
            TextField::Jvm => {
                app.global_jvm = text;
                app.config.extra_jvm_args = words;
            }
            TextField::Game => {
                app.global_game = text;
                app.config.extra_game_args = words;
            }
            TextField::Env => {
                app.global_env = text;
                app.config.env = words;
            }
        }
    }
    changed
}

fn display_row(app: &mut GuiApp, ui: &mut egui::Ui, palette: &theme::Palette) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        field_label(ui, palette, "显示模式");
        for (mode, text) in [(false, "窗口化"), (true, "全屏")] {
            let selected = app.config.fullscreen == mode;
            if components::chip(ui, palette, text, selected) && !selected {
                app.config.fullscreen = mode;
                changed = true;
            }
        }
        ui.add_space(theme::SPACE_2);
        let fullscreen = app.config.fullscreen;
        ui.add_enabled_ui(!fullscreen, |ui| {
            let width = egui::DragValue::new(&mut app.config.width)
                .range(0..=7680)
                .speed(16.0)
                .custom_formatter(|n, _| match n as u32 {
                    0 => "自动".to_owned(),
                    value => value.to_string(),
                });
            let height = egui::DragValue::new(&mut app.config.height)
                .range(0..=4320)
                .speed(16.0)
                .custom_formatter(|n, _| match n as u32 {
                    0 => "自动".to_owned(),
                    value => value.to_string(),
                });
            if ui.add(width).changed() || ui.label("×").clicked() || ui.add(height).changed() {
                changed = true;
            }
        });
    });
    changed
}
