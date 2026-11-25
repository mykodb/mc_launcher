//! `GuiApp` 的 dialogs 方法（从 app.rs 拆出）。
use super::*;

impl GuiApp {
    /// 拖进来的文件：模组页里是 jar / zip，其它页面 zip / mrpack 当整合包。
    pub(super) fn take_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        if self.detail_content == Some(ContentKind::Mods) {
            let mut files = Vec::new();
            let mut skipped = 0;
            for file in dropped {
                let path = file.path().to_path_buf();
                let extension = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if matches!(extension.as_str(), "jar" | "zip") {
                    files.push(path);
                } else {
                    skipped += 1;
                }
            }
            if !files.is_empty() {
                self.install_mods(files);
            }
            if skipped > 0 {
                self.notify(format!("忽略了 {skipped} 个不是 .jar / .zip 的文件"));
            }
            return;
        }
        for file in dropped {
            let path = file.path().to_path_buf();
            let extension = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(extension.as_str(), "zip" | "mrpack") {
                self.request_modpack(path);
            } else {
                self.notify("只支持 .zip / .mrpack 整合包");
            }
        }
    }

    /// 整合包预览弹窗。
    pub(super) fn draw_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(name) = self.confirm_delete.clone() else {
            return;
        };
        let palette = self.palette;
        let mut close = false;
        let mut confirmed = false;
        egui::Modal::new(egui::Id::unique("delete_instance_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(
                    egui::RichText::new("删除实例")
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(theme::SPACE_3);
                ui.label(
                    egui::RichText::new(&name)
                        .size(theme::FONT_BODY)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("会连同这个实例目录一起删掉：存档、模组、配置都不可恢复。")
                        .size(theme::FONT_SMALL)
                        .color(palette.danger),
                );
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::danger_button(ui, palette, "删除").clicked() {
                            confirmed = true;
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.confirm_delete = None;
        }
        if confirmed {
            self.confirm_delete_instance();
        }
    }

    /// 「删除模组」确认弹窗。
    /// 市场「安装」弹层：选版本 → 下载落盘。
    pub(super) fn draw_market_install_dialog(&mut self, ctx: &egui::Context) {
        let Some(state) = self.market_install.clone() else {
            return;
        };
        let palette = self.palette;
        let mut close = false;
        let mut confirm = false;
        let mut picked: Option<usize> = None;
        egui::Modal::new(egui::Id::unique("market_install_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.label(
                    egui::RichText::new(format!("安装 {}", state.title))
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.label(
                    egui::RichText::new("选择要安装的版本")
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                ui.add_space(theme::SPACE_3);

                if state.loading {
                    theme::hint(ui, palette, "正在获取可用版本…");
                } else if let Some(error) = &state.error {
                    ui.label(
                        egui::RichText::new(error)
                            .size(theme::FONT_SMALL)
                            .color(palette.danger),
                    );
                } else if state.versions.is_empty() {
                    theme::hint(ui, palette, "这个项目没有适配当前版本和加载器的文件。");
                } else {
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (index, version) in state.versions.iter().enumerate() {
                                let published = version
                                    .published
                                    .as_deref()
                                    .unwrap_or_default()
                                    .get(..10)
                                    .unwrap_or_default();
                                let text = if published.is_empty() {
                                    format!("{}  ·  {}", version.name, version.kind_label())
                                } else {
                                    format!(
                                        "{}  ·  {}  ·  {published}",
                                        version.name,
                                        version.kind_label()
                                    )
                                };
                                if ui
                                    .selectable_label(
                                        state.selected == Some(index),
                                        egui::RichText::new(text).size(theme::FONT_BODY),
                                    )
                                    .clicked()
                                {
                                    picked = Some(index);
                                }
                            }
                        });
                    if let Some(version) =
                        state.selected.and_then(|index| state.versions.get(index))
                    {
                        ui.add_space(theme::SPACE_2);
                        let size = version
                            .file_size
                            .map(crate::gui::pages::format_size)
                            .unwrap_or_default();
                        theme::hint(
                            ui,
                            palette,
                            &format!("将下载：{}  {size}", version.file_name),
                        );
                    }
                    if state.installing {
                        ui.add_space(theme::SPACE_2);
                        theme::hint(ui, palette, "正在下载并安装…");
                    }
                }

                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    let can_confirm = !state.loading
                        && !state.installing
                        && state.selected.is_some()
                        && !state.versions.is_empty();
                    if theme::primary_button(ui, palette, "安装").clicked() && can_confirm {
                        confirm = true;
                    }
                    if theme::secondary_button(ui, palette, "取消").clicked() {
                        close = true;
                    }
                });
            });

        if let (Some(index), Some(state)) = (picked, self.market_install.as_mut()) {
            state.selected = Some(index);
        }
        if confirm {
            self.confirm_market_install();
        }
        if close {
            self.close_market_install();
        }
    }

    pub(super) fn draw_mods_delete_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_mods_delete {
            return;
        }
        let palette = self.palette;
        let mut names: Vec<String> = self.mods_selected.iter().cloned().collect();
        names.sort();
        let mut close = false;
        let mut confirmed = false;
        egui::Modal::new(egui::Id::unique("mods_delete_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(
                    egui::RichText::new(format!("删除 {} 个模组", names.len()))
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(theme::SPACE_3);
                let shown = names.len().min(8);
                for name in &names[..shown] {
                    ui.label(
                        egui::RichText::new(name)
                            .size(theme::FONT_BODY)
                            .color(palette.text),
                    );
                }
                if names.len() > shown {
                    ui.label(
                        egui::RichText::new(format!("…还有 {} 个", names.len() - shown))
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("这些文件会从 mods/ 里永久删除，不可恢复。")
                        .size(theme::FONT_SMALL)
                        .color(palette.danger),
                );
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::danger_button(ui, palette, "删除").clicked() {
                            confirmed = true;
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.confirm_mods_delete = false;
        }
        if confirmed {
            self.delete_selected_mods();
        }
    }

    pub(super) fn draw_modpack_dialog(&mut self, ctx: &egui::Context) {
        let Some(preview) = self.modpack.clone() else {
            return;
        };
        let palette = self.palette;
        let mut close = false;
        let mut start = false;
        egui::Modal::new(egui::Id::unique("modpack_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("导入整合包")
                            .size(theme::FONT_HEADING)
                            .strong()
                            .color(palette.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::text_button(ui, palette, "×").clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(theme::SPACE_3);
                ui.label(
                    egui::RichText::new(&preview.name)
                        .size(theme::FONT_BODY)
                        .strong()
                        .color(palette.text),
                );
                if let Some(summary) = preview.summary.as_deref().filter(|text| !text.is_empty()) {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(summary)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }
                ui.add_space(theme::SPACE_3);

                let mut facts = vec![
                    format!("游戏版本 {}", preview.game_version),
                    format!("文件 {}", preview.files),
                    format!("格式 {}", preview.kind),
                ];
                if let Some(loader) = preview.loader.as_deref() {
                    facts.insert(1, format!("加载器 {loader}"));
                }
                if let Some(size) = preview.size {
                    facts.push(format!("下载 {}", human_size(size)));
                }
                ui.label(
                    egui::RichText::new(facts.join(" · "))
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                if !preview.summary_dirs.is_empty() {
                    ui.add_space(theme::SPACE_2);
                    let dirs = preview
                        .summary_dirs
                        .iter()
                        .take(5)
                        .map(|(dir, count)| format!("{dir} {count}"))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    ui.label(
                        egui::RichText::new(dirs)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }

                ui.add_space(theme::SPACE_4);
                ui.label(
                    egui::RichText::new("实例名")
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                ui.add_sized(
                    [ui.available_width(), theme::CONTROL_HEIGHT],
                    egui::TextEdit::singleline(&mut self.modpack_name),
                );
                ui.add_space(theme::SPACE_2);
                ui.label(
                    egui::RichText::new("导入会先建实例，再装加载器、下文件；中途失败可以重来。")
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );

                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::primary_button(ui, palette, "开始导入").clicked() {
                            start = true;
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if start {
            self.start_modpack_import();
        } else if close {
            self.modpack = None;
        }
    }
}
