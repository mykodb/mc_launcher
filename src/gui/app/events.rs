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
                Event::Cancelled(id) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = TaskState::Cancelled;
                        task.ended = Some(Instant::now());
                        task.detail = "已取消".to_owned();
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
                    let default_selected = {
                        let Some(install) = &mut self.market_install else {
                            continue;
                        };
                        if install.request != request {
                            continue;
                        }
                        install.loading = false;
                        let selected = versions
                            .iter()
                            .position(|version| version.kind == "release")
                            .or(if versions.is_empty() { None } else { Some(0) });
                        install.selected = selected;
                        // 一个正式版都没有的 mod（只有 beta/alpha）：默认就得把
                        // 测试版列出来，否则下拉会是空的、玩家没得选。
                        install.include_prerelease =
                            !versions.iter().any(|version| version.is_release());
                        install.versions = versions;
                        selected
                    };
                    // 弹层打开时默认已选中最新版：顺手把主版本的依赖清单带出来。
                    if let Some(index) = default_selected {
                        self.on_market_version_picked(index);
                    }
                }
                Event::MarketDepIdentity {
                    request,
                    project_id,
                    title,
                    icon_url,
                    ..
                } => {
                    // 名字比版本列表先到很常见：卡片从「依赖 #xxxx」立刻换成真名。
                    if let Some(dep) = self.market_install.as_mut().and_then(|install| {
                        install
                            .deps
                            .iter_mut()
                            .find(|dep| dep.project_id == project_id)
                    }) {
                        if dep.title_request != Some(request) {
                            continue;
                        }
                        dep.title_request = None;
                        if !title.is_empty() {
                            // 批次对不上（用户换了主版本）时名字仍可用：同平台同一项目，
                            // 版本只是在另一个主版本下挑。
                            dep.title = title;
                            dep.titled = true;
                        }
                        dep.icon_url = icon_url;
                    }
                }
                Event::MarketDepVersions {
                    request,
                    dep_request,
                    project_id,
                    versions,
                } => {
                    let Some(install) = &mut self.market_install else {
                        continue;
                    };
                    if install.deps_request != dep_request || install.installing {
                        continue;
                    }
                    if let Some(dep) = install
                        .deps
                        .iter_mut()
                        .find(|dep| dep.project_id == project_id && dep.request == request)
                    {
                        dep.loading = false;
                        if dep.installed {
                            continue;
                        }
                        let selected = versions
                            .iter()
                            .position(|version| version.kind == "release")
                            .or(if versions.is_empty() { None } else { Some(0) });
                        dep.versions = versions;
                        dep.selected = selected;
                    }
                    // 版本列表到了才知道这条依赖自己的子依赖：勾着的立刻展开一层。
                    if let Some(dep) = self
                        .market_install
                        .as_ref()
                        .and_then(|install| {
                            install.deps.iter().find(|dep| dep.project_id == project_id)
                        })
                        .cloned()
                        && dep.including
                    {
                        self.expand_dep_children(&project_id);
                    }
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
                        entry.cross = link.clone();
                        entry.cross_checked = true;
                    }
                    // 弹层里等着的依赖：对应关系一查到就挂上。除了用来标「另见 X」，
                    // 还要判断对方平台是不是**已经装过**——装过的话这条依赖就是同一个
                    // 模组，不该再给一次安装机会。
                    let mods_dir = instance_dir.join("mods");
                    let cross_installed = link.as_ref().and_then(|cross| {
                        let platform = crate::core::market::MarketPlatform::parse(&cross.platform)?;
                        let cross_key =
                            crate::core::relations::project_key(platform, &cross.project_id);
                        self.market_installed
                            .get(&cross_key)
                            .filter(|entry| {
                                mods_dir.join(&entry.file_name).exists()
                                    || mods_dir
                                        .join(format!(
                                            "{}{}",
                                            entry.file_name,
                                            crate::core::mods::DISABLED_SUFFIX
                                        ))
                                        .exists()
                            })
                            .cloned()
                    });
                    if let Some(install) = self.market_install.as_mut() {
                        for dep in install.deps.iter_mut() {
                            if crate::core::relations::project_key(
                                install.platform,
                                &dep.project_id,
                            ) != key
                            {
                                continue;
                            }
                            dep.cross = link.clone();
                            if let Some(entry) = &cross_installed {
                                dep.installed = true;
                                dep.including = false;
                                dep.cross_installed = Some(entry.clone());
                                // 借对方的标题先顶上，仍保持「未确认名字」，让身份查询继续把它补成
                                // 本平台项目的正式名称（缓存里的名字可能为空或不是这次要显示的）。
                                if dep.title.starts_with("依赖 #") && !entry.title.is_empty() {
                                    dep.title = entry.title.clone();
                                }
                            }
                        }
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
                Event::MarketInstallDone {
                    request,
                    file_names,
                    installed_projects,
                    attempted_projects,
                } => {
                    // 下载在后台进行，弹层可以被提前关掉；结果仍要落地提示和刷新。
                    if self.market_install.as_ref().map(|install| install.request) == Some(request)
                    {
                        self.market_install = None;
                    }
                    // 刚装上的项目：本地立刻标成「已安装」，并补查一次跨平台对应。
                    // 关系缓存要等下一次 backfill 才补全，这中间市场卡片 / 依赖列表
                    // 会误以为「没装」，所以这里先记下（`installed` 字段）再让后台补齐。
                    for (platform, project_id) in installed_projects {
                        self.remember_installed_project(platform, &project_id);
                    }
                    // 本次尝试过的项目全部摘掉「正在安装」：装上的随即变「已安装」，
                    // 没装上的（依赖跳过了 / 后半截失败）回到可再装的样子。
                    for (platform, project_id) in &attempted_projects {
                        self.market_install_finished(*platform, std::slice::from_ref(project_id));
                    }
                    // 完成提示由后台随任务一起发（任务面板里也能看到），这里只负责刷新。
                    let _ = file_names;
                    self.reload_relations();
                    self.rescan_mods();
                }
                Event::MarketInstallFailed {
                    request,
                    message,
                    attempted_projects,
                } => {
                    // 不管弹层还在不在，这次尝试过的项目都不再是「正在安装」了。
                    for (platform, project_id) in &attempted_projects {
                        self.market_install_finished(*platform, std::slice::from_ref(project_id));
                    }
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
                    // 可能是市场主页的主版本列表失败（这批 loading 挂在 `market` 上），
                    // 也可能是安装弹层里主版本 / 依赖的版本列表失败。
                    if request == self.market.versions_request {
                        self.market.versions_loading = false;
                        self.notify(format!("获取游戏版本列表失败：{message}"));
                        continue;
                    }
                    if let Some(install) = &mut self.market_install {
                        if install.request == request {
                            install.loading = false;
                            install.error = Some(message.clone());
                        } else if let Some(dep) = install
                            .deps
                            .iter_mut()
                            .find(|dep| dep.request == request && !dep.installed)
                        {
                            dep.loading = false;
                            dep.error = Some(message.clone());
                        }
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
