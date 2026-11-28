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
use crate::core::progress::{Cancel, Reporter};
use crate::core::{auth, download, instance, launch, loader, lock};
use crate::{Config, Paths};

use super::events::{
    AccountRow, Command, Event, InstanceRow, ModpackPreview, ModpackReport, TaskId, TaskState,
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

impl Bridge {
    /// 只建通道、不起后台线程：给无窗口测试用。
    ///
    /// 返回的接收端让测试直接看到界面发了什么命令，不需要真的跑 worker。
    #[cfg(debug_assertions)]
    pub(super) fn headless() -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
        Sender<Event>,
    ) {
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = channel();
        (
            Self {
                commands: cmd_tx,
                events: evt_rx,
            },
            cmd_rx,
            evt_tx,
        )
    }
}

/// 把事件塞进 channel 并唤醒界面。
#[derive(Clone)]
pub(super) struct Emitter {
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

pub(super) type GameSlot = Arc<AsyncMutex<Option<GameProcess>>>;
pub(super) type CancelMap = Arc<AsyncMutex<HashMap<TaskId, Cancel>>>;
pub(super) type GameMap = Arc<AsyncMutex<HashMap<TaskId, GameSlot>>>;
/// 正在进行中的设备码登录：`(请求编号, 取消令牌)`。
pub(super) type LoginMap = Arc<AsyncMutex<Option<(u64, Cancel)>>>;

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

mod handlers;

use self::handlers::*;

/// worker 各分支共用的上下文。
///
/// 里面装的都是 `Arc`（`Paths` 内部也是），克隆一次几乎不花钱，所以每个分支
/// 都可以直接 `ctx.clone()` 交给 `tokio::spawn`——原先每个分支都要自己写
/// `let emitter = emitter.clone(); let paths = paths.clone();` 再 spawn，
/// 18 个分支重复同一套前缀。
#[derive(Clone)]
pub(super) struct Ctx {
    pub(super) paths: Paths,
    pub(super) emitter: Emitter,
    pub(super) cancels: CancelMap,
    pub(super) games: GameMap,
    pub(super) logins: LoginMap,
}

/// 命令分派：每个分支只决定「要不要 spawn、交给哪个处理器」。
///
/// 具体逻辑在 [`handlers`] 里。要 spawn 的分支保留原来的后台执行语义；
/// 不 spawn 的分支（刷新列表这类很快的操作）仍在事件循环里同步做完。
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
    let ctx = Ctx {
        paths,
        emitter,
        cancels: Default::default(),
        games: Default::default(),
        logins: Default::default(),
    };

    refresh_instances(&ctx.paths, &ctx.emitter);
    ctx.emitter.send(Event::Accounts(account_rows(&ctx.paths)));

