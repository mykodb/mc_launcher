//! worker 的 33 个命令处理器。
//!
//! 从 `worker` 的巨型 `match` 里搬出来：每个处理器只做一件事，签名就是它需要
//! 的那几个命令字段；路径、事件通道和几张任务表都从 [`Ctx`] 取。

use std::path::PathBuf;

use crate::Config;
use crate::core::instance::LoaderKind;
use crate::core::progress::{Cancel, Progress, Reporter, Stage};
use crate::core::{auth, download, instance, loader, loader_cache, lock, meta, modpack};
use crate::gui::events::{Event, LoaderVersionRow, TaskId, TaskState, VersionRow};

use super::{
    CreateRequest, Ctx, account_row_of, account_rows, failure_texts, import_modpack,
    launch_instance, modpack_preview, mods_lock_or_report, now_secs, prepare_instance,
    refresh_instances, relations_backfill,
};

pub(super) fn handle_refresh_instances(ctx: &Ctx) {
    refresh_instances(&ctx.paths, &ctx.emitter)
}

pub(super) async fn handle_delete_instance(ctx: Ctx, name: String) {
    let why = format!("delete {name}");
    let _guard = match crate::core::lock::acquire(&ctx.paths, &why).await {
        Ok(guard) => guard,
        Err(err) => {
            ctx.emitter.send(Event::InstanceDeleteFailed {
                name,
                message: format!("{err:#}"),
            });
            return;
        }
    };
    match crate::core::instance::remove(&ctx.paths, &name) {
        Ok(()) => {
            ctx.emitter.send(Event::InstanceDeleted(name));
            refresh_instances(&ctx.paths, &ctx.emitter);
        }
        Err(err) => ctx.emitter.send(Event::InstanceDeleteFailed {
            name,
            message: format!("{err:#}"),
        }),
    }
}

pub(super) fn handle_reload_config(_ctx: &Ctx) {}

pub(super) async fn handle_load_manifest(ctx: Ctx) {
    let config = Config::load(&ctx.paths.config_file());
    match meta::load_manifest(&config, &ctx.paths).await {
        Ok(outcome) => {
            let versions = outcome
                .manifest
                .versions
                .iter()
                .map(|version| VersionRow {
                    id: version.id.clone(),
                    kind: version.kind.mc_name(),
                    release: version.kind == crate::core::version::VersionKind::Release,
                    snapshot: version.kind == crate::core::version::VersionKind::Snapshot,
                    release_time: version.release_time.clone(),
                    installed: crate::core::install::version_json_path(&ctx.paths, &version.id)
                        .is_file(),
                })
                .collect();
            ctx.emitter.send(Event::Manifest {
                versions,
                error: None,
            });
        }
        Err(err) => ctx.emitter.send(Event::Manifest {
            versions: Vec::new(),
            error: Some(format!("{err:#}")),
        }),
    }
}

pub(super) async fn handle_loader_versions(
    ctx: Ctx,
    kind: LoaderKind,
    minecraft: String,
    request: u64,
    force: bool,
) {
    let config = Config::load(&ctx.paths.config_file());
    let Some(downloader) = download::Downloader::new(&config).ok() else {
        ctx.emitter.send(Event::LoaderVersions {
            request,
            minecraft,
            versions: Vec::new(),
            error: Some("下载器初始化失败".to_owned()),
            cached_secs: None,
        });
        return;
    };
    // 加载器版本是否已经装过：目录名和 install 时算的一致。
    let installed_id = |exact: &str| match kind {
        instance::LoaderKind::NeoForge => format!("neoforge-{exact}"),
        instance::LoaderKind::Forge => format!("{minecraft}-forge-{exact}"),
        _ => loader::version_id(kind, &minecraft, exact).unwrap_or_default(),
    };
    let to_row = |version: crate::core::loader::LoaderVersion| {
        let id = installed_id(&version.version);
        LoaderVersionRow {
            installed: !id.is_empty()
                && crate::core::install::version_json_path(&ctx.paths, &id).is_file(),
            version: version.version,
            stable: version.stable,
        }
    };
    // 磁盘缓存优先：一天内的直接给，不再联网。
    if !force
        && let Some(hit) = loader_cache::load(&ctx.paths, kind, &minecraft)
        && hit.is_fresh()
    {
        {
            let versions = hit.versions.iter().cloned().map(to_row).collect();
            ctx.emitter.send(Event::LoaderVersions {
                request,
                minecraft,
                versions,
                error: None,
                cached_secs: Some(hit.age_secs()),
            });
            return;
        }
    }
    match loader::list_versions(&downloader, kind, &minecraft).await {
        Ok(versions) => {
            let _ = loader_cache::store(&ctx.paths, kind, &minecraft, &versions);
            let versions = versions.into_iter().map(to_row).collect();
            ctx.emitter.send(Event::LoaderVersions {
                request,
                minecraft,
                versions,
                error: None,
                cached_secs: None,
            });
        }
        Err(err) => {
            // 联网失败就退回旧缓存，至少还能建实例。
            if let Some(hit) = loader_cache::load(&ctx.paths, kind, &minecraft) {
                let versions = hit.versions.iter().cloned().map(to_row).collect();
                ctx.emitter.send(Event::LoaderVersions {
                    request,
                    minecraft,
                    versions,
                    error: None,
                    cached_secs: Some(hit.age_secs()),
                });
                return;
            }
            // 「这个版本没有构建」不是网络错误，是要展示的结论；
            // 只有真的取不到（超时、HTTP 失败）才算错误。
            let text = format!("{err:#}");
            let unsupported = text.contains("has no build for");
            ctx.emitter.send(Event::LoaderVersions {
                request,
                minecraft,
                versions: Vec::new(),
                error: if unsupported { None } else { Some(text) },
                cached_secs: None,
            });
        }
    }
}

