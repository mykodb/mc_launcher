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

    /// 文件名看着像副本（copy / _1 / (1)）。
    fn looks_like_copy(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower.contains("copy") || lower.contains("_1.") || lower.contains(" (1)")
    }

    /// 版本号里是否带预发布标记（beta/alpha/rc/pre/snapshot）。
    fn version_is_prerelease(version: &str) -> bool {
        let lower = version.to_ascii_lowercase();
        ["alpha", "beta", "rc", "pre", "snapshot"]
            .iter()
            .any(|tag| lower.contains(tag))
    }

    /// 把版本号粗解析成数字序列（忽略 `+`/`-` 后面的构建与预发布标记）。
    fn version_numbers(version: &str) -> Vec<u64> {
        let core = version.split(['+', '-']).next().unwrap_or(version);
        core.split('.')
            .map(|part| {
                part.chars()
                    .take_while(|ch| ch.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect()
    }

    /// a 是否比 b 新：先比数字段（短的补 0），数字相同时正式版比预发布新。
    fn version_is_newer(a: &str, b: &str) -> bool {
        let (left, right) = (Self::version_numbers(a), Self::version_numbers(b));
        let len = left.len().max(right.len());
        for index in 0..len {
            let l = left.get(index).copied().unwrap_or(0);
            let r = right.get(index).copied().unwrap_or(0);
            if l != r {
                return l > r;
            }
        }
        Self::version_is_prerelease(b) && !Self::version_is_prerelease(a)
    }

    /// 组里版本号最新的那份；版本相同或无法比较时返回 None。
    fn newest_key(group: &super::super::pages::instance::DuplicateGroup) -> Option<String> {
        let mut newest: Option<&super::super::pages::instance::DuplicateMember> = None;
        let mut tie = false;
        for member in &group.members {
            let Some(version) = member.version.as_deref() else {
                continue;
            };
            match newest.and_then(|current| current.version.as_deref()) {
                None => newest = Some(member),
                Some(current) if Self::version_is_newer(version, current) => {
                    newest = Some(member);
                    tie = false;
                }
                Some(current) if Self::version_is_newer(current, version) => {}
                Some(_) => tie = true,
            }
        }
        if tie {
            return None;
        }
        newest.map(|member| member.key.clone())
    }

    /// 重复组默认保留谁：优先启用中的，其次版本最新的，再避开文件名像副本的。
    fn default_keep_key(group: &super::super::pages::instance::DuplicateGroup) -> Option<String> {
        let newest = Self::newest_key(group);
        let mut best: Option<(&super::super::pages::instance::DuplicateMember, u8)> = None;
        for member in &group.members {
            let score = (member.enabled as u8) * 4
                + u8::from(Some(&member.key) == newest.as_ref()) * 2
                + u8::from(!Self::looks_like_copy(&member.file_name));
            if best.is_none_or(|(_, best_score)| score > best_score) {
                best = Some((member, score));
            }
        }
        best.map(|(member, _)| member.key.clone())
    }

    /// 「可更新的模组」弹窗：勾选要更新的条目，点「更新」逐条执行。
    pub(super) fn draw_mods_updates_dialog(&mut self, ctx: &egui::Context) {
        if !self.mods_updates_open {
            return;
        }
        let palette = self.palette;
        let entries: Vec<crate::core::market::ModUpdate> =
            self.mods_updates.values().cloned().collect();
        let mut close = false;
        let mut start = false;
        egui::Modal::new(egui::Id::unique("mods_updates_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(640.0);
                ui.label(
                    egui::RichText::new(format!("可更新的模组（{} 个）", entries.len()))
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(theme::SPACE_2);
                ui.label(
                    egui::RichText::new(if self.mods_updates_loading {
                        "正在检查更新，结果会陆续出现在下面…"
                    } else {
                        "勾选要更新的模组，逐个下载并替换旧文件；旧的会备份到 mods_backup/ 下留底。"
                    })
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
                );
                ui.add_space(theme::SPACE_3);
                if entries.is_empty() && !self.mods_updates_loading {
                    ui.label(
                        egui::RichText::new("没有可更新的模组。")
                            .size(theme::FONT_BODY)
                            .color(palette.text_dim),
                    );
                }
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .show(ui, |ui| {
                        for update in &entries {
                            ui.push_id(("mod_update", &update.key), |ui| {
                                let mut checked = self.mods_updates_checked.contains(&update.key);
                                let display = update
                                    .key
                                    .strip_suffix(crate::core::mods::DISABLED_SUFFIX)
                                    .unwrap_or(&update.key);
                                let current = update
                                    .current_version
                                    .clone()
                                    .unwrap_or_else(|| "未知版本".to_owned());
                                let label =
                                    format!("{} · {} → {}", display, current, update.latest.name);
                                if ui
                                    .add_enabled(
                                        !self.mods_updates_running,
                                        egui::Checkbox::new(
                                            &mut checked,
                                            egui::RichText::new(label)
                                                .size(theme::FONT_SMALL)
                                                .color(palette.text),
                                        ),
                                    )
                                    .changed()
                                {
                                    if checked {
                                        self.mods_updates_checked.insert(update.key.clone());
                                    } else {
                                        self.mods_updates_checked.remove(&update.key);
                                    }
                                }
                                if let Some(status) = self.mods_updates_status.get(&update.key) {
                                    ui.label(
                                        egui::RichText::new(status)
                                            .size(theme::FONT_SMALL)
                                            .color(palette.text_dim),
                                    );
                                }
                            });
                        }
                    });
                ui.add_space(theme::SPACE_4);
                let count = entries
                    .iter()
                    .filter(|update| self.mods_updates_checked.contains(&update.key))
                    .count();
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.mods_updates_running {
                            "更新中…".to_owned()
                        } else {
                            format!("更新（{count}）")
                        };
                        if theme::primary_button(ui, palette, &label).clicked()
                            && count > 0
                            && !self.mods_updates_running
                        {
                            start = true;
                        }
                        if theme::text_button(ui, palette, "关闭").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if start {
            self.start_mod_updates();
        }
        if close {
            self.mods_updates_open = false;
            // 关闭弹窗顺带清掉每条更新的进度/结果文案，免得下次打开残留旧状态。
            self.mods_updates_status.clear();
        }
    }

    /// 「重复检查」弹窗：每组选一份保留，其余可以直接禁用或删除。
    pub(super) fn draw_mods_duplicates_dialog(&mut self, ctx: &egui::Context) {
        if !self.mods_duplicates_open {
            return;
        }
        let palette = self.palette;
        let groups = self.mods_duplicates.clone();
        let mut close = false;
        let mut disable = false;
        let mut remove = false;
        egui::Modal::new(egui::Id::unique("mods_duplicates_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(600.0);
                ui.label(
                    egui::RichText::new(format!("重复的模组（{} 组）", groups.len()))
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(theme::SPACE_2);
                ui.label(
                    egui::RichText::new(
                        "同一个 mod id 有多个启用中的文件。每组选一份保留，其余可以禁用或删除。",
                    )
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
                );
                ui.add_space(theme::SPACE_3);
                if groups.is_empty() {
                    ui.label(
                        egui::RichText::new("没有发现重复的模组。")
                            .size(theme::FONT_BODY)
                            .color(palette.text_dim),
                    );
                }
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .show(ui, |ui| {
                        for (group_index, group) in groups.iter().enumerate() {
                            ui.push_id(("dup_group", group_index), |ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} · {}",
                                        group.title, group.mod_id
                                    ))
                                    .size(theme::FONT_BODY)
                                    .strong()
                                    .color(palette.text),
                                );
                                let kept = self
                                    .mods_duplicates_keep
                                    .get(&group.mod_id)
                                    .cloned()
                                    .or_else(|| Self::default_keep_key(group));
                                for (member_index, member) in group.members.iter().enumerate() {
                                    ui.push_id(("dup_member", member_index), |ui| {
                                        let mut text = member.file_name.clone();
                                        if let Some(version) = member.version.as_deref() {
                                            text.push_str(&format!(" · {version}"));
                                        }
                                        text.push_str(if member.enabled {
                                            " · 启用中"
                                        } else {
                                            " · 已禁用"
                                        });
                                        let selected = kept.as_deref() == Some(member.key.as_str());
                                        if ui
                                            .radio(
                                                selected,
                                                egui::RichText::new(text)
                                                    .size(theme::FONT_SMALL)
                                                    .color(palette.text_dim),
                                            )
                                            .clicked()
                                        {
                                            self.mods_duplicates_keep
                                                .insert(group.mod_id.clone(), member.key.clone());
                                        }
                                    });
                                }
                                let extras = group.members.len().saturating_sub(1);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "保留 1 份，其余 {extras} 份待处理"
                                    ))
                                    .size(theme::FONT_SMALL)
                                    .color(palette.text_dim),
                                );
                                ui.add_space(theme::SPACE_2);
                            });
                        }
                    });
                ui.add_space(theme::SPACE_4);
                let doomed = self.duplicate_doomed_keys(&groups);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let delete_label = format!("删除（{}）", doomed.len());
                        if theme::danger_button(ui, palette, &delete_label).clicked()
                            && !doomed.is_empty()
                        {
                            remove = true;
                        }
                        let disable_label = format!("禁用（{}）", doomed.len());
                        if theme::secondary_button(ui, palette, &disable_label).clicked()
                            && !doomed.is_empty()
                        {
                            disable = true;
                        }
                        if theme::secondary_button(ui, palette, "关闭").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.mods_duplicates_open = false;
        }
        if disable || remove {
            let doomed = self.duplicate_doomed_keys(&groups);
            if remove {
                self.delete_mods(doomed);
            } else if !doomed.is_empty() {
                self.set_mods_enabled(&doomed, false);
            }
            self.mods_duplicates_open = false;
            self.mods_duplicates_keep.clear();
        }
    }

    /// 重复组里除「保留」那份之外的所有文件。
    fn duplicate_doomed_keys(
        &self,
        groups: &[super::super::pages::instance::DuplicateGroup],
    ) -> Vec<String> {
        groups
            .iter()
            .flat_map(|group| {
                let kept = self
                    .mods_duplicates_keep
                    .get(&group.mod_id)
                    .cloned()
                    .or_else(|| Self::default_keep_key(group));
                group
                    .members
                    .iter()
                    .filter(|member| Some(&member.key) != kept.as_ref())
                    .map(|member| member.key.clone())
                    .collect::<Vec<String>>()
            })
            .collect()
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
