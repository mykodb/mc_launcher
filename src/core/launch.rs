//! 把「下好的文件」拼成一条启动命令，并把游戏进程拉起来。
//!
//! 分工：`install` 负责下载客户端 jar 和库；这里负责解压 natives、拼 classpath、
//! 替换 `${...}` 变量、挑 Java、spawn。
//!
//! 两种用法：CLI 调 [`run`]（直接写日志文件、等退出）；GUI 调 [`spawn_with`]
//! 拿一个 [`GameProcess`]，既能显示 pid，也能逐行跟实时日志。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command as Process};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zip::ZipArchive;

use crate::core::auth;
use crate::core::config::{Config, Paths};
use crate::core::download::{DownloadItem, Downloader};
use crate::core::install::{self, client_jar_path_for};
use crate::core::java;
use crate::core::meta;
use crate::core::paths::{safe_file_name, safe_join};
use crate::core::platform::Platform;
use crate::core::progress::{GameStream, Progress, Reporter, Stage};
use crate::core::runtime;
use crate::core::version::{Features, VersionJson};

/// 启动计划：命令行的全部要素。先算出来，测试时只检查、不真的启动。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub java: PathBuf,
    /// 前置命令（可能为空）：启动时先跑它，再把 java 和参数接上。
    pub wrapper: Vec<String>,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub log_file: PathBuf,
    /// 传给游戏进程的环境变量（`KEY=VALUE`）。
    pub env: Vec<String>,
    pub platform: Platform,
}

/// 组装启动计划需要的、和 json 无关的东西。
pub struct PlanInput<'a> {
    pub paths: &'a Paths,
    pub platform: Platform,
    pub java: PathBuf,
    pub username: &'a str,
    /// 有正版账号就带上；`None` 表示离线。
    pub account: Option<&'a auth::Account>,
    /// 最大堆；`None` 表示不传 `-Xmx`。
    pub memory_mb: Option<u32>,
    /// 最小堆；`None` 表示不传 `-Xms`。
    pub memory_min_mb: Option<u32>,
    /// 前置命令（`gamemoderun` 之类），排在 java 前面。
    pub wrapper: Vec<String>,
    pub extra_jvm_args: &'a [String],
    /// 追加在游戏参数后面的额外参数（实例里配置的）。
    pub extra_game_args: &'a [String],
    pub env: &'a [String],
    /// 覆盖 gameDir；`None` 用 `<data>/instances/<版本 id>`（裸版本行为）。
    pub working_dir: Option<PathBuf>,
    /// 覆盖日志文件；`None` 用 `<data>/logs/instances/<版本 id>.log`。
    pub log_file: Option<PathBuf>,
    /// 分辨率覆盖；`None` 用游戏默认的 854x480。
    pub resolution: Option<(u32, u32)>,
}

/// natives 解压目录：`<data>/versions/<id>/natives-<os>-<arch>`。
pub fn natives_dir(paths: &Paths, version_id: &str, platform: Platform) -> PathBuf {
    paths.versions_dir().join(version_id).join(format!(
        "natives-{}-{}",
        platform.os_name(),
        platform.arch_name()
    ))
}

/// 游戏目录：`<data>/instances/<id>`。
pub fn game_dir(paths: &Paths, version_id: &str) -> PathBuf {
    paths.instances_dir().join(version_id)
}

/// 游戏日志：`<data>/logs/instances/<id>.log`。
pub fn log_file(paths: &Paths, version_id: &str) -> PathBuf {
    paths
        .logs_dir()
        .join("instances")
        .join(format!("{version_id}.log"))
}

/// 离线用户的 UUID（Java 的 `UUID.nameUUIDFromBytes("OfflinePlayer:" + name)`）。
pub fn offline_uuid(username: &str) -> String {
    let digest = md5::compute(format!("OfflinePlayer:{username}"));
    let mut bytes = digest.0;
    // 版本 3（MD5），变体 IETF。
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// 把 token 里的 `${key}` 换成 `vars[key]`；不认识的变量原样留着，方便排查。
pub fn substitute(tokens: &[String], vars: &HashMap<String, String>) -> Vec<String> {
    tokens
        .iter()
        .map(|token| {
            if !token.contains("${") {
                return token.clone();
            }
            let mut out = String::with_capacity(token.len());
            let mut rest = token.as_str();
            while let Some(start) = rest.find("${") {
                out.push_str(&rest[..start]);
                let after = &rest[start + 2..];
                match after.find('}') {
                    Some(end) => {
                        let key = &after[..end];
                        match vars.get(key) {
                            Some(value) => out.push_str(value),
                            None => {
                                out.push_str("${");
                                out.push_str(key);
                                out.push('}');
                            }
                        }
                        rest = &after[end + 1..];
                    }
                    None => {
                        out.push_str(&rest[start..]);
                        rest = "";
                    }
                }
            }
            out.push_str(rest);
            out
        })
        .collect()
}

/// classpath：所有生效的库 + 客户端 jar（官方启动器也是把客户端 jar 放最后）。
pub fn classpath(
    paths: &Paths,
    json: &VersionJson,
    platform: Platform,
    features: Features,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for library in &json.libraries {
        if !library.allows(&platform, features) {
            continue;
        }
        let Some(artifact) = library.artifact_for_classpath() else {
            continue;
        };
        let relative = artifact
            .path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| library.maven_path(None));
        let Some(relative) = relative else {
            continue;
        };
        let path = paths
            .libraries_dir()
            .join(relative)
            .to_string_lossy()
            .into_owned();
        // 官方 json 里偶尔同一个库出现两次（1.12.2 的 text2speech 就是），去个重。
        if seen.insert(path.clone()) {
            parts.push(path);
        }
    }
    // Forge 的版本 json 有时已经把这个补丁 jar 当普通库列出来（26.3 就是），
    // 这里再去一次重，避免同一个 jar 在 classpath 上出现两遍。
    let client_jar = patched_client_jar(paths, json)
        .unwrap_or_else(|| client_jar_path_for(paths, json))
        .to_string_lossy()
        .into_owned();
    if seen.insert(client_jar.clone()) {
        parts.push(client_jar);
    }
    parts.join(&platform.classpath_sep().to_string())
}