pub(super) async fn handle_save_instance(
    ctx: Ctx,
    name: String,
    edits: Box<crate::core::instance::Edits>,
) {
    let result = match lock::acquire(&ctx.paths, &format!("save {name}")).await {
        Ok(_guard) => instance::edit(&ctx.paths, &name, &edits),
        Err(err) => Err(err),
    };
    match result {
        Ok(instance) => {
            ctx.emitter.send(Event::InstanceSaved(Box::new(instance)));
            refresh_instances(&ctx.paths, &ctx.emitter);
        }
        Err(err) => ctx
            .emitter
            .send(Event::InstanceSaveFailed(format!("{err:#}"))),
    }
}

pub(super) async fn handle_relations_backfill(
    ctx: Ctx,
    instance_dir: PathBuf,
    files: Vec<(String, PathBuf)>,
    stale: Vec<String>,
) {
    let instance = instance_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // 一直持有到写完：和安装/删除 mods 的命令互斥，避免关系缓存丢更新。
    let _guard = match lock::acquire(&ctx.paths, &format!("relations {instance}")).await {
        Ok(guard) => guard,
        Err(err) => {
            tracing::warn!(error = %err, "relations backfill lock failed");
            ctx.emitter.send(Event::RelationsBackfilled { added: 0 });
            return;
        }
    };
    // sha1 要读整份 jar，别占着 tokio 的异步线程，丢给阻塞线程池。
    let cache_dir = ctx.paths.cache_dir();
    let added = tokio::task::spawn_blocking(move || {
        relations_backfill(&instance_dir, &cache_dir, files, stale)
    })
    .await
    .unwrap_or_else(|err| {
        tracing::warn!(error = %err, "relations backfill task join failed");
        0
    });
    ctx.emitter.send(Event::RelationsBackfilled { added });
}

pub(super) fn handle_create_instance(
    ctx: &Ctx,
    task: TaskId,
    name: String,
    version: String,
    loader: LoaderKind,
    loader_version: Option<String>,
) {
    tokio::spawn(prepare_instance(
        task,
        CreateRequest {
            name,
            version,
            loader,
            loader_version,
        },
        ctx.paths.clone(),
        ctx.emitter.clone(),
        ctx.cancels.clone(),
    ));
}

pub(super) async fn handle_load_modpack(ctx: Ctx, request: u64, path: PathBuf) {
    match modpack::open(&path, Some(&ctx.paths.cache_dir())).await {
        Ok(pack) => {
            let preview = modpack_preview(&ctx.paths, &path, &pack);
            ctx.emitter.send(Event::ModpackPreview { request, preview });
        }
        Err(err) => ctx.emitter.send(Event::ModpackPreviewFailed {
            request,
            message: format!("{err:#}"),
        }),
    }
}

pub(super) async fn handle_import_modpack(
    ctx: Ctx,
    task: TaskId,
    request: u64,
    path: PathBuf,
    name: String,
) {
    import_modpack(
        task,
        request,
        path,
        name,
        ctx.paths,
        ctx.emitter,
        ctx.cancels,
    )
    .await;
}

pub(super) fn handle_load_accounts(ctx: &Ctx) {
    ctx.emitter.send(Event::Accounts(account_rows(&ctx.paths)))
}

