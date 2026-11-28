//! `GuiApp` 的 market 方法（从 app.rs 拆出）。
use super::*;
use crate::core::market::DepSpec;

impl GuiApp {
    /// 进「下载」页时把第一次搜索发出去。
    pub fn open_market(&mut self) {
        let market = &self.market;
        if market.items.is_empty()
            && !market.loading
            && market.error.is_none()
            && market.dirty_since.is_none()
        {
            self.request_market_search(0);
        }
    }

    /// 输入框改了，等停止输入 400ms 再搜。
    pub fn mark_market_dirty(&mut self) {
        self.market.dirty_since = Some(Instant::now());
    }

    /// 每帧调一下：防抖到点就真的发请求。
    pub fn tick_market(&mut self) {
        let due = self
            .market
            .dirty_since
            .is_some_and(|since| since.elapsed() >= Duration::from_millis(400));
        if due {
            self.market.dirty_since = None;
            self.request_market_search(0);
        }
    }

    /// 换平台 / 换筛选后立刻重搜第一页。
    pub fn set_market_platform(&mut self, platform: MarketPlatform) {
        if self.market.platform == platform && !self.market.items.is_empty() {
            return;
        }
        if self.market.platform != platform {
            self.market.platform = platform;
            self.market.categories.clear();
            self.market.categories_ready = None;
        }
        self.request_market_search(0);
    }

    pub fn reload_market(&mut self) {
        self.request_market_search(0);
    }

    pub fn load_more_market(&mut self) {
        if self.market.loading || !self.market.has_more {
            return;
        }
        self.request_market_search(self.market.items.len());
    }

    /// 点市场卡片「安装」：先拉这个项目的版本列表。
    pub fn open_market_install_with_attempt(
        &mut self,
        item: &crate::core::market::MarketItem,
        attempt: Option<InstallAttempt>,
    ) {
        self.open_market_install(item);
        if let Some(attempt) = attempt
            && let Some(state) = self.market_install.as_mut()
        {
            state.last_attempt = Some(attempt);
        }
    }

    pub fn open_market_install(&mut self, item: &crate::core::market::MarketItem) {
        let Some(instance) = self.detail.as_ref() else {
            return;
        };
        let game_version = self
            .market
            .game_version
            .clone()
            .unwrap_or_else(|| instance.version.clone());
        let loader = self.market.loader;
        self.market_install_request += 1;
        let request = self.market_install_request;
        // 弹层里的选项全部重建（重试时不带上次的复原记，由调用方另放）。
        self.market_install = Some(InstallState {
            title: item.title.clone(),
            platform: item.platform,
            project_id: item.project_id.clone(),
            request,
            loading: true,
            ..Default::default()
        });
        self.bridge.send(Command::MarketProjectVersions {
            request,
            platform: item.platform,
            project_id: item.project_id.clone(),
            game_version,
            loader,
        });
    }

    /// 给已识别但还没查过跨平台对应的项目排队发请求（一次最多 3 个）。
    pub fn request_cross_links(&mut self) {
        if self.detail_content != Some(ContentKind::Mods) {
            return;
        }
        let queued: Vec<(String, String, String, crate::core::market::MarketPlatform)> = self
            .market_installed
            .iter()
            .filter(|(key, entry)| {
                !entry.cross_checked && !self.market_cross_pending.contains(*key)
            })
            .take(3)
            .map(|(key, entry)| {
                let platform = if entry.platform == "modrinth" {
                    crate::core::market::MarketPlatform::Modrinth
                } else {
                    crate::core::market::MarketPlatform::CurseForge
                };
                (
                    key.clone(),
                    entry.project_id.clone(),
                    entry.title.clone(),
                    platform,
                )
            })
            .collect();
        for (key, project_id, title, platform) in queued {
            self.market_cross_pending.insert(key.clone());
            self.market_cross_request = self.market_cross_request.wrapping_add(1);
            self.bridge.send(Command::MarketCrossLink {
                request: self.market_cross_request,
                key,
                platform,
                project_id,
                title,
            });
        }
    }

    /// 补齐已安装项目的详情页地址：CurseForge 的数字 id 不能直接当链接，得查一次 slug。
    pub fn request_project_urls(&mut self) {
        let queued: Vec<(String, String, String)> = self
            .market_installed
            .iter()
            .filter(|(key, entry)| {
                entry.platform == "curseforge"
                    && entry.url.is_none()
                    && !self.market_url_pending.contains(*key)
            })
            .take(3)
            .map(|(key, entry)| {
                (
                    key.clone(),
                    entry.platform.clone(),
                    entry.project_id.clone(),
                )
            })
            .collect();
        for (key, platform, project_id) in queued {
            self.market_url_pending.insert(key.clone());
            self.market_url_request = self.market_url_request.wrapping_add(1);
            self.bridge.send(Command::MarketProjectUrl {
                request: self.market_url_request,
                key,
                platform,
                project_id,
            });
        }
    }

