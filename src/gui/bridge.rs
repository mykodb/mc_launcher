//! 后台线程：跑 tokio runtime，收界面发来的 [`Command`]，把结果变成 [`Event`]。
//!
//! 规矩：
//!
//! - 所有会写数据目录的动作都在这里发生，并且**先拿数据写锁**；
//! - 界面线程永远不阻塞，也不会碰 core 的异步接口；
//! - 每发一条事件都 `request_repaint`，界面不用轮询。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use tokio::runtime::Runtime;
use tokio::sync::Mutex as AsyncMutex;

use crate::core::launch::GameProcess;
use crate::core::meta;
use crate::core::modpack;
use crate::core::progress::{Cancel, Progress, Reporter, Stage};
use crate::core::{auth, download, instance, launch, loader, loader_cache, lock};
use crate::{Config, Paths};

use super::events::{
    AccountRow, Command, Event, InstanceRow, LoaderVersionRow, ModpackPreview, ModpackReport,
    TaskId, TaskState, VersionRow,
};

/// 界面手里的发送端 + 接收端。
pub struct Bridge {
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    events: Receiver<Event>,
}

impl Bridge {
    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// 取走这一帧攒下的事件。
    pub fn drain(&self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }
}

/// 把事件塞进 channel 并唤醒界面。
#[derive(Clone)]
struct Emitter {
    events: Sender<Event>,
    ctx: egui::Context,
}

impl Emitter {
    fn send(&self, event: Event) {
        let _ = self.events.send(event);
        self.ctx.request_repaint();
    }

    fn state(&self, task: TaskId, state: TaskState) {
        self.send(Event::State(task, state));
    }

    fn notice(&self, text: impl Into<String>) {
        self.send(Event::Notice(text.into()));
    }
}

type GameSlot = Arc<AsyncMutex<Option<GameProcess>>>;
type CancelMap = Arc<AsyncMutex<HashMap<TaskId, Cancel>>>;
type GameMap = Arc<AsyncMutex<HashMap<TaskId, GameSlot>>>;
/// 正在进行中的设备码登录：`(请求编号, 取消令牌)`。
type LoginMap = Arc<AsyncMutex<Option<(u64, Cancel)>>>;

/// 起后台线程。
pub fn spawn(ctx: egui::Context, paths: Paths) -> Bridge {
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = channel();

    std::thread::Builder::new()
        .name("mc-launcher-gui-worker".to_owned())
        .spawn(move || {
            let runtime = match Runtime::new() {
                Ok(runtime) => runtime,
                Err(err) => {
                    tracing::error!(error = %err, "failed to start tokio runtime");
                    return;
                }
            };
            runtime.block_on(worker(ctx, paths, cmd_rx, evt_tx));
        })
        .expect("failed to spawn worker thread");

    Bridge {
        commands: cmd_tx,
        events: evt_rx,
    }
}

