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
        // 这次安装的任务：有它在就显示真实进度（整批 + 当前文件的字节进度），
        // 别只挂一句「正在下载」。克隆一份数据，后面还要改 self，不能借引用。
        let live = state.task.and_then(|id| {
            self.tasks
                .iter()
                .find(|task| task.id == id)
                .map(|task| InstallLive {
                    fraction: task.fraction(),
                    state: task.state,
                    current_file: task.current_file.clone(),
                    file_done: task.file_done,
                    file_total: task.file_total,
                    attempt: task.attempt,
                    stage: task.stage,
                    error: task.error.clone(),
                })
        });
        // 依赖卡片上的图标：名字拿到后才发请求，下载好的纹理从市场图标缓存里直接取。
        let icons: std::collections::HashMap<String, egui::TextureHandle> = state
            .deps
            .iter()
            .filter_map(|dep| {
                let key = crate::core::relations::project_key(state.platform, &dep.project_id);
                dep.icon_url.as_ref()?;
                self.ensure_market_icon(&key, dep.icon_url.as_deref());
                self.market_icons
                    .get(&key)
                    .map(|texture| (dep.project_id.clone(), texture.clone()))
            })
            .collect();
        let mut close = false;
        let mut confirm = false;
        let mut picked: Option<usize> = None;
        // 依赖区交互：勾选/取消某个可选依赖、给某条依赖选版本。
        let mut toggle_dep: Option<usize> = None;
        // 「停止安装」要取消的任务 id。
        let mut cancel_task: Option<TaskId> = None;
        let mut pick_dep: Option<(usize, usize)> = None;
        // ComboBox 内部用于 selectable_value 的占位（真正选中走 pick_dep）；每条依赖各一个，
        // 初值对齐各自的当前选中，下拉里才会高亮对的行。
        let mut dep_selected_placeholder: Vec<usize> = state
            .deps
            .iter()
            .map(|dep| dep.selected.unwrap_or(0))
            .collect();
        // 主版本选择面板的本地副本：帧末统一写回（`state` 是克隆出来的）。
        let mut picker_open = state.picker_open;
        // 这层弹层正在安装时（`state.installing`），依赖行整行只读。
        // 弹层在本次实现里点「安装」就关了，所以这里通常是 false；保留是为了
        // 万一将来改回「弹层钉住显示进度」时，依赖行也不会被再点一次。
        let installing = state.installing;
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
                    // 主版本选择：和「安装原版」那套完全同款——收起时是一行选择框，
                    // 展开后是「搜索 + 类型胶囊 + 三栏列表（版本名 / 类型标签 / 日期）」。
                    // 不用 ComboBox 是因为它处理不了搜索框和胶囊：弹层任何点击都会关掉。
                    // 收起时只显示版本号：日期与类型在展开的列表里都有了。
                    let label = state
                        .selected
                        .and_then(|index| state.versions.get(index))
                        .map(|version| version.name.clone())
                        .unwrap_or_else(|| "选择版本".to_owned());
                    if crate::gui::pages::home::selector_row(ui, palette, &label, state.picker_open)
                        .clicked()
                    {
                        picker_open = !picker_open;
                    }
                    if picker_open {
                        draw_version_panel(
                            ui,
                            palette,
                            &state.versions,
                            state.selected,
                            &mut picked,
                        );
                    }
                    // 依赖清单：主版本选好后，把它声明的依赖（必须/可选）逐张卡片列出。
                    // 卡片排成网格式的两列自适布局，长版本名也不会把弹层撑宽。
                    if state.selected.is_some() && !state.deps.is_empty() {
                        ui.add_space(theme::SPACE_3);
                        ui.separator();
                        ui.label(
                            egui::RichText::new("依赖")
                                .size(theme::FONT_BODY)
                                .strong()
                                .color(palette.text),
                        );
                        ui.add_space(theme::SPACE_2);
                        // 列表：每条依赖一行，所有行等宽对齐，版本下拉靠右收口。
                        // （两列网格里长短卡片会被内容撑成不同宽度，看着像拼图。）
                        // 卡片间距只由 `item_spacing` 决定（全局 SPACE_2 = 8px），
                        // 这里**不要**再 `add_space`：两者会叠加，实测变成 16px。
                        //
                        // 依赖可能是长树（依赖的依赖再展开，动辄十几行）：这一块单独
                        // 滚动，别把弹层顶出屏幕，也让「安装 / 取消」始终留在可见处。
                        // 只滚列表本身，标题、版本选择与按钮都不动。
                        // 高度对齐到「整行」的整数倍：否则最下面那张卡片会被从中间
                        // 切断，看着像界面坏了。
                        make_scroll_bars_visible(ui, palette);
                        let list_max = dependency_list_height(
                            ui.ctx().content_rect().height(),
                            ui.spacing().item_spacing.y,
                        );
                        egui::ScrollArea::vertical()
                            .id_salt("market_dependency_list")
                            .max_height(list_max)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (dep_index, dep) in state.deps.iter().enumerate() {
                                    dependency_row(
                                        ui,
                                        palette,
                                        dep,
                                        dep_index,
                                        icons.get(&dep.project_id),
                                        installing,
                                        &mut dep_selected_placeholder,
                                        &mut toggle_dep,
                                        &mut pick_dep,
                                    );
                                }
                            });
                    }
                    if state.installing {
                        ui.add_space(theme::SPACE_3);
                        ui.separator();
                        ui.add_space(theme::SPACE_2);
                        match &live {
                            Some(live) => draw_install_progress(ui, palette, live),
                            None => theme::hint(ui, palette, "正在下载并安装…"),
                        }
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
                    // 安装进行中：「取消」变成停止安装（在文件之间生效，已装部分保留）。
                    if state.installing {
                        if theme::secondary_button(ui, palette, "停止安装").clicked() {
                            cancel_task = state.task;
                        }
                    } else if theme::secondary_button(ui, palette, "取消").clicked() {
                        close = true;
                    }
                });
            });

        if let (Some(index), Some(state)) = (picked, self.market_install.as_mut()) {
            // 主版本换了：重建依赖列表并拉每个已选依赖的可用版本。
            if state.selected != Some(index) {
                state.selected = Some(index);
                self.on_market_version_picked(index);
            }
        }
        // 勾选 = 装不装，真值写回依赖树；取消勾选时连它的子依赖一起变成「不安装」。
        if let Some(index) = toggle_dep {
            self.toggle_dep_choice(index);
        }
        if let Some((dep_index, version_index)) = pick_dep {
            self.pick_dep_version(dep_index, version_index);
        }
        if let Some(install) = self.market_install.as_mut() {
            install.picker_open = picker_open;
        }
        if let Some(task) = cancel_task {
            self.bridge.send(Command::Cancel { task });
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

    /// 「可更新的模组」弹窗：只列待更新项，顶部是检查时间与「刷新」。
    ///
    /// 检查本身是一条普通任务（任务抽屉里能看到进度），这里不重复画进度条——
    /// 弹窗只回答「有哪些要更新、什么时候查的」。
    pub(super) fn draw_mods_updates_dialog(&mut self, ctx: &egui::Context) {
        if !self.mods_updates_open {
            return;
        }
        let palette = self.palette;
        // 只显示待更新项：已经更新掉的条目在收事件时就移出了 `mods_updates`，
        // 这里再滤一次「检查失败」的残留状态，保证列表里不会出现查不动的行。
        let mut entries: Vec<crate::core::market::ModUpdate> = self
            .mods_updates
            .values()
            .filter(|update| !self.mods_updates_status.contains_key(&update.key))
            .cloned()
            .collect();
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        let cooldown = self.mods_updates_cooldown();
        let age = self.mods_updates_age();
        let checked = self
            .mods_updates_checked_at
            .as_ref()
            .map(|(_, count)| *count)
            .unwrap_or(0);
        let mut close = false;
        let mut start = false;
        let mut refresh = false;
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
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("待更新的模组（{} 个）", entries.len()))
                            .size(theme::FONT_HEADING)
                            .strong()
                            .color(palette.text),
                    );
                    // 检查信息靠右：上次什么时候查的、这次是缓存还是刚联网查的。
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.mods_updates_loading {
                            "检查中…".to_owned()
                        } else {
                            match cooldown {
                                // 冷却中就把「还有多久能重查」直接写在按钮上。
                                Some(left) => format!(
                                    "刷新（{} 后）",
                                    crate::gui::tasks::format_duration(left)
                                ),
                                None => "刷新".to_owned(),
                            }
                        };
                        let enabled = !self.mods_updates_loading;
                        if ui
                            .add_enabled(
                                enabled,
                                egui::Button::new(
                                    egui::RichText::new(label)
                                        .size(theme::FONT_SMALL)
                                        .color(palette.text_dim),
                                )
                                .fill(egui::Color32::TRANSPARENT)
                                .stroke(egui::Stroke::NONE)
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
                                .min_size(egui::vec2(0.0, theme::CONTROL_HEIGHT)),
                            )
                            .on_hover_text("重新联网检查一遍（5 分钟内手动刷新会被忽略）")
                            .clicked()
                            && cooldown.is_none()
                        {
                            refresh = true;
                        }
                        let info = if self.mods_updates_loading {
                            format!(
                                "上次检查 {}",
                                age.map(crate::gui::tasks::format_duration_ago)
                                    .unwrap_or_else(|| "—".to_owned())
                            )
                        } else {
                            match age {
                                Some(age) => format!(
                                    "上次检查 {} · 共 {checked} 个{}",
                                    crate::gui::tasks::format_duration_ago(age),
                                    if self.mods_updates_cached {
                                        " · 缓存结果"
                                    } else {
                                        ""
                                    }
                                ),
                                None => "还没有检查过".to_owned(),
                            }
                        };
                        ui.label(
                            egui::RichText::new(info)
                                .size(theme::FONT_SMALL)
                                .color(palette.text_disabled),
                        );
                    });
                });
                ui.add_space(theme::SPACE_2);
                ui.label(
                    egui::RichText::new(if self.mods_updates_loading {
                        "正在检查更新，进度在任务栏里；查到的新版本会出现在下面。"
                    } else if self.mods_updates_cached {
                        "这是几分钟内的检查结果，没有重新联网。想强制重查点右上角「刷新」。"
                    } else {
                        "点一下要更新的模组（实心点 = 会更新），逐个下载并替换旧文件；旧的会备份到 mods_backup/ 下留底。"
                    })
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
                );
                ui.add_space(theme::SPACE_3);
                if entries.is_empty() && !self.mods_updates_loading {
                    ui.label(
                        egui::RichText::new("没有待更新的模组。")
                            .size(theme::FONT_BODY)
                            .color(palette.text_dim),
                    );
                }
                let failed: Vec<(&String, &String)> = self
                    .mods_updates_status
                    .iter()
                    .filter(|(_, status)| status.starts_with("检查失败"))
                    .collect();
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
                                // 标题优先用关系缓存里的项目名；拿不到才退回文件名。
                                let relation_key = crate::core::relations::project_key(
                                    update.platform,
                                    &update.project_id,
                                );
                                let title = self
                                    .market_installed
                                    .get(&relation_key)
                                    .map(|entry| entry.title.clone())
                                    .filter(|title| !title.is_empty())
                                    .unwrap_or_else(|| {
                                        display
                                            .trim_end_matches(".jar")
                                            .trim_end_matches(".zip")
                                            .to_owned()
                                    });
                                let icon = self.scan.as_ref().and_then(|scan| {
                                    scan.icons.get(display).and_then(|icon| icon.clone())
                                });
                                // 不显示旧版本与体积：这一行出现本身就说明「有更新」，
                                // 旧版本号经常就是文件名里的那个数字，体积也不是决策点。

                                // 一行一张卡片，和依赖列表同一套外观：用状态点表示
                                // 「这次更新它 / 跳过它」，点整卡切换（和依赖行一致）。
                                let row = dependency_frame(palette)
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            // 图标 24px 比控件高矮，先钉住行高再放右对齐块，
                                            // 否则左侧元素会被顶到上边、看着没居中。
                                            ui.set_min_height(theme::CONTROL_HEIGHT);
                                            // ---- 状态点：实心 = 会更新，空心 = 跳过 ----
                                            let (dot_rect, _) = ui.allocate_exact_size(
                                                egui::vec2(8.0, 8.0),
                                                egui::Sense::hover(),
                                            );
                                            let dot = if checked {
                                                palette.ok
                                            } else {
                                                palette.text_disabled
                                            };
                                            ui.painter().circle_filled(dot_rect.center(), 4.0, dot);
                                            ui.add_space(theme::SPACE_1);

                                            // 图标（没有就用首字母占位），和已安装页一致。
                                            let (icon_rect, _) = ui.allocate_exact_size(
                                                egui::vec2(24.0, 24.0),
                                                egui::Sense::hover(),
                                            );
                                            match icon.as_ref() {
                                                Some(texture) => {
                                                    ui.painter().image(
                                                        texture.id(),
                                                        icon_rect,
                                                        egui::Rect::from_min_max(
                                                            egui::pos2(0.0, 0.0),
                                                            egui::pos2(1.0, 1.0),
                                                        ),
                                                        egui::Color32::WHITE,
                                                    );
                                                }
                                                None => {
                                                    ui.painter().rect_filled(
                                                        icon_rect,
                                                        egui::CornerRadius::same(4),
                                                        theme::blend(
                                                            palette.panel,
                                                            palette.text,
                                                            0.10,
                                                        ),
                                                    );
                                                }
                                            }
                                            ui.add_space(theme::SPACE_2);

                                        // 单行：左边项目名，右边新版本号（贴右收口）。
                                        let version_text = &update.latest.name;
                                        let version_width = ui
                                            .painter()
                                            .layout_no_wrap(
                                                version_text.clone(),
                                                egui::FontId::proportional(theme::FONT_SMALL),
                                                palette.text_dim,
                                            )
                                            .size()
                                            .x;
                                        let title_width = (ui.available_width()
                                            - version_width
                                            - theme::SPACE_4 * 2.0)
                                            .max(60.0);
                                        let shown_title = crate::gui::pages::tasks::fit_text(
                                            ui,
                                            &title,
                                            egui::FontId::proportional(theme::FONT_BODY),
                                            palette.text,
                                            title_width,
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&shown_title)
                                                    .size(theme::FONT_BODY)
                                                    .strong()
                                                    .color(palette.text),
                                            )
                                            .truncate(),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(version_text)
                                                        .size(theme::FONT_SMALL)
                                                        .color(palette.text_dim),
                                                );
                                            },
                                        );
                                        });
                                    })
                                    .response;

                                // 整卡点击切换「更新 / 跳过」，安装进行中不给点。
                                if !self.mods_updates_running {
                                    let response = row.interact(egui::Sense::click());
                                    if response.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if response.clicked() {
                                        checked = !checked;
                                        if checked {
                                            self.mods_updates_checked.insert(update.key.clone());
                                        } else {
                                            self.mods_updates_checked.remove(&update.key);
                                        }
                                    }
                                    // 悬停提示：告诉用户这里的点是「更新/跳过」。
                                    let hint = if checked {
                                        "点一下跳过这个更新"
                                    } else {
                                        "点一下更新这个模组"
                                    };
                                    response.on_hover_text(hint);
                                }

                                if let Some(status) = self.mods_updates_status.get(&update.key) {
                                    ui.label(
                                        egui::RichText::new(status)
                                            .size(theme::FONT_SMALL)
                                            .color(palette.text_dim),
                                    );
                                }
                                ui.add_space(theme::SPACE_1);
                            });
                        }
                        // 查不动的项目不混进「待更新」列表，只在下面单列一行原因。
                        if !failed.is_empty() {
                            ui.add_space(theme::SPACE_2);
                            let line = format!("{} 个模组检查失败，稍后刷新再试", failed.len());
                            ui.label(
                                egui::RichText::new(line)
                                    .size(theme::FONT_SMALL)
                                    .color(palette.warn),
                            )
                            .on_hover_text(
                                failed
                                    .iter()
                                    .map(|(key, status)| format!("{key}：{status}"))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            );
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
        if refresh {
            // 弹窗里手动刷新 = 强制重查，但同样受最小间隔约束（连点不重复打接口）。
            self.start_mod_update_check();
        }
        if close {
            self.mods_updates_open = false;
            // 关闭弹窗顺带清掉每条更新的进度/结果文案，免得下次打开残留旧状态。
            // 检查结果本身留着：几分钟内再点「更新」直接复用。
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

/// 弹层里展示安装进度用的一份任务快照（每帧重新取，避免借用 `self.tasks`）。
struct InstallLive {
    /// 整批比例（含当前文件的字节进度）——细进度条画的就是它。
    fraction: f32,
    state: TaskState,
    current_file: Option<String>,
    file_done: u64,
    file_total: Option<u64>,
    /// 当前文件第几次尝试（>1 表示断流后正在重下）。
    attempt: u32,
    /// 还没开始下文件时用来显示「元数据 / 文件」这类阶段名。
    stage: Option<crate::core::progress::Stage>,
    error: Option<String>,
}

/// 版本下拉的宽度：所有依赖行统一，右边收得齐。
const DEP_VERSION_WIDTH: f32 = 180.0;
/// 名称最多占多宽：长项目名一律省略（悬停看全名），不会把右侧的徽标和下拉挤歪。
const DEP_NAME_MAX_WIDTH: f32 = 200.0;
/// 状态点所占的一格宽度（点 + 间距），用来给名称预留位置。
const DEP_DOT_WIDTH: f32 = 14.0;

/// 安装弹层里的一条依赖：整张卡片就是一个开关，不额外放勾选框。
///
/// ```text
/// [图标] [●] 名称 ........ 必须  [版本下拉 ▼]
/// ```
///
/// 是否安装**只看两处视觉信号**，其它地方不重复表达：
/// - **卡片底色**：白（`palette.panel`）= 会装，灰 = 不安装；
/// - **版本下拉**：会装时是正常可点的下拉，不安装时整块变灰写「不安装」（不可点）。
///
/// 左侧状态点只是个小记号（实心 = 装、空心 = 不装），不用彩色。
/// 「必须 / 可选」徽标位置固定在版本下拉前面，所有行对齐；「必须」只是提示依赖关系、
/// 不强制，必须依赖默认开、可选默认关，玩家都可以改。
///
/// 行内控件改的是本地占位副本；真正的状态在 `state.deps` 上，走 `toggle_dep` / `pick_dep`。
#[allow(clippy::too_many_arguments)]
fn dependency_row(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    dep: &DepChoice,
    dep_index: usize,
    // 已经加载好的项目图标（没加载完/没有就是 None，用一个字母占位）。
    icon: Option<&egui::TextureHandle>,
    // 这次安装是否已经开始了：开始了就把整行做成只读的「正在安装」。
    installing: bool,
    selections: &mut [usize],
    toggle_dep: &mut Option<usize>,
    pick_dep: &mut Option<(usize, usize)>,
) -> RowBoxes {
    use crate::core::market::DependencyKind;
    // 能不能切换：已安装的固定为不装（mods 里已有），其余都能自己选。
    // 安装已经在跑了就不再让改——改了也不会生效，反而让人以为清单变了。
    let clickable = !dep.installed && !installing;
    let on = dep.including && !dep.installed;
    // 版本区那一块不参与「整卡点击切换」：按下/松开只要落在它身上，就交给版本下拉自己处理。
    let mut version_rect: Option<egui::Rect> = None;
    // 版本框里显示的完整文案（框内可能被截断），悬停提示要用。
    let mut version_label: Option<String> = None;
    // 仅测试用：图标 / 状态点 / 名称的矩形，用来验垂直居中。
    let mut icon_box: Option<egui::Rect> = None;
    let mut dot_box: Option<egui::Rect> = None;
    let mut name_box: Option<egui::Rect> = None;
    // 版本框文字被截断了吗（只有截断时才挂悬浮全名）。
    let mut version_truncated = false;
    // 卡片底色统一（所有行一样）；装/不装只由「圆点 + 版本框」表达。
    //
    // 缩进放在**卡片外面**：子依赖的卡片本身右移并变窄，看起来才是「嵌在父级
    // 里面」；若像原先那样只在卡片内容里 `add_space`，所有卡片一样宽、只是文字
    // 往右挪，层级感出不来。
    let indent_per_level = theme::SPACE_4;
    let indent = indent_per_level * f32::from(dep.depth);
    let response = ui
        .horizontal(|ui| {
            if indent > 0.0 {
                ui.add_space(indent);
            }
            dependency_frame(palette)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        // 先把行高钉成控件高：右对齐那块（版本框）会占满可用高度，
                        // 若先放图标/名称再由它把行撑高，那些元素会停在顶边、看着没居中。
                        ui.set_min_height(theme::CONTROL_HEIGHT);
                        // 从左到右固定顺序：[图标][状态点][名称(限长)][徽标][剩余][版本区]。
                        // 「必须/可选」在版本区前面，位置每行一致。
                        let badge_text = match dep.kind {
                            DependencyKind::Required => "必须",
                            DependencyKind::Optional => "可选",
                            _ => "",
                        };
                        let badge_color = if on {
                            match dep.kind {
                                DependencyKind::Required => palette.danger,
                                _ => palette.text_dim,
                            }
                        } else {
                            // 不安装时徽标也变灰，不再用红色强调。
                            palette.text_disabled
                        };
                        let badge_width = if badge_text.is_empty() {
                            0.0
                        } else {
                            ui.painter()
                                .layout_no_wrap(
                                    badge_text.to_owned(),
                                    egui::FontId::proportional(theme::FONT_SMALL),
                                    badge_color,
                                )
                                .size()
                                .x
                                + theme::SPACE_2
                        };
                        // 名称宽度上限 200：再长也省略，右侧控件才有固定位置。
                        let name_width = (ui.available_width()
                            - DEP_DOT_WIDTH
                            - badge_width
                            - DEP_VERSION_WIDTH
                            - theme::SPACE_2 * 2.0)
                            .clamp(48.0, DEP_NAME_MAX_WIDTH);

                        // ---- 图标 ----
                        let size = 20.0;
                        let (icon_rect, _) =
                            ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
                        icon_box = Some(icon_rect);
                        match icon {
                            Some(texture) => {
                                ui.painter().image(
                                    texture.id(),
                                    icon_rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                            None => {
                                ui.painter().rect_filled(
                                    icon_rect,
                                    egui::CornerRadius::same(4),
                                    theme::blend(palette.panel, palette.text, 0.10),
                                );
                                let initial = dep
                                    .title
                                    .chars()
                                    .next()
                                    .map(|ch| ch.to_uppercase().collect::<String>())
                                    .unwrap_or_default();
                                ui.painter().text(
                                    icon_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    initial,
                                    egui::FontId::proportional(11.0),
                                    palette.text_dim,
                                );
                            }
                        }

                        // ---- 状态点：小记号，实心 = 会装，空心 = 不装（不用彩色） ----
                        let (dot_rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        dot_box = Some(dot_rect);
                        if installing {
                            // 正在装着：用强调色区别于「会装 / 不装」两种静态状态。
                            ui.painter()
                                .circle_filled(dot_rect.center(), 4.0, palette.accent);
                        } else if on {
                            ui.painter()
                                .circle_filled(dot_rect.center(), 4.0, palette.ok);
                        } else {
                            ui.painter().circle_filled(
                                dot_rect.center(),
                                4.0,
                                palette.text_disabled,
                            );
                        }
                        ui.add_space(theme::SPACE_1);

                        // ---- 名称（限长省略） ----
                        let shown = crate::gui::pages::tasks::fit_text(
                            ui,
                            &dep.title,
                            egui::FontId::proportional(theme::FONT_BODY),
                            palette.text,
                            name_width,
                        );
                        let name_color = if on || dep.installed {
                            palette.text
                        } else {
                            // 不安装：名字变淡，和灰底一致。
                            palette.text_dim
                        };
                        // 只有名字被折叠（补了省略号）时才挂悬浮全名；没折叠的话
                        // 整行都顶着一条重复的提示，反而挡视线。
                        let name_truncated = needs_full_name_hint(&shown, &dep.title);
                        let name_response = ui.add(
                            egui::Label::new(
                                egui::RichText::new(shown)
                                    .size(theme::FONT_BODY)
                                    .strong()
                                    .color(name_color),
                            )
                            .truncate(),
                        );
                        name_box = Some(name_response.rect);
                        if name_truncated {
                            name_response.on_hover_text(&dep.title);
                        }
                        // 两个平台都有这个项目：提前提醒「装哪边都行，别各装一份」。
                        if let Some(cross) = &dep.cross {
                            let label = format!(
                                "另见 {}",
                                if cross.platform == "modrinth" {
                                    "Modrinth"
                                } else {
                                    "CurseForge"
                                }
                            );
                            ui.label(
                                egui::RichText::new(label)
                                    .size(theme::FONT_SMALL)
                                    .color(palette.text_dim),
                            )
                            .on_hover_text(
                                "另一个平台也发布了这个项目：任选一边安装即可，两边都装会撞车",
                            );
                        }

                        // ---- 剩余空间推开，徽标与版本区贴右对齐 ----
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if installing {
                                // 安装进行中：版本区换成一句状态，下拉不可用。
                                ui.label(
                                    egui::RichText::new("正在安装")
                                        .size(theme::FONT_SMALL)
                                        .color(palette.accent),
                                );
                            } else {
                                let (rect, label, truncated) =
                                    draw_version_area(ui, palette, dep, installing);
                                version_rect = Some(rect);
                                version_label = Some(label);
                                version_truncated = truncated;
                            }
                            ui.add_space(theme::SPACE_2);
                            if !badge_text.is_empty() {
                                ui.label(
                                    egui::RichText::new(badge_text)
                                        .size(theme::FONT_SMALL)
                                        .strong()
                                        .color(badge_color),
                                );
                            }
                        });
                    });
                })
                .response
        })
        .inner;

    // 层级导引线：卡片之间的缩进只有 16px，在 500 多像素宽的卡片上几乎看不出来，
    // 光凭左右边缘分不清谁是谁的子项。这里在缩进缝里画竖线（每个祖先一列），
    // 再画一小段横线接到卡片上，像树形目录一样把层级挑明。
    if dep.depth > 0 {
        let spacing_y = ui.spacing().item_spacing.y;
        // 竖线上下各探出半个行距，相邻行的线才能接成一条，不会一截一截断开。
        let top = response.rect.top() - spacing_y * 0.5;
        let bottom = response.rect.bottom() + spacing_y * 0.5;
        let stroke = egui::Stroke::new(1.0, theme::blend(palette.border, palette.text_dim, 0.35));
        let painter = ui.painter();
        for level in 1..=dep.depth {
            let x = response.rect.left() - (f32::from(level) - 0.5) * indent_per_level;
            painter.vline(x, top..=bottom, stroke);
            if level == dep.depth {
                painter.hline(x..=response.rect.left(), response.rect.center().y, stroke);
            }
        }
    }

    // 整卡点击切换：版本区那一块不参与——**但只在它确实是个版本选择区时**。
    // 不安装时版本框不属于安装区，点它就等于「我要装」，要交回整卡切换。
    // `interact` 只认整卡矩形，分不清「点在版本框边上」，所以这里用指针位置判断。
    let version_is_zone = version_box_is_zone(dep, installing);
    if clickable {
        // 指针是否停在「版本选择区」里（悬停与按下都按这个算）。
        let over_version_area = version_is_zone
            && version_rect.is_some_and(|rect| {
                ui.ctx()
                    .pointer_latest_pos()
                    .is_some_and(|pos| rect.contains(pos))
            });
        let response = response.interact(egui::Sense::click());
        if response.hovered() && !over_version_area {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if !over_version_area && response.clicked() {
            *toggle_dep = Some(dep_index);
        }
    }

    // 版本框的交互放在整卡 `interact` **之后**注册：egui 里重叠区域由后注册的
    // 控件接管点击。放在前面会被整卡抢走，表现为「点版本框没反应、版本切不了」。
    if let (Some(rect), Some(label)) = (version_rect, version_label.as_deref()) {
        version_dropdown(
            ui,
            dep,
            dep_index,
            installing,
            VersionBox {
                rect,
                label,
                truncated: version_truncated,
            },
            selections,
            pick_dep,
        );
    }
    // 把两个矩形交回去：`card` 用来断言缩进/宽度，`version` 让测试能精确点到
    // 「版本区」。正常调用方忽略。
    RowBoxes {
        card: response.rect,
        version: version_rect,
        icon: icon_box,
        dot: dot_box,
        name: name_box,
    }
}