/// Forge 安装器在 `libraries/net/minecraftforge/forge/<mc>-<loader>/` 里留下
/// 打过补丁的客户端 `forge-<mc>-<loader>-client.jar`。官方启动器启动的
/// 就是这份；若换成原版 `<mc>.jar`，BootstrapLauncher 会把原版 jar 也建成
/// 一个模块（`_1._20._1`），和它自己的 `minecraft` 模块重复导出
/// `net.minecraft.*`，于是 `ResolutionException` / JVM abort。
///
/// 1.12.2 这类旧版只有 `forge-<mc>-<loader>.jar`（universal），没有 client，
/// 返回 `None`，仍旧使用原版 jar。
/// 从 `--fml.mcVersion` 参数里取原版版本号（合并后的 loader json 里 `inheritsFrom` 已经空了）。
fn fml_mc_version(json: &VersionJson) -> Option<&str> {
    let mut want = false;
    for arg in &json.arguments.as_ref()?.game {
        if let crate::core::version::Argument::Plain(text) = arg {
            if want {
                return Some(text.as_str());
            }
            want = text == "--fml.mcVersion";
        }
    }
    None
}

/// 找 `libraries/net/minecraft/client/<mc>-<neoform>/client-<mc>-<neoform>-srg.jar`。
fn srg_client_jar(paths: &Paths, minecraft: &str) -> Option<std::path::PathBuf> {
    let root = paths.libraries_dir().join("net/minecraft/client");
    let entries = std::fs::read_dir(root).ok()?;
    let prefix = format!("client-{minecraft}-");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&format!("{minecraft}-")) {
            continue;
        }
        let candidate = entry
            .path()
            .join(format!("{prefix}{}-srg.jar", &name[minecraft.len() + 1..]));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn patched_client_jar(paths: &Paths, json: &VersionJson) -> Option<std::path::PathBuf> {
    let path = if let Some((minecraft, loader)) = json.id.split_once("-forge-") {
        paths.libraries_dir().join(format!(
            "net/minecraftforge/forge/{minecraft}-{loader}/forge-{minecraft}-{loader}-client.jar"
        ))
    } else if json.id.starts_with("neoforge-") {
        // NeoForge 21.x（BootstrapLauncher 那一代）要的是 SRG 名字的 client jar，
        // 补丁由 FML 在运行期叠加；原版混淆 jar 里的类名对不上。
        // 26.x 改用 `net.neoforged.fml.startup.Client`，它自己认得 `minecraft-client-patched`，
        // 这里扫不到 SRG jar 就返回 None，让调用方退回原版 jar。
        srg_client_jar(paths, fml_mc_version(json)?)?
    } else {
        return None;
    };
    path.is_file().then_some(path)
}

/// 旧格式（1.6–1.12.2）要解压的 natives 包：下载项 + 每个包的排除前缀。
///
/// 新格式（1.13+）的 natives 是带 classifier 的普通库，直接上 classpath，
/// 由 LWJGL 自己解压，这里不会返回任何东西。
pub fn natives_plan(
    paths: &Paths,
    json: &VersionJson,
    platform: Platform,
    features: Features,
) -> Vec<(DownloadItem, Vec<String>)> {
    let mut plan = Vec::new();
    for library in &json.libraries {
        if !library.allows(&platform, features) {
            continue;
        }
        let Some(classifier) = library.natives_classifier(&platform) else {
            continue;
        };
        let Some(download) = library.natives_download(&platform) else {
            continue;
        };
        let Some(relative) = library
            .maven_path(Some(classifier))
            .or_else(|| download.path.as_deref().map(PathBuf::from))
        else {
            warn!(name = %library.name, "natives archive has no resolvable path, skipping");
            continue;
        };
        let excludes = library
            .extract
            .as_ref()
            .map(|extract| extract.exclude.clone())
            .unwrap_or_default();
        // 库路径同样来自远程 json：natives 包要解到 libraries/ 下，先校验再说。
        let dest = match safe_join(&paths.libraries_dir(), &relative.to_string_lossy()) {
            Ok(dest) => dest,
            Err(err) => {
                warn!(name = %library.name, "natives archive path is unsafe, skipping: {err}");
                continue;
            }
        };
        plan.push((
            DownloadItem::new(
                download.url.clone(),
                download.sha1.clone(),
                download.size,
                dest,
            ),
            excludes,
        ));
    }
    plan
}

/// 把 natives jar 里的文件平铺解压到 `dest`，跳过 `exclude` 前缀（例如 `META-INF/`）。
pub fn extract_archive(archive: &Path, dest: &Path, exclude: &[String]) -> Result<usize> {
    let file = std::fs::File::open(archive)
        .with_context(|| format!("failed to open natives archive: {}", archive.display()))?;
    let mut zip = ZipArchive::new(file)
        .with_context(|| format!("failed to parse natives archive: {}", archive.display()))?;
    std::fs::create_dir_all(dest)
        .with_context(|| format!("failed to create natives directory: {}", dest.display()))?;

    let mut count = 0;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).with_context(|| {
            format!(
                "failed to read natives archive entry: {}",
                archive.display()
            )
        })?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.enclosed_name() else {
            warn!(archive = %archive.display(), "suspicious natives entry path, skipping");
            continue;
        };
        let flat = name.to_string_lossy().replace('\\', "/");
        if exclude
            .iter()
            .any(|prefix| flat.starts_with(prefix.as_str()))
        {
            continue;
        }
        let Some(file_name) = name.file_name() else {
            continue;
        };
        let target = dest.join(file_name);
        let mut out = std::fs::File::create(&target)
            .with_context(|| format!("failed to write natives file: {}", target.display()))?;
        std::io::copy(&mut entry, &mut out)
            .with_context(|| format!("failed to extract natives file: {}", target.display()))?;
        count += 1;
    }
    Ok(count)
}