async fn worker(
    ctx: egui::Context,
    paths: Paths,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
    events_tx: Sender<Event>,
) {
    let emitter = Emitter {
        events: events_tx,
        ctx,
    };
    let cancels: CancelMap = Default::default();
    let games: GameMap = Default::default();
    let logins: LoginMap = Default::default();

    refresh_instances(&paths, &emitter);
    emitter.send(Event::Accounts(account_rows(&paths)));

    while let Some(command) = commands.recv().await {
        match command {
            Command::RefreshInstances => refresh_instances(&paths, &emitter),
            Command::DeleteInstance { name } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let why = format!("delete {name}");
                    let _guard = match crate::core::lock::acquire(&paths, &why).await {
                        Ok(guard) => guard,
                        Err(err) => {
                            emitter.send(Event::InstanceDeleteFailed {
                                name,
                                message: format!("{err:#}"),
                            });
                            return;
                        }
                    };
                    match crate::core::instance::remove(&paths, &name) {
                        Ok(()) => {
                            emitter.send(Event::InstanceDeleted(name));
                            refresh_instances(&paths, &emitter);
                        }
                        Err(err) => emitter.send(Event::InstanceDeleteFailed {
                            name,
                            message: format!("{err:#}"),
                        }),
                    }
                });
            }
            Command::ReloadConfig => {}
            Command::LoadManifest => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let config = Config::load(&paths.config_file());
                    match meta::load_manifest(&config, &paths).await {
                        Ok(outcome) => {
                            let versions = outcome
                                .manifest
                                .versions
                                .iter()
                                .map(|version| VersionRow {
                                    id: version.id.clone(),
                                    kind: version.kind.mc_name(),
                                    release: version.kind
                                        == crate::core::version::VersionKind::Release,
                                    snapshot: version.kind
                                        == crate::core::version::VersionKind::Snapshot,
                                    release_time: version.release_time.clone(),
                                    installed: crate::core::install::version_json_path(
                                        &paths,
                                        &version.id,
                                    )
                                    .is_file(),
                                })
                                .collect();
                            emitter.send(Event::Manifest {
                                versions,
                                error: None,
                            });
                        }
                        Err(err) => emitter.send(Event::Manifest {
                            versions: Vec::new(),
                            error: Some(format!("{err:#}")),
                        }),
                    }
                });
            }
            Command::LoaderVersions {
                kind,
                minecraft,
                request,
                force,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let config = Config::load(&paths.config_file());
                    let Some(downloader) = download::Downloader::new(&config).ok() else {
                        emitter.send(Event::LoaderVersions {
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
                                && crate::core::install::version_json_path(&paths, &id).is_file(),
                            version: version.version,
                            stable: version.stable,
                        }
                    };
                    // 磁盘缓存优先：一天内的直接给，不再联网。
                    if !force
                        && let Some(hit) = loader_cache::load(&paths, kind, &minecraft)
                        && hit.is_fresh()
                    {
                        {
                            let versions = hit.versions.iter().cloned().map(to_row).collect();
                            emitter.send(Event::LoaderVersions {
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
                            let _ = loader_cache::store(&paths, kind, &minecraft, &versions);
                            let versions = versions.into_iter().map(to_row).collect();
                            emitter.send(Event::LoaderVersions {
                                request,
                                minecraft,
                                versions,
                                error: None,
                                cached_secs: None,
                            });
                        }
                        Err(err) => {
                            // 联网失败就退回旧缓存，至少还能建实例。
                            if let Some(hit) = loader_cache::load(&paths, kind, &minecraft) {
                                let versions = hit.versions.iter().cloned().map(to_row).collect();
                                emitter.send(Event::LoaderVersions {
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
                            emitter.send(Event::LoaderVersions {
                                request,
                                minecraft,
                                versions: Vec::new(),
                                error: if unsupported { None } else { Some(text) },
                                cached_secs: None,
                            });
                        }
                    }
                });
            }
            Command::SaveInstance { name, edits } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let result = match lock::acquire(&paths, &format!("save {name}")).await {
                        Ok(_guard) => instance::edit(&paths, &name, &edits),
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(instance) => {
                            emitter.send(Event::InstanceSaved(Box::new(instance)));
                            refresh_instances(&paths, &emitter);
                        }
                        Err(err) => emitter.send(Event::InstanceSaveFailed(format!("{err:#}"))),
                    }
                });
            }
            Command::RelationsBackfill {
                instance_dir,
                files,
                stale,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let instance = instance_dir
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    // 一直持有到写完：和安装/删除 mods 的命令互斥，避免关系缓存丢更新。
                    let _guard = match lock::acquire(&paths, &format!("relations {instance}")).await
                    {
                        Ok(guard) => guard,
                        Err(err) => {
                            tracing::warn!(error = %err, "relations backfill lock failed");
                            emitter.send(Event::RelationsBackfilled { added: 0 });
                            return;
                        }
                    };
                    // sha1 要读整份 jar，别占着 tokio 的异步线程，丢给阻塞线程池。
                    let cache_dir = paths.cache_dir();
                    let added = tokio::task::spawn_blocking(move || {
                        relations_backfill(&instance_dir, &cache_dir, files, stale)
                    })
                    .await
                    .unwrap_or_else(|err| {
                        tracing::warn!(error = %err, "relations backfill task join failed");
                        0
                    });
                    emitter.send(Event::RelationsBackfilled { added });
                });
            }
            Command::CreateInstance {
                task,
                name,
                version,
                loader,
                loader_version,
            } => {
                let cancels = cancels.clone();
                tokio::spawn(prepare_instance(
                    task,
                    CreateRequest {
                        name,
                        version,
                        loader,
                        loader_version,
                    },
                    paths.clone(),
                    emitter.clone(),
                    cancels,
                ));
            }
            Command::LoadModpack { request, path } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    match modpack::open(&path, Some(&paths.cache_dir())).await {
                        Ok(pack) => {
                            let preview = modpack_preview(&paths, &path, &pack);
                            emitter.send(Event::ModpackPreview { request, preview });
                        }
                        Err(err) => emitter.send(Event::ModpackPreviewFailed {
                            request,
                            message: format!("{err:#}"),
                        }),
                    }
                });
            }
            Command::ImportModpack {
                task,
                request,
                path,
                name,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                let cancels = cancels.clone();
                tokio::spawn(async move {
                    import_modpack(task, request, path, name, paths, emitter, cancels).await;
                });
            }
            Command::LoadAccounts => emitter.send(Event::Accounts(account_rows(&paths))),
            Command::Login { request } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                let logins = logins.clone();
                tokio::spawn(async move {
                    // 上一次还没等到用户完成的，先让它退出轮询。
                    if let Some((_, previous)) = logins.lock().await.take() {
                        previous.cancel();
                    }
                    let pending = match auth::PendingLogin::start().await {
                        Ok(pending) => pending,
                        Err(err) => {
                            emitter.send(Event::LoginFailed {
                                request,
                                message: format!("{err:#}"),
                            });
                            return;
                        }
                    };
                    let code = pending.code().clone();
                    let cancel = Cancel::new();
                    *logins.lock().await = Some((request, cancel.clone()));
                    emitter.send(Event::LoginCode {
                        request,
                        user_code: code.user_code,
                        verification_uri: code.verification_uri,
                        expires_in: code.expires_in,
                    });

                    let result = pending.finish(&cancel).await;

                    // 还在等的是不是这一次？不是（超时/被新请求顶掉）就别动表。
                    let mut current = logins.lock().await;
                    if current.as_ref().is_some_and(|(id, _)| *id == request) {
                        current.take();
                    }
                    drop(current);

                    match result {
                        Ok(account) => {
                            let saved = match lock::acquire(&paths, "save account").await {
                                Ok(_guard) => auth::save_account(&paths, &account),
                                Err(err) => Err(err),
                            };
                            match saved {
                                Ok(()) => {
                                    emitter.send(Event::LoggedIn {
                                        request,
                                        account: account_row_of(&account, now_secs()),
                                    });
                                    emitter.send(Event::Accounts(account_rows(&paths)));
                                }
                                Err(err) => emitter.send(Event::LoginFailed {
                                    request,
                                    message: format!("账号写入失败：{err:#}"),
                                }),
                            }
                        }
                        Err(_) if cancel.is_cancelled() => emitter.send(Event::LoginFailed {
                            request,
                            message: "已取消登录".to_owned(),
                        }),
                        Err(err) => emitter.send(Event::LoginFailed {
                            request,
                            message: format!("{err:#}"),
                        }),
                    }
                });
            }
            Command::CancelLogin { request } => {
                if let Some((id, cancel)) = logins.lock().await.as_ref()
                    && *id == request
                {
                    cancel.cancel();
                }
            }
            Command::SetDefaultAccount { uuid } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let result = match lock::acquire(&paths, "set default account").await {
                        Ok(_guard) => {
                            let mut accounts = auth::Accounts::load(&paths);
                            if accounts.set_default(&uuid) {
                                accounts.save(&paths)
                            } else {
                                Ok(())
                            }
                        }
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(()) => emitter.send(Event::Accounts(account_rows(&paths))),
                        Err(err) => emitter.notice(format!("切换默认账号失败：{err:#}")),
                    }
                });
            }
            Command::RemoveAccount { uuid } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let result = match lock::acquire(&paths, "remove account").await {
                        Ok(_guard) => {
                            let mut accounts = auth::Accounts::load(&paths);
                            if accounts.remove(&uuid) {
                                accounts.save(&paths)
                            } else {
                                Ok(())
                            }
                        }
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(()) => emitter.send(Event::Accounts(account_rows(&paths))),
                        Err(err) => emitter.notice(format!("删除账号失败：{err:#}")),
                    }
                });
            }
            Command::RefreshAccount { uuid } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let result = match lock::acquire(&paths, "refresh account").await {
                        Ok(_guard) => auth::refresh_account(&paths, &uuid).await,
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(account) => {
                            emitter.notice(format!("{} 的登录已刷新", account.name));
                            emitter.send(Event::Accounts(account_rows(&paths)));
                        }
                        Err(err) => emitter.notice(format!("刷新登录失败：{err:#}")),
                    }
                });
            }
            Command::SetModsEnabled {
                instance,
                dir,
                keys,
                enabled,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let verb = if enabled { "启用" } else { "禁用" };
                    let Some(_guard) =
                        mods_lock_or_report(&paths, &instance, &emitter, verb, keys.clone()).await
                    else {
                        return;
                    };
                    let outcome = crate::core::mods::set_enabled_many(&dir, &keys, enabled);
                    emitter.send(Event::ModsChanged {
                        verb,
                        done: outcome.done,
                        keys: keys.clone(),
                        failed: failure_texts(outcome.failed),
                    });
                });
            }
            Command::DeleteMods {
                instance,
                dir,
                instance_dir,
                keys,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let Some(_guard) =
                        mods_lock_or_report(&paths, &instance, &emitter, "删除", keys.clone())
                            .await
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
                    emitter.send(Event::ModsChanged {
                        verb: "删除",
                        done: outcome.done,
                        keys: keys.clone(),
                        failed: failure_texts(outcome.failed),
                    });
                });
            }
            Command::InstallMods {
                instance,
                dir,
                files,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let Some(_guard) =
                        mods_lock_or_report(&paths, &instance, &emitter, "安装", Vec::new()).await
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
                    emitter.send(Event::ModsChanged {
                        verb: "安装",
                        done,
                        keys: installed,
                        failed,
                    });
                });
            }
            Command::ModUpdate {
                request,
                instance_dir,
                mods_dir,
                tmp_dir,
                items,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let instance = instance_dir
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "unknown".to_owned());
                    let total = items.len();
                    let _guard = match lock::acquire(&paths, &format!("mods {instance}")).await {
                        Ok(guard) => guard,
                        Err(err) => {
                            for job in items {
                                emitter.send(Event::ModUpdateItem {
                                    request,
                                    key: job.key,
                                    ok: false,
                                    message: format!("{err:#}"),
                                });
                            }
                            emitter.send(Event::ModUpdatesFinished {
                                request,
                                done: 0,
                                failed: total,
                            });
                            return;
                        }
                    };
                    let (mut done, mut failed) = (0usize, 0usize);
                    for job in items {
                        let key = job.key.clone();
                        match crate::core::market::update_one(
                            &job,
                            &mods_dir,
                            &instance_dir,
                            &tmp_dir,
                        )
                        .await
                        {
                            Ok((file_name, _sha1)) => {
                                done += 1;
                                emitter.send(Event::ModUpdateItem {
                                    request,
                                    key,
                                    ok: true,
                                    message: file_name,
                                });
                            }
                            Err(err) => {
                                failed += 1;
                                emitter.send(Event::ModUpdateItem {
                                    request,
                                    key,
                                    ok: false,
                                    message: format!("{err:#}"),
                                });
                            }
                        }
                    }
                    emitter.send(Event::ModUpdatesFinished {
                        request,
                        done,
                        failed,
                    });
                });
            }
            Command::CheckModUpdates {
                task,
                request,
                items,
                game_version,
                loader,
            } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    use futures_util::StreamExt;
                    // 检查不算下载，但任务抽屉里同样要看到「查了 3/86、正在查谁」，
                    // 所以先摆好总数，每回一条就记一次完成 + 下一条正在查。
                    let total = items.len();
                    let mut keys = std::collections::VecDeque::with_capacity(total);
                    keys.extend(items.iter().map(|item| item.key.clone()));
                    emitter.send(Event::Progress(
                        task,
                        Progress::StageStart {
                            stage: Stage::Meta,
                            total,
                        },
                    ));
                    if let Some(first) = keys.front() {
                        emitter.send(Event::Progress(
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
                            let outcome =
                                crate::core::market::check_update_one(item, &game_version, loader)
                                    .await;
                            (key, outcome)
                        }
                    }))
                    .buffer_unordered(4);
                    let mut failed = 0usize;
                    while let Some((key, outcome)) = stream.next().await {
                        keys.pop_front();
                        // 并发 4 条，正在查的那几条都要显示出来。
                        let current = keys.iter().take(4).cloned().collect::<Vec<_>>().join("、");
                        emitter.send(Event::Progress(
                            task,
                            Progress::FileDone {
                                path: key.clone(),
                                ok: outcome.is_ok(),
                                skipped: false,
                            },
                        ));
                        if !current.is_empty() {
                            emitter.send(Event::Progress(
                                task,
                                Progress::FileStart {
                                    path: current,
                                    total_bytes: None,
                                },
                            ));
                        }
                        match outcome {
                            Ok(Some(update)) => {
                                emitter.send(Event::ModUpdateFound { request, update });
                            }
                            Ok(None) => {}
                            Err(err) => {
                                failed += 1;
                                emitter.send(Event::ModCheckFailed {
                                    request,
                                    key,
                                    message: format!("{err:#}"),
                                });
                            }
                        }
                    }
                    emitter.send(Event::ModCheckFinished { request, failed });
                });
            }
            Command::MarketProjectVersions {
                request,
                platform,
                project_id,
                game_version,
                loader,
            } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    let outcome = tokio::time::timeout(
                        std::time::Duration::from_secs(45),
                        crate::core::market::project_versions(
                            platform,
                            &project_id,
                            &game_version,
                            loader,
                        ),
                    )
                    .await;
                    match outcome {
                        Ok(Ok(versions)) => {
                            emitter.send(Event::MarketProjectVersions { request, versions })
                        }
                        Ok(Err(err)) => emitter.send(Event::MarketVersionsFailed {
                            request,
                            message: format!("{err:#}"),
                        }),
                        Err(_) => emitter.send(Event::MarketVersionsFailed {
                            request,
                            message: "获取版本列表超时，点重试再试一次。".to_owned(),
                        }),
                    }
                });
            }
            Command::MarketDepVersions {
                request,
                dep_request,
                project_id,
                platform,
                game_version,
                loader,
            } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    let request_timeout = std::time::Duration::from_secs(45);
                    let versions = tokio::time::timeout(
                        request_timeout,
                        crate::core::market::project_versions(
                            platform,
                            &project_id,
                            &game_version,
                            loader,
                        ),
                    )
                    .await;
                    match versions {
                        Ok(Ok(versions)) => emitter.send(Event::MarketDepVersions {
                            request,
                            dep_request,
                            project_id,
                            versions,
                        }),
                        Ok(Err(err)) => emitter.send(Event::MarketVersionsFailed {
                            request,
                            message: format!("{err:#}"),
                        }),
                        Err(_) => emitter.send(Event::MarketVersionsFailed {
                            request,
                            message: "获取依赖版本超时，点重试再试一次。".to_owned(),
                        }),
                    }
                });
            }
            Command::MarketDepIdentity {
                request,
                dep_request,
                project_id,
                platform,
            } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    // 名称/图标只是展示用，拿不到就不发事件，卡片保持占位，不影响安装。
                    if let Some(identity) = tokio::time::timeout(
                        std::time::Duration::from_secs(20),
                        crate::core::market::project_identity(platform, &project_id),
                    )
                    .await
                    .ok()
                    .flatten()
                    {
                        emitter.send(Event::MarketDepIdentity {
                            request,
                            dep_request,
                            project_id,
                            title: identity.title,
                            icon_url: identity.icon_url,
                        });
                    }
                });
            }
            Command::MarketCrossLink {
                request,
                key,
                platform,
                project_id,
                title,
            } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    let outcome = tokio::time::timeout(
                        std::time::Duration::from_secs(40),
                        crate::core::market::cross_link(platform, &project_id, &title),
                    )
                    .await;
                    let link = outcome.ok().and_then(|result| result.ok()).flatten();
                    emitter.send(Event::MarketCrossLink { request, key, link });
                });
            }
            Command::MarketProjectUrl {
                request,
                key,
                platform,
                project_id,
            } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    let outcome = tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        crate::core::market::project_page(&platform, &project_id),
                    )
                    .await;
                    let url = outcome.ok().and_then(|result| result.ok()).flatten();
                    emitter.send(Event::MarketProjectUrl { request, key, url });
                });
            }
            Command::MarketInstall {
                task,
                request,
                version,
                chosen,
                skipped,
                dir,
                instance_dir,
                platform,
                project_id,
                title,
            } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                let cancels = cancels.clone();
                tokio::spawn(async move {
                    emitter.state(task, TaskState::Running);
                    // 这次尝试装的全部项目（主件 + 依赖）：失败 / 取消时也要把界面上
                    // 的「正在安装」摘干净，所以在 `all` 被消耗前先算一份。
                    let mut attempted_projects: Vec<(crate::core::market::MarketPlatform, String)> =
                        vec![(platform, project_id.clone())];
                    for (dep_project, _) in &chosen {
                        attempted_projects.push((platform, dep_project.clone()));
                    }
                    // 登记取消令牌：任务面板的「取消」在文件之间生效（单个文件下载不可中断）。
                    let cancel = Cancel::new();
                    cancels.lock().await.insert(task, cancel.clone());
                    // 逐块字节进度直接灌给任务面板（速度、剩余时间由界面自己算）。
                    // 只转发 Bytes：FileStart 由下面按「文件 + Content-Length」发，
                    // 才能让任务知道当前这个文件下到哪儿了（进度条按字节推进）。
                    let sink = emitter.clone();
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
                    let _guard = match lock::acquire(&paths, &format!("mods {instance}")).await {
                        Ok(guard) => guard,
                        Err(err) => {
                            let message = format!("{err:#}");
                            cancels.lock().await.remove(&task);
                            emitter.send(Event::MarketInstallFailed {
                                request,
                                message: message.clone(),
                                attempted_projects: attempted_projects.clone(),
                            });
                            emitter.send(Event::Failed(task, message));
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
                    all.retain(|(dep_project, _)| {
                        !skipped.iter().any(|skipped| skipped == dep_project)
                    });

                    // 装的文件数就是清单长度：发一次 Files 阶段，进度条的分母是准的。
                    let total_files = all.len();
                    emitter.send(Event::Progress(
                        task,
                        Progress::StageStart {
                            stage: Stage::Files,
                            total: total_files,
                        },
                    ));
                    let mut relations = crate::core::relations::Relations::load(&instance_dir);
                    let mut installed_names: Vec<String> = Vec::new();
                    let mut installed_projects: Vec<(crate::core::market::MarketPlatform, String)> =
                        Vec::new();
                    for (order, (item_project, item)) in all.into_iter().enumerate() {
                        // 取消在文件之间生效：正在下的那个文件会下完，后面的不再开始。
                        if cancel.is_cancelled() {
                            let _ = relations.save(&instance_dir);
                            cancels.lock().await.remove(&task);
                            emitter.send(Event::Cancelled(task));
                            emitter.send(Event::MarketInstallFailed {
                                request,
                                message: "已取消安装".to_owned(),
                                attempted_projects: attempted_projects.clone(),
                            });
                            return;
                        }
                        emitter.send(Event::Progress(
                            task,
                            Progress::FileStart {
                                path: item.file_name.clone(),
                                total_bytes: item.file_size,
                            },
                        ));
                        match crate::core::market::install_version(
                            &item,
                            &dir,
                            &tmp_dir,
                            &mod_reporter,
                            &cancel,
                        )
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
                                    platform: crate::core::relations::platform_key(platform)
                                        .to_owned(),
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
                                emitter.send(Event::Progress(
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
                                cancels.lock().await.remove(&task);
                                emitter.send(Event::Cancelled(task));
                                emitter.send(Event::MarketInstallFailed {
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
                                cancels.lock().await.remove(&task);
                                let message =
                                    format!("安装 {name} 失败：{err:#}", name = item.name);
                                emitter.send(Event::MarketInstallFailed {
                                    request,
                                    message: message.clone(),
                                    attempted_projects: attempted_projects.clone(),
                                });
                                emitter.send(Event::Failed(task, message));
                                return;
                            }
                        }
                    }
                    let _ = relations.save(&instance_dir);
                    cancels.lock().await.remove(&task);
                    tracing::info!(count = installed_names.len(), "market install batch done");
                    let count = installed_names.len();
                    emitter.send(Event::MarketInstallDone {
                        request,
                        file_names: installed_names,
                        installed_projects,
                        attempted_projects,
                    });
                    emitter.state(task, TaskState::Succeeded);
                    emitter.notice(if count > 1 {
                        format!("已安装 {count} 个（含依赖）")
                    } else {
                        "安装完成".to_owned()
                    });
                });
            }
            Command::MarketSearch { request, query } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    // 兜底超时：镜像偶尔会挂着不返回，界面不能一直显示「正在搜索…」。
                    let outcome = tokio::time::timeout(
                        std::time::Duration::from_secs(45),
                        crate::core::market::search(&query),
                    )
                    .await;
                    match outcome {
                        Ok(Ok(page)) => emitter.send(Event::MarketResults {
                            request,
                            page: Box::new(page),
                        }),
                        Ok(Err(err)) => emitter.send(Event::MarketFailed {
                            request,
                            message: format!("{err:#}"),
                        }),
                        Err(_) => emitter.send(Event::MarketFailed {
                            request,
                            message: "请求超时，镜像可能暂时不可用，点「重试」再试一次。"
                                .to_owned(),
                        }),
                    }
                });
            }
            Command::MarketCategories {
                request,
                platform,
                game_version: _,
                loader: _,
            } => {
                let categories = crate::core::market::categories(platform);
                emitter.send(Event::MarketCategories {
                    request,
                    categories,
                });
            }
            Command::MarketVersions { request } => {
                let emitter = emitter.clone();
                tokio::spawn(async move {
                    match crate::core::market::game_versions().await {
                        Ok(versions) => emitter.send(Event::MarketVersions { request, versions }),
                        Err(err) => {
                            tracing::warn!(error = %err, "market versions failed");
                            // 不发事件的话主版本下拉会永远停在「加载中」。
                            emitter.send(Event::MarketVersionsFailed {
                                request,
                                message: format!("{err:#}"),
                            });
                        }
                    }
                });
            }
            Command::MarketIcon { key, url } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    // 共享进程内唯一的客户端，别每张图标都重新建连接池/TLS 会话。
                    let client = match crate::core::identify::client() {
                        Ok(client) => client,
                        Err(err) => {
                            tracing::warn!(error = %err, "market icon client init failed");
                            emitter.send(Event::MarketIcon { key, ok: false });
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
                            crate::core::identify::save_icon(&paths.cache_dir(), &key, &icon);
                            emitter.send(Event::MarketIcon { key, ok: true });
                        }
                        None => {
                            emitter.send(Event::MarketIcon { key, ok: false });
                        }
                    }
                });
            }
            Command::Cancel { task } => {
                let cancel = cancels.lock().await.get(&task).cloned();
                if let Some(cancel) = cancel {
                    cancel.cancel();
                }
                // 游戏在跑的话，取消等于关掉进程。
                let slot = games.lock().await.get(&task).cloned();
                if let Some(slot) = slot {
                    let mut guard = slot.lock().await;
                    if let Some(process) = guard.as_mut()
                        && let Err(err) = process.kill().await
                    {
                        tracing::warn!(error = %err, "failed to kill game process");
                    }
                }
            }
            Command::Launch { task, instance } => {
                let emitter = emitter.clone();
                let paths = paths.clone();
                let cancels = cancels.clone();
                let games = games.clone();
                tokio::spawn(async move {
                    launch_instance(task, instance, paths, emitter, cancels, games).await;
                });
            }
        }
    }
}