/// 一行依赖画完之后的几何信息（只给测试与调用方定位用）。
///
/// 正式路径不读这两个字段（它们只服务于无窗口测试里的断言），
/// 所以非测试构建下放过 dead_code。
#[cfg_attr(not(test), allow(dead_code))]
struct RowBoxes {
    /// 整张卡片的矩形。
    card: egui::Rect,
    /// 版本框的矩形；正在安装或已安装时是 `None`。
    version: Option<egui::Rect>,
    /// 下面三个只为「垂直居中」这类版式断言服务。
    icon: Option<egui::Rect>,
    dot: Option<egui::Rect>,
    name: Option<egui::Rect>,
}

/// 文字被折叠（`fit_text` 补了省略号）时才需要挂悬浮全名。
///
/// 没折叠时整块都顶着一条重复的提示，既挡视线又没信息量。
fn needs_full_name_hint(shown: &str, full: &str) -> bool {
    shown != full
}

/// 让某块区域里的滚动条**看得见**。
///
/// 全局滚动条是悬浮式（悬停才浮出），长列表用不了；换成常显之后还有个坑：
/// `ScrollStyle::solid()` 的手柄色取 `visuals.widgets.inactive.bg_fill`，而主题里
/// 那个值是 `palette.elevated`——和卡片底色几乎一样，画了等于没画。
/// 这里改成 `foreground_color` 取色，并把 fg_stroke 调成「边框与次要文字之间」的灰。
fn make_scroll_bars_visible(ui: &mut egui::Ui, palette: &theme::Palette) {
    let mut scroll = egui::style::ScrollStyle::solid();
    scroll.foreground_color = true;
    let style = ui.style_mut();
    style.spacing.scroll = scroll;
    style.visuals.widgets.inactive.fg_stroke.color =
        theme::blend(palette.border, palette.text_dim, 0.55);
}

