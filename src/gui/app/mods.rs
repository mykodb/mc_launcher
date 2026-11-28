//! `GuiApp` 的 mods 方法（从 app.rs 拆出）。
use super::*;

impl GuiApp {
    /// 当前详情实例的 `mods/` 目录。
    pub fn mods_dir(&self) -> Option<PathBuf> {
        let instance = self.detail.as_ref()?;
        Some(instance.dir(&self.paths).join(ContentKind::Mods.dir()))
    }

    /// 当前实例的检查作用域：实例名 + 加载器 + 游戏版本。
    /// 换了任何一个，之前的检查结果都不能再用（候选版本是按这三样筛的）。
    pub fn instance_scope_key(&self) -> String {
        let Some(instance) = &self.detail else {
            return String::new();
        };
        format!(
            "{}|{}|{}",
            instance.name,
            instance.loader.label(),
            instance.version
        )
    }

    /// 点「更新」按钮：弹窗立刻打开，里面显示已知的待更新项。
    ///
    /// 上一次检查还在 [`MOD_UPDATE_MIN_GAP`] 之内、且是同一个实例，就直接复用结果，
    /// 不再联网——网络抖动或手滑连点不该反复打接口。想强制重查点弹窗里的「刷新」。
    pub fn open_mod_updates(&mut self) {
        self.mods_updates_open = true;
        if self.mods_updates_loading {
            // 已经有检查在跑：等它回来即可，别开第二个。
            return;
        }
        if self.mods_updates_fresh() {
            self.mods_updates_cached = true;
            return;
        }
        self.start_mod_update_check();
    }

    /// 上一次检查是不是「够新」，可以直接复用。
    pub fn mods_updates_fresh(&self) -> bool {
        let Some((at, _)) = self.mods_updates_checked_at else {
            return false;
        };
        self.mods_updates_scope.as_deref() == Some(&self.instance_scope_key())
            && at.elapsed() < MOD_UPDATE_MIN_GAP
    }

    /// 更新弹窗顶部那一行状态；没有要说的就返回 `None`（不占地方）。
    ///
    /// 只在三种情况下有内容：正在检查、正在更新（带进度和当前文件）、结果是缓存。
    pub fn mods_updates_banner(&self) -> Option<String> {
        if self.mods_updates_loading {
            return Some("正在检查更新，进度在任务栏里；查到的新版本会出现在下面。".to_owned());
        }
        // 更新进行中：就近给一行进度，别逼用户去任务抽屉里找。
        if self.mods_updates_running {
            let progress = self
                .mods_updates_task
                .and_then(|id| self.tasks.iter().find(|task| task.id == id))
                .map(|task| {
                    let current = task
                        .current_file
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .unwrap_or("");
                    if task.total > 0 && current.is_empty() {
                        format!("（{}/{}）", task.done, task.total)
                    } else if current.is_empty() {
                        String::new()
                    } else if task.total > 0 {
                        format!("（{}/{}）{current}", task.done, task.total)
                    } else {
                        format!(" {current}")
                    }
                })
                .unwrap_or_default();
            return Some(format!("正在更新…{progress}"));
        }
        if self.mods_updates_cached {
            return Some(
                "这是几分钟内的检查结果，没有重新联网。想强制重查点右上角「刷新」。".to_owned(),
            );
        }
        None
    }

    /// 距离上次检查过了多久（弹窗里显示「上次检查 N 分钟前」；`None` 表示这个实例还没查过）。
    pub fn mods_updates_age(&self) -> Option<std::time::Duration> {
        let (at, _) = self.mods_updates_checked_at?;
        if self.mods_updates_scope.as_deref() != Some(&self.instance_scope_key()) {
            return None;
        }
        Some(at.elapsed())
    }