fn refresh_instances(paths: &Paths, emitter: &Emitter) {
    match instance::list(paths) {
        Ok(entries) => {
            let rows = entries
                .into_iter()
                .map(|entry| match &entry.instance {
                    Some(instance) => InstanceRow {
                        name: entry.name.clone(),
                        version: instance.version.clone(),
                        loader: instance.loader.label().to_owned(),
                        loader_version: instance.loader_version.clone(),
                        playtime_secs: instance.playtime_secs,
                        last_played: instance.last_played,
                        legacy: false,
                        broken: false,
                    },
                    None => InstanceRow {
                        name: entry.name.clone(),
                        version: entry.name.clone(),
                        loader: "未知".to_owned(),
                        loader_version: None,
                        playtime_secs: 0,
                        last_played: None,
                        legacy: true,
                        broken: false,
                    },
                })
                .collect();
            emitter.send(Event::Instances(rows));
        }
        Err(err) => {
            emitter.notice(format!("读取实例列表失败：{err}"));
            emitter.send(Event::Instances(Vec::new()));
        }
    }
}

/// `accounts.toml` → 界面用的行；默认账号的判定和 `default_account()` 一致（没有默认就第一个）。
fn account_rows(paths: &Paths) -> Vec<AccountRow> {
    let accounts = auth::Accounts::load(paths);
    let default_uuid = accounts.default.clone().or_else(|| {
        accounts
            .accounts
            .first()
            .map(|account| account.uuid.clone())
    });
    let now = now_secs();
    accounts
        .accounts
        .iter()
        .map(|account| {
            let mut row = account_row_of(account, now);
            row.default = default_uuid.as_deref() == Some(account.uuid.as_str());
            row
        })
        .collect()
}

