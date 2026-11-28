//! `GuiApp` 的 mods 方法（从 app.rs 拆出）。
use super::*;

impl GuiApp {
    /// 当前详情实例的 `mods/` 目录。
    pub fn mods_dir(&self) -> Option<PathBuf> {
        let instance = self.detail.as_ref()?;
        Some(instance.dir(&self.paths).join(ContentKind::Mods.dir()))
    }

    /// 「检查更新」：把 relations 里记了来源的模组打包发给后台批量查。
    /// 只查有项目 id 的记录；同一个项目只发一条（按文件名去重）。
    pub fn request_mod_updates(&mut self) {
        if self.mods_updates_loading {
            return;
        }
        let Some(instance) = &self.detail else {
            return;
        };
        let game_version = instance.version.clone();
        let loader = Some(instance.loader)
            .filter(|loader| *loader != crate::core::instance::LoaderKind::None);
        let Some(scan) = self.scan.as_ref() else {
            return;
        };

        let mut by_file: std::collections::HashMap<&str, &crate::core::relations::RelationEntry> =
            std::collections::HashMap::new();
        for entry in self.market_installed.values() {
            by_file.insert(entry.file_name.as_str(), entry);
        }

        let mut items = Vec::new();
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
            items.push(crate::core::market::UpdateItem {
                key: row.name.clone(),
                platform,
                project_id: entry.project_id.clone(),
                version_id: Some(entry.version_id.clone()).filter(|id| !id.is_empty()),
                version_name: Some(entry.version_name.clone()).filter(|name| !name.is_empty()),
                sha1: Some(entry.sha1.clone()).filter(|sha1| !sha1.is_empty()),
            });
        }

        if items.is_empty() {
            self.notify("没有可检查来源的模组");
            return;
        }
        self.mods_updates_request = self.mods_updates_request.wrapping_add(1);
        self.mods_updates_loading = true;
        self.bridge.send(Command::CheckModUpdates {
            request: self.mods_updates_request,
            items,
            game_version,
            loader,
        });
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
        self.bridge.send(Command::ModUpdate {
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
