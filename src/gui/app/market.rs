//! `GuiApp` 的 market 方法（从 app.rs 拆出）。
use super::*;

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
        let cross_outdated = relations.files.values().any(|entry| {
            entry.cross_checked
                && entry
                    .cross
                    .as_ref()
                    .is_some_and(|cross| cross.platform == "curseforge" && cross.slug.is_none())
        });
        let fix_cross = cross_outdated && !self.relations_cross_sent;
        if !files.is_empty() || fix_cross {
            if fix_cross {
                self.relations_cross_sent = true;
            }
            self.bridge.send(Command::RelationsBackfill {
                instance_dir: instance_dir.clone(),
                files,
            });
        }

        self.market_installed = relations
            .by_project()
            .into_iter()
            .map(|(key, entry)| (key, entry.clone()))
            .collect();
    }

    pub fn close_market_install(&mut self) {
        self.market_install = None;
    }

    /// 弹层里点了「安装」：下载选中的版本。
    pub fn confirm_market_install(&mut self) {
        let Some(dir) = self.mods_dir() else {
            return;
        };
        let Some(install) = &mut self.market_install else {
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
        install.installing = true;
        install.error = None;
        let request = install.request;
        let platform = install.platform;
        let project_id = install.project_id.clone();
        let title = install.title.clone();
        let instance_dir = self
            .detail
            .as_ref()
            .map(|instance| instance.dir(&self.paths))
            .unwrap_or_default();
        self.bridge.send(Command::MarketInstall {
            request,
            version: Box::new(version),
            dir,
            instance_dir,
            platform,
            project_id,
            title,
        });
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
}