fn account_row_of(account: &auth::Account, now: u64) -> AccountRow {
    AccountRow {
        name: account.name.clone(),
        uuid: account.uuid.clone(),
        user_type: account.user_type.clone(),
        expires_at: account.expires_at,
        has_refresh_token: !account.refresh_token.is_empty(),
        default: false,
        valid: account.is_token_valid(now),
    }
}

/// 启动一个实例：补文件 → 拉进程 → 等退出。
async fn launch_instance(
    task: TaskId,
    name: String,
    paths: Paths,
    emitter: Emitter,
    cancels: CancelMap,
    games: GameMap,
) {
    emitter.state(task, TaskState::Running);

    let cancel = Cancel::new();
    let cancel_token = cancel.clone();
    cancels.lock().await.insert(task, cancel.clone());
    let sink = emitter.clone();
    let reporter = Reporter::new(move |progress| {
        sink.send(Event::Progress(task, progress));
    });

    let result = prepare_and_spawn(
        &name,
        &paths,
        &emitter,
        task,
        reporter.clone(),
        cancel,
        &cancels,
        &games,
    )
    .await;

    match result {
        Ok(()) => emitter.state(task, TaskState::Running),
        Err(err) => {
            cancels.lock().await.remove(&task);
            let text = format!("{err:#}");
            if cancel_token.is_cancelled() {
                emitter.state(task, TaskState::Cancelled);
                emitter.notice(format!("已取消：{name}"));
            } else {
                emitter.state(task, TaskState::Failed);
                emitter.send(Event::Failed(task, text));
            }
        }
    }
}