pub(super) async fn handle_login(ctx: Ctx, request: u64) {
    // 上一次还没等到用户完成的，先让它退出轮询。
    if let Some((_, previous)) = ctx.logins.lock().await.take() {
        previous.cancel();
    }
    let pending = match auth::PendingLogin::start().await {
        Ok(pending) => pending,
        Err(err) => {
            ctx.emitter.send(Event::LoginFailed {
                request,
                message: format!("{err:#}"),
            });
            return;
        }
    };
    let code = pending.code().clone();
    let cancel = Cancel::new();
    *ctx.logins.lock().await = Some((request, cancel.clone()));
    ctx.emitter.send(Event::LoginCode {
        request,
        user_code: code.user_code,
        verification_uri: code.verification_uri,
        expires_in: code.expires_in,
    });

    let result = pending.finish(&cancel).await;

    // 还在等的是不是这一次？不是（超时/被新请求顶掉）就别动表。
    let mut current = ctx.logins.lock().await;
    if current.as_ref().is_some_and(|(id, _)| *id == request) {
        current.take();
    }
    drop(current);

    match result {
        Ok(account) => {
            let saved = match lock::acquire(&ctx.paths, "save account").await {
                Ok(_guard) => auth::save_account(&ctx.paths, &account),
                Err(err) => Err(err),
            };
            match saved {
                Ok(()) => {
                    ctx.emitter.send(Event::LoggedIn {
                        request,
                        account: account_row_of(&account, now_secs()),
                    });
                    ctx.emitter.send(Event::Accounts(account_rows(&ctx.paths)));
                }
                Err(err) => ctx.emitter.send(Event::LoginFailed {
                    request,
                    message: format!("账号写入失败：{err:#}"),
                }),
            }
        }
        Err(_) if cancel.is_cancelled() => ctx.emitter.send(Event::LoginFailed {
            request,
            message: "已取消登录".to_owned(),
        }),
        Err(err) => ctx.emitter.send(Event::LoginFailed {
            request,
            message: format!("{err:#}"),
        }),
    }
}

pub(super) async fn handle_cancel_login(ctx: &Ctx, request: u64) {
    if let Some((id, cancel)) = ctx.logins.lock().await.as_ref()
        && *id == request
    {
        cancel.cancel();
    }
}

pub(super) async fn handle_set_default_account(ctx: Ctx, uuid: String) {
    let result = match lock::acquire(&ctx.paths, "set default account").await {
        Ok(_guard) => {
            let mut accounts = auth::Accounts::load(&ctx.paths);
            if accounts.set_default(&uuid) {
                accounts.save(&ctx.paths)
            } else {
                Ok(())
            }
        }
        Err(err) => Err(err),
    };
    match result {
        Ok(()) => ctx.emitter.send(Event::Accounts(account_rows(&ctx.paths))),
        Err(err) => ctx.emitter.notice(format!("切换默认账号失败：{err:#}")),
    }
}

pub(super) async fn handle_remove_account(ctx: Ctx, uuid: String) {
    let result = match lock::acquire(&ctx.paths, "remove account").await {
        Ok(_guard) => {
            let mut accounts = auth::Accounts::load(&ctx.paths);
            if accounts.remove(&uuid) {
                accounts.save(&ctx.paths)
            } else {
                Ok(())
            }
        }
        Err(err) => Err(err),
    };
    match result {
        Ok(()) => ctx.emitter.send(Event::Accounts(account_rows(&ctx.paths))),
        Err(err) => ctx.emitter.notice(format!("删除账号失败：{err:#}")),
    }
}

pub(super) async fn handle_refresh_account(ctx: Ctx, uuid: String) {
    let result = match lock::acquire(&ctx.paths, "refresh account").await {
        Ok(_guard) => auth::refresh_account(&ctx.paths, &uuid).await,
        Err(err) => Err(err),
    };
    match result {
        Ok(account) => {
            ctx.emitter.notice(format!("{} 的登录已刷新", account.name));
            ctx.emitter.send(Event::Accounts(account_rows(&ctx.paths)));
        }
        Err(err) => ctx.emitter.notice(format!("刷新登录失败：{err:#}")),
    }
}