    /// 起一次真的检查：清掉旧结果，在任务抽屉里挂一行任务，把请求发给后台。
    pub fn start_mod_update_check(&mut self) {
        if self.mods_updates_loading {
            return;
        }
        let items = self.collect_mod_update_items();
        if items.is_empty() {
            self.mods_updates.clear();
            self.mods_updates_checked.clear();
            self.mods_updates_done = 0;
            self.mods_updates_total = 0;
            self.mods_updates_current = None;
            self.mods_updates_cached = false;
            // 没有可查的来源也算「查过了」：否则每点一次都会再来一遍空检查。
            self.mods_updates_checked_at = Some((Instant::now(), 0));
            self.mods_updates_scope = Some(self.instance_scope_key());
            self.notify("没有可检查来源的模组");
            return;
        }
        let (game_version, loader) = match &self.detail {
            Some(instance) => (
                instance.version.clone(),
                Some(instance.loader)
                    .filter(|loader| *loader != crate::core::instance::LoaderKind::None),
            ),
            None => return,
        };

        let total = items.len();
        let title = self
            .detail
            .as_ref()
            .map(|instance| instance.name.clone())
            .unwrap_or_default();
        let task = self.new_task(TaskKind::CheckModUpdates, title);
        if let Some(row) = self.tasks.iter_mut().find(|row| row.id == task) {
            row.state = TaskState::Running;
            row.start_counting(total);
        }

        self.mods_updates_request = self.mods_updates_request.wrapping_add(1);
        self.mods_updates_loading = true;
        self.mods_updates_task = Some(task);
        self.mods_updates_cached = false;
        self.mods_updates.clear();
        self.mods_updates_checked.clear();
        self.mods_updates_status.clear();
        self.mods_updates_scope = Some(self.instance_scope_key());
        self.mods_updates_done = 0;
        self.mods_updates_total = total;
        self.mods_updates_current = None;
        self.bridge.send(Command::CheckModUpdates {
            task,
            request: self.mods_updates_request,
            items,
            game_version,
            loader,
        });
    }

    /// 挑出这次要查的条目：relations 里有来源记录（平台 + 项目 id）的模组文件。
    /// 同一个项目只发一条（按文件名去重）。
    fn collect_mod_update_items(&self) -> Vec<crate::core::market::UpdateItem> {
        let Some(scan) = self.scan.as_ref() else {
            return Vec::new();
        };
        let mut by_file: std::collections::HashMap<&str, &crate::core::relations::RelationEntry> =
            std::collections::HashMap::new();
        for entry in self.market_installed.values() {
            by_file.insert(entry.file_name.as_str(), entry);
        }

        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for row in &scan.entries {
            if row.is_dir {
                continue;
            }
            let base = row
                .name
                .strip_suffix(crate::core::mods::DISABLED_SUFFIX)
                .unwrap_or(&row.name);
            let Some(entry) = by_file.get(base) else {
                continue;
            };
            let Some(platform) = crate::core::market::MarketPlatform::parse(&entry.platform) else {
                continue;
            };
            if entry.project_id.is_empty() {
                continue;
            }
            if !seen.insert(row.name.clone()) {
                continue;
            }
            items.push(crate::core::market::UpdateItem {
                key: row.name.clone(),
                platform,
                project_id: entry.project_id.clone(),
                version_id: Some(entry.version_id.clone()).filter(|id| !id.is_empty()),
                version_name: Some(entry.version_name.clone()).filter(|name| !name.is_empty()),
                sha1: Some(entry.sha1.clone()).filter(|sha1| !sha1.is_empty()),
            });
        }
        items
    }

    /// 一条检查结果回来了：更新进度条与「正在查」的那一项。
    pub(super) fn bump_mod_update_progress(&mut self, finished_key: &str) {
        self.mods_updates_done = (self.mods_updates_done + 1).min(self.mods_updates_total.max(1));
        self.mods_updates_current = None;
        if let Some(id) = self.mods_updates_task
            && let Some(row) = self.tasks.iter_mut().find(|row| row.id == id)
        {
            row.set_current(finished_key.to_owned());
            row.sync_counting(self.mods_updates_done, None);
        }
    }

    /// 检查跑完了：收起任务行（成功的通知几秒后自己消失），记下检查时间。
    pub(super) fn finish_mod_update_check(&mut self, failed: usize) {
        self.mods_updates_loading = false;
        self.mods_updates_current = None;
        self.mods_updates_checked_at = Some((Instant::now(), self.mods_updates_total));
        let mut line = format!("已检查 {} 个模组", self.mods_updates_total);
        if failed > 0 {
            line.push_str(&format!("，{failed} 个检查失败"));
        }
        if let Some(id) = self.mods_updates_task.take()
            && let Some(row) = self.tasks.iter_mut().find(|row| row.id == id)
        {
            row.sync_counting(self.mods_updates_done, None);
            row.detail = line.clone();
            row.ended = Some(Instant::now());
            row.state = if self.mods_updates_done == 0 && failed > 0 {
                row.error = Some(format!("{failed} 个模组检查失败"));
                TaskState::Failed
            } else {
                TaskState::Succeeded
            };
        }
        let found = self.mods_updates.len();
        if found == 0 {
            self.notify(if failed > 0 {
                format!("检查更新失败（{failed} 个）")
            } else {
                "已是最新版本".to_owned()
            });
        } else {
            self.notify(format!("{found} 个模组可更新"));
        }
    }