/// 准备 + 拉进程；返回后游戏还在跑，由 `wait_for_exit` 收尾。
#[allow(clippy::too_many_arguments)]
async fn prepare_and_spawn(
    name: &str,
    paths: &Paths,
    emitter: &Emitter,
    task: TaskId,
    reporter: Reporter,
    cancel: Cancel,
    cancels: &CancelMap,
    games: &GameMap,
) -> anyhow::Result<()> {
    let config = Config::load(&paths.config_file());
    let guard = lock::acquire(paths, &format!("launch {name}")).await?;

    let platform = crate::Platform::current();
    let dir = instance::instance_dir(paths, name);
    let instance = match instance::load_dir(&dir)? {
        Some(instance) => instance,
        None if dir.is_dir() => instance::adopt(paths, name, Some(name))?,
        None => anyhow::bail!("实例 {name} 不存在"),
    };
    let resolved = instance.resolve(&config, &dir);

    let version_id = if resolved.loader.is_none() {
        resolved.version.clone()
    } else {
        loader::install(
            &downloader(&config, &reporter, &cancel)?,
            paths,
            &config,
            platform,
            resolved.loader,
            &resolved.version,
            resolved.loader_version.as_deref(),
        )
        .await?
    };

    let log = paths
        .logs_dir()
        .join("instances")
        .join(format!("{name}.log"));
    let downloader = downloader(&config, &reporter, &cancel)?;
    let account = saved_account(paths);
    let plan = launch::prepare_with(
        &downloader,
        paths,
        &config,
        launch::LaunchRequest {
            version_id: &version_id,
            username: offline_username(paths, &config),
            account: account.as_ref(),
            memory_mb: resolved.memory_mb,
            memory_min_mb: resolved.memory_min_mb,
            wrapper: resolved.wrapper.clone(),
            extra_jvm_args: resolved.extra_jvm_args.clone(),
            extra_game_args: resolved.extra_game_args.clone(),
            env: resolved.env.clone(),
            resolution: resolved.resolution(),
            java: resolved.java_path.clone(),
            java_major: resolved.java_major,
            working_dir: Some(resolved.game_dir.clone()),
            log_file: Some(log),
        },
    )
    .await?;

    drop(guard);

    let started = now_secs();
    let process = launch::spawn_with(&plan, &reporter).await?;
    let pid = process.pid;
    let log_file = process.log.clone();
    if let Err(err) = instance::mark_started(paths, name) {
        tracing::warn!(error = %err, "failed to update instance last played");
    }
    emitter.send(Event::GameStarted(task, pid, log_file));
    refresh_instances(paths, emitter);

    let slot: GameSlot = Arc::new(AsyncMutex::new(Some(process)));
    games.lock().await.insert(task, slot.clone());

    // 槽位注册之前玩家就点了「取消」：那时 `Command::Cancel` 还找不到槽位，
    // 只有取消令牌被置位。进程刚起来，这里补一刀，否则游戏会一直跑到自己退出。
    if cancel.is_cancelled() {
        let mut guard = slot.lock().await;
        if let Some(process) = guard.as_mut()
            && let Err(err) = process.kill().await
        {
            tracing::warn!(error = %err, "failed to kill game process after early cancel");
        }
    }

    let emitter = emitter.clone();
    let paths = paths.clone();
    let name = name.to_owned();
    // `wait_for_exit` 负责游戏结束后的清理，所以两张表要跟着它一起进 spawn。
    let cancels_for_exit = cancels.clone();
    let games_for_exit = games.clone();
    tokio::spawn(async move {
        wait_for_exit(RunningGame {
            task,
            name,
            paths,
            started,
            slot,
            cancel,
            emitter,
            cancels: cancels_for_exit,
            games: games_for_exit,
        })
        .await;
    });
    Ok(())
}