    while let Some(command) = commands.recv().await {
        match command {
            Command::RefreshInstances => handle_refresh_instances(&ctx),
            Command::DeleteInstance { name } => {
                tokio::spawn(handle_delete_instance(ctx.clone(), name));
            }
            Command::ReloadConfig => handle_reload_config(&ctx),
            Command::LoadManifest => {
                tokio::spawn(handle_load_manifest(ctx.clone()));
            }
            Command::LoaderVersions {
                kind,
                minecraft,
                request,
                force,
            } => {
                tokio::spawn(handle_loader_versions(
                    ctx.clone(),
                    kind,
                    minecraft,
                    request,
                    force,
                ));
            }
            Command::SaveInstance { name, edits } => {
                tokio::spawn(handle_save_instance(ctx.clone(), name, edits));
            }
            Command::RelationsBackfill {
                instance_dir,
                files,
                stale,
            } => {
                tokio::spawn(handle_relations_backfill(
                    ctx.clone(),
                    instance_dir,
                    files,
                    stale,
                ));
            }
            Command::CreateInstance {
                task,
                name,
                version,
                loader,
                loader_version,
            } => handle_create_instance(&ctx, task, name, version, loader, loader_version),
            Command::LoadModpack { request, path } => {
                tokio::spawn(handle_load_modpack(ctx.clone(), request, path));
            }
            Command::ImportModpack {
                task,
                request,
                path,
                name,
            } => {
                tokio::spawn(handle_import_modpack(
                    ctx.clone(),
                    task,
                    request,
                    path,
                    name,
                ));
            }
            Command::LoadAccounts => handle_load_accounts(&ctx),
            Command::Login { request } => {
                tokio::spawn(handle_login(ctx.clone(), request));
            }
            Command::CancelLogin { request } => handle_cancel_login(&ctx, request).await,
            Command::SetDefaultAccount { uuid } => {
                tokio::spawn(handle_set_default_account(ctx.clone(), uuid));
            }
            Command::RemoveAccount { uuid } => {
                tokio::spawn(handle_remove_account(ctx.clone(), uuid));
            }
            Command::RefreshAccount { uuid } => {
                tokio::spawn(handle_refresh_account(ctx.clone(), uuid));
            }
            Command::SetModsEnabled {
                instance,
                dir,
                keys,
                enabled,
            } => {
                tokio::spawn(handle_set_mods_enabled(
                    ctx.clone(),
                    instance,
                    dir,
                    keys,
                    enabled,
                ));
            }
            Command::DeleteMods {
                instance,
                dir,
                instance_dir,
                keys,
            } => {
                tokio::spawn(handle_delete_mods(
                    ctx.clone(),
                    instance,
                    dir,
                    instance_dir,
                    keys,
                ));
            }
            Command::InstallMods {
                instance,
                dir,
                files,
            } => {
                tokio::spawn(handle_install_mods(ctx.clone(), instance, dir, files));
            }
            Command::ModUpdate {
                task,
                request,
                instance_dir,
                mods_dir,
                tmp_dir,
                items,
            } => {
                tokio::spawn(handle_mod_update(
                    ctx.clone(),
                    task,
                    request,
                    instance_dir,
                    mods_dir,
                    tmp_dir,
                    items,
                ));
            }
            Command::CheckModUpdates {
                task,
                request,
                items,
                game_version,
                loader,
            } => {
                tokio::spawn(handle_check_mod_updates(
                    ctx.clone(),
                    task,
                    request,
                    items,
                    game_version,
                    loader,
                ));
            }
            Command::MarketProjectVersions {
                request,
                platform,
                project_id,
                game_version,
                loader,
            } => {
                tokio::spawn(handle_market_project_versions(
                    ctx.clone(),
                    request,
                    platform,
                    project_id,
                    game_version,
                    loader,
                ));
            }
            Command::MarketDepVersions {
                request,
                dep_request,
                project_id,
                platform,
                game_version,
                loader,
            } => {
                tokio::spawn(handle_market_dep_versions(
                    ctx.clone(),
                    request,
                    dep_request,
                    project_id,
                    platform,
                    game_version,
                    loader,
                ));
            }
            Command::MarketDepIdentity {
                request,
                dep_request,
                project_id,
                platform,
            } => {
                tokio::spawn(handle_market_dep_identity(
                    ctx.clone(),
                    request,
                    dep_request,
                    project_id,
                    platform,
                ));
            }
            Command::MarketCrossLink {
                request,
                key,
                platform,
                project_id,
                title,
            } => {
                tokio::spawn(handle_market_cross_link(
                    ctx.clone(),
                    request,
                    key,
                    platform,
                    project_id,
                    title,
                ));
            }
            Command::MarketProjectUrl {
                request,
                key,
                platform,
                project_id,
            } => {
                tokio::spawn(handle_market_project_url(
                    ctx.clone(),
                    request,
                    key,
                    platform,
                    project_id,
                ));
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
                tokio::spawn(handle_market_install(
                    ctx.clone(),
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
                ));
            }
            Command::MarketSearch { request, query } => {
                tokio::spawn(handle_market_search(ctx.clone(), request, query));
            }
            Command::MarketCategories {
                request,
                platform,
                game_version,
                loader,
            } => handle_market_categories(&ctx, request, platform, game_version, loader),
            Command::MarketVersions { request } => {
                tokio::spawn(handle_market_versions(ctx.clone(), request));
            }
            Command::MarketIcon { key, url } => {
                tokio::spawn(handle_market_icon(ctx.clone(), key, url));
            }
            Command::Cancel { task } => handle_cancel(&ctx, task).await,
            Command::Launch { task, instance } => {
                tokio::spawn(handle_launch(ctx.clone(), task, instance));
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

pub(super) fn account_row_of(account: &auth::Account, now: u64) -> AccountRow {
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
pub(super) struct CreateRequest {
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
pub(super) fn modpack_preview(paths: &Paths, path: &Path, pack: &modpack::Pack) -> ModpackPreview {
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

pub(super) fn now_secs() -> u64 {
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