pub(super) async fn handle_set_mods_enabled(
    ctx: Ctx,
    instance: String,
    dir: PathBuf,
    keys: Vec<String>,
    enabled: bool,
) {
    let verb = if enabled { "启用" } else { "禁用" };
    let Some(_guard) =
        mods_lock_or_report(&ctx.paths, &instance, &ctx.emitter, verb, keys.clone()).await
    else {
        return;
    };
    let outcome = crate::core::mods::set_enabled_many(&dir, &keys, enabled);
    ctx.emitter.send(Event::ModsChanged {
        verb,
        done: outcome.done,
        keys: keys.clone(),
        failed: failure_texts(outcome.failed),
    });
}

pub(super) async fn handle_delete_mods(
    ctx: Ctx,
    instance: String,
    dir: PathBuf,
    instance_dir: PathBuf,
    keys: Vec<String>,
) {
    let Some(_guard) =
        mods_lock_or_report(&ctx.paths, &instance, &ctx.emitter, "删除", keys.clone()).await
    else {
        return;
    };
    let outcome = crate::core::mods::remove_many(&dir, &keys);
    // 删成功的文件要同步摘掉关系缓存里的记录，否则市场卡片会一直显示
    // 「已安装」（`by_project()` 还认这个项目，但 mods/ 里已经没有文件）。
    let removed: Vec<String> = keys
        .iter()
        .filter(|key| !outcome.failed.iter().any(|(name, _)| name == *key))
        .cloned()
        .collect();
    if !removed.is_empty() {
        let mut relations = crate::core::relations::Relations::load(&instance_dir);
        if relations.remove_file_names(&removed) > 0 {
            let _ = relations.save(&instance_dir);
        }
    }
    ctx.emitter.send(Event::ModsChanged {
        verb: "删除",
        done: outcome.done,
        keys: keys.clone(),
        failed: failure_texts(outcome.failed),
    });
}

pub(super) async fn handle_install_mods(
    ctx: Ctx,
    instance: String,
    dir: PathBuf,
    files: Vec<PathBuf>,
) {
    let Some(_guard) =
        mods_lock_or_report(&ctx.paths, &instance, &ctx.emitter, "安装", Vec::new()).await
    else {
        return;
    };
    let mut done = 0;
    let mut failed = Vec::new();
    let mut installed = Vec::new();
    for file in &files {
        match crate::core::mods::install_file(file, &dir) {
            Ok(path) => {
                done += 1;
                if let Some(name) = path.file_name() {
                    installed.push(name.to_string_lossy().into_owned());
                }
            }
            Err(err) => failed.push(format!(
                "{}：{err:#}",
                file.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.display().to_string())
            )),
        }
    }
    ctx.emitter.send(Event::ModsChanged {
        verb: "安装",
        done,
        keys: installed,
        failed,
    });
}

pub(super) async fn handle_mod_update(
    ctx: Ctx,
    task: TaskId,
    request: u64,
    instance_dir: PathBuf,
    mods_dir: PathBuf,
    tmp_dir: PathBuf,
    items: Vec<crate::core::market::UpdateJob>,
) {
    let instance = instance_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    let total = items.len();
    ctx.emitter.state(task, TaskState::Running);
    // 和安装一样登记取消令牌：任务面板的「取消」在文件之间生效。
    let cancel = Cancel::new();
    ctx.cancels.lock().await.insert(task, cancel.clone());
    ctx.emitter.send(Event::Progress(
        task,
        Progress::StageStart {
            stage: Stage::Files,
            total,
        },
    ));
    let _guard = match lock::acquire(&ctx.paths, &format!("mods {instance}")).await {
        Ok(guard) => guard,
        Err(err) => {
            for job in items {
                ctx.emitter.send(Event::ModUpdateItem {
                    request,
                    key: job.key,
                    ok: false,
                    message: format!("{err:#}"),
                });
            }
            ctx.cancels.lock().await.remove(&task);
            ctx.emitter.send(Event::ModUpdatesFinished {
                request,
                done: 0,
                failed: total,
            });
            ctx.emitter.send(Event::Failed(task, format!("{err:#}")));
            return;
        }
    };
    let (mut done, mut failed) = (0usize, 0usize);
    let mut cancelled = false;
    for job in items {
        // 取消在文件之间生效：正在下的那个会下完，后面的不再开始。
        if cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        let key = job.key.clone();
        ctx.emitter.send(Event::Progress(
            task,
            Progress::FileStart {
                path: job.update.latest.file_name.clone(),
                total_bytes: job.update.latest.file_size,
            },
        ));
        match crate::core::market::update_one(&job, &mods_dir, &instance_dir, &tmp_dir).await {
            Ok((file_name, _sha1)) => {
                done += 1;
                ctx.emitter.send(Event::Progress(
                    task,
                    Progress::FileDone {
                        path: file_name.clone(),
                        ok: true,
                        skipped: false,
                    },
                ));
                ctx.emitter.send(Event::ModUpdateItem {
                    request,
                    key,
                    ok: true,
                    message: file_name,
                });
            }
            Err(err) => {
                failed += 1;
                ctx.emitter.send(Event::Progress(
                    task,
                    Progress::FileDone {
                        path: job.update.latest.file_name.clone(),
                        ok: false,
                        skipped: false,
                    },
                ));
                ctx.emitter.send(Event::ModUpdateItem {
                    request,
                    key,
                    ok: false,
                    message: format!("{err:#}"),
                });
            }
        }
    }
    ctx.cancels.lock().await.remove(&task);
    ctx.emitter.send(Event::ModUpdatesFinished {
        request,
        done,
        failed,
    });
    if cancelled {
        ctx.emitter.send(Event::Cancelled(task));
    } else if failed > 0 && done == 0 {
        ctx.emitter.send(Event::Failed(
            task,
            format!("{failed} 个模组更新失败（详情见列表）"),
        ));
    } else {
        ctx.emitter.state(task, TaskState::Succeeded);
    }
}