/// 建实例 + 把版本/加载器缺的东西一次补全。
///
/// 建实例本身只要几毫秒，真正耗时的是下载版本 json、客户端 jar、库、资源
/// 文件，以及跑加载器安装器。这些都放进任务列表里，用户能看到进度，也能取消。
struct CreateRequest {
    name: String,
    version: String,
    loader: crate::core::instance::LoaderKind,
    loader_version: Option<String>,
}

async fn prepare_instance(
    task: TaskId,
    request: CreateRequest,
    paths: Paths,
    emitter: Emitter,
    cancels: CancelMap,
) {
    let CreateRequest {
        name,
        version,
        loader,
        loader_version,
    } = request;
    emitter.state(task, TaskState::Running);
    let cancel = Cancel::new();
    cancels.lock().await.insert(task, cancel.clone());
    let sink = emitter.clone();
    let reporter = Reporter::new(move |progress| {
        sink.send(Event::Progress(task, progress));
    });

    let result = async {
        let config = Config::load(&paths.config_file());
        let platform = crate::Platform::current();
        let _guard = lock::acquire(&paths, &format!("create {name}")).await?;

        instance::create(
            &paths,
            &name,
            &version,
            instance::CreateOptions {
                loader,
                loader_version: loader_version.clone(),
                ..instance::CreateOptions::default()
            },
        )?;

        // 目录建好了就先让卡片出现，后面的下载继续在这个任务里跑。
        emitter.send(Event::InstanceCreated(name.clone()));
        refresh_instances(&paths, &emitter);

        let downloader = downloader(&config, &reporter, &cancel)?;
        let outcome = meta::load_manifest(&config, &paths).await?;
        let json = crate::core::install::load_version_json(
            &downloader,
            &paths,
            &outcome.manifest,
            &version,
        )
        .await?;
        let summary = crate::core::install::ensure_version_files(
            &downloader,
            &paths,
            &json,
            &platform,
            crate::core::version::Features::default(),
        )
        .await?;
        crate::core::assets::ensure_assets(&downloader, &paths, &json).await?;
        if loader != crate::core::instance::LoaderKind::None {
            loader::install(
                &downloader,
                &paths,
                &config,
                platform,
                loader,
                &version,
                loader_version.as_deref(),
            )
            .await?;
        }
        Ok::<_, anyhow::Error>(summary)
    }
    .await;

    cancels.lock().await.remove(&task);
    match result {
        Ok(summary) => {
            emitter.state(task, TaskState::Succeeded);
            emitter.notice(format!(
                "实例 {name} 已就绪（{} 个文件需要下载）",
                summary.total()
            ));
        }
        Err(err) => {
            let text = format!("{err:#}");
            if cancel.is_cancelled() {
                emitter.state(task, TaskState::Cancelled);
                emitter.send(Event::InstanceCreateFailed("已取消".to_owned()));
            } else {
                // 任务卡片需要错误文本（`State(Failed)` 不带）；弹层那条继续给
                // 新建实例对话框显示，两者是不同界面，不算重复提示。
                emitter.send(Event::Failed(task, text.clone()));
                emitter.send(Event::InstanceCreateFailed(text));
            }
        }
    }
}

