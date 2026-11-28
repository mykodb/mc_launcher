//! `GuiApp` 的 events 方法（从 app.rs 拆出）。
use super::*;

impl GuiApp {
    pub(super) fn handle_events(&mut self) {
        for event in self.bridge.drain() {
            match event {
                Event::Instances(rows) => {
                    let selected_still_there = self
                        .selected
                        .as_ref()
                        .is_some_and(|name| rows.iter().any(|row| &row.name == name));
                    if !selected_still_there {
                        self.selected = rows.first().map(|row| row.name.clone());
                    }
                    self.instances = rows;
                }
                Event::State(id, state) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = state;
                        if !state.is_active() && task.ended.is_none() {
                            task.ended = Some(Instant::now());
                        }
                    }
                }
                Event::Progress(id, progress) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.apply(&progress);
                    }
                }
                Event::GameStarted(id, pid, log) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.pid = Some(pid);
                        task.log_file = Some(log);
                        task.state = TaskState::Running;
                        task.detail = "运行中".to_owned();
                    }
                }
                Event::Succeeded(id) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = TaskState::Succeeded;
                        task.ended = Some(Instant::now());
                    }
                }
                Event::Failed(id, message) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = TaskState::Failed;
                        task.error = Some(message.clone());
                        task.ended = Some(Instant::now());
                        task.detail = "失败".to_owned();
                    }
                    self.notify(message);
                }
                Event::GameExited(id, status) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.detail = format!("已退出（{status}）");
                        task.pid = None;
                    }
                }
                Event::Notice(text) => self.notify(text),
                Event::ModsChanged {
                    verb,
                    done,
                    failed,
                    keys,
                } => {
                    if failed.is_empty() {
                        if done > 0 {
                            self.notify(format!("已{verb} {done} 个模组"));
                        }
                    } else {
                        let first: Vec<&str> = failed.iter().take(2).map(String::as_str).collect();
                        let mut text = format!(
                            "{verb} {done} 个，{} 个失败：{}",
                            failed.len(),
                            first.join("；")
                        );
                        if failed.len() > first.len() {
                            text.push_str(" …");
                        }
                        self.notify(text);
                    }
                    self.confirm_mods_delete = false;
                    self.apply_mods_changed(verb, &keys, &failed);
                }
                Event::MarketResults { request, page } => {
                    if request != self.market.request {
                        continue;
                    }
                    self.market.loading = false;
                    self.market.total = page.total;
                    self.market.has_more = page.has_more;
                    self.market.items.extend(page.items);
                }
                Event::MarketFailed { request, message } => {
                    if request != self.market.request {
                        continue;
                    }
                    self.market.loading = false;
                    self.market.error = Some(message);
                }
                Event::MarketCategories {
                    request,
                    categories,
                } => {
                    if request != self.market.categories_request {
                        continue;
                    }
                    self.market.categories_ready = Some((self.market.platform, categories));
                }
                Event::MarketVersions { request, versions } => {
                    self.market.versions_loading = false;
                    if request == self.market.versions_request {
                        self.market.versions_ready = Some(versions);
                    }
                }
                Event::MarketProjectVersions { request, versions } => {
                    let Some(install) = &mut self.market_install else {
                        continue;
                    };
                    if install.request != request {
                        continue;
                    }
                    install.loading = false;
                    install.selected = versions
                        .iter()
                        .position(|version| version.kind == "release")
                        .or(if versions.is_empty() { None } else { Some(0) });
                    install.versions = versions;
                }
                Event::MarketCrossLink { request, key, link } => {
                    if request == 0 {
                        continue;
                    }
                    self.market_cross_pending.remove(&key);
                    let Some(instance) = &self.detail else {
                        continue;
                    };
                    let instance_dir = instance.dir(&self.paths);
                    let mut relations = crate::core::relations::Relations::load(&instance_dir);
                    if let Some(entry) = relations
                        .files
                        .values_mut()
                        .find(|entry| format!("{}:{}", entry.platform, entry.project_id) == key)
                    {
                        entry.cross = link.clone();
                        entry.cross_checked = true;
                    }
                    let _ = relations.save(&instance_dir);
                    if let Some(entry) = self.market_installed.get_mut(&key) {
                        entry.cross = link;
                        entry.cross_checked = true;
                    }
                }
                Event::MarketProjectUrl { request, key, url } => {
                    if request == 0 {
                        continue;
                    }
                    self.market_url_pending.remove(&key);
                    let Some(instance) = &self.detail else {
                        continue;
                    };
                    let instance_dir = instance.dir(&self.paths);
                    let mut relations = crate::core::relations::Relations::load(&instance_dir);
                    if let Some(entry) = relations
                        .files
                        .values_mut()
                        .find(|entry| format!("{}:{}", entry.platform, entry.project_id) == key)
                    {
                        entry.url = url.clone();
                    }
                    let _ = relations.save(&instance_dir);
                    if let Some(entry) = self.market_installed.get_mut(&key) {
                        entry.url = url;
                    }
                }
                Event::MarketInstallDone { request, file_name } => {
                    // 下载在后台进行，弹层可以被提前关掉；结果仍要落地提示和刷新。
                    if self.market_install.as_ref().map(|install| install.request) == Some(request)
                    {
                        self.market_install = None;
                    }
                    self.reload_relations();
                    self.notify(format!("已安装 {file_name}"));
                    self.rescan_mods();
                }
                Event::MarketInstallFailed { request, message } => {
                    if let Some(install) = &mut self.market_install
                        && install.request == request
                    {
                        install.loading = false;
                        install.installing = false;
                        install.error = Some(message);
                    } else {
                        self.notify(format!("安装失败：{message}"));
                    }
                }
                Event::ModUpdateFound { request, update } => {
                    if request != self.mods_updates_request {
                        continue;
                    }
                    self.mods_updates_checked.insert(update.key.clone());
                    self.bump_mod_update_progress(&update.key);
                    self.mods_updates.insert(update.key.clone(), update);
                }
                Event::ModCheckFailed {
                    request,
                    key,
                    message,
                } => {
                    if request != self.mods_updates_request {
                        continue;
                    }
                    self.bump_mod_update_progress(&key);
                    self.mods_updates_status
                        .insert(key, format!("检查失败：{message}"));
                }
                Event::ModCheckFinished { request, failed } => {
                    if request != self.mods_updates_request {
                        continue;
                    }
                    self.finish_mod_update_check(failed);
                }
                Event::ModUpdateItem {
                    request,
                    key,
                    ok,
                    message,
                } => {
                    if request != self.mods_update_request {
                        continue;
                    }
                    self.mods_updates_status.insert(
                        key.clone(),
                        if ok {
                            format!("完成：{message}")
                        } else {
                            format!("失败：{message}")
                        },
                    );
                    if ok {
                        self.mods_updates.remove(&key);
                        self.mods_updates_checked.remove(&key);
                    }
                }
                Event::ModUpdatesFinished {
                    request,
                    done,
                    failed,
                } => {
                    if request != self.mods_update_request {
                        continue;
                    }
                    self.mods_updates_running = false;
                    // 已经更新掉的条目不再是「待更新」，弹窗里立刻消失。
                    let done_keys: Vec<String> = self
                        .mods_updates
                        .iter()
                        .filter(|(key, _)| {
                            self.mods_updates_status
                                .get(*key)
                                .is_some_and(|status| status.starts_with("完成："))
                        })
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in done_keys {
                        self.mods_updates.remove(&key);
                        self.mods_updates_checked.remove(&key);
                    }
                    // 刚更新过就别再拿旧结果当「几分钟内已检查」的凭据。
                    self.mods_updates_checked_at = None;
                    self.mods_updates_cached = false;
                    // 文件已经换了，重扫一遍让列表和图标跟着更新。
                    self.rescan_mods();
                    self.notify(format!("更新完成：成功 {done} / 失败 {failed}"));
                }
                Event::MarketVersionsFailed { request, message } => {
                    if let Some(install) = &mut self.market_install
                        && install.request == request
                    {
                        install.loading = false;
                        install.error = Some(message);
                    }
                }
                Event::MarketIcon { key, ok } => {
                    self.market_icons_pending.remove(&key);
                    if !ok {
                        // 失败也要清 pending，并记住别再为重试；图标位显示占位即可。
                        self.market_icon_failed.insert(key);
                        continue;
                    }
                    self.market_icon_failed.remove(&key);
                    if self.market_icons.contains_key(&key) {
                        continue;
                    }
                    let dir = self.paths.cache_dir();
                    if let Some(icon) = crate::core::identify::load_icon(&dir, &key) {
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [icon.width, icon.height],
                            &icon.rgba,
                        );
                        let texture = self.ctx.load_texture(
                            format!("market-icon-{key}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        );
                        self.market_icons.insert(key, texture);
                    }
                }
                Event::RelationsBackfilled { .. } => {
                    // 后台已经把认出的身份补进关系缓存（sha1 是它算的），
                    // 这里只从磁盘重读一次，很快，界面不再自己读 jar。
                    if self.detail.is_some() && self.detail_content == Some(ContentKind::Mods) {
                        self.reload_relations();
                    }
                }
                Event::Manifest { versions, error } => {
                    self.new_versions_loading = false;
                    self.new_versions = versions;
                    self.new_versions_error = error;
                }
                Event::LoaderVersions {
                    request,
                    minecraft,
                    versions,
                    error,
                    cached_secs,
                } => {
                    if request != self.new_request {
                        continue;
                    }
                    self.new_loader_versions_loading = false;
                    self.new_loader_error = error;
                    self.new_loader_versions = versions;
                    self.new_loader_cache_age = cached_secs;
                    // 第一次拿到列表就默认选最新的稳定版。
                    if self.new_loader_version.is_none() {
                        self.new_loader_version = self
                            .new_loader_versions
                            .iter()
                            .find(|row| row.stable)
                            .or_else(|| self.new_loader_versions.first())
                            .map(|row| row.version.clone());
                    }
                    let key = self.loader_cache_key(self.new_loader, &minecraft);
                    self.new_loader_cache
                        .retain(|(existing, _, _)| existing != &key);
                    if self.new_loader_error.is_none() {
                        // 空列表也缓存：这个版本就是没有构建，别反复去问。
                        self.new_loader_cache.push((
                            key,
                            Instant::now(),
                            self.new_loader_versions.clone(),
                        ));
                    }
                }
                Event::InstanceSaved(instance) => {
                    // 注意：**不要**用保存回来的实例重建 `detail_edit`。
                    // 每次保存都会回一个事件，重建会把用户刚改、还没保存的那几项覆盖掉，
                    // 表现就是"开关点了没反应"（点了→保存→回包把状态弹回去）。
                    self.detail_error = None;
                    self.detail = Some(*instance);
                    self.notify("设置已保存".to_owned());
                }
                Event::InstanceSaveFailed(text) => {
                    // 详情页里显示在表单下方；离开页面后也要在状态条上留一句，
                    // 不然防抖落盘失败会完全看不见。
                    self.notify(format!("保存设置失败：{text}"));
                    self.detail_error = Some(text);
                }
                Event::InstanceCreateFailed(text) => {
                    self.new_error = Some(text);
                }
                Event::InstanceDeleted(name) => {
                    if self.selected.as_deref() == Some(name.as_str()) {
                        self.selected = None;
                    }
                    self.notify(format!("已删除实例 {name}"));
                }
                Event::InstanceDeleteFailed { name, message } => {
                    self.notify(format!("删除 {name} 失败：{message}"));
                }
                Event::InstanceCreated(name) => {
                    self.show_new = false;
                    self.selected = Some(name.clone());
                    self.notify(format!("已创建实例 {name}"));
                }
                Event::ModpackPreview { request, preview } => {
                    if request == self.modpack_request {
                        self.modpack_name = preview.instance_name.clone();
                        self.modpack = Some(preview);
                    }
                }
                Event::ModpackPreviewFailed { request, message } => {
                    if request == self.modpack_request {
                        self.notify(format!("读不了这个整合包：{message}"));
                    }
                }
                Event::ModpackImported(report) => {
                    self.notify(format!(
                        "已导入 {}：{} 个文件，{} 个配置",
                        report.instance, report.files, report.overrides
                    ));
                    self.page = Page::Home;
                    self.selected = Some(report.instance.clone());
                }
                Event::ModpackImportFailed { name, message } => {
                    self.notify(format!("导入 {name} 失败：{message}"));
                }
                Event::Accounts(rows) => {
                    self.accounts = rows;
                    // 正在等确认删除的账号被别人删了，就把确认框收掉。
                    if let Some(uuid) = self.confirm_remove.clone()
                        && self.account(&uuid).is_none()
                    {
                        self.confirm_remove = None;
                    }
                }
                Event::LoginCode {
                    request,
                    user_code,
                    verification_uri,
                    expires_in,
                } => {
                    let Some(login) = self.login.as_mut() else {
                        continue;
                    };
                    if login.request != request {
                        continue;
                    }
                    login.user_code = Some(user_code);
                    login.verification_uri = verification_uri;
                    login.expires_in = expires_in;
                    login.started = Instant::now();
                }
                Event::LoggedIn { request, account } => {
                    let current = self
                        .login
                        .as_ref()
                        .is_some_and(|login| login.request == request);
                    if current {
                        self.login = None;
                    }
                    self.notify(format!("已登录 {}", account.name));
                }
                Event::LoginFailed { request, message } => {
                    let Some(login) = self.login.as_mut() else {
                        continue;
                    };
                    if login.request != request {
                        continue;
                    }
                    login.error = Some(message);
                }
            }
        }
    }
}