/// 下载并解压这个版本的 natives。返回解压目录。
pub async fn extract_natives(
    downloader: &Downloader,
    paths: &Paths,
    json: &VersionJson,
    platform: Platform,
    features: Features,
) -> Result<PathBuf> {
    let dir = natives_dir(paths, &json.id, platform);
    if dir.exists() {
        tokio::fs::remove_dir_all(&dir)
            .await
            .with_context(|| format!("failed to clean old natives directory: {}", dir.display()))?;
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .with_context(|| format!("failed to create natives directory: {}", dir.display()))?;

    let plan = natives_plan(paths, json, platform, features);
    if plan.is_empty() {
        return Ok(dir);
    }
    let archives: Vec<(PathBuf, Vec<String>)> = plan
        .iter()
        .map(|(item, exclude)| (item.dest.clone(), exclude.clone()))
        .collect();
    downloader
        .download_all(plan.into_iter().map(|(item, _)| item).collect())
        .await?;

    // 解压 natives 是整份 zip 遍历 + 逐文件写盘，放阻塞线程池，别占 async worker。
    let dir_for_extract = dir.clone();
    let total = crate::core::run_blocking("解压 natives", move || -> Result<usize> {
        let mut total = 0;
        for (archive, exclude) in archives {
            total += extract_archive(&archive, &dir_for_extract, &exclude)?;
        }
        Ok(total)
    })
    .await??;
    info!(natives = %dir.display(), files = total, "natives extracted");
    Ok(dir)
}

/// 组装启动计划。纯函数，不碰文件系统（目录由 [`prepare`] 建）。
pub fn build_plan(
    input: PlanInput<'_>,
    json: &VersionJson,
    log_config: Option<&Path>,
) -> Result<LaunchPlan> {
    let platform = input.platform;
    // 现代版本把 --width/--height 藏在 `has_custom_resolution` 特性后面，
    // 实例/全局设了分辨率就把这个特性打开，否则设置里的宽高不会进参数表。
    let features = Features {
        custom_resolution: input.resolution.is_some(),
        ..Features::default()
    };
    let version_id = json.id.as_str();

    let natives = natives_dir(input.paths, version_id, platform);
    let working_dir = input
        .working_dir
        .clone()
        .unwrap_or_else(|| game_dir(input.paths, version_id));
    let plan_log_file = input
        .log_file
        .clone()
        .unwrap_or_else(|| log_file(input.paths, version_id));
    let (resolution_width, resolution_height) = input.resolution.unwrap_or((854, 480));
    let assets_root = input.paths.assets_dir();
    let assets_index = json.asset_index_id().unwrap_or("legacy");
    let classpath = classpath(input.paths, json, platform, features);

    let mut vars: HashMap<String, String> = HashMap::new();
    let insert = |vars: &mut HashMap<String, String>, key: &str, value: String| {
        vars.insert(key.to_owned(), value);
    };
    // 正版账号的 uuid / token / xuid 都从账号里来，没有就退回离线那套。
    let (player_name, player_uuid, access_token, xuid, user_type, client_id) = match input.account {
        Some(account) => (
            account.name.clone(),
            account.uuid.clone(),
            account.access_token().to_owned(),
            auth::xuid_of(account),
            account.user_type.clone(),
            auth::CLIENT_ID.to_owned(),
        ),
        None => (
            input.username.to_owned(),
            offline_uuid(input.username),
            "0".to_owned(),
            "0".to_owned(),
            "legacy".to_owned(),
            "0".to_owned(),
        ),
    };
    insert(&mut vars, "auth_player_name", player_name);
    insert(&mut vars, "version_name", version_id.to_owned());
    insert(
        &mut vars,
        "game_directory",
        working_dir.to_string_lossy().into_owned(),
    );
    insert(
        &mut vars,
        "assets_root",
        assets_root.to_string_lossy().into_owned(),
    );
    insert(&mut vars, "assets_index_name", assets_index.to_owned());
    insert(&mut vars, "auth_uuid", player_uuid);
    insert(&mut vars, "auth_access_token", access_token);
    insert(&mut vars, "auth_session", "0".to_owned());
    insert(&mut vars, "clientid", client_id);
    insert(&mut vars, "auth_xuid", xuid);
    insert(&mut vars, "user_type", user_type);
    insert(
        &mut vars,
        "version_type",
        json.kind
            .map(|kind| kind.mc_name().to_owned())
            .unwrap_or_else(|| "release".to_owned()),
    );
    insert(&mut vars, "launcher_name", "mc_launcher".to_owned());
    insert(
        &mut vars,
        "launcher_version",
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    insert(
        &mut vars,
        "natives_directory",
        natives.to_string_lossy().into_owned(),
    );
    insert(&mut vars, "classpath", classpath.clone());
    insert(
        &mut vars,
        "library_directory",
        input.paths.libraries_dir().to_string_lossy().into_owned(),
    );
    insert(
        &mut vars,
        "classpath_separator",
        platform.classpath_sep().to_string(),
    );
    insert(&mut vars, "resolution_width", resolution_width.to_string());
    insert(
        &mut vars,
        "resolution_height",
        resolution_height.to_string(),
    );
    insert(&mut vars, "user_properties", "{}".to_owned());
    // 1.6 之前要摆一份 virtual/legacy 资源目录。
    insert(
        &mut vars,
        "game_assets",
        assets_root
            .join("virtual")
            .join(assets_index)
            .to_string_lossy()
            .into_owned(),
    );

    let mut args: Vec<String> = Vec::new();
    if let Some(min) = input.memory_min_mb {
        args.push(format!("-Xms{min}M"));
    }
    if let Some(max) = input.memory_mb {
        args.push(format!("-Xmx{max}M"));
    }
    args.extend(input.extra_jvm_args.iter().cloned());

    let jvm = json.jvm_arguments(&platform, features);
    let has_cp = jvm.iter().any(|arg| arg == "-cp" || arg == "-classpath");
    if !has_cp {
        // 旧格式：启动器自己补 -Djava.library.path 和 -cp。
        args.push(format!("-Djava.library.path={}", natives.to_string_lossy()));
    }
    args.extend(substitute(&jvm, &vars));
    // FML 的 ignoreList 把 client jar 排除在模块层外、交给它自己造 `minecraft` 模块。
    // 我们把 client jar 换成 SRG / 打过补丁的那份之后，要把新文件名补进 ignoreList，
    // 否则它会被当成独立自动模块，和 FML 自己的模块撞包。
    if let Some(client) = patched_client_jar(input.paths, json)
        && let Some(name) = client.file_name().and_then(|name| name.to_str())
    {
        for arg in args.iter_mut() {
            if let Some(list) = arg.strip_prefix("-DignoreList=")
                && !list.split(',').any(|entry| entry == name)
            {
                *arg = format!("-DignoreList={list},{name}");
            }
        }
    }
    if !has_cp {
        args.push("-cp".to_owned());
        args.push(classpath);
    }

    // log4j 配置文件（1.7+ 都有）。
    if let Some(path) = log_config {
        let mut log_vars = vars.clone();
        insert(&mut log_vars, "path", path.to_string_lossy().into_owned());
        if let Some(logging) = &json.logging {
            args.extend(substitute(
                std::slice::from_ref(&logging.client.argument),
                &log_vars,
            ));
        }
    }

    if json.main_class.is_empty() {
        bail!("version json has no mainClass: {version_id}");
    }
    args.push(json.main_class.clone());
    args.extend(substitute(&json.game_arguments(&platform, features), &vars));
    // 实例里配置的额外游戏参数排在最后，MC 自己的参数之后。
    args.extend(input.extra_game_args.iter().cloned());

    Ok(LaunchPlan {
        java: input.java,
        wrapper: input.wrapper,
        args,
        working_dir,
        log_file: plan_log_file,
        env: input.env.to_vec(),
        platform,
    })
}

/// 一次启动请求：实例解析后的配置塞这里；裸版本用 [`prepare`] 填默认值。
pub struct LaunchRequest<'a> {
    pub version_id: &'a str,
    pub username: &'a str,
    /// 有正版账号就带上；`None` 表示离线。
    pub account: Option<&'a auth::Account>,
    pub memory_mb: Option<u32>,
    pub memory_min_mb: Option<u32>,
    /// 前置命令。
    pub wrapper: Vec<String>,
    /// 全局 JVM 参数 + 实例追加的 JVM 参数（已经合并好）。
    pub extra_jvm_args: Vec<String>,
    pub extra_game_args: Vec<String>,
    /// 传给游戏进程的环境变量（`KEY=VALUE`）。
    pub env: Vec<String>,
    pub resolution: Option<(u32, u32)>,
    /// 实例指定的 Java：可执行文件或 JRE 根目录都行。
    pub java: Option<PathBuf>,
    /// 实例锁定的 Java 主版本。
    pub java_major: Option<u32>,
    pub working_dir: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
}

/// 把某个 java 路径解析成可执行文件：目录按 `bin/java` 拼，文件直接用。
pub fn resolve_java_exe(path: &Path, platform: Platform) -> PathBuf {
    if path.is_dir() {
        path.join("bin").join(platform.java_exe())
    } else {
        path.to_path_buf()
    }
}

/// 裸版本启动（没有实例）：内存、Java、目录都用全局默认。
pub async fn prepare(
    downloader: &Downloader,
    paths: &Paths,
    config: &Config,
    version_id: &str,
    username: &str,
    account: Option<&auth::Account>,
) -> Result<LaunchPlan> {
    prepare_with(
        downloader,
        paths,
        config,
        LaunchRequest {
            version_id,
            username,
            account,
            memory_mb: config.memory_max_for(crate::core::config::MemoryDemand::Vanilla),
            memory_min_mb: config.memory_min_for(crate::core::config::MemoryDemand::Vanilla),
            wrapper: Vec::new(),
            extra_jvm_args: config.extra_jvm_args.clone(),
            extra_game_args: Vec::new(),
            env: Vec::new(),
            resolution: None,
            java: None,
            java_major: None,
            working_dir: None,
            log_file: None,
        },
    )
    .await
}

/// 按 [`LaunchRequest`] 准备启动（下文件、解 natives、挑 Java），返回可直接运行的启动计划。
pub async fn prepare_with(
    downloader: &Downloader,
    paths: &Paths,
    config: &Config,
    request: LaunchRequest<'_>,
) -> Result<LaunchPlan> {
    let platform = Platform::current();
    let features = Features::default();
    paths.ensure()?;
    let version_id = request.version_id;

    let outcome = meta::load_manifest(config, paths).await?;
    let json = install::load_version_json(downloader, paths, &outcome.manifest, version_id).await?;

    let summary =
        install::ensure_version_files(downloader, paths, &json, &platform, features).await?;
    info!(
        version = %json.id,
        files = summary.total(),
        downloaded = summary.downloaded,
        "client files ready"
    );

    extract_natives(downloader, paths, &json, platform, features).await?;
    crate::core::assets::ensure_assets(downloader, paths, &json).await?;

    // log4j 的配置文件也要下，参数里用 ${path} 指过去。
    // 有些加载器生成的 json 会带一个空的 logging 对象，跳过没有 URL 的。
    let log_config = match &json.logging {
        Some(logging) if !logging.client.file.url.is_empty() => {
            let file = &logging.client.file;
            // `file.id` 是远程给的字符串，只能当单个文件名用。
            let file_name = safe_file_name(&file.id)
                .with_context(|| format!("log4j 配置文件名非法：{}", file.id))?;
            let dest = paths
                .data_dir
                .join("assets")
                .join("log_configs")
                .join(&file_name);
            downloader
                .download_file(&DownloadItem::new(
                    file.url.clone(),
                    file.sha1.clone(),
                    file.size,
                    dest.clone(),
                ))
                .await?;
            Some(dest)
        }
        _ => None,
    };

    let java_exe = resolve_java(downloader, paths, config, &json, &request, platform).await?;
    info!(
        version = %json.id,
        java = %java_exe.display(),
        "Java selected"
    );

    // 游戏目录和日志目录得提前建好，spawn 时要往里写。
    let working_dir = request
        .working_dir
        .clone()
        .unwrap_or_else(|| game_dir(paths, &json.id));
    std::fs::create_dir_all(&working_dir)
        .with_context(|| format!("failed to create game directory: {}", working_dir.display()))?;
    let plan_log_file = request
        .log_file
        .clone()
        .unwrap_or_else(|| log_file(paths, &json.id));
    if let Some(parent) = plan_log_file.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("failed to create game log directory: {}", parent.display())
        })?;
    }

    build_plan(
        PlanInput {
            paths,
            platform,
            java: java_exe,
            username: request.username,
            account: request.account,
            memory_mb: request.memory_mb,
            memory_min_mb: request.memory_min_mb,
            wrapper: request.wrapper,
            extra_jvm_args: &request.extra_jvm_args,
            extra_game_args: &request.extra_game_args,
            env: &request.env,
            working_dir: request.working_dir,
            log_file: request.log_file,
            resolution: request.resolution,
        },
        &json,
        log_config.as_deref(),
    )
}