/// 主版本选择面板：三栏列表（版本名 / 类型标签 / 发布日期）。
///
/// 收起时是一行选择框，展开是这张表；版式和「安装原版」那套一致。
/// 不做搜索与类型筛选——版本数量通常不大，多两行控件反而占地方。
fn draw_version_panel(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    versions: &[crate::core::market::MarketVersion],
    selected: Option<usize>,
    picked: &mut Option<usize>,
) {
    use crate::gui::pages::home;

    egui::Frame::new()
        .fill(palette.bg)
        .stroke(egui::Stroke::new(1.0, palette.border))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_BUTTON))
        .inner_margin(theme::SPACE_2 as i8)
        .show(ui, |ui| {
            if versions.is_empty() {
                theme::hint(ui, palette, "没有可用版本");
                return;
            }
            make_scroll_bars_visible(ui, palette);
            egui::ScrollArea::vertical()
                .id_salt("market_version_panel")
                .max_height(220.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (index, version) in versions.iter().enumerate() {
                        let date = version
                            .published
                            .as_deref()
                            .unwrap_or_default()
                            .get(..10)
                            .unwrap_or_default();
                        if home::three_column_row(
                            ui,
                            *palette,
                            &version.name,
                            Some(version.kind_label()),
                            (!date.is_empty()).then_some(date),
                            selected == Some(index),
                        )
                        .clicked()
                        {
                            *picked = Some(index);
                        }
                    }
                });
        });
}

