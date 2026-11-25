//! 实例详情页的 settings 部分（从 instance.rs 拆出）。
use super::*;

pub(super) fn settings(app: &mut GuiApp, ui: &mut egui::Ui, _instance: &Instance) {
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

    // 防抖：拖滑块时这个函数每帧都会进来，不能每帧都发一次保存命令。
    if changed {
        app.mark_detail_dirty();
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