    /// 重新读实例内的关系缓存，市场卡片靠它显示「已安装」。
    ///
    /// 顺便把「扫描认出的项目」补进缓存：早期装的 jar 没有安装记录，
    /// 但扫描已经知道它属于哪个平台项目，补一条就能标「已安装」。
    ///
    /// 这里**不读文件、不算 sha1**：整份 jar 读一遍放在界面线程会把 UI 卡住，
    /// 候选文件名交给后台线程算完再发事件回来重读。
    pub fn reload_relations(&mut self) {
        let Some(mods_dir) = self.mods_dir() else {
            self.market_installed.clear();
            return;
        };
        let Some(instance) = &self.detail else {
            self.market_installed.clear();
            return;
        };
        let instance_dir = instance.dir(&self.paths);
        let relations = crate::core::relations::Relations::load(&instance_dir);

        let mut candidates: Vec<String> = Vec::new();
        if let Some(scan) = &self.scan {
            let known: HashSet<String> = relations
                .files
                .values()
                .map(|entry| entry.file_name.clone())
                .collect();
            for entry in &scan.entries {
                if known.contains(entry.name.as_str()) {
                    continue;
                }
                // 只有「扫描已经认出平台项目」的才值得补，否则白算一次 sha1。
                if !scan.source.contains_key(&entry.name) {
                    continue;
                }
                candidates.push(entry.name.clone());
            }
        }

        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for name in candidates {
            if !self.relations_backfill_sent.insert(name.clone()) {
                continue;
            }
            files.push((name.clone(), mods_dir.join(&name)));
        }

        // 早期版本的跨平台记录没有存 CurseForge slug，补不到 slug 就拼不出可点的
        // 详情页链接；让后台把这类记录标成「没查过」再重新匹配一次。UI 不再自己写盘，
        // 免得和后台的保存互相覆盖。
        // 记录里文件已经不在 mods/ 的，就是陈旧条目（旧版本删除没清缓存、用户手动删文件等）：
        // 让后台顺手从 JSON 里摘掉，界面这边也会按磁盘存在性过滤，不用等写回才生效。
        let stale: Vec<String> = relations
            .files
            .values()
            .filter(|entry| !mod_file_present(&mods_dir, &entry.file_name))
            .map(|entry| entry.file_name.clone())
            .collect();
        let stale_pending = !stale.is_empty() && !self.relations_stale_sent;

        let cross_outdated = relations.files.values().any(|entry| {
            entry.cross_checked
                && entry
                    .cross
                    .as_ref()
                    .is_some_and(|cross| cross.platform == "curseforge" && cross.slug.is_none())
        });
        let fix_cross = cross_outdated && !self.relations_cross_sent;
        if !files.is_empty() || fix_cross || stale_pending {
            if fix_cross {
                self.relations_cross_sent = true;
            }
            if stale_pending {
                self.relations_stale_sent = true;
            }
            self.bridge.send(Command::RelationsBackfill {
                instance_dir: instance_dir.clone(),
                files,
                stale,
            });
        }

        // 只认「文件真的还在 mods/ 里」的记录。关系缓存是可以在外面删文件的
        // （手动删、旧版本删除功能没清缓存等），光读 JSON 会让市场卡片一直显示
        // 「已安装」却根本装不上。这里按磁盘现状过滤一遍，缓存陈旧也能自愈。
        self.market_installed = relations
            .by_project()
            .into_iter()
            .filter(|(_, entry)| mod_file_present(&mods_dir, &entry.file_name))
            .map(|(key, entry)| (key, entry.clone()))
            .collect();
        // 刚装完、关系缓存还没来得及补写的项目：并进来，别让卡片 / 依赖列表在
        // 这几秒里误判成「没装」；文件已经被删掉的补偿记录趁机清掉。
        let just: Vec<(String, crate::core::relations::RelationEntry)> =
            self.market_just_installed.clone().into_iter().collect();
        for (key, entry) in just {
            if mod_file_present(&mods_dir, &entry.file_name) {
                self.market_installed.entry(key).or_insert(entry);
            } else {
                self.market_just_installed.remove(&key);
            }
        }
    }