/// 依赖列表的可视高度：只取整行，避免卡片被切断。
///
/// 行距 = 卡片高 + `item_spacing.y`。卡片高 = 控件高 + 上下内边距
/// （`SPACE_2 + 2` 各一边）+ 上下边框各 1px。
fn dependency_list_height(screen_height: f32, spacing_y: f32) -> f32 {
    let card_height = theme::CONTROL_HEIGHT + 2.0 * (theme::SPACE_2 + 2.0) + 2.0;
    let stride = card_height + spacing_y;
    let want = (screen_height * 0.32).clamp(120.0, 300.0);
    let rows = ((want + spacing_y) / stride).floor().max(1.0);
    rows * stride - spacing_y
}

/// 版本框算不算「安装区」的一部分：会安装、没装过、也没在装。
///
/// 在这个状态下点版本框**不能**切换装/不装——它是版本选择区。
/// 反过来，不安装时版本框不属于安装区，点它就等于表达「我要装」，
/// 应当照常切换装/不装。
fn version_box_is_zone(dep: &DepChoice, installing: bool) -> bool {
    !installing && dep.including && !dep.installed
}

/// 版本框能不能真的展开下拉：是安装区，**且版本列表已经到手**。
///
/// 版本还没拉回来（或拉失败）时不展开——否则会弹出一个空的选择栏，
/// 看着像「有得选」，其实一项都没有。
fn version_box_can_open(dep: &DepChoice, installing: bool) -> bool {
    version_box_is_zone(dep, installing) && !dep.versions.is_empty()
}