/// 启动游戏并等它退出；stdout/stderr 全部写进日志文件（CLI 的入口）。
pub async fn run(plan: &LaunchPlan) -> Result<ExitStatus> {
    spawn_with(plan, &Reporter::silent()).await?.wait().await
}

/// 已经在跑的游戏进程。
///
/// CLI 只需要 [`run`]；GUI 拿它显示 pid、跟实时日志、等退出码（判断崩溃）。
pub struct GameProcess {
    /// 进程号。
    pub pid: u32,
    /// 日志文件：不跟实时日志时 stdout/stderr 直接写这里（见 [`spawn_with`]）。
    pub log: PathBuf,
    child: Child,
    /// 日志 tee 任务。`wait` 要等它们把管道读干净、把最后几行写进文件再返回。
    tasks: Vec<JoinHandle<()>>,
}

impl GameProcess {
    /// 等游戏退出。会把日志任务一起收尾，保证返回时文件内容完整。
    pub async fn wait(mut self) -> Result<ExitStatus> {
        let status = self
            .child
            .wait()
            .await
            .context("error while waiting for game process to exit")?;
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
        info!(%status, "game process exited");
        Ok(status)
    }

    /// 进程还在跑吗？不阻塞。
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// 强杀（界面上的「结束游戏」）。
    pub async fn kill(&mut self) -> Result<()> {
        self.child
            .kill()
            .await
            .with_context(|| format!("failed to kill game process {}", self.pid))
    }
}