    /// mods/ 里是否已有「文件名像这个项目」的 jar。
    ///
    /// 项目标题未必已经查到，退化用 project id / slug 比较；`file_stem_key` 去掉版本号
    /// 与加载器后，`guideme-21.1.22.jar` 与 `Guideme` 就能对上。
    fn project_file_installed(&self, project_id: &str) -> bool {
        let Some(mods_dir) = self.mods_dir() else {
            return false;
        };
        let Ok(entries) = std::fs::read_dir(&mods_dir) else {
            return false;
        };
        let wanted = crate::core::relations::file_stem_key(project_id);
        // 关系缓存里的标题一并当候选（缓存里有标题时比 id 更准）。
        let key = self
            .market_install
            .as_ref()
            .map(|install| crate::core::relations::project_key(install.platform, project_id));
        let title_key = key
            .as_ref()
            .and_then(|key| self.market_installed.get(key))
            .map(|entry| crate::core::relations::file_stem_key(&entry.title))
            .filter(|stem| !stem.is_empty());
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".jar") && !name.ends_with(".jar.disabled") {
                return false;
            }
            let stem = crate::core::relations::file_stem_key(&name);
            !stem.is_empty() && (stem == wanted || title_key.as_deref() == Some(stem.as_str()))
        })
    }

    /// 按文件名判断「这个项目是不是已经装在 mods/ 里了」。
    ///
    /// 用于跨平台对应还没查到时的兜底：取项目名（标题 / 原 id）归一化成模组键，和
    /// `mods/` 里现有文件比较。命中返回那条已装记录，调用方据此把它当「已安装」。
    fn installed_by_file_name(
        &self,
        platform: crate::core::market::MarketPlatform,
        project_id: &str,
    ) -> Option<&crate::core::relations::RelationEntry> {
        let mods_dir = self.mods_dir()?;
        // 原标题：弹层里可能已经查到，关系缓存里也可能有。
        let key = crate::core::relations::project_key(platform, project_id);
        let title = self
            .market_installed
            .get(&key)
            .map(|entry| entry.title.clone())
            .filter(|title| !title.is_empty())
            .or_else(|| {
                self.market_install.as_ref().and_then(|install| {
                    install
                        .deps
                        .iter()
                        .find(|dep| dep.project_id == project_id)
                        .map(|dep| dep.title.clone())
                        .filter(|title| !title.starts_with("依赖 #"))
                })
            });
        let title = title?;
        let wanted = crate::core::relations::file_stem_key(&title);
        if wanted.is_empty() {
            return None;
        }
        self.market_installed.values().find(|entry| {
            mod_file_present(&mods_dir, &entry.file_name)
                && crate::core::relations::file_stem_key(&entry.file_name) == wanted
        })
    }

    /// 记下这次安装真正下载的项目（主件 + 玩家勾选的依赖），让界面立刻显示「正在安装」。
    ///
    /// 只有真的会下载的才记：勾掉的、已经装过的依赖不在这份清单里，也就不该闪一下
    /// 「正在安装」再变回原样。`platform` / `project_id` 是主件。
    pub(super) fn markets_install_started(
        &mut self,
        platform: crate::core::market::MarketPlatform,
        project_id: &str,
        chosen: &[(String, crate::core::market::MarketVersion)],
    ) {
        self.market_installing
            .insert(crate::core::relations::project_key(platform, project_id));
        for (dep_project, _) in chosen {
            // 依赖都来自同一个平台（主版本声明的依赖），所以平台沿用主件。
            self.market_installing
                .insert(crate::core::relations::project_key(platform, dep_project));
        }
    }

    /// 安装结束（成功 / 失败 / 取消）：把这次登记过的项目从「正在安装」里摘掉。
    ///
    /// 成功后这些项目立刻进「已安装」，所以摘掉和 `remember_installed_project` 是
    /// 同一帧的事，列表上不会出现一段空窗。
    pub(super) fn market_install_finished(
        &mut self,
        platform: crate::core::market::MarketPlatform,
        project_ids: &[String],
    ) {
        for project_id in project_ids {
            self.market_installing
                .remove(&crate::core::relations::project_key(platform, project_id));
        }
    }

    /// 某个市场项目现在是否正在安装（主件或作为依赖）。
    pub fn market_is_installing(&self, key: &str) -> bool {
        self.market_installing.contains(key)
    }

    /// 记下「刚装上」的项目：先补一条最小关系记录，再补查一次跨平台对应。
    ///
    /// 关系缓存里的完整记录由后台补写（`RelationsBackfill`），这里只保证界面立刻是对的。
    pub(super) fn remember_installed_project(
        &mut self,
        platform: crate::core::market::MarketPlatform,
        project_id: &str,
    ) {
        let key = crate::core::relations::project_key(platform, project_id);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        // 标题/文件名尽量沿用内存里已有的（刚装完的关系缓存可能还没写文件名）。
        let existing = self.market_installed.get(&key).cloned();
        let entry = existing.unwrap_or_else(|| crate::core::relations::RelationEntry {
            platform: crate::core::relations::platform_key(platform).to_owned(),
            project_id: project_id.to_owned(),
            version_id: String::new(),
            version_name: String::new(),
            title: self
                .market_install
                .as_ref()
                .filter(|install| install.project_id == project_id)
                .map(|install| install.title.clone())
                .unwrap_or_default(),
            file_name: String::new(),
            sha1: format!("just-{now}"),
            dependencies: Vec::new(),
            cross: None,
            cross_checked: false,
            url: None,
        });
        self.market_installed.insert(key.clone(), entry.clone());
        self.market_just_installed.insert(key.clone(), entry);
        // 补查跨平台对应：这样「从 Modrinth 装过 AE2、再从 CurseForge 装」能立刻识别。
        if !self.market_cross_pending.contains(&key) {
            self.market_cross_pending.insert(key.clone());
            self.market_cross_request = self.market_cross_request.wrapping_add(1);
            let title = self
                .market_installed
                .get(&key)
                .map(|entry| entry.title.clone())
                .unwrap_or_default();
            self.bridge.send(Command::MarketCrossLink {
                request: self.market_cross_request,
                key,
                platform,
                project_id: project_id.to_owned(),
                title,
            });
        }
    }

    pub fn close_market_install(&mut self) {
        self.market_install = None;
    }

    /// 弹层里点了「安装」：下载选中的版本，连同它声明的依赖一起装。
    /// 弹层里点了「安装」：下载选中的版本，连同它声明的依赖一起装。
    ///
    /// 同一模组的跨平台重复不在这里拦：已经装过的（不论哪个平台）在依赖列表里就是
    /// `installed`，根本不会进安装集合——同一个模组装第二份没有意义。
    pub fn confirm_market_install(&mut self) {
        if self.mods_dir().is_none() {
            return;
        }
        self.start_market_install();
    }

    /// 弹层里点了「安装」：把选择收成一份清单，交给后台任务，然后**立刻关掉弹层**。
    ///
    /// 弹层一关状态就没了，所以这里先把整份 `Command` 全部算好、最后再关弹层并发命令；
    /// 中间任何一步都还在用弹层里的数据（包括失败重试要复原的 `last_attempt`）。
    fn start_market_install(&mut self) {
        let Some(dir) = self.mods_dir() else {
            return;
        };
        let Some(install) = self.market_install.as_mut() else {
            return;
        };
        if install.installing {
            return;
        }
        let Some(version) = install
            .selected
            .and_then(|index| install.versions.get(index))
            .cloned()
        else {
            return;
        };
        // 勾选清单 = 安装清单：只收「勾上且没装」的依赖，跳过的（含必须依赖）一律不带。
        let chosen: Vec<(String, crate::core::market::MarketVersion)> = install
            .deps
            .iter()
            .filter(|dep| dep.including && !dep.installed)
            .filter_map(|dep| {
                dep.selected
                    .and_then(|index| dep.versions.get(index))
                    .cloned()
                    .map(|version| (dep.project_id.clone(), version))
            })
            .collect();
        let skipped: Vec<String> = install
            .deps
            .iter()
            .filter(|dep| !dep.including && !dep.installed)
            .map(|dep| dep.project_id.clone())
            .collect();
        let total = chosen.len() + 1;
        // 失败重试用：记住这次选的版本和依赖版本。
        install.last_attempt = Some(InstallAttempt {
            selected: install.selected,
            chosen: install
                .deps
                .iter()
                .filter(|dep| dep.including && !dep.installed)
                .map(|dep| {
                    let version_id = dep
                        .selected
                        .and_then(|index| dep.versions.get(index))
                        .map(|version| version.id.clone());
                    (dep.project_id.clone(), version_id)
                })
                .collect(),
        });
        let attempt = install.last_attempt.clone().unwrap_or_default();
        let request = install.request;
        let platform = install.platform;
        let project_id = install.project_id.clone();
        let title = install.title.clone();
        // 失败重试要能重开弹层：记下这个项目在市场列表里的条目快照。
        let retry_item = self
            .market
            .items
            .iter()
            .find(|item| item.project_id == project_id && item.platform == platform)
            .cloned();
        let instance_dir = self
            .detail
            .as_ref()
            .map(|instance| instance.dir(&self.paths))
            .unwrap_or_default();

        // 任务：进度、成败、取消都走任务抽屉。
        // 标题只写「装的是什么」：任务卡片自己会拼上 `TaskKind` 的「安装模组」前缀，
        // 这里再写一次「安装」就变成「安装模组 安装 xxx」了。
        let task = self.new_task(TaskKind::InstallMods, format!("{title}（共 {total} 个）"));
        if let Some(each) = self.tasks.iter_mut().find(|each| each.id == task) {
            each.state = crate::gui::events::TaskState::Running;
        }
        // 这次要装的项目（主件 + 勾选的依赖）：市场卡片和依赖行立刻显示「正在安装」。
        // 必须在关弹层之前记，`chosen` 还活着。
        self.markets_install_started(platform, &project_id, &chosen);
        if let Some(item) = retry_item {
            self.last_install = Some(super::InstallRetry {
                task,
                title: title.clone(),
                item,
                instance_dir: instance_dir.clone(),
                attempt,
            });
        }
        // 弹层的数据到此全部用完：先关弹层，再发命令。
        // 进度看任务抽屉（阶段/当前文件/速度/剩余）和状态栏，不用弹层钉在屏幕上，
        // 装完也不会留下一个「已安装」的弹层要手动关。
        //
        // 反过来的风险是同一帧里「安装」被重复触发（按住回车 / 连点 / 键盘焦点在按钮上
        // 又触发了别的路径），每次都会开一条新任务，于是任务抽屉里冒出好几条一模一样的
        // 安装。这里先落位 `installing`：`start_market_install` 开头就是靠它挡重入的。
        if let Some(install) = self.market_install.as_mut() {
            install.installing = true;
            install.task = Some(task);
        }
        self.market_install = None;
        self.bridge.send(Command::MarketInstall {
            task,
            request,
            version: Box::new(version),
            chosen: chosen
                .into_iter()
                .map(|(pid, v)| (pid, Box::new(v)))
                .collect(),
            skipped,
            dir,
            instance_dir,
            platform,
            project_id,
            title,
        });
    }

    /// 安装弹层里改了主版本：按新选版本的依赖清单重建带选列表，并为每条依赖拉可用版本。
    /// required 恒选、optional 默认不选且不自动拉版本（勾上才拉）。
    pub fn on_market_version_picked(&mut self, index: usize) {
        let Some(version) = self
            .market_install
            .as_ref()
            .and_then(|install| install.versions.get(index).cloned())
        else {
            return;
        };
        if self.market_install.as_mut().is_none() {
            return;
        }
        // 主版本换了：依赖列表整个重建（只留 required / optional；embedded 内嵌、
        // incompatible 冲突都不进安装），然后按依赖树逐层展开。
        let specs: Vec<DepSpec> = version
            .dependencies
            .iter()
            .filter(|dep| {
                dep.kind == crate::core::market::DependencyKind::Required
                    || dep.kind == crate::core::market::DependencyKind::Optional
            })
            .map(DepSpec::from_market)
            .collect();
        // 树只存声明；卡片身份（是否已装、标题、版本列表）在摊平时按需生成。
        let nodes = self.dep_nodes_for(&specs);
        if let Some(install) = self.market_install.as_mut() {
            install.deps.clear();
            install.deps_tree = nodes;
        }
        self.sync_deps();
    }

    /// 勾选/取消某条依赖：真值以「树」为准，勾选状态从树上重新算出来。
    pub fn toggle_dep_choice(&mut self, index: usize) {
        let Some(dep) = self
            .market_install
            .as_mut()
            .and_then(|install| install.deps.get_mut(index))
        else {
            return;
        };
        if dep.installed {
            return;
        }
        let project_id = dep.project_id.clone();
        let include = !dep.including;
        self.set_dep_tree_wanted(&project_id, include);
        self.sync_deps();
        // 刚勾上的依赖：它的子依赖在树里还没有卡片，按当前选中版本展开一层。
        if include {
            self.expand_dep_children(&project_id);
        }
    }

    /// 把某条依赖的勾选写回依赖树里的那个节点。
    ///
    /// 摊平是每次从树重新算的，所以勾选状态必须落在树上——否则下一次 `sync_deps`
    /// 会按树里的旧默认值把勾选冲掉（之前「勾了又被重置」就是这么来的）。
    fn set_dep_tree_wanted(&mut self, project_id: &str, include: bool) {
        let Some(install) = self.market_install.as_mut() else {
            return;
        };
        fn mark(nodes: &mut [crate::core::market::DepSpec], project_id: &str, include: bool) {
            for node in nodes.iter_mut() {
                if node.project_id == project_id {
                    node.forced_wanted = Some(include);
                }
                mark(&mut node.children, project_id, include);
            }
        }
        for node in &mut install.deps_tree {
            mark(std::slice::from_mut(&mut node.spec), project_id, include);
        }
    }

    /// 勾选某条依赖后，按它「当前选中版本」里声明的依赖展开一层。
    ///
    /// 版本列表要等 `MarketDepVersions` 回来；拿到后子依赖才写得进树里，
    /// 所以这里既可能立刻展开（版本已在），也可能在事件里再调一次。
    pub fn expand_dep_children(&mut self, project_id: &str) {
        let Some(install) = self.market_install.as_ref() else {
            return;
        };
        let Some(dep) = install.deps.iter().find(|dep| dep.project_id == project_id) else {
            return;
        };
        let Some(version) = dep.selected.and_then(|index| dep.versions.get(index)) else {
            return;
        };
        let specs = crate::core::market::dependency_specs(version);
        if specs.is_empty() {
            return;
        }
        // 子依赖写进 `spec.children`——摊平（`flatten_dep_node` 读 `pending_children`，
        // 而它来自 `spec.children`）只认这一份表示。原先写的是 `DepNode.members`，
        // 那份没人读，所以必选依赖永远展不开。
        //
        // 返回 `Some(true)` 表示这次真挂上了新的子层；`Some(false)` 表示已经展开过；
        // `None` 表示树里没有这个项目。
        fn attach(
            nodes: &mut [crate::core::market::DepSpec],
            project_id: &str,
            children: &[crate::core::market::DepSpec],
        ) -> Option<bool> {
            for node in nodes.iter_mut() {
                if node.project_id == project_id {
                    if !node.children.is_empty() {
                        return Some(false);
                    }
                    node.children = children.to_vec();
                    return Some(true);
                }
                if let Some(added) = attach(&mut node.children, project_id, children) {
                    return Some(added);
                }
            }
            None
        }
        let mut expanded = false;
        if let Some(install) = self.market_install.as_mut() {
            for node in &mut install.deps_tree {
                if let Some(added) =
                    attach(std::slice::from_mut(&mut node.spec), project_id, &specs)
                {
                    expanded = added;
                    break;
                }
            }
        }
        if expanded {
            self.sync_deps();
        }
    }

    /// 选定某条依赖的版本下标。
    pub fn pick_dep_version(&mut self, dep_index: usize, version_index: usize) {
        let project_id = match self
            .market_install
            .as_mut()
            .and_then(|install| install.deps.get_mut(dep_index))
        {
            Some(dep) => {
                dep.selected = Some(version_index);
                dep.project_id.clone()
            }
            None => return,
        };
        // 换版本后它的子依赖可能变了：清掉旧的子层，再按新版本重新展开。
        if let Some(install) = self.market_install.as_mut() {
            fn clear(nodes: &mut [crate::core::market::DepSpec], project_id: &str) {
                for node in nodes.iter_mut() {
                    if node.project_id == project_id {
                        node.children.clear();
                    }
                    clear(&mut node.children, project_id);
                }
            }
            for node in &mut install.deps_tree {
                clear(std::slice::from_mut(&mut node.spec), &project_id);
            }
        }
        self.expand_dep_children(&project_id);
        self.sync_deps();
    }

    /// 把「依赖树」摊平成卡片列表，并保持勾选联动。
    ///
    /// 树的结构只在「展开新层」时变化，勾选只改 `including`，所以两次摊平之间
    /// `dep_index` 稳定，界面上的勾选/版本选择可以放心按 index 回写。
    ///
    /// 勾选规则：
    /// - 父级不勾 → 自身与整棵子树都不装；重新勾上父级时按记录恢复；
    /// - 自身不勾 → 它的子依赖也不装（主件装不上，子依赖没意义）；
    /// - 重新勾上 → 原先勾过的子依赖恢复，从没勾过的一律不勾（必须的也是）。
    pub fn sync_deps(&mut self) {
        let Some(install) = self.market_install.as_ref() else {
            return;
        };
        let old_index: std::collections::HashMap<String, usize> = install
            .deps
            .iter()
            .enumerate()
            .map(|(index, dep)| (dep.project_id.clone(), index))
            .collect();
        let mut tree = install.deps_tree.clone();
        // 摊平前先排一遍：同一层里必选在前、可选在后（层内保持原有顺序）。
        // 只排同一层的兄弟，父子关系不动，树形导引线才不会错位。
        sort_dep_nodes(&mut tree);
        // 先把树摊成完整节点序列（含子层），同一项目只保留最靠前的一张。
        let mut flat: Vec<DepChoice> = Vec::new();
        let mut kept: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for node in &tree {
            Self::flatten_dep_node(
                self.dep_choice_for(&node.spec),
                0,
                true,
                node.spec.forced_wanted,
                &mut kept,
                &mut flat,
            );
        }
        // 老卡片里已经有名字/版本列表的，按 project_id 把身份信息搬过来，
        // 避免每次勾选都闪回「依赖 #xxxx」或重新加载版本。
        for dep in flat.iter_mut() {
            if let Some(index) = old_index.get(&dep.project_id)
                && let Some(prev) = install.deps.get(*index)
            {
                if !dep.titled && prev.titled {
                    dep.title.clone_from(&prev.title);
                    dep.titled = true;
                }
                dep.icon_url.clone_from(&prev.icon_url);
                dep.cross.clone_from(&prev.cross);
                dep.cross_installed.clone_from(&prev.cross_installed);
                dep.file_present = prev.file_present;
                dep.installed = prev.installed;
                dep.versions.clone_from(&prev.versions);
                dep.selected = prev.selected;
                dep.request = prev.request;
                dep.loading = prev.loading;
                dep.error.clone_from(&prev.error);
                dep.pending_children.clone_from(&prev.pending_children);
                dep.forced_wanted = prev.forced_wanted;
            }
        }
        if let Some(install) = self.market_install.as_mut() {
            install.deps = flat;
        }
        self.tick_market_dep_versions();
        self.tick_dep_identities();
    }

    /// 摊平依赖树，同时算出每张卡片「这次要不要装」。
    ///
    /// 「树」指的是逻辑上的层级关系：每个节点的子依赖放在它自己卡片的
    /// `pending_children` 里（勾选时才知道该展开哪一版）。摊平时按**先序遍历**递归：
    /// 先推入父卡片，再推入它的子依赖——同一个项目在整棵树里只保留最靠前的一张卡
    /// （父 mod 的依赖和子依赖重合时，子层那份直接跳过，不会出现两行）。
    fn flatten_dep_node(
        dep: DepChoice,
        depth: u8,
        allowed: bool,
        node_forced: Option<bool>,
        kept: &mut std::collections::HashMap<String, usize>,
        out: &mut Vec<DepChoice>,
    ) {
        let project_id = dep.project_id.clone();
        // 去重：同一个项目只留一张卡片（最靠前、最浅的那个位置）。
        if let Some(index) = kept.get(&project_id).copied() {
            if let Some(existing) = out.get_mut(index) {
                existing.depth = existing.depth.min(depth);
            }
            return;
        }
        let mut dep = dep;
        dep.depth = depth;
        // 勾选优先级：树上记录的强制值 > 卡片上玩家改过的值 > 默认（必须勾、可选不勾）。
        let personal = match node_forced {
            Some(forced) => forced,
            None => match dep.forced_wanted {
                Some(forced) => forced,
                None => dep.kind_wanted_by_default(),
            },
        };
        let want = allowed && personal;
        // 这张卡是「被上级关闭」还是「自己关」：界面靠它区分提示语。
        dep.disabled_by_parent = !allowed;
        dep.including = want;
        dep.previous_want = want;
        dep.forced_wanted = node_forced;
        let children = dep.pending_children.clone();
        kept.insert(project_id, out.len());
        out.push(dep);
        // 不装的依赖不展开子层：它们不会进安装清单，列出来只是白占地方、还挡视线。
        // 勾上之后下一次摊平自然会重新展开（子层的声明一直留在 `spec.children` 里，
        // 所以这个折叠只是「不显示」，不是丢数据）。
        if !want {
            return;
        }
        for child in children {
            let forced = child.forced_wanted;
            let child = Self::dep_placeholder(&child);
            Self::flatten_dep_node(child, depth.saturating_add(1), want, forced, kept, out);
        }
    }

    /// 还没生成过卡片的依赖先放一张占位（名字用短 id，身份查询后补全）。
    fn dep_placeholder(spec: &DepSpec) -> DepChoice {
        let mut dep = DepChoice::placeholder(spec);
        dep.pending_children = spec.children.clone();
        dep
    }

    /// 按依赖声明新建依赖树的第一层（卡片身份信息在这里一次性判定）。
    fn dep_nodes_for(&self, specs: &[DepSpec]) -> Vec<DepNode> {
        specs
            .iter()
            .map(|spec| DepNode {
                // 子层不预先生成（`spec.children` 为空）：展开时按「拿到的版本」
                // 再去市场查一次依赖，这样换版本时子依赖自然跟着变。
                spec: spec.clone(),
            })
            .collect()
    }

    /// 生成一张依赖卡片（已安装 / 跨平台已装 / 文件已在都在这里判定）。
    fn dep_choice_for(&self, spec: &DepSpec) -> DepChoice {
        let Some(install) = self.market_install.as_ref() else {
            return DepChoice::placeholder(spec);
        };
        let platform = install.platform;
        let key = crate::core::relations::project_key(platform, &spec.project_id);
        // 已装的依赖能直接从关系缓存拿到标题，不用再联网查。
        let installed_title = self
            .market_installed
            .get(&key)
            .map(|entry| entry.title.clone())
            .filter(|title| !title.is_empty());
        // 跨平台已装：本项目的 cross 指向对方、或对方记录的 cross 指向本项目、
        // 或者 mods/ 里已经有同名文件。
        let cross_installed = self
            .market_installed
            .get(&key)
            .and_then(|entry| entry.cross.as_ref())
            .and_then(|cross| {
                let other = crate::core::market::MarketPlatform::parse(&cross.platform)?;
                let cross_key = crate::core::relations::project_key(other, &cross.project_id);
                self.market_installed.get(&cross_key)
            })
            .or_else(|| {
                self.market_installed.values().find(|entry| {
                    entry.cross.as_ref().is_some_and(|cross| {
                        cross.project_id == spec.project_id
                            && crate::core::market::MarketPlatform::parse(&cross.platform)
                                == Some(platform)
                    })
                })
            })
            .or_else(|| self.installed_by_file_name(platform, &spec.project_id))
            .cloned();
        let file_present = self.project_file_installed(&spec.project_id);
        // 已装的项目：关系缓存认它 / 跨平台认它 / 磁盘上已经有同名文件，任一条都算。
        let installed = installed_title.is_some()
            || self.market_installed.contains_key(&key)
            || cross_installed.is_some()
            || file_present;
        DepChoice {
            project_id: spec.project_id.clone(),
            request: 0,
            file_present,
            titled: installed_title.is_some(),
            title: installed_title
                .unwrap_or_else(|| format!("依赖 #{}", short_project_id(&spec.project_id))),
            icon_url: None,
            title_request: None,
            cross: self
                .market_installed
                .get(&key)
                .and_then(|entry| entry.cross.clone()),
            cross_installed,
            kind: spec.kind,
            including: false,
            installed,
            versions: Vec::new(),
            selected: None,
            loading: false,
            error: None,
            previous_want: false,
            depth: 0,
            pending_children: spec.children.clone(),
            forced_wanted: None,
            disabled_by_parent: false,
        }
    }

    /// 为还没拿到名字/图标的依赖补一次身份查询（与是否勾选无关）。
    pub fn tick_dep_identities(&mut self) {
        let Some(install) = &mut self.market_install else {
            return;
        };
        if install.installing {
            return;
        }
        // 这一批依赖共用当前的 `deps_request`；换主版本后旧结果会被丢弃。
        let dep_request = install.deps_request;
        let platform = install.platform;
        let mut wanted: Vec<String> = Vec::new();
        for dep in &mut install.deps {
            // 名字一定要拿到——哪怕已经装过、哪怕只是「跳过」，卡片上也得写清楚是哪个模组。
            // 关系缓存里的标题可能是空的或旧名，占位（「依赖 #xxxx」）一律补查一次。
            if dep.titled {
                continue;
            }
            if dep.title_request.is_some() {
                continue;
            }
            wanted.push(dep.project_id.clone());
        }
        for project_id in wanted {
            let request = self.dep_versions_request.wrapping_add(1);
            self.dep_versions_request = request;
            // 顺带记下标题：查跨平台对应时要用它跟对方平台的名称比。
            let mut title = String::new();
            if let Some(dep) = install
                .deps
                .iter_mut()
                .find(|dep| dep.project_id == project_id)
            {
                dep.title_request = Some(request);
                title.clone_from(&dep.title);
            }
            self.bridge.send(Command::MarketDepIdentity {
                request,
                dep_request,
                project_id: project_id.clone(),
                platform,
            });
            // 同一个项目在另一个平台常也有一份：查一次，卡片上就能提前标出
            // 「Modrinth / CurseForge 都能装」，玩家不用装完才发现撞车。
            let key = crate::core::relations::project_key(platform, &project_id);
            let known = self
                .market_installed
                .get(&key)
                .is_some_and(|entry| entry.cross_checked);
            if !known && self.market_cross_pending.insert(key.clone()) {
                self.market_cross_request = self.market_cross_request.wrapping_add(1);
                self.bridge.send(Command::MarketCrossLink {
                    request: self.market_cross_request,
                    key,
                    platform,
                    project_id,
                    title,
                });
            }
        }
    }

    /// 为安装弹层里「已选中的依赖」逐个拉可用版本（场景切换后的批次绑定到 `deps_request`）。
    pub fn tick_market_dep_versions(&mut self) {
        let Some(install) = &mut self.market_install else {
            return;
        };
        if install.installing {
            return;
        }
        // 需要拉版本的是：必须依赖（自动带）+ 已勾上的可选依赖，且还没拉过、没在拉。
        let mut needed: Vec<usize> = Vec::new();
        for (position, dep) in install.deps.iter().enumerate() {
            let want = dep.including && !dep.installed && dep.versions.is_empty() && !dep.loading;
            if want {
                needed.push(position);
            }
        }
        if needed.is_empty() {
            return;
        }
        // 沿用当前批次号：同一批依赖的版本列表和身份信息共用 `deps_request`，
        // 换主版本时由 `on_market_version_picked` 起新批次，旧结果自然作废。
        let dep_request = install.deps_request;
        let platform = install.platform;
        let Some(instance) = self.detail.clone() else {
            return;
        };
        let game_version = self
            .market
            .game_version
            .clone()
            .unwrap_or_else(|| instance.version.clone());
        let loader = self.market.loader;
        for position in needed {
            let request = self.dep_versions_request.wrapping_add(1);
            self.dep_versions_request = request;
            if let Some(dep) = install.deps.get_mut(position) {
                dep.request = request;
                dep.loading = true;
                let project_id = dep.project_id.clone();
                self.bridge.send(Command::MarketDepVersions {
                    request,
                    dep_request,
                    project_id,
                    platform,
                    game_version: game_version.clone(),
                    loader,
                });
            }
        }
    }

    /// 发一次搜索；`offset == 0` 等于重新开始。
    pub fn request_market_search(&mut self, offset: usize) {
        let Some(instance) = self.detail.as_ref() else {
            return;
        };
        let platform = self.market.platform;
        let query = MarketQuery {
            platform,
            search: self.market.search.trim().to_owned(),
            categories: self.market.categories.clone(),
            game_version: self
                .market
                .game_version
                .clone()
                .unwrap_or_else(|| instance.version.clone()),
            loader: self.market.loader,
            sort: self.market.sort,
            client_side: self.market.client_side,
            server_side: self.market.server_side,
            offset,
            limit: PAGE_SIZE,
        };
        self.market.request += 1;
        let request = self.market.request;
        self.market.loading = true;
        self.market.error = None;
        if offset == 0 {
            self.market.items.clear();
            self.market.total = None;
            self.market.has_more = false;
        }
        self.bridge.send(Command::MarketSearch {
            request,
            query: Box::new(query),
        });
    }

    /// 分类列表按需拉一次（换平台会重拉）。
    pub fn ensure_market_categories(&mut self) {
        let platform = self.market.platform;
        if self
            .market
            .categories_ready
            .as_ref()
            .is_some_and(|(ready, _)| *ready == platform)
        {
            return;
        }
        let Some(instance) = self.detail.as_ref() else {
            return;
        };
        self.market.categories_request += 1;
        let request = self.market.categories_request;
        self.bridge.send(Command::MarketCategories {
            request,
            platform,
            game_version: instance.version.clone(),
            loader: (!instance.loader.is_none()).then_some(instance.loader),
        });
    }

    /// 有缓存就读成纹理，没有就让后台去下一张。
    pub fn ensure_market_versions(&mut self) {
        if self.market.versions_ready.is_some() || self.market.versions_loading {
            return;
        }
        self.market.versions_loading = true;
        self.market.versions_request += 1;
        let request = self.market.versions_request;
        self.bridge.send(Command::MarketVersions { request });
    }

    pub fn ensure_market_icon(&mut self, key: &str, url: Option<&str>) {
        if self.market_icons.contains_key(key) {
            return;
        }
        // 这个会话里已经失败过：别再重排队，否一张坏图标会一直转圈。
        if self.market_icon_failed.contains(key) {
            return;
        }
        if !self.market_icons_pending.insert(key.to_owned()) {
            return;
        }
        let dir = self.paths.cache_dir();
        if let Some(icon) = crate::core::identify::load_icon(&dir, key) {
            let color =
                egui::ColorImage::from_rgba_unmultiplied([icon.width, icon.height], &icon.rgba);
            let texture = self.ctx.load_texture(
                format!("market-icon-{key}"),
                color,
                egui::TextureOptions::LINEAR,
            );
            self.market_icons.insert(key.to_owned(), texture);
            self.market_icons_pending.remove(key);
            return;
        }
        let Some(url) = url else {
            self.market_icons_pending.remove(key);
            return;
        };
        self.bridge.send(Command::MarketIcon {
            key: key.to_owned(),
            url: url.to_owned(),
        });
    }

    /// 任务面板里对失败的安装任务点「重试」：重新打开发安装弹层，并复原上次的选择。
    ///
    /// 实例已经切走、或这个任务不是本会话最近一次安装时直接忽略（重试不能落到别的实例上）。
    pub fn retry_market_install(&mut self) {
        let Some(retry) = self.last_install.clone() else {
            return;
        };
        let current = self
            .detail
            .as_ref()
            .map(|instance| instance.dir(&self.paths));
        if current.as_ref() != Some(&retry.instance_dir) {
            self.notify("重试请回到安装时的那个实例再操作。");
            return;
        }
        // 弹层拿到版本列表后会默认选最新版；把上次的版本和依赖选项挂在弹层上，
        // 等列表到了再按它复原（见 `restore_install_attempt`）。
        self.open_market_install_with_attempt(&retry.item, Some(retry.attempt));
    }

    /// 版本列表到手后，按 `last_attempt` 复原上次选的版本和依赖勾选。
    pub fn restore_install_attempt(&mut self) {
        let Some(attempt) = self
            .market_install
            .as_ref()
            .and_then(|state| state.last_attempt.clone())
        else {
            return;
        };
        let target = attempt.selected.filter(|index| {
            self.market_install
                .as_ref()
                .and_then(|state| state.versions.get(*index))
                .is_some()
        });
        // 版本列表里可能已经没有上次那个版本（被作者删除），退回默认最新版。
        if let Some(index) = target {
            self.on_market_version_picked(index);
        }
        // 复原完把旧错误清掉：弹层现在是「待安装」，不该挂着上次的失败提示。
        if let Some(state) = self.market_install.as_mut() {
            state.error = None;
        }
        // 依赖按 project_id 找回上次选的版本 id；找不到就退回默认（最新正式版）。
        if let Some(state) = self.market_install.as_mut() {
            for (project_id, version_id) in &attempt.chosen {
                if let Some(dep) = state
                    .deps
                    .iter_mut()
                    .find(|dep| &dep.project_id == project_id)
                {
                    dep.including = true;
                    if let Some(version_id) = version_id
                        && let Some(index) = dep
                            .versions
                            .iter()
                            .position(|version| &version.id == version_id)
                    {
                        dep.selected = Some(index);
                    }
                }
            }
        }
        self.tick_market_dep_versions();
        // 只复原一次：之后用户自己改弹层选项就按新的来。
        if let Some(state) = self.market_install.as_mut() {
            state.last_attempt = None;
        }
    }
}