/// 依赖行右侧的固定宽度区域：只负责**画**，不注册交互也不开下拉。
///
/// 宽度由 [`DEP_VERSION_WIDTH`] 常数决定，不交给 `ComboBox` 自己算（它会把按钮
/// 收缩到文字宽度，几步就会让各行的框宽窄不一）。这里先用 `allocate_exact_size`
/// 占好这一格，再手动画按钮外观和文字，内容超长用 `fit_text` 截断。
///
/// 交互必须留给 [`version_dropdown`] 在**整卡点击注册之后**做：egui 里重叠区域
/// 由后注册的控件接管点击，先注册的版本框会被整卡的 `interact` 抢走，
/// 表现为「点版本框没反应、版本切不了」。
///
/// 返回 `(矩形, 完整文案)`；文案给悬停提示用（框里显示的是截断版）。
fn draw_version_area(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    dep: &DepChoice,
    installing: bool,
) -> (egui::Rect, String, bool) {
    let on = dep.including && !dep.installed;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(DEP_VERSION_WIDTH, theme::CONTROL_HEIGHT),
        egui::Sense::hover(),
    );
    let radius = egui::CornerRadius::same(theme::RADIUS_BUTTON);
    let (fill, stroke, text_color) = if on {
        (
            palette.panel,
            egui::Stroke::new(1.0, palette.border),
            palette.text,
        )
    } else {
        // 不安装：整块变灰（这就是「灰色 = 不安装」那个信号）。
        (
            theme::blend(palette.panel, palette.text, 0.07),
            egui::Stroke::new(1.0, theme::blend(palette.panel, palette.border, 0.7)),
            palette.text_disabled,
        )
    };
    ui.painter()
        .rect(rect, radius, fill, stroke, egui::StrokeKind::Inside);
    let arrow_width = theme::SPACE_4;
    let label = if on {
        dep.selected
            .and_then(|index| dep.versions.get(index))
            .map(|version| version.name.clone())
            .unwrap_or_else(|| {
                if dep.loading {
                    "加载中…".to_owned()
                } else if dep.error.is_some() {
                    "加载失败".to_owned()
                } else {
                    "请选择版本".to_owned()
                }
            })
    } else if dep.installed {
        // 已安装的项目：状态只在这里说一次，名字后面不再重复。
        "已安装".to_owned()
    } else {
        "不安装".to_owned()
    };
    let shown = crate::gui::pages::tasks::fit_text(
        ui,
        &label,
        egui::FontId::proportional(theme::FONT_SMALL),
        text_color,
        DEP_VERSION_WIDTH - theme::SPACE_3 * 2.0 - arrow_width,
    );
    let text_pos = egui::pos2(rect.left() + theme::SPACE_3, rect.center().y);
    ui.painter().text(
        text_pos,
        egui::Align2::LEFT_CENTER,
        &shown,
        egui::FontId::proportional(theme::FONT_SMALL),
        text_color,
    );
    if version_box_can_open(dep, installing) {
        // 箭头画在右侧固定位置，和文字截断互不影响。
        let center = egui::pos2(
            rect.right() - theme::SPACE_3 - arrow_width / 2.0,
            rect.center().y,
        );
        let half = 4.0;
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(center.x - half, center.y - half * 0.5),
                egui::pos2(center.x + half, center.y - half * 0.5),
                egui::pos2(center.x, center.y + half * 0.7),
            ],
            palette.text_dim,
            egui::Stroke::NONE,
        ));
    }
    (rect, label.clone(), needs_full_name_hint(&shown, &label))
}

/// 版本框的交互与下拉：**必须在整卡点击注册之后调用**（见 [`draw_version_area`]）。
///
/// 只在「会安装、且还没开始装」时才有交互；不安装时整块是灰的，点了什么都不做，
/// 也绝不能变成「切换装/不装」。
/// 版本框画在哪儿、悬停提示什么——由 [`draw_version_area`] 交回来。
struct VersionBox<'a> {
    rect: egui::Rect,
    /// 完整文案（框里显示的可能是截断版）。
    label: &'a str,
    /// 框内文字是否被截断——只有截断了才值得挂悬浮提示。
    truncated: bool,
}