/// 拉起游戏但不等待，返回可控句柄。
///
/// `reporter` 是静默的就沿用老行为：stdout/stderr 直接写日志文件。
/// 装了 reporter 就改成管道 + 逐行 tee：既写文件，也把每一行作为
/// [`Progress::GameLine`] 发出去（GUI 的实时日志靠这个）。
pub async fn spawn_with(plan: &LaunchPlan, reporter: &Reporter) -> Result<GameProcess> {
    // 前置命令（gamemoderun / mangohud 之类）先跑，java 和它的参数接在后面。
    let mut command = match plan.wrapper.split_first() {
        Some((program, _)) => Process::new(program),
        None => Process::new(&plan.java),
    };
    configure(&mut command, plan);
    // 日志目录（`logs/instances`）可能还不存在：两种写日志的方式都要先建好。
    if let Some(parent) = plan.log_file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create log directory: {}", parent.display()))?;
    }
    let tee = reporter.is_active();

    if tee {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        let log = open_log(&plan.log_file)?;
        let errors = log.try_clone().with_context(|| {
            format!(
                "failed to duplicate game log handle: {}",
                plan.log_file.display()
            )
        })?;
        command.stdout(Stdio::from(log)).stderr(Stdio::from(errors));
    }

    let mut child = command.spawn().with_context(|| {
        format!(
            "failed to launch game: {} (working directory {})",
            plan.java.display(),
            plan.working_dir.display()
        )
    })?;
    let pid = child.id().unwrap_or_default();

    let tasks = if tee {
        let stdout = child.stdout.take().context("game stdout pipe missing")?;
        let stderr = child.stderr.take().context("game stderr pipe missing")?;
        spawn_tee(stdout, stderr, plan.log_file.clone(), reporter.clone())
    } else {
        Vec::new()
    };
    info!(
        pid,
        log = %plan.log_file.display(),
        "game process started"
    );
    Ok(GameProcess {
        pid,
        log: plan.log_file.clone(),
        child,
        tasks,
    })
}

/// 拼命令行：参数、工作目录、stdin，以及 Windows 上「不弹黑框」。
fn configure(command: &mut Process, plan: &LaunchPlan) {
    if let Some((_, rest)) = plan.wrapper.split_first() {
        command.arg(&plan.java);
        command.args(rest);
    }
    for entry in &plan.env {
        match entry.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                command.env(key.trim(), value);
            }
            _ => warn!(entry = %entry, "ignoring malformed env entry (expected KEY=VALUE)"),
        }
    }
    command
        .args(&plan.args)
        .current_dir(&plan.working_dir)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        if plan.platform.create_no_window_flag() != 0 {
            command.creation_flags(plan.platform.create_no_window_flag());
        }
    }
}

fn open_log(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("failed to open game log: {}", path.display()))
}