    /// 弹窗里点了「更新」：把勾选的模组打包成一批交给后台逐条执行。
    pub fn start_mod_updates(&mut self) {
        if self.mods_updates_running {
            return;
        }
        let Some(mods_dir) = self.mods_dir() else {
            return;
        };
        let Some(instance) = &self.detail else {
            return;
        };
        let instance_dir = instance.dir(&self.paths);
        let tmp_dir = instance_dir.join(".mc_launcher").join("tmp");
        let items: Vec<crate::core::market::UpdateJob> = self
            .mods_updates
            .iter()
            .filter(|(key, _)| self.mods_updates_checked.contains(*key))
            .map(|(key, update)| crate::core::market::UpdateJob {
                key: key.clone(),
                update: update.clone(),
            })
            .collect();
        if items.is_empty() {
            return;
        }
        self.mods_update_request = self.mods_update_request.wrapping_add(1);
        self.mods_updates_running = true;
        for key in &self.mods_updates_checked {
            self.mods_updates_status
                .insert(key.clone(), "等待更新…".to_owned());
        }
        // 更新和安装一样走任务：进度、速度、取消都在任务抽屉里。
        let task = self.new_task(
            crate::gui::events::TaskKind::UpdateMods,
            format!("更新 {} 个模组", items.len()),
        );
        if let Some(each) = self.tasks.iter_mut().find(|each| each.id == task) {
            each.state = crate::gui::events::TaskState::Running;
        }
        self.mods_updates_task = Some(task);
        self.bridge.send(Command::ModUpdate {
            task,
            request: self.mods_update_request,
            instance_dir,
            mods_dir,
            tmp_dir,
            items,
        });
    }

    /// 重读 `mods/`：只把变了的东西应用上去，不整体重建扫描。外加固态改名（.disabled）
    /// 会认成同一份文件的改名，元数据/图标跟着迁过去，列表不会闪。
    pub fn rescan_mods(&mut self) {
        let Some(dir) = self.mods_dir() else {
            return;
        };
        let entries = crate::gui::modscan::read_entries(&dir, ContentKind::Mods);
        let Some(scan) = self.scan.as_ref() else {
            self.restart_mods_scan(dir, entries);
            return;
        };

        let new_names: HashSet<String> = entries.iter().map(|entry| entry.name.clone()).collect();
        let mut added = Vec::new();
        let mut content_changed = false;
        for entry in &entries {
            match scan.entries.iter().find(|old| old.name == entry.name) {
                Some(old) => content_changed |= old.size != entry.size,
                None => added.push(entry.clone()),
            }
        }
        let mut removed: Vec<(String, u64)> = scan
            .entries
            .iter()
            .filter(|old| !new_names.contains(&old.name))
            .map(|old| (old.name.clone(), old.size))
            .collect();

        if content_changed {
            // 同名文件内容被换了（外部替换/更新），元数据得重扫。
            self.restart_mods_scan(dir, entries);
            return;
        }
        if added.is_empty() && removed.is_empty() {
            return;
        }

        let normalized = |name: &str| -> String {
            name.strip_suffix(crate::core::mods::DISABLED_SUFFIX)
                .unwrap_or(name)
                .to_owned()
        };
        let mut renames: Vec<(String, String, bool)> = Vec::new();
        let mut remainder = Vec::new();
        for entry in added {
            let pos = removed.iter().position(|(name, size)| {
                *size == entry.size && normalized(name) == normalized(&entry.name)
            });
            match pos {
                Some(pos) => {
                    let (old_name, _) = removed.remove(pos);
                    renames.push((old_name, entry.name, entry.enabled));
                }
                None => remainder.push(entry),
            }
        }
        let ctx = self.ctx.clone();
        let cache_dir = self.paths.cache_dir();
        if let Some(scan) = self.scan.as_mut() {
            for (old_name, new_name, enabled) in &renames {
                scan.rename_entry(old_name, new_name, *enabled);
            }
            for (name, _) in &removed {
                scan.remove_entry(name);
            }
            // 真有新文件（拖进来/手动放进来）才补扫——只扫这几个，已有条目不动。
            if !remainder.is_empty() {
                scan.scan_more(ctx, cache_dir, dir.clone(), remainder);
            }
        }
        for (old_name, new_name, _) in &renames {
            if self.mods_selected.remove(old_name) {
                self.mods_selected.insert(new_name.clone());
            }
        }
        for (name, _) in &removed {
            self.mods_selected.remove(name);
        }
        if let Some(scan) = self.scan.as_ref() {
            let names: HashSet<&str> = scan
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect();
            self.mods_selected
                .retain(|key| names.contains(key.as_str()));
        }
        self.mods_anchor = None;
        self.mods_paint = None;
    }