/// 一个正在跑的游戏进程，`wait_for_exit` 收尾时需要的一切。
///
/// 原先这些是一个 9 参数的函数；收到结构体里既过 clippy 的 7 参数线，
/// 也让「进程 + 它对应的任务 / 取消令牌 / 两张表」在类型上绑成一件事。
struct RunningGame {
    task: TaskId,
    name: String,
    paths: Paths,
    started: u64,
    slot: GameSlot,
    cancel: Cancel,
    emitter: Emitter,
    cancels: CancelMap,
    games: GameMap,
}

/// 每 500ms 看一眼进程；退出了就把 playtime 记上，并把两张表里的登记摘干净。
async fn wait_for_exit(game: RunningGame) {
    let RunningGame {
        task,
        name,
        paths,
        started,
        slot,
        cancel,
        emitter,
        cancels,
        games,
    } = game;
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let finished = {
            let mut guard = slot.lock().await;
            let Some(process) = guard.as_mut() else {
                // 进程已经被别处取走（取消时 kill 掉了）：照样要收尾，不能直接 return。
                break;
            };
            match process.try_wait() {
                Ok(Some(_)) => guard.take(),
                Ok(None) => None,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to poll game process");
                    None
                }
            }
        };
        if let Some(process) = finished {
            let status = match process.wait().await {
                Ok(status) => status.to_string(),
                Err(err) => format!("无法取得退出状态：{err}"),
            };
            if let Err(err) = instance::record_launch(&paths, &name, started) {
                tracing::warn!(error = %err, "failed to update instance playtime");
            }
            emitter.send(Event::GameExited(task, status));
            if cancel.is_cancelled() {
                emitter.state(task, TaskState::Cancelled);
            } else {
                emitter.state(task, TaskState::Succeeded);
            }
            // 玩过时长变了，顺手刷新一下列表。
            refresh_instances(&paths, &emitter);
            break;
        }
    }
    // 单一收尾点：不论进程是正常退出还是被别处取走，这两张表都要摘干净。
    forget_game(task, &cancels, &games).await;
}

/// 拿实例的 mods 写锁；拿不到就按「一个文件都没动」上报一条 `ModsChanged` 并返回 `None`。
///
/// 启停 / 删除 / 批量装这三个命令的失败处理完全同构（同样的 `ModsChanged`、同样
/// `done: 0`），区别只在 `verb` 和回填给界面的键。抽出来省掉三份一样的分支。
async fn mods_lock_or_report(
    paths: &Paths,
    instance: &str,
    emitter: &Emitter,
    verb: &'static str,
    keys: Vec<String>,
) -> Option<crate::core::lock::LockGuard> {
    match lock::acquire(paths, &format!("mods {instance}")).await {
        Ok(guard) => Some(guard),
        Err(err) => {
            emitter.send(Event::ModsChanged {
                verb,
                done: 0,
                keys,
                // `{err:#}` 保留 anyhow 上下文链；`to_string()` 会把「为什么锁不上」丢掉。
                failed: vec![format!("{err:#}")],
            });
            None
        }
    }
}

/// 游戏结束后把任务从取消表和进程槽位表里摘掉。
///
/// 这两张表原先只在「启动失败」分支清理，正常退出那条路径漏了：每成功启动一次
/// 游戏就永久残留一条取消令牌和一个进程槽位，长会话里会一直涨。
async fn forget_game(task: TaskId, cancels: &CancelMap, games: &GameMap) {
    cancels.lock().await.remove(&task);
    games.lock().await.remove(&task);
}

/// 把解析好的 `Pack` 变成弹窗要显示的东西（顺便保证实例名不撞车）。
fn modpack_preview(paths: &Paths, path: &Path, pack: &modpack::Pack) -> ModpackPreview {
    let base = pack.default_instance_name();
    let mut name = base.clone();
    let mut suffix = 2;
    while instance::name_taken(paths, &name).unwrap_or(false) {
        name = format!("{base} ({suffix})");
        suffix += 1;
    }
    let loader = pack.loader.as_ref().map(|spec| match &spec.version {
        Some(version) => format!("{} {version}", spec.kind.label()),
        None => spec.kind.label().to_owned(),
    });
    ModpackPreview {
        path: path.to_path_buf(),
        kind: pack.kind.label().to_owned(),
        name: pack.name.clone(),
        summary: pack.summary.clone(),
        version: pack.version.clone(),
        game_version: pack.game_version.clone(),
        loader,
        files: pack.files.len(),
        overrides: pack.overrides.len(),
        size: Some(pack.known_size()).filter(|size| *size > 0),
        instance_name: name,
        summary_dirs: modpack::import::summarize_by_top_dir(pack)
            .into_iter()
            .collect(),
    }
}

/// 导入整合包：建实例 → 装加载器 → 下文件 → 解 overrides。
#[allow(clippy::too_many_arguments)]
async fn import_modpack(
    task: TaskId,
    request: u64,
    path: PathBuf,
    name: String,
    paths: Paths,
    emitter: Emitter,
    cancels: CancelMap,
) {
    emitter.state(task, TaskState::Running);
    let cancel = Cancel::new();
    cancels.lock().await.insert(task, cancel.clone());
    let sink = emitter.clone();
    let reporter = Reporter::new(move |progress| {
        sink.send(Event::Progress(task, progress));
    });

    let result = async {
        let config = Config::load(&paths.config_file());
        let pack = modpack::open(&path, Some(&paths.cache_dir())).await?;
        let downloader = downloader(&config, &reporter, &cancel)?;
        let _guard = lock::acquire(&paths, &format!("import {name}")).await?;
        modpack::import::import(
            &downloader,
            &paths,
            &config,
            crate::Platform::current(),
            &pack,
            &path,
            &name,
        )
        .await
    }
    .await;

    cancels.lock().await.remove(&task);
    match result {
        Ok(report) => {
            emitter.state(task, TaskState::Succeeded);
            emitter.notice(format!(
                "导入完成：{}（{} 个文件，{} 个配置）",
                report.instance, report.files, report.overrides
            ));
            emitter.send(Event::ModpackImported(Box::new(ModpackReport {
                instance: report.instance.clone(),
                version: report.version.clone(),
                loader: report.loader.label().to_owned(),
                loader_version: report.loader_version.clone(),
                files: report.files,
                retried: report.retried,
                kept: report.kept,
                overrides: report.overrides,
                skipped: report.skipped,
            })));
            let _ = request;
            refresh_instances(&paths, &emitter);
        }
        Err(err) => {
            let text = format!("{err:#}");
            if cancel.is_cancelled() {
                emitter.state(task, TaskState::Cancelled);
                emitter.notice(format!("已取消导入：{name}"));
            } else {
                // 走统一失败通道：任务卡片能拿到错误文本，提示也只有一条。
                emitter.send(Event::Failed(task, format!("导入 {name} 失败：{text}")));
            }
        }
    }
}