/// 起三个任务：stdout 读、stderr 读、单写者落盘。写者只有一个，行序不会打架。
fn spawn_tee(
    stdout: ChildStdout,
    stderr: ChildStderr,
    log: PathBuf,
    reporter: Reporter,
) -> Vec<JoinHandle<()>> {
    let (tx, mut rx) = mpsc::unbounded_channel::<(GameStream, String)>();
    let mut tasks = Vec::with_capacity(3);
    tasks.push(tokio::spawn(pump(stdout, GameStream::Stdout, tx.clone())));
    tasks.push(tokio::spawn(pump(stderr, GameStream::Stderr, tx.clone())));
    // 两个读任务各自持有一份 sender，这里丢掉最后一个，写者的 recv 才会在 EOF 结束。
    drop(tx);

    tasks.push(tokio::spawn(async move {
        let mut file = match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .await
        {
            Ok(file) => file,
            Err(error) => {
                warn!(log = %log.display(), error = %error, "failed to open game log");
                // 落盘失败不影响界面：继续把行发出去，只是没留文件。
                while rx.recv().await.is_some() {}
                return;
            }
        };
        while let Some((stream, line)) = rx.recv().await {
            let _ = file.write_all(line.as_bytes()).await;
            let _ = file.write_all(b"\n").await;
            reporter.send(Progress::GameLine { stream, line });
        }
        let _ = file.flush().await;
    }));
    tasks
}

async fn pump<R>(reader: R, stream: GameStream, tx: mpsc::UnboundedSender<(GameStream, String)>)
where
    R: AsyncRead + Unpin,
{
    let mut lines = BufReader::new(reader).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if tx.send((stream, line)).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                warn!(%error, "failed to read game output");
                break;
            }
        }
    }
}

/// 挑一个能用的 Java；本机没有就自动下 Mojang 运行时再挑一次。
///
/// 优先级：实例指定路径 > 实例锁定的主版本 > 版本 json 要求的主版本。
async fn resolve_java(
    downloader: &Downloader,
    paths: &Paths,
    config: &Config,
    json: &VersionJson,
    request: &LaunchRequest<'_>,
    platform: Platform,
) -> Result<PathBuf> {
    let required = java::required_major(json);

    // 实例明确指定了就照办，缺文件直接报错，不去猜。
    // 唯一的例外：钉的版本比这个游戏版本要求的老 —— 那样连字节码都读不了，直接忽略钉的路径。
    let mut ignore_pin = false;
    if let Some(path) = &request.java {
        let exe = resolve_java_exe(path, platform);
        if !exe.is_file() {
            bail!("instance-specified Java does not exist: {}", exe.display());
        }
        match request.java_major {
            Some(major) if major < required => {
                warn!(
                    version = %json.id,
                    required,
                    pinned = major,
                    path = %exe.display(),
                    "instance pins an older Java than this version needs; ignoring the pin and picking automatically"
                );
                ignore_pin = true;
            }
            Some(major) if major > required => {
                warn!(
                    version = %json.id,
                    required,
                    pinned = major,
                    "instance pins a newer Java than version json requires; launching with instance setting"
                );
                return Ok(exe);
            }
            _ => return Ok(exe),
        }
    }

    let mut installs = java::scan_cached(platform, paths, config, false);

    // 实例锁版本：本机没有就按锁的版本下，下完还是对不上才报错。
    if let Some(major) = request.java_major.filter(|_| !ignore_pin) {
        if let Some(found) = installs.iter().find(|java| java.major == major) {
            return Ok(found.java_exe(platform));
        }
        info!(major, "pinned Java not found, downloading Mojang runtime");
        download_runtime(downloader, paths, json, major, platform).await?;
        installs = java::scan_cached(platform, paths, config, true);
        return match installs.iter().find(|java| java.major == major) {
            Some(found) => Ok(found.java_exe(platform)),
            None => bail!(
                "instance pins Java {major}, but it is still missing after downloading the runtime"
            ),
        };
    }

    match java::pick(&installs, required) {
        java::Pick::Exact(java) => return Ok(java.java_exe(platform)),
        java::Pick::Newer(java) => {
            warn!(
                version = %json.id,
                required,
                found = java.major,
                path = %java.home.display(),
                "no exact Java match, using a newer version instead (old Minecraft versions may crash)"
            );
            return Ok(java.java_exe(platform));
        }
        java::Pick::Missing => {}
    }

    // 一个都没有：下 Mojang 运行时再挑一次（比让用户自己去跑 runtime 命令友好）。
    info!(required, "Java not found, downloading Mojang runtime");
    download_runtime(downloader, paths, json, required, platform).await?;
    let installs = java::scan_cached(platform, paths, config, true);
    match java::pick(&installs, required) {
        java::Pick::Exact(java) => Ok(java.java_exe(platform)),
        java::Pick::Newer(java) => {
            warn!(
                version = %json.id,
                required,
                found = java.major,
                "downloaded runtime is newer than required, using it anyway"
            );
            Ok(java.java_exe(platform))
        }
        java::Pick::Missing => bail!(
            "Java {required} is still missing after downloading the Mojang runtime; set the instance `java` path manually"
        ),
    }
}