pub(super) async fn handle_check_mod_updates(
    ctx: Ctx,
    task: TaskId,
    request: u64,
    items: Vec<crate::core::market::UpdateItem>,
    game_version: String,
    loader: Option<LoaderKind>,
) {
    use futures_util::StreamExt;
    // 检查不算下载，但任务抽屉里同样要看到「查了 3/86、正在查谁」，
    // 所以先摆好总数，每回一条就记一次完成 + 下一条正在查。
    let total = items.len();
    let mut keys = std::collections::VecDeque::with_capacity(total);
    keys.extend(items.iter().map(|item| item.key.clone()));
    ctx.emitter.send(Event::Progress(
        task,
        Progress::StageStart {
            stage: Stage::Meta,
            total,
        },
    ));
    if let Some(first) = keys.front() {
        ctx.emitter.send(Event::Progress(
            task,
            Progress::FileStart {
                path: first.clone(),
                total_bytes: None,
            },
        ));
    }
    let mut stream = futures_util::stream::iter(items.into_iter().map(|item| {
        let game_version = game_version.clone();
        async move {
            let key = item.key.clone();
            let outcome = crate::core::market::check_update_one(item, &game_version, loader).await;
            (key, outcome)
        }
    }))
    .buffer_unordered(4);
    let mut failed = 0usize;
    while let Some((key, outcome)) = stream.next().await {
        keys.pop_front();
        // 并发 4 条，正在查的那几条都要显示出来。
        let current = keys.iter().take(4).cloned().collect::<Vec<_>>().join("、");
        ctx.emitter.send(Event::Progress(
            task,
            Progress::FileDone {
                path: key.clone(),
                ok: outcome.is_ok(),
                skipped: false,
            },
        ));
        if !current.is_empty() {
            ctx.emitter.send(Event::Progress(
                task,
                Progress::FileStart {
                    path: current,
                    total_bytes: None,
                },
            ));
        }
        match outcome {
            Ok(Some(update)) => {
                ctx.emitter.send(Event::ModUpdateFound { request, update });
            }
            Ok(None) => {}
            Err(err) => {
                failed += 1;
                ctx.emitter.send(Event::ModCheckFailed {
                    request,
                    key,
                    message: format!("{err:#}"),
                });
            }
        }
    }
    ctx.emitter
        .send(Event::ModCheckFinished { request, failed });
}

pub(super) async fn handle_market_project_versions(
    ctx: Ctx,
    request: u64,
    platform: crate::core::market::MarketPlatform,
    project_id: String,
    game_version: String,
    loader: Option<LoaderKind>,
) {
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(45),
        crate::core::market::project_versions(platform, &project_id, &game_version, loader),
    )
    .await;
    match outcome {
        Ok(Ok(versions)) => ctx
            .emitter
            .send(Event::MarketProjectVersions { request, versions }),
        Ok(Err(err)) => ctx.emitter.send(Event::MarketVersionsFailed {
            request,
            message: format!("{err:#}"),
        }),
        Err(_) => ctx.emitter.send(Event::MarketVersionsFailed {
            request,
            message: "获取版本列表超时，点重试再试一次。".to_owned(),
        }),
    }
}