fn downloader(
    config: &Config,
    reporter: &Reporter,
    cancel: &Cancel,
) -> anyhow::Result<download::Downloader> {
    Ok(download::Downloader::with_reporter(config, reporter.clone())?.with_cancel(cancel.clone()))
}

/// 没有正版账号就用这个离线名。
fn offline_username(_paths: &Paths, _config: &Config) -> &'static str {
    "Steve"
}

/// 有保存的正版账号并且 token 还没过期就用它。
fn saved_account(paths: &Paths) -> Option<auth::Account> {
    let store = auth::Accounts::load(paths);
    store
        .default_account()
        .filter(|account| account.is_token_valid(now_secs()))
        .cloned()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `(文件名, 原因)` → 「文件名：原因」，给界面提示用。
fn failure_texts(failed: Vec<(String, String)>) -> Vec<String> {
    failed
        .into_iter()
        .map(|(name, why)| format!("{name}：{why}"))
        .collect()
}

/// 日志文件的尾巴：日志抽屉用。
pub fn tail_lines(path: &Path, limit: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = text.lines().map(|line| line.to_owned()).collect();
    if lines.len() > limit {
        lines.drain(..lines.len() - limit);
    }
    lines
}

/// 日志文件路径（和 CLI 一致）。
pub fn log_file_of(paths: &Paths, name: &str) -> PathBuf {
    paths
        .logs_dir()
        .join("instances")
        .join(format!("{name}.log"))
}

/// identify 写在磁盘上的身份缓存（只取补关系需要的字段）。
#[derive(serde::Deserialize)]
struct CachedIdentity {
    source: String,
    project_id: String,
    name: String,
    version: String,
}

/// identify 的缓存文件外层：`{"sha1": ..., "identity": {...}}`。
#[derive(serde::Deserialize)]
struct Cached {
    identity: CachedIdentity,
}

/// 从 identify 的磁盘缓存里读某个 sha1 对应的身份。
///
/// 扫描结果里的身份都经过 `save_cached`，所以只要 `mods/` 里这个 jar
/// 还认得出来，缓存文件就一定在；缓存过期的判断这里故意不做——补关系用的是
/// 「曾经认出过什么」，旧身份比没有强。
fn cached_identity(cache_dir: &Path, sha1: &str) -> Option<CachedIdentity> {
    let path = cache_dir.join("mods").join(format!("{sha1}.json"));
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Cached>(&text)
        .ok()
        .map(|cached| cached.identity)
}

/// 把「扫描认出的身份」补进关系缓存。
///
/// 界面线程只挑出候选文件名，sha1 在这里读整份 jar 算出来，算完一次性写盘。
fn relations_backfill(
    instance_dir: &Path,
    cache_dir: &Path,
    files: Vec<(String, PathBuf)>,
    stale: Vec<String>,
) -> usize {
    let mut relations = crate::core::relations::Relations::load(instance_dir);
    let mut changed = false;
    // 文件已经不在 mods/ 里的记录顺手摘掉，让旧版本留下的陈旧条目自愈。
    if !stale.is_empty() && relations.remove_file_names(&stale) > 0 {
        changed = true;
    }
    // 早期版本的跨平台记录没有存 CurseForge slug，标成「没查过」让后台重新匹配。
    for entry in relations.files.values_mut() {
        if entry.cross_checked
            && let Some(cross) = &entry.cross
            && cross.platform == "curseforge"
            && cross.slug.is_none()
        {
            entry.cross_checked = false;
            changed = true;
        }
    }
    let mut added = 0usize;
    for (file_name, path) in files {
        if relations
            .files
            .values()
            .any(|entry| entry.file_name == file_name)
        {
            continue;
        }
        let Ok(sha1) = crate::core::identify::sha1_file(&path) else {
            continue;
        };
        if relations.files.contains_key(&sha1) {
            continue;
        }
        let Some(identity) = cached_identity(cache_dir, &sha1) else {
            continue;
        };
        relations.record(crate::core::relations::RelationEntry {
            platform: identity.source,
            project_id: identity.project_id,
            version_id: String::new(),
            version_name: identity.version,
            title: identity.name,
            file_name,
            sha1,
            dependencies: Vec::new(),
            cross: None,
            cross_checked: false,
            url: None,
        });
        added += 1;
    }
    if (changed || added > 0)
        && let Err(err) = relations.save(instance_dir)
    {
        tracing::warn!(error = %err, "failed to save relations");
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_lines_keeps_the_end() {
        let path = std::env::temp_dir().join(format!("mc-launcher-tail-{}", std::process::id()));
        std::fs::write(&path, "a\nb\nc\nd\n").unwrap();
        assert_eq!(tail_lines(&path, 2), vec!["c".to_owned(), "d".to_owned()]);
        assert_eq!(tail_lines(&path, 10).len(), 4);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn relations_backfill_reads_identity_cache() {
        let root =
            std::env::temp_dir().join(format!("mc-launcher-backfill-{}", std::process::id()));
        let instance = root.join("inst");
        let cache = root.join("cache");
        let mods = instance.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let jar = mods.join("foo.jar");
        std::fs::write(&jar, b"not really a jar").unwrap();
        let sha1 = crate::core::identify::sha1_file(&jar).unwrap();
        let cache_mods = cache.join("mods");
        std::fs::create_dir_all(&cache_mods).unwrap();
        let identity = format!(
            r#"{{"sha1":"{sha1}","identity":{{"source":"modrinth","project_id":"abc123","name":"Foo","version":"1.0.0","enriched":true}}}}"#
        );
        std::fs::write(cache_mods.join(format!("{sha1}.json")), identity).unwrap();

        let files = vec![("foo.jar".to_owned(), jar.clone())];
        assert_eq!(relations_backfill(&instance, &cache, files, Vec::new()), 1);
        let relations = crate::core::relations::Relations::load(&instance);
        let entry = relations.files.get(&sha1).expect("should be recorded");
        assert_eq!(entry.title, "Foo");
        assert_eq!(entry.platform, "modrinth");
        assert_eq!(entry.project_id, "abc123");
        assert_eq!(entry.file_name, "foo.jar");

        // 已经记过的文件不会再算一遍 sha1、也不会重复写。
        assert_eq!(
            relations_backfill(
                &instance,
                &cache,
                vec![("foo.jar".to_owned(), jar)],
                Vec::new()
            ),
            0
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