/// 下载某个主版本对应的 Mojang 运行时。组件名优先用版本 json 里的权威值。
async fn download_runtime(
    downloader: &Downloader,
    paths: &Paths,
    json: &VersionJson,
    major: u32,
    platform: Platform,
) -> Result<()> {
    let component = json
        .java_version
        .as_ref()
        .map(|java| java.component.clone())
        .filter(|component| !component.is_empty())
        .or_else(|| runtime::component_for_major(major).map(str::to_owned))
        .ok_or_else(|| anyhow::anyhow!("no Mojang runtime component is known for Java {major}"))?;
    info!(component, major, "downloading java runtime from Mojang");
    let downloader = downloader.stage(Stage::Runtime);
    let dir = runtime::ensure_runtime(&downloader, paths, &component, platform).await?;
    info!(component, dir = %dir.display(), "java runtime ready");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const V26: &str = include_str!("../../tests/fixtures/26.3.json");
    const V1122: &str = include_str!("../../tests/fixtures/1.12.2.json");

    fn paths() -> Paths {
        Paths {
            config_dir: PathBuf::from("/tmp/mc-test-config"),
            data_dir: PathBuf::from("/tmp/mc-test-data"),
        }
    }

    fn linux() -> Platform {
        Platform::detect("linux", "x86_64").unwrap()
    }

    fn java() -> PathBuf {
        PathBuf::from("/tmp/mc-test-java/bin/java")
    }

    #[test]
    fn classpath_prefers_patched_client_jar() {
        let dir = std::env::temp_dir().join(format!("mc-forge-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let jar = dir.join("libraries/net/minecraftforge/forge/1.20.1-47.4.0");
        std::fs::create_dir_all(&jar).unwrap();
        std::fs::write(jar.join("forge-1.20.1-47.4.0-client.jar"), b"x").unwrap();
        let paths = Paths {
            config_dir: dir.clone(),
            data_dir: dir.clone(),
        };
        let json: VersionJson = serde_json::from_str(V1122).unwrap();
        let mut json = json;
        json.id = "1.20.1-forge-47.4.0".to_owned();
        let classpath = classpath(&paths, &json, linux(), Features::default());
        assert!(
            classpath.ends_with("forge-1.20.1-47.4.0-client.jar"),
            "classpath should end with the patched client jar: {classpath}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patched_client_jar_falls_back_to_vanilla() {
        let paths = paths();
        let mut json: VersionJson = serde_json::from_str(V1122).unwrap();
        json.id = "1.12.2-forge-14.23.5.2859".to_owned();
        assert!(patched_client_jar(&paths, &json).is_none());
        let classpath = classpath(&paths, &json, linux(), Features::default());
        assert!(
            !classpath.contains("client.jar"),
            "legacy forge keeps the vanilla jar: {classpath}"
        );
        assert!(
            classpath.ends_with(".jar"),
            "classpath ends with a jar: {classpath}"
        );
    }

    #[test]
    fn substitutes_known_variables_and_leaves_unknown() {
        let mut vars = HashMap::new();
        vars.insert("classpath".to_owned(), "/a:/b".to_owned());
        vars.insert("version_name".to_owned(), "26.3".to_owned());
        let tokens = vec![
            "-cp".to_owned(),
            "${classpath}".to_owned(),
            "--version".to_owned(),
            "${version_name}".to_owned(),
            "${nope}".to_owned(),
            "tail${version_name}".to_owned(),
        ];
        let out = substitute(&tokens, &vars);
        assert_eq!(
            out,
            vec![
                "-cp".to_owned(),
                "/a:/b".to_owned(),
                "--version".to_owned(),
                "26.3".to_owned(),
                "${nope}".to_owned(),
                "tail26.3".to_owned(),
            ]
        );
    }

    #[test]
    fn offline_uuid_is_md5_v3() {
        let uuid = offline_uuid("Player");
        assert_eq!(uuid.len(), 36);
        let hex: String = uuid.chars().filter(|c| *c != '-').collect();
        assert_eq!(hex.len(), 32);
        // 版本位是 3，变体位是 8/9/a/b。
        let version = u8::from_str_radix(&hex[12..13], 16).unwrap();
        assert_eq!(version, 3);
        let variant = u8::from_str_radix(&hex[16..17], 16).unwrap();
        assert!((0b1000..=0b1011).contains(&variant));
        // 同一个名字要稳定。
        assert_eq!(uuid, offline_uuid("Player"));
        assert_ne!(uuid, offline_uuid("player"));
    }

    #[test]
    fn classpath_puts_libraries_then_client_jar() {
        let json: VersionJson = serde_json::from_str(V26).unwrap();
        let cp = classpath(&paths(), &json, linux(), Features::default());
        let parts: Vec<&str> = cp.split(':').collect();
        // 至少有一堆库 + 客户端 jar。
        assert!(parts.len() > 1);
        assert!(parts.last().unwrap().ends_with("/versions/26.3/26.3.jar"));
        // 每一项都是绝对路径风格（这里只是拼字符串，不校验存在性）。
        assert!(
            parts
                .iter()
                .all(|part| part.starts_with("/tmp/mc-test-data"))
        );
        // 64 位 Linux 上不应该出现 natives-windows 的库。
        assert!(!cp.contains("natives-windows"));
    }

    #[test]
    fn modern_plan_keeps_json_classpath_and_natives_dir() {
        let json: VersionJson = serde_json::from_str(V26).unwrap();
        let plan = build_plan(
            PlanInput {
                paths: &paths(),
                platform: linux(),
                java: java(),
                username: "Steve",
                account: None,
                memory_mb: Some(4096),
                memory_min_mb: None,
                wrapper: Vec::new(),
                extra_jvm_args: &[],
                extra_game_args: &[],
                env: &[],
                working_dir: None,
                log_file: None,
                resolution: None,
            },
            &json,
            None,
        )
        .unwrap();

        assert!(plan.args.iter().any(|arg| arg == "-cp"));
        assert!(
            plan.args
                .iter()
                .any(|arg| arg.starts_with("-Djava.library.path="))
        );
        // json 里本来就带 -cp 和 ${classpath}，不应该再补一份。
        assert_eq!(plan.args.iter().filter(|arg| *arg == "-cp").count(), 1);
        assert!(plan.args.iter().any(|arg| arg == "-Xmx4096M"));
        // 主类和游戏参数。
        let main_class = plan
            .args
            .iter()
            .position(|arg| arg == "net.minecraft.client.main.Main")
            .expect("missing mainClass");
        let game = &plan.args[main_class + 1..];
        assert!(game.iter().any(|arg| arg == "--username"));
        assert!(game.iter().any(|arg| arg == "Steve"));
        assert!(game.iter().any(|arg| arg.ends_with("/instances/26.3")));
        assert!(game.iter().any(|arg| arg == "26.3"));
        assert_eq!(plan.working_dir, paths().instances_dir().join("26.3"));
    }

    #[test]
    fn legacy_plan_adds_classpath_and_library_path() {
        let json: VersionJson = serde_json::from_str(V1122).unwrap();
        let plan = build_plan(
            PlanInput {
                paths: &paths(),
                platform: linux(),
                java: java(),
                username: "Steve",
                account: None,
                memory_mb: Some(2048),
                memory_min_mb: None,
                wrapper: Vec::new(),
                extra_jvm_args: &["-XX:+UseG1GC".to_owned()],
                extra_game_args: &[],
                env: &[],
                working_dir: None,
                log_file: None,
                resolution: None,
            },
            &json,
            None,
        )
        .unwrap();

        let lib_path = plan
            .args
            .iter()
            .find(|arg| arg.starts_with("-Djava.library.path="))
            .expect("legacy format should add -Djava.library.path");
        assert!(lib_path.contains("/versions/1.12.2/natives-linux-x86_64"));

        let cp_index = plan
            .args
            .iter()
            .position(|arg| arg == "-cp")
            .expect("legacy format should add -cp");
        let cp = &plan.args[cp_index + 1];
        assert!(cp.ends_with("/versions/1.12.2/1.12.2.jar"));
        assert!(cp.contains("/libraries/"));
        // 同一个库在 json 里出现两次时，classpath 里只留一份。
        assert_eq!(
            cp.matches("text2speech/1.10.3/text2speech-1.10.3.jar")
                .count(),
            1
        );

        assert!(plan.args.iter().any(|arg| arg == "-Xmx2048M"));
        assert!(plan.args.iter().any(|arg| arg == "-XX:+UseG1GC"));
        let main_class = plan
            .args
            .iter()
            .position(|arg| arg == "net.minecraft.client.main.Main")
            .expect("missing mainClass");
        // 1.12.2 的 minecraftArguments 里带 --username ${auth_player_name}。
        assert_eq!(plan.args[main_class + 1], "--username");
        assert_eq!(plan.args[main_class + 2], "Steve");
    }

    #[test]
    fn natives_plan_for_legacy_uses_classifier_jars() {
        let json: VersionJson = serde_json::from_str(V1122).unwrap();
        let plan = natives_plan(&paths(), &json, linux(), Features::default());
        // 2.9.2 只允许 osx，被 rules 干掉，Linux 上剩 3 个包。
        assert_eq!(
            plan.len(),
            3,
            "1.12.2 should have 3 natives archives on Linux"
        );
        let dests: Vec<String> = plan
            .iter()
            .map(|(item, _)| item.dest.to_string_lossy().into_owned())
            .collect();
        assert!(
            dests
                .iter()
                .any(|path| path
                    .ends_with("lwjgl-platform-2.9.4-nightly-20150209-natives-linux.jar"))
        );
        // 排除规则来自 extract.exclude。
        assert!(plan.iter().any(|(_, exclude)| !exclude.is_empty()));

        // 新格式没有要解压的 natives 包。
        let json26: VersionJson = serde_json::from_str(V26).unwrap();
        assert!(natives_plan(&paths(), &json26, linux(), Features::default()).is_empty());
    }

    #[test]
    fn extract_archive_flattens_and_skips_excludes() {
        let root = std::env::temp_dir().join(format!("mc_launcher_natives_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let archive = root.join("natives.jar");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
            std::io::Write::write_all(&mut zip, b"manifest").unwrap();
            zip.start_file("a/b/libfoo.so", options).unwrap();
            std::io::Write::write_all(&mut zip, b"foo").unwrap();
            zip.start_file("libbar.so", options).unwrap();
            std::io::Write::write_all(&mut zip, b"bar").unwrap();
            zip.finish().unwrap();
        }

        let dest = root.join("out");
        let count = extract_archive(&archive, &dest, &["META-INF/".to_owned()]).unwrap();
        assert_eq!(count, 2);
        assert!(dest.join("libfoo.so").is_file());
        assert!(dest.join("libbar.so").is_file());
        assert!(!dest.join("MANIFEST.MF").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
    /// 用一个 shell 脚本冒充 java：验证 spawn/tee/退出码这条链路（不需要真 JDK）。
    #[cfg(unix)]
    fn fake_plan(dir: &Path) -> LaunchPlan {
        LaunchPlan {
            java: PathBuf::from("/bin/sh"),
            wrapper: Vec::new(),
            args: vec![
                "-c".to_owned(),
                "echo hello-stdout; echo hello-stderr >&2; exit 3".to_owned(),
            ],
            working_dir: dir.to_path_buf(),
            log_file: dir.join("game.log"),
            env: Vec::new(),
            platform: linux(),
        }
    }

    #[cfg(unix)]
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mc-launcher-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_writes_stdout_and_stderr_to_log() {
        let dir = temp_dir("launch-run");
        let plan = fake_plan(&dir);
        let status = run(&plan).await.unwrap();
        assert_eq!(status.code(), Some(3));
        let text = std::fs::read_to_string(&plan.log_file).unwrap();
        assert!(text.contains("hello-stdout"), "log was: {text}");
        assert!(text.contains("hello-stderr"), "log was: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_with_tees_lines_to_reporter() {
        use std::sync::{Arc, Mutex};

        let dir = temp_dir("launch-tee");
        let plan = fake_plan(&dir);

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let reporter = Reporter::new(move |progress| sink.lock().unwrap().push(progress));

        let process = spawn_with(&plan, &reporter).await.unwrap();
        assert!(
            process.pid > 0,
            "pid should be reported while the game runs"
        );
        assert_eq!(process.log, plan.log_file);
        let status = process.wait().await.unwrap();
        assert_eq!(status.code(), Some(3));

        // 日志文件里两行都在（tee 会同时写文件）。
        let text = std::fs::read_to_string(&plan.log_file).unwrap();
        assert!(text.contains("hello-stdout"), "log was: {text}");
        assert!(text.contains("hello-stderr"), "log was: {text}");

        // 界面也收到了两行，并且能分清是哪个流。
        let seen = seen.lock().unwrap();
        let lines: Vec<_> = seen
            .iter()
            .filter_map(|progress| match progress {
                Progress::GameLine { stream, line } => Some((*stream, line.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            lines.len(),
            2,
            "expected two GameLine events, got {lines:?}"
        );
        assert!(
            lines.iter().any(
                |(stream, line)| *stream == GameStream::Stdout && line.contains("hello-stdout")
            )
        );
        assert!(
            lines.iter().any(
                |(stream, line)| *stream == GameStream::Stderr && line.contains("hello-stderr")
            )
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