    /// 目录变化大到需要重建：重新起一次扫描。
    pub(super) fn restart_mods_scan(
        &mut self,
        dir: PathBuf,
        entries: Vec<crate::gui::modscan::Entry>,
    ) {
        let keys: HashSet<&str> = entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| entry.key.as_str())
            .collect();
        self.mods_selected.retain(|key| keys.contains(key.as_str()));
        self.mods_anchor = None;
        self.mods_paint = None;
        self.scan = Some(crate::gui::modscan::start(
            self.ctx.clone(),
            self.paths.cache_dir(),
            dir,
            entries,
        ));
    }

    /// 批量启用/禁用选中的模组。
    pub fn set_mods_enabled(&mut self, keys: &[String], enabled: bool) {
        if keys.is_empty() {
            return;
        }
        let (Some(instance), Some(dir)) = (self.detail.as_ref(), self.mods_dir()) else {
            return;
        };
        self.bridge.send(Command::SetModsEnabled {
            instance: instance.name.clone(),
            dir,
            keys: keys.to_vec(),
            enabled,
        });
    }

    /// 弹「删除模组」确认。
    pub fn request_mods_delete(&mut self) {
        if !self.mods_selected.is_empty() {
            self.confirm_mods_delete = true;
        }
    }

    /// 文件操作完成：就地改扫描结果，不重建整个列表——选中保留、图片和元数据不闪。
    pub(super) fn apply_mods_changed(&mut self, verb: &str, keys: &[String], failed: &[String]) {
        let failed_names: std::collections::HashSet<&str> = failed
            .iter()
            .filter_map(|message| message.split_once('：').map(|(name, _)| name))
            .collect();
        match verb {
            "启用" | "禁用" => {
                let enabled = verb == "启用";
                if let Some(scan) = self.scan.as_mut() {
                    for key in keys {
                        if failed_names.contains(key.as_str()) {
                            continue;
                        }
                        // 已经是目标状态的条目本来就不会改名（批量禁用里混着已禁用的项很常见），
                        // 这里再拼一次后缀会把名字弄成 `foo.jar.disabled.disabled`。
                        // 目标状态和现状一致就不改名：`E == ！enabled` 表示已经在目标状态。
                        let disabled_name = key.ends_with(crate::core::mods::DISABLED_SUFFIX);
                        if disabled_name != enabled {
                            continue;
                        }
                        let new_name = if enabled {
                            key.strip_suffix(crate::core::mods::DISABLED_SUFFIX)
                                .map(str::to_owned)
                                .unwrap_or_else(|| key.clone())
                        } else {
                            format!("{key}{}", crate::core::mods::DISABLED_SUFFIX)
                        };
                        scan.rename_entry(key, &new_name, enabled);
                        if self.mods_selected.remove(key) {
                            self.mods_selected.insert(new_name);
                        }
                    }
                }
            }
            "删除" => {
                if let Some(scan) = self.scan.as_mut() {
                    for key in keys {
                        if failed_names.contains(key.as_str()) {
                            continue;
                        }
                        scan.remove_entry(key);
                        self.mods_selected.remove(key);
                    }
                }
                // 关系缓存里对应的记录后台已摘掉，这里重读一次让市场卡片的
                // 「已安装」立刻变回「安装」，不用等切页。
                self.reload_relations();
            }
            _ => {
                // 安装成功才清掉「失败重试」的上下文：任务面板里的重试按钮只对失败有效。
                self.last_install = None;
                // 安装落地的是新文件，直接整目录重扫一次即可。
                self.rescan_mods();
                return;
            }
        }
        self.mods_anchor = None;
        self.mods_paint = None;
        // 选中集合里被顶掉/删掉的旧名字清掉。
        if let Some(scan) = self.scan.as_ref() {
            let names: std::collections::HashSet<&str> = scan
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect();
            self.mods_selected
                .retain(|key| names.contains(key.as_str()));
        }
    }

    /// 确认后真的删：后台逐个删，回 `ModsChanged`。
    pub fn delete_selected_mods(&mut self) {
        let keys: Vec<String> = self.mods_selected.iter().cloned().collect();
        self.delete_mods(keys);
    }

    /// 删除指定的模组文件（重复组清理用）。
    pub fn delete_mods(&mut self, keys: Vec<String>) {
        if keys.is_empty() {
            return;
        }
        let (Some(instance), Some(dir)) = (self.detail.as_ref(), self.mods_dir()) else {
            return;
        };
        self.bridge.send(Command::DeleteMods {
            instance: instance.name.clone(),
            dir,
            instance_dir: instance.dir(&self.paths),
            keys,
        });
    }

    /// 把拖进来的 jar / zip 复制进当前实例的 `mods/`。
    pub fn install_mods(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let (Some(instance), Some(dir)) = (self.detail.as_ref(), self.mods_dir()) else {
            return;
        };
        self.bridge.send(Command::InstallMods {
            instance: instance.name.clone(),
            dir,
            files,
        });
    }
}