pub(super) async fn handle_market_dep_versions(
    ctx: Ctx,
    request: u64,
    dep_request: u64,
    project_id: String,
    platform: crate::core::market::MarketPlatform,
    game_version: String,
    loader: Option<LoaderKind>,
) {
    let request_timeout = std::time::Duration::from_secs(45);
    let versions = tokio::time::timeout(
        request_timeout,
        crate::core::market::project_versions(platform, &project_id, &game_version, loader),
    )
    .await;
    match versions {
        Ok(Ok(versions)) => ctx.emitter.send(Event::MarketDepVersions {
            request,
            dep_request,
            project_id,
            versions,
        }),
        Ok(Err(err)) => ctx.emitter.send(Event::MarketVersionsFailed {
            request,
            message: format!("{err:#}"),
        }),
        Err(_) => ctx.emitter.send(Event::MarketVersionsFailed {
            request,
            message: "获取依赖版本超时，点重试再试一次。".to_owned(),
        }),
    }
}

pub(super) async fn handle_market_dep_identity(
    ctx: Ctx,
    request: u64,
    dep_request: u64,
    project_id: String,
    platform: crate::core::market::MarketPlatform,
) {
    // 名称/图标只是展示用，拿不到就不发事件，卡片保持占位，不影响安装。
    if let Some(identity) = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        crate::core::market::project_identity(platform, &project_id),
    )
    .await
    .ok()
    .flatten()
    {
        ctx.emitter.send(Event::MarketDepIdentity {
            request,
            dep_request,
            project_id,
            title: identity.title,
            icon_url: identity.icon_url,
        });
    }
}

pub(super) async fn handle_market_cross_link(
    ctx: Ctx,
    request: u64,
    key: String,
    platform: crate::core::market::MarketPlatform,
    project_id: String,
    title: String,
) {
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(40),
        crate::core::market::cross_link(platform, &project_id, &title),
    )
    .await;
    let link = outcome.ok().and_then(|result| result.ok()).flatten();
    ctx.emitter
        .send(Event::MarketCrossLink { request, key, link });
}

pub(super) async fn handle_market_project_url(
    ctx: Ctx,
    request: u64,
    key: String,
    platform: String,
    project_id: String,
) {
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::core::market::project_page(&platform, &project_id),
    )
    .await;
    let url = outcome.ok().and_then(|result| result.ok()).flatten();
    ctx.emitter
        .send(Event::MarketProjectUrl { request, key, url });
}