/// 市场项目 id 的短写法：Modrinth 是 8 位随机串（取前 6 位就够区分），
/// CurseForge 是数字 id（取后 4 位）。查不到名字时卡片上用「依赖 #xxxx」占位。
pub(super) fn short_project_id(project_id: &str) -> String {
    if project_id.chars().all(|ch| ch.is_ascii_digit()) {
        let from = project_id.len().saturating_sub(4);
        return project_id[from..].to_owned();
    }
    project_id.chars().take(6).collect()
}

/// 关系记录里的文件是否还在 `mods/` 里（`.disabled` 算同一个文件）。
///
/// 市场卡片的「已安装」必须以磁盘为准：关系缓存可能在文件被外部删掉、
/// 或旧版本删除功能没清缓存时留下陈旧记录。
fn mod_file_present(mods_dir: &std::path::Path, file_name: &str) -> bool {
    if mods_dir.join(file_name).exists() {
        return true;
    }
    let disabled = format!("{file_name}{}", crate::core::mods::DISABLED_SUFFIX);
    mods_dir.join(disabled).exists()
}

/// 同一层的依赖排序：**必须**排前面，**可选**排后面。
///
/// 只排兄弟节点，不跨层搬动——子依赖必须留在自己父级下面，否则树形导引线和
/// 「缩进表示层级」的约定就废了。同类之间保持原顺序（`sort_by_key` 是稳定排序）。
fn sort_dep_nodes(nodes: &mut [crate::gui::app::DepNode]) {
    nodes.sort_by_key(|node| dependency_rank(node.spec.kind));
    for node in nodes.iter_mut() {
        sort_dep_specs(&mut node.spec.children);
    }
}