fn version_dropdown(
    ui: &mut egui::Ui,
    dep: &DepChoice,
    dep_index: usize,
    installing: bool,
    version_box: VersionBox<'_>,
    selections: &mut [usize],
    pick_dep: &mut Option<(usize, usize)>,
) {
    let VersionBox {
        rect,
        label,
        truncated,
    } = version_box;
    if !version_box_can_open(dep, installing) {
        // 没版本可选的（还在加载 / 加载失败 / 不安装 / 已安装）不注册交互：
        // 这次点击自然落回整卡，该切装/不装的切换、该无反应的无反应。
        return;
    }
    // id 里带上项目 id 与行下标：前者让顺序变化时下拉不会串到别的依赖上，
    // 后者保证同一个项目 id 出现两次（理论上不该有）时也不会 id 冲突——
    // 冲突会让 egui 画出一条调试警告，并把 🔥 塞进界面。
    let id = ui
        .scope_id()
        .with(("dep_version", dep.project_id.as_str(), dep_index));
    let response = ui.interact(rect, id, egui::Sense::click());
    let response = if truncated {
        response.on_hover_text(label)
    } else {
        response
    };
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    // 点下拉时这次的点击被 `from_toggle_button_response` 消费掉，不会再冒泡成
    // 「切换装/不装」——整卡那边的点击本来就因为区域重叠判给了这里。
    egui::Popup::from_toggle_button_response(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .width(DEP_VERSION_WIDTH)
        .show(|ui| {
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    for (version_index, version) in dep.versions.iter().enumerate() {
                        ui.selectable_value(
                            &mut selections[dep_index],
                            version_index,
                            egui::RichText::new(&version.name).size(theme::FONT_SMALL),
                        )
                        .clicked()
                        .then(|| *pick_dep = Some((dep_index, version_index)));
                    }
                });
        });
}

/// 依赖行的外框：所有行统一白底 + 普通边框（装/不装不靠卡片底色区分）。
///
/// 只用 `Frame` 的 fill/stroke，不再手动 `painter().rect`——手动画容易用错矩形
/// （之前在闭包里用 `ui.max_rect()` 把上下的按钮都盖住了）。
fn dependency_frame(palette: &theme::Palette) -> egui::Frame {
    let (fill, stroke) = (palette.panel, egui::Stroke::new(1.0, palette.border));
    egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
        .inner_margin(egui::Margin::same(theme::SPACE_2 as i8 + 2))
}

/// 把后台的原始失败信息压成一句人话（完整原文去任务面板/日志里看）。
fn friendly_install_error(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if lower.contains("tls") || lower.contains("peer closed") || lower.contains("eof") {
        "下载连接被服务器中断，已自动重试仍失败，请稍后再试。"
    } else if lower.contains("http 404") || lower.contains("http 403") {
        "下载地址已失效（文件可能被作者删除），换一个版本试试。"
    } else if message.contains("已存在同名文件") {
        "mods 里已有同名文件，先删除或改名再装。"
    } else if lower.contains("timed out") || lower.contains("timeout") || message.contains("超时")
    {
        "下载超时，请检查网络后重试。"
    } else if message.contains("已取消") {
        "已取消安装。"
    } else {
        "安装失败，详细原因见任务面板。"
    }
}