// 参数就是 `Command::MarketInstall` 的字段清单，逐字对应；拆成结构体只是把
// 同一个东西换个地方拼一次，反而看不出「命令字段 → 处理器参数」的对应关系。
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_market_install(
    ctx: Ctx,
    task: TaskId,
    request: u64,
    version: Box<crate::core::market::MarketVersion>,
    chosen: Vec<(String, Box<crate::core::market::MarketVersion>)>,
    skipped: Vec<String>,
    dir: PathBuf,
    instance_dir: PathBuf,
    platform: crate::core::market::MarketPlatform,
    project_id: String,
    title: String,
) {
    ctx.emitter.state(task, TaskState::Running);
    // 这次尝试装的全部项目（主件 + 依赖）：失败 / 取消时也要把界面上
    // 的「正在安装」摘干净，所以在 `all` 被消耗前先算一份。
    let mut attempted_projects: Vec<(crate::core::market::MarketPlatform, String)> =
        vec![(platform, project_id.clone())];
    for (dep_project, _) in &chosen {
        attempted_projects.push((platform, dep_project.clone()));
    }
    // 登记取消令牌：任务面板的「取消」在文件之间生效（单个文件下载不可中断）。
    let cancel = Cancel::new();
    ctx.cancels.lock().await.insert(task, cancel.clone());
    // 逐块字节进度直接灌给任务面板（速度、剩余时间由界面自己算）。
    // 只转发 Bytes：FileStart 由下面按「文件 + Content-Length」发，
    // 才能让任务知道当前这个文件下到哪儿了（进度条按字节推进）。
    let sink = ctx.emitter.clone();
    let mod_reporter = Reporter::new(move |progress| {
        if matches!(progress, Progress::Bytes { .. }) {
            sink.send(Event::Progress(task, progress));
        }
    });
    // 实例名就是实例目录名（实例按名字落在 `instances/<name>/`）。
    let instance = instance_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    // 和其他写 mods 的命令拿同一把锁，并一直持有到下载完成、rename
    // 进 mods/、关系缓存写完：避免和启停/删除/批量安装并发。
    let _guard = match lock::acquire(&ctx.paths, &format!("mods {instance}")).await {
        Ok(guard) => guard,
        Err(err) => {
            let message = format!("{err:#}");
            ctx.cancels.lock().await.remove(&task);
            ctx.emitter.send(Event::MarketInstallFailed {
                request,
                message: message.clone(),
                attempted_projects: attempted_projects.clone(),
            });
            ctx.emitter.send(Event::Failed(task, message));
            return;
        }
    };
    let tmp_dir = instance_dir.join(".mc_launcher").join("tmp");
    // 这次要装的文件 = **主件 + 玩家在弹层里勾选的依赖**，不多不少。
    //
    // 不再展开「依赖的依赖」：弹层上没列出来的东西，安装时就不该多出来。
    // 勾选与实装必须是同一份清单。
    // 主件在前，依赖按弹层里的顺序跟在后面。
    let mut all: Vec<(String, crate::core::market::MarketVersion)> = Vec::new();
    all.push((project_id, *version));
    for (dep_project, dep_version) in chosen {
        all.push((dep_project, *dep_version));
    }
    // 玩家明确跳过的项目（包括「必须」依赖）一律不装：勾选说了算。
    // 它们本来就不在 `chosen` 里，这里再兜一次，万一被塞进来也不下载。
    all.retain(|(dep_project, _)| !skipped.iter().any(|skipped| skipped == dep_project));

    // 装的文件数就是清单长度：发一次 Files 阶段，进度条的分母是准的。
    let total_files = all.len();
    ctx.emitter.send(Event::Progress(
        task,
        Progress::StageStart {
            stage: Stage::Files,
            total: total_files,
        },
    ));
    let mut relations = crate::core::relations::Relations::load(&instance_dir);
    let mut installed_names: Vec<String> = Vec::new();
    let mut installed_projects: Vec<(crate::core::market::MarketPlatform, String)> = Vec::new();
    for (order, (item_project, item)) in all.into_iter().enumerate() {
        // 取消在文件之间生效：正在下的那个文件会下完，后面的不再开始。
        if cancel.is_cancelled() {
            let _ = relations.save(&instance_dir);
            ctx.cancels.lock().await.remove(&task);
            ctx.emitter.send(Event::Cancelled(task));
            ctx.emitter.send(Event::MarketInstallFailed {
                request,
                message: "已取消安装".to_owned(),
                attempted_projects: attempted_projects.clone(),
            });
            return;
        }
        ctx.emitter.send(Event::Progress(
            task,
            Progress::FileStart {
                path: item.file_name.clone(),
                total_bytes: item.file_size,
            },
        ));
        match crate::core::market::install_version(&item, &dir, &tmp_dir, &mod_reporter, &cancel)
            .await
        {
            Ok((path, sha1)) => {
                let file_name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                // 主件带标题；依赖项标题回退用版本名占位。
                let entry_title = if order == 0 {
                    title.clone()
                } else {
                    item.name.clone()
                };
                relations.record(crate::core::relations::RelationEntry {
                    platform: crate::core::relations::platform_key(platform).to_owned(),
                    project_id: item_project.clone(),
                    version_id: item.id.clone(),
                    version_name: item.name.clone(),
                    title: entry_title,
                    file_name: file_name.clone(),
                    sha1,
                    dependencies: Vec::new(),
                    cross: None,
                    cross_checked: false,
                    url: None,
                });
                installed_names.push(file_name.clone());
                // 回报给界面的必须是**项目** id（`item.id` 是版本 id），
                // 否则界面上「刚安装」记到错误的键上，市场卡片还是显示未安装。
                installed_projects.push((platform, item_project.clone()));
                ctx.emitter.send(Event::Progress(
                    task,
                    Progress::FileDone {
                        path: file_name,
                        ok: true,
                        skipped: false,
                    },
                ));
            }
            Err(_) if cancel.is_cancelled() => {
                // 下载途中按了停止：半个文件已经被 TempGuard 清掉，
                // 这不是失败，报「已取消」，任务面板按取消收尾。
                let _ = relations.save(&instance_dir);
                ctx.cancels.lock().await.remove(&task);
                ctx.emitter.send(Event::Cancelled(task));
                ctx.emitter.send(Event::MarketInstallFailed {
                    request,
                    message: "已取消安装".to_owned(),
                    attempted_projects: attempted_projects.clone(),
                });
                return;
            }
            Err(err) => {
                // 某个文件装不上：已落盘的部分保留（下次重试会按已装跳过），
                // 只把失败原因报回界面，不再写坏本次的关系缓存。
                let _ = relations.save(&instance_dir);
                ctx.cancels.lock().await.remove(&task);
                let message = format!("安装 {name} 失败：{err:#}", name = item.name);
                ctx.emitter.send(Event::MarketInstallFailed {
                    request,
                    message: message.clone(),
                    attempted_projects: attempted_projects.clone(),
                });
                ctx.emitter.send(Event::Failed(task, message));
                return;
            }
        }
    }
    let _ = relations.save(&instance_dir);
    ctx.cancels.lock().await.remove(&task);
    tracing::info!(count = installed_names.len(), "market install batch done");
    let count = installed_names.len();
    ctx.emitter.send(Event::MarketInstallDone {
        request,
        file_names: installed_names,
        installed_projects,
        attempted_projects,
    });
    ctx.emitter.state(task, TaskState::Succeeded);
    ctx.emitter.notice(if count > 1 {
        format!("已安装 {count} 个（含依赖）")
    } else {
        "安装完成".to_owned()
    });
}