fn sort_dep_specs(specs: &mut [crate::core::market::DepSpec]) {
    specs.sort_by_key(|spec| dependency_rank(spec.kind));
    for spec in specs.iter_mut() {
        sort_dep_specs(&mut spec.children);
    }
}

/// 排序权重：必须 0、可选 1，其余（理论上不会进列表）排最后。
fn dependency_rank(kind: crate::core::market::DependencyKind) -> u8 {
    use crate::core::market::DependencyKind;
    match kind {
        DependencyKind::Required => 0,
        DependencyKind::Optional => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use crate::core::market::{DependencyKind, MarketDependency, MarketPlatform, MarketVersion};
    use crate::gui::app::{GuiApp, RuntimeDeps};
    use crate::gui::events::{Event, TaskId};
    use crate::gui::theme::ThemePreference;
    use crate::{Config, Paths};

    fn temp_paths(tag: &str) -> Paths {
        let root =
            std::env::temp_dir().join(format!("mc-launcher-dep-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        }
    }

    fn version(name: &str, deps: Vec<(&str, DependencyKind)>) -> MarketVersion {
        MarketVersion {
            id: format!("vid-{name}"),
            name: name.to_owned(),
            kind: "release".to_owned(),
            published: None,
            file_name: format!("{name}.jar"),
            download_url: "https://example.invalid/x.jar".to_owned(),
            sha1: None,
            file_size: None,
            dependencies: deps
                .into_iter()
                .map(|(project_id, kind)| MarketDependency {
                    project_id: project_id.to_owned(),
                    kind,
                    version_id: None,
                })
                .collect(),
        }
    }

    /// 同层排序：必须在前、可选在后，且子依赖不会离开自己的父级。
    mod dep_sorting {
        use crate::core::market::{DepSpec, DependencyKind};
        use crate::gui::app::DepNode;

        fn spec(id: &str, kind: DependencyKind) -> DepSpec {
            DepSpec {
                project_id: id.to_owned(),
                kind,
                version_id: None,
                children: Vec::new(),
                forced_wanted: None,
            }
        }

        fn node(id: &str, kind: DependencyKind) -> DepNode {
            DepNode {
                spec: spec(id, kind),
            }
        }

        #[test]
        fn required_sorts_before_optional() {
            let mut nodes = vec![
                node("opt-a", DependencyKind::Optional),
                node("req-a", DependencyKind::Required),
                node("opt-b", DependencyKind::Optional),
                node("req-b", DependencyKind::Required),
            ];
            super::super::sort_dep_nodes(&mut nodes);
            let ids: Vec<&str> = nodes.iter().map(|n| n.spec.project_id.as_str()).collect();
            assert_eq!(
                ids,
                ["req-a", "req-b", "opt-a", "opt-b"],
                "同类之间保持原顺序"
            );
        }

        #[test]
        fn sorting_is_per_level_not_flat() {
            // 可选的父级带着必选的子依赖：排序后父级整体往后挪，
            // 但子依赖必须还挂在它下面，不能跑到根层去。
            let mut parent = node("opt-parent", DependencyKind::Optional);
            parent.spec.children = vec![
                spec("child-opt", DependencyKind::Optional),
                spec("child-req", DependencyKind::Required),
            ];
            let mut nodes = vec![parent, node("req-root", DependencyKind::Required)];
            super::super::sort_dep_nodes(&mut nodes);

            assert_eq!(nodes[0].spec.project_id, "req-root", "必选在根层排前面");
            let parent = &nodes[1];
            assert_eq!(parent.spec.project_id, "opt-parent");
            let kids: Vec<&str> = parent
                .spec
                .children
                .iter()
                .map(|c| c.project_id.as_str())
                .collect();
            assert_eq!(
                kids,
                ["child-req", "child-opt"],
                "子层内部也必选优先，但仍在父级下面"
            );
        }
    }

    /// 不安装的依赖要折叠子层；勾上之后再展开。
    mod dep_collapse {
        use crate::core::market::{DepSpec, DependencyKind, MarketPlatform};
        use crate::gui::app::{DepNode, GuiApp, InstallState, RuntimeDeps};
        use crate::gui::theme::ThemePreference;
        use crate::{Config, Paths};

        fn temp_paths(tag: &str) -> Paths {
            let root = std::env::temp_dir()
                .join(format!("mc-launcher-collapse-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("data")).unwrap();
            std::fs::create_dir_all(root.join("config")).unwrap();
            Paths {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
            }
        }

        fn spec(id: &str, kind: DependencyKind) -> DepSpec {
            DepSpec {
                project_id: id.to_owned(),
                kind,
                version_id: None,
                children: Vec::new(),
                forced_wanted: None,
            }
        }

        /// 造一个「父级（可选/必须）+ 一个必须子依赖」的树，摊平后取所有行的 id。
        fn flattened_ids(parent_kind: DependencyKind) -> Vec<String> {
            let (deps, _commands, _events) = RuntimeDeps::headless();
            let mut app = GuiApp::with_context(
                eframe::egui::Context::default(),
                temp_paths("tree"),
                Config::default(),
                ThemePreference::Dark,
                deps,
            );
            let mut parent = spec("parent", parent_kind);
            parent.children = vec![spec("child", DependencyKind::Required)];
            app.market_install = Some(InstallState {
                title: "t".to_owned(),
                platform: MarketPlatform::Modrinth,
                project_id: "main".to_owned(),
                deps_request: 1,
                deps_tree: vec![DepNode { spec: parent }],
                ..Default::default()
            });
            app.sync_deps();
            app.market_install
                .as_ref()
                .expect("弹层还在")
                .deps
                .iter()
                .map(|dep| dep.project_id.clone())
                .collect()
        }

        #[test]
        fn excluded_parent_hides_its_children() {
            // 可选依赖默认不装 → 它的子依赖不该占位置。
            let ids = flattened_ids(DependencyKind::Optional);
            assert_eq!(ids, ["parent"], "不装的父级应当把子层收起来");
        }

        #[test]
        fn included_parent_shows_its_children() {
            // 必须依赖默认装 → 子层照常展开。
            let ids = flattened_ids(DependencyKind::Required);
            assert_eq!(ids, ["parent", "child"], "会装的父级要展开子层");
        }
    }

    /// 造一个停在「主版本已选、依赖刚摊平」状态的界面。
    fn app_with_main_version(
        main: MarketVersion,
    ) -> (GuiApp, std::sync::mpsc::Sender<Event>, TaskId) {
        let (deps, _commands, events) = RuntimeDeps::headless();
        let mut app = GuiApp::with_context(
            eframe::egui::Context::default(),
            temp_paths("cascade"),
            Config::default(),
            ThemePreference::Dark,
            deps,
        );
        let request = app.market_install_request.wrapping_add(1);
        app.market_install_request = request;
        app.market_install = Some(crate::gui::app::InstallState {
            title: "Test Mod".to_owned(),
            platform: MarketPlatform::Modrinth,
            project_id: "mainmod".to_owned(),
            request,
            versions: vec![main],
            selected: Some(0),
            deps_request: 1,
            ..Default::default()
        });
        app.on_market_version_picked(0);
        (app, events, 0)
    }

    /// **必选依赖的依赖也要展开。**
    ///
    /// 之前只在「手动勾选」时展开，而必选依赖默认就是纳入状态，永远走不到那次
    /// 勾选，于是 `Apotheosis` 这类「必选 + 自己还有必须依赖」的卡下面什么都没有。
    #[test]
    fn required_dependency_expands_into_its_own_dependencies() {
        // 主模组 → 必选依赖 A；A 自己又必选依赖 B。
        let main = version("main", vec![("dep-a", DependencyKind::Required)]);
        let (mut app, events, _) = app_with_main_version(main);

        let install = app.market_install.as_ref().expect("弹层还在");
        assert_eq!(install.deps.len(), 1, "先摊出主版本的一条依赖");
        let dep_a = &install.deps[0];
        assert_eq!(dep_a.project_id, "dep-a");
        assert!(dep_a.including, "必选依赖默认是纳入的");
        let request = dep_a.request;
        let dep_request = install.deps_request;

        // A 的版本列表到达（A 自己声明了必选依赖 dep-b）。
        events
            .send(Event::MarketDepVersions {
                request,
                dep_request,
                project_id: "dep-a".to_owned(),
                versions: vec![version("a-1.0", vec![("dep-b", DependencyKind::Required)])],
            })
            .unwrap();
        app.handle_events();

        let deps = &app.market_install.as_ref().expect("弹层还在").deps;
        let ids: Vec<&str> = deps.iter().map(|dep| dep.project_id.as_str()).collect();
        assert!(
            ids.contains(&"dep-b"),
            "必选依赖自己的依赖也应当展开，实际只有 {ids:?}"
        );
    }
}