#[cfg(test)]
mod tests {

    /// 更新弹窗顶部状态行：只在检查中 / 更新中 / 缓存结果时出现。
    mod update_banner {
        use crate::gui::app::{GuiApp, RuntimeDeps};
        use crate::gui::theme::ThemePreference;
        use crate::{Config, Paths};

        fn temp_paths(tag: &str) -> Paths {
            let root = std::env::temp_dir()
                .join(format!("mc-launcher-banner-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("data")).unwrap();
            std::fs::create_dir_all(root.join("config")).unwrap();
            Paths {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
            }
        }

        fn app(tag: &str) -> GuiApp {
            let (deps, _commands, _events) = RuntimeDeps::headless();
            GuiApp::with_context(
                eframe::egui::Context::default(),
                temp_paths(tag),
                Config::default(),
                ThemePreference::Dark,
                deps,
            )
        }

        #[test]
        fn idle_shows_nothing() {
            // 没有临时状态时不留一行空白说明——操作说明不该常驻。
            assert!(app("idle").mods_updates_banner().is_none());
        }

        #[test]
        fn checking_beats_everything_else() {
            let mut app = app("checking");
            app.mods_updates_loading = true;
            app.mods_updates_cached = true;
            let line = app.mods_updates_banner().expect("检查中要有提示");
            assert!(line.contains("正在检查"), "{line}");
        }

        #[test]
        fn cached_result_explains_itself() {
            let mut app = app("cached");
            app.mods_updates_cached = true;
            let line = app.mods_updates_banner().expect("缓存结果要说明");
            assert!(line.contains("没有重新联网"), "{line}");
        }

        #[test]
        fn running_shows_progress_and_current_file() {
            use crate::gui::events::{TaskKind, TaskState};
            let mut app = app("running");
            app.mods_updates_running = true;
            let task = app.new_task(TaskKind::UpdateMods, "更新模组".to_owned());
            if let Some(row) = app.tasks.iter_mut().find(|row| row.id == task) {
                row.state = TaskState::Running;
                row.done = 2;
                row.total = 5;
                row.current_file = Some("Building Gadgets-2.26.1.2.3.jar".to_owned());
            }
            app.mods_updates_task = Some(task);

            let line = app.mods_updates_banner().expect("更新中要有提示");
            assert!(line.contains("正在更新"), "{line}");
            assert!(line.contains("2/5"), "{line}");
            assert!(line.contains("Building Gadgets"), "{line}");
        }
    }
}