pub(super) async fn handle_market_search(
    ctx: Ctx,
    request: u64,
    query: Box<crate::core::market::MarketQuery>,
) {
    // 兜底超时：镜像偶尔会挂着不返回，界面不能一直显示「正在搜索…」。
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(45),
        crate::core::market::search(&query),
    )
    .await;
    match outcome {
        Ok(Ok(page)) => ctx.emitter.send(Event::MarketResults {
            request,
            page: Box::new(page),
        }),
        Ok(Err(err)) => ctx.emitter.send(Event::MarketFailed {
            request,
            message: format!("{err:#}"),
        }),
        Err(_) => ctx.emitter.send(Event::MarketFailed {
            request,
            message: "请求超时，镜像可能暂时不可用，点「重试」再试一次。".to_owned(),
        }),
    }
}

pub(super) fn handle_market_categories(
    ctx: &Ctx,
    request: u64,
    platform: crate::core::market::MarketPlatform,
    _game_version: String,
    _loader: Option<LoaderKind>,
) {
    let categories = crate::core::market::categories(platform);
    ctx.emitter.send(Event::MarketCategories {
        request,
        categories,
    });
}

pub(super) async fn handle_market_versions(ctx: Ctx, request: u64) {
    match crate::core::market::game_versions().await {
        Ok(versions) => ctx
            .emitter
            .send(Event::MarketVersions { request, versions }),
        Err(err) => {
            tracing::warn!(error = %err, "market versions failed");
            // 不发事件的话主版本下拉会永远停在「加载中」。
            ctx.emitter.send(Event::MarketVersionsFailed {
                request,
                message: format!("{err:#}"),
            });
        }
    }
}

pub(super) async fn handle_market_icon(ctx: Ctx, key: String, url: String) {
    // 共享进程内唯一的客户端，别每张图标都重新建连接池/TLS 会话。
    let client = match crate::core::identify::client() {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!(error = %err, "market icon client init failed");
            ctx.emitter.send(Event::MarketIcon { key, ok: false });
            return;
        }
    };
    let icon = match crate::core::identify::fetch_icon(&client, &url).await {
        Ok(bytes) => crate::core::identify::IconImage::decode(&bytes),
        Err(err) => {
            tracing::warn!(error = %err, key = %key, "market icon fetch failed");
            None
        }
    };
    // 成功和失败都要发事件：界面靠它清 `market_icons_pending`，
    // 失败还要记住别再重试，不然这张图标会永远卡在「加载中」。
    match icon {
        Some(icon) => {
            crate::core::identify::save_icon(&ctx.paths.cache_dir(), &key, &icon);
            ctx.emitter.send(Event::MarketIcon { key, ok: true });
        }
        None => {
            ctx.emitter.send(Event::MarketIcon { key, ok: false });
        }
    }
}

pub(super) async fn handle_cancel(ctx: &Ctx, task: TaskId) {
    let cancel = ctx.cancels.lock().await.get(&task).cloned();
    if let Some(cancel) = cancel {
        cancel.cancel();
    }
    // 游戏在跑的话，取消等于关掉进程。
    let slot = ctx.games.lock().await.get(&task).cloned();
    if let Some(slot) = slot {
        let mut guard = slot.lock().await;
        if let Some(process) = guard.as_mut()
            && let Err(err) = process.kill().await
        {
            tracing::warn!(error = %err, "failed to kill game process");
        }
    }
}

pub(super) async fn handle_launch(ctx: Ctx, task: TaskId, instance: String) {
    launch_instance(
        task,
        instance,
        ctx.paths,
        ctx.emitter,
        ctx.cancels,
        ctx.games,
    )
    .await;
}