/// 安装弹层里的进度块：一条按字节推进的细进度条，下面是「文件名 · 已下 / 总量」。
///
/// 不再画整批的 `ProgressBar`（阶段 · 0/1 · 速度 · 剩 N 秒）：绝大多数安装只装一个
/// jar，那行信息全是「文件 · 0/1」这种噪音，真正有用的是当前文件下了多少。
fn draw_install_progress(ui: &mut egui::Ui, palette: &theme::Palette, live: &InstallLive) {
    let width = ui.available_width().min(520.0);
    let format_bytes = |bytes: u64| crate::gui::tasks::format_size(bytes as f64);

    // 正在下文件：整批比例 = 已完成文件 + 当前文件字节比例，只装一个时就是文件自己的进度；
    // 还没开始下（解析依赖 / 排队）时按 0 画，细进度条照样出现，看得出在等。
    super::thin_progress(
        ui,
        palette,
        live.fraction,
        super::progress_color_for_state(palette, live.state),
        width,
    );
    ui.add_space(theme::SPACE_1);
    let mut detail: Vec<String> = Vec::new();
    if let Some(file) = &live.current_file {
        detail.push(crate::gui::tasks::short_name(file));
        if let Some(total) = live.file_total.filter(|total| *total > 0) {
            detail.push(format!(
                "{} / {}",
                format_bytes(live.file_done),
                format_bytes(total)
            ));
        } else if live.file_done > 0 {
            detail.push(format!("已下载 {}", format_bytes(live.file_done)));
        }
    } else if let Some(stage) = live.stage {
        detail.push(stage.label().to_owned());
    } else {
        detail.push("准备中…".to_owned());
    }
    if live.attempt > 1 {
        // 断流重下：进度从 0 重来，得说清楚是重试而不是倒着走。
        detail.push(format!("连接中断，重试 {}/3", live.attempt));
    }
    ui.label(
        egui::RichText::new(detail.join(" · "))
            .size(theme::FONT_SMALL)
            .color(palette.text_dim),
    );

    // 取消/失败留一句话，别让弹层看起来还在正常跑。
    match live.state {
        TaskState::Cancelled => theme::hint(ui, palette, "已取消安装，已完成的部分保留。"),
        TaskState::Failed => {
            if let Some(error) = &live.error {
                // 原始错误往往是几百字的 reqwest 串（还夹着文档链接），弹层只放一句能看懂的话。
                ui.label(
                    egui::RichText::new(friendly_install_error(error))
                        .size(theme::FONT_SMALL)
                        .color(palette.danger),
                );
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::friendly_install_error;

    /// 列表高度必须对齐整行，别把卡片切一半。
    mod list_height {
        use super::super::dependency_list_height;
        use crate::gui::theme::{CONTROL_HEIGHT, SPACE_2};

        #[test]
        fn height_is_a_whole_number_of_rows() {
            let spacing = 8.0;
            let stride = CONTROL_HEIGHT + 2.0 * (SPACE_2 + 2.0) + 2.0 + spacing;
            for screen in [400.0, 700.0, 1000.0, 1400.0] {
                let h = dependency_list_height(screen, spacing);
                // 高度必须是「n 行 + (n-1) 个间距」：除回去不能有余数。
                let rows = (h + spacing) / stride;
                assert!(
                    (rows - rows.round()).abs() < 1e-3,
                    "屏幕 {screen} 高时算出的列表高度 {h} 不是整行（{rows} 行）"
                );
                assert!(h >= stride - spacing, "至少要放得下一行");
            }
        }

        #[test]
        fn very_short_screen_still_fits_one_row() {
            // 窗口很矮时落到 clamp 下界，仍然要能完整显示一行，而不是半行。
            let spacing = 8.0;
            let h = dependency_list_height(200.0, spacing);
            let stride = CONTROL_HEIGHT + 2.0 * (SPACE_2 + 2.0) + 2.0 + spacing;
            assert!(h >= stride - spacing - 0.5, "至少一整行，实际 {h}");
        }
    }

    /// 版本框两个判定的纯逻辑（不涉及绘制，直接锁规则）。
    mod version_box_rules {
        use super::super::{version_box_can_open, version_box_is_zone};
        use super::dependency_row_clicks::dep_with;

        #[test]
        fn cannot_open_before_versions_are_loaded() {
            // 版本还没拉回来（或拉失败）：能展开的话会弹出一个空选择栏，
            // 看着像「有得选」其实一项都没有。
            assert!(!version_box_can_open(&dep_with(true, false), false));
            assert!(version_box_can_open(&dep_with(true, true), false));
        }

        #[test]
        fn not_including_is_not_a_version_zone() {
            // 不安装时版本框不属于安装区 → 点击要交回整卡去切换装/不装。
            assert!(!version_box_is_zone(&dep_with(false, true), false));
            assert!(!version_box_can_open(&dep_with(false, true), false));
            assert!(version_box_is_zone(&dep_with(true, true), false));
        }

        #[test]
        fn installing_disables_the_zone() {
            // 安装已经在跑：整行只读，版本框没有交互。
            assert!(!version_box_is_zone(&dep_with(true, true), true));
            assert!(!version_box_can_open(&dep_with(true, true), true));
        }
    }

    /// 依赖行交互的回归测试。
    ///
    /// 之前的 bug：版本框的点击先注册，整卡的 `interact` 后注册又覆盖了同一块区域，
    /// egui 把按下判给整卡，于是「点版本框」永远打不开下拉、也切不了版本。
    mod dependency_row_clicks {
        use eframe::egui;
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;

        use super::super::dependency_row;
        use crate::core::market::{DependencyKind, MarketVersion};
        use crate::gui::app::DepChoice;
        use crate::gui::theme;

        /// 一行三选一的依赖，默认「会安装」。
        fn dep() -> DepChoice {
            dep_with(true, true)
        }

        /// 可调「是否纳入安装 / 版本是否已加载」的依赖。
        pub(super) fn dep_with(including: bool, versions_loaded: bool) -> DepChoice {
            let version = |name: &str| MarketVersion {
                id: name.to_owned(),
                name: name.to_owned(),
                kind: "release".to_owned(),
                published: None,
                file_name: format!("{name}.jar"),
                download_url: "https://example.invalid/x.jar".to_owned(),
                sha1: None,
                file_size: None,
                dependencies: Vec::new(),
            };
            DepChoice {
                project_id: "AANobbMI".to_owned(),
                request: 1,
                title: "Sodium".to_owned(),
                titled: true,
                icon_url: None,
                title_request: None,
                cross: None,
                cross_installed: None,
                file_present: false,
                kind: DependencyKind::Required,
                including,
                installed: false,
                versions: if versions_loaded {
                    vec![version("0.6.13"), version("0.6.12"), version("0.6.11")]
                } else {
                    Vec::new()
                },
                selected: if versions_loaded { Some(0) } else { None },
                loading: false,
                error: None,
                previous_want: true,
                depth: 0,
                pending_children: Vec::new(),
                forced_wanted: None,
                disabled_by_parent: false,
            }
        }

        /// 这一帧的交互结果。
        #[derive(Default)]
        struct Row {
            toggle: Option<usize>,
            pick: Option<(usize, usize)>,
            selections: Vec<usize>,
            version_rect: Option<egui::Rect>,
        }

        /// 把「点某处」送进去：先移动指针再按下抬起，和真实点击一致。
        fn click_at(harness: &mut Harness<'static, Row>, pos: egui::Pos2) {
            harness.event(egui::Event::PointerMoved(pos));
            for pressed in [true, false] {
                harness.event(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                });
            }
        }

        fn harness_of(dep: DepChoice) -> Harness<'static, Row> {
            let palette = theme::DARK;
            let mut harness = Harness::new_ui_state(
                move |ui, row: &mut Row| {
                    // 行里有中文徽标（「必须」）；harness 默认字体没有 CJK，不装会 panic。
                    theme::install_fonts(ui.ctx());
                    if row.selections.is_empty() {
                        row.selections = vec![0; 3];
                    }
                    let mut toggle = row.toggle;
                    let mut pick = row.pick;
                    row.version_rect = dependency_row(
                        ui,
                        &palette,
                        &dep,
                        0,
                        None,
                        false,
                        &mut row.selections,
                        &mut toggle,
                        &mut pick,
                    )
                    .version;
                    row.toggle = toggle;
                    row.pick = pick;
                },
                Row::default(),
            );
            harness.set_size(egui::vec2(600.0, 120.0));
            harness.run();
            harness
        }

        fn harness() -> Harness<'static, Row> {
            harness_of(dep())
        }

        #[test]
        fn clicking_version_box_opens_the_dropdown() {
            let mut harness = harness();
            let rect = harness.state().version_rect.expect("版本框应当画出来了");
            click_at(&mut harness, rect.center());
            harness.run();

            // 下拉里的三行版本应当出现在辅助功能树上。
            assert!(
                harness.query_by_label("0.6.12").is_some(),
                "点版本框后应当展开版本列表"
            );
        }

        #[test]
        fn clicking_version_box_does_not_toggle_install() {
            let mut harness = harness();
            let rect = harness.state().version_rect.expect("版本框应当画出来了");
            click_at(&mut harness, rect.center());
            harness.run();
            assert_eq!(
                harness.state().toggle,
                None,
                "点版本区不能变成「切换装/不装」"
            );
        }

        #[test]
        fn picking_a_version_reports_it() {
            let mut harness = harness();
            let rect = harness.state().version_rect.expect("版本框应当画出来了");
            click_at(&mut harness, rect.center());
            harness.run();

            harness.get_by_label("0.6.12").click();
            harness.run();
            assert_eq!(
                harness.state().pick,
                Some((0, 1)),
                "点第二项应当报告 (依赖下标 0, 版本下标 1)"
            );
        }

        /// 卡片间距只能由 `item_spacing` 决定。
        ///
        /// 之前这里既 `add_space(SPACE_2)` 又吃全局 `item_spacing = SPACE_2`，
        /// 实测变成 16px（截图量出来的），和声明的 8px 对不上。这条测试直接量
        /// 两行之间的实际间隙，谁再往里塞 `add_space` 就会失败。
        #[test]
        fn card_gap_is_item_spacing_only() {
            use crate::gui::theme::{CONTROL_HEIGHT, SPACE_2};

            let mut harness = Harness::new_ui_state(
                |ui, out: &mut (f32, f32, f32)| {
                    theme::install_fonts(ui.ctx());
                    theme::apply(ui.ctx(), &theme::DARK);
                    let dep = dep_with(true, true);
                    let mut selections = vec![0usize; 1];
                    let mut toggle = None;
                    let mut pick = None;
                    let first = dependency_row(
                        ui,
                        &theme::DARK,
                        &dep,
                        0,
                        None,
                        false,
                        &mut selections,
                        &mut toggle,
                        &mut pick,
                    )
                    .version
                    .expect("版本框应画出来");
                    let second = dependency_row(
                        ui,
                        &theme::DARK,
                        &dep,
                        1,
                        None,
                        false,
                        &mut selections,
                        &mut toggle,
                        &mut pick,
                    )
                    .version
                    .expect("版本框应画出来");
                    out.0 = first.center().y;
                    out.1 = second.center().y;
                    out.2 = ui.spacing().item_spacing.y;
                },
                (0.0, 0.0, 0.0),
            );
            harness.set_size(egui::vec2(600.0, 300.0));
            harness.run();

            let (first_y, second_y, spacing) = *harness.state();
            // 行高 = 控件高 + 上下内边距（SPACE_2+2 各一边）+ 上下边框各 1px。
            let row_height = CONTROL_HEIGHT + 2.0 * (SPACE_2 + 2.0) + 2.0;
            let gap = (second_y - first_y) - row_height;
            assert!(
                (gap - spacing).abs() < 0.5,
                "卡片间隙应等于 item_spacing（{spacing}），实际 {gap}；\
                 是不是又在循环里加了 add_space？"
            );
        }

        /// 子依赖的卡片要**变窄并右移**（真嵌套），而不是卡片一样宽、只把内容挪进去。
        ///
        /// 版本框贴右对齐，所以卡片变窄时它整体左移：用它左右边的差值就能量出缩进。
        /// 实测卡片高度，校验 `dependency_list_height` 里那条假设没跑偏。
        ///
        /// 那个函数按「卡片高 = 控件高 + 内边距 + 边框」推算行距；这里用真实渲染
        /// 出来的高度对账，改了内边距/控件高而忘了同步公式时这条会先失败。
        /// 「要不要挂悬浮全名」的规则：只有文字被折叠（补了省略号）才要。
        #[test]
        fn hint_only_when_text_was_truncated() {
            use super::super::needs_full_name_hint;

            // 没超宽：`fit_text` 原样返回，不该提示。
            assert!(!needs_full_name_hint("Sodium", "Sodium"));
            // 超宽：补了省略号，提示完整名字。
            assert!(needs_full_name_hint("Apothic Attri…", "Apothic Attributes"));
            assert!(needs_full_name_hint("…", "Very Long Mod Name"));
        }

        /// 卡片里的图标 / 状态点 / 名称 / 版本框都要垂直居中。
        #[test]
        fn row_parts_are_vertically_centered() {
            let mut harness = Harness::new_ui_state(
                |ui, out: &mut Vec<(&'static str, f32, f32)>| {
                    theme::install_fonts(ui.ctx());
                    theme::apply(ui.ctx(), &theme::DARK);
                    let mut selections = vec![0usize; 1];
                    let mut toggle = None;
                    let mut pick = None;
                    let row = dependency_row(
                        ui,
                        &theme::DARK,
                        &dep_with(true, true),
                        0,
                        None,
                        false,
                        &mut selections,
                        &mut toggle,
                        &mut pick,
                    );
                    let cy = row.card.center().y;
                    out.push(("card", cy, cy));
                    if let Some(r) = row.icon {
                        out.push(("icon", r.center().y, cy));
                    }
                    if let Some(r) = row.dot {
                        out.push(("dot", r.center().y, cy));
                    }
                    if let Some(r) = row.name {
                        out.push(("name", r.center().y, cy));
                    }
                    if let Some(r) = row.version {
                        out.push(("version", r.center().y, cy));
                    }
                },
                Vec::new(),
            );
            harness.set_size(egui::vec2(600.0, 120.0));
            harness.run();

            let rows = harness.state().clone();
            assert!(rows.len() >= 5, "图标/点/名称/版本框都应画出来：{rows:?}");
            for (what, actual, expected) in rows {
                assert!(
                    (actual - expected).abs() < 1.0,
                    "{what} 的中心 {actual} 应等于卡片中心 {expected}"
                );
            }
        }

        #[test]
        fn card_height_matches_the_layout_formula() {
            use crate::gui::theme::{CONTROL_HEIGHT, SPACE_2};

            let mut harness = Harness::new_ui_state(
                |ui, out: &mut f32| {
                    theme::install_fonts(ui.ctx());
                    theme::apply(ui.ctx(), &theme::DARK);
                    let mut selections = vec![0usize; 1];
                    let mut toggle = None;
                    let mut pick = None;
                    let row = dependency_row(
                        ui,
                        &theme::DARK,
                        &dep_with(true, true),
                        0,
                        None,
                        false,
                        &mut selections,
                        &mut toggle,
                        &mut pick,
                    );
                    *out = row.card.height();
                },
                0.0,
            );
            harness.set_size(egui::vec2(600.0, 200.0));
            harness.run();

            let actual = *harness.state();
            let expected = CONTROL_HEIGHT + 2.0 * (SPACE_2 + 2.0) + 2.0;
            assert!(
                (actual - expected).abs() < 0.5,
                "卡片实测高 {actual}px，公式算是 {expected}px——`dependency_list_height` 要同步"
            );
        }

        #[test]
        fn nested_card_is_indented_not_full_width() {
            use crate::gui::theme::SPACE_4;

            let mut harness = Harness::new_ui_state(
                |ui, out: &mut (f32, f32)| {
                    theme::install_fonts(ui.ctx());
                    theme::apply(ui.ctx(), &theme::DARK);
                    let mut selections = vec![0usize; 1];
                    let mut toggle = None;
                    let mut pick = None;

                    let mut root = dep_with(true, true);
                    root.depth = 0;
                    let parent = dependency_row(
                        ui,
                        &theme::DARK,
                        &root,
                        0,
                        None,
                        false,
                        &mut selections,
                        &mut toggle,
                        &mut pick,
                    )
                    .card;

                    let mut child = dep_with(true, true);
                    child.project_id = "child-proj".to_owned();
                    child.depth = 1;
                    let nested = dependency_row(
                        ui,
                        &theme::DARK,
                        &child,
                        1,
                        None,
                        false,
                        &mut selections,
                        &mut toggle,
                        &mut pick,
                    )
                    .card;

                    out.0 = parent.left();
                    out.1 = nested.left();
                },
                (0.0, 0.0),
            );
            harness.set_size(egui::vec2(600.0, 300.0));
            harness.run();

            let (parent_left, child_left) = *harness.state();
            // 子卡片从父卡片左边缘往右挪一档（同时右边缘保持不变 → 卡片变窄）。
            let inset = child_left - parent_left;
            assert!(
                (inset - SPACE_4).abs() < 1.0,
                "子卡片应当缩进约 {SPACE_4}px（卡片变窄而不是内容平移），实际 {inset}px"
            );
        }

        #[test]
        fn no_versions_means_no_dropdown() {
            // 版本还没拉回来时点版本框不能弹出空的选择栏——那看着像「有得选」，
            // 实际一项都没有。此时它也不是「安装区」，不该顺手切掉装/不装。
            let mut harness = harness_of(dep_with(true, false));
            let rect = harness.state().version_rect.expect("版本框应当画出来了");
            click_at(&mut harness, rect.center());
            harness.run();
            assert_eq!(
                harness.state().toggle,
                None,
                "版本没加载好时点版本框不该切换装/不装"
            );
            assert!(
                harness.query_by_label("0.6.12").is_none(),
                "版本列表为空时不该展开下拉"
            );
        }

        #[test]
        fn clicking_version_box_when_not_including_toggles_install() {
            // 不安装时版本框不属于安装区：点它的意图就是「我要装」，应当切换装/不装。
            let mut harness = harness_of(dep_with(false, true));
            let rect = harness.state().version_rect.expect("版本框应当画出来了");
            click_at(&mut harness, rect.center());
            harness.run();
            assert_eq!(
                harness.state().toggle,
                Some(0),
                "不安装时点版本框应当切换成安装"
            );
        }

        #[test]
        fn clicking_the_row_toggles_install() {
            let mut harness = harness();
            // 点行左侧（名称区），远离版本框。
            click_at(&mut harness, egui::pos2(40.0, 20.0));
            harness.run();
            assert_eq!(
                harness.state().toggle,
                Some(0),
                "点行内其它位置应当切换装/不装"
            );
        }
    }

    /// 原始 reqwest 串（带文档链接、多层 cause）不能原样丢给用户。
    #[test]
    fn install_errors_are_reduced_to_a_sentence() {
        let tls = "安装 Iris 失败：下载模组失败：iris.jar：下载响应读取失败：error decoding \
                   response body: request or response body error: error reading a body from \
                   connection: peer closed connection without sending TLS close_notify: \
                   https://docs.rs/rustls/latest/rustls/manual/_03_howto/index.html#unexpected-eof";
        assert!(friendly_install_error(tls).contains("连接"));
        assert!(friendly_install_error("下载失败：x 返回 HTTP 404").contains("失效"));
        assert!(friendly_install_error("安装失败：a.jar 已存在同名文件").contains("同名"));
        assert!(friendly_install_error("完全看不懂的一场灾难").contains("任务面板"));
    }
}
