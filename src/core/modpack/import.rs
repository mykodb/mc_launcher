//! 导入整合包：建实例 → 装加载器 → 下载文件清单 → 解 overrides。
//!
//! 顺序刻意是「先建实例，后下载」：中途失败时实例还在，`modpack.json` 记着来源
//! 信息，不用重新解析压缩包。
//!
//! 注意：**目前没有断点续传**。重试时如果同名实例已存在，`instance::create` 会直接
//! 报「实例已存在」，需要用户先删掉半成品实例再导入（见审计 P1 #7）。
//!
//! 版本文件（客户端 jar / 库 / 资源）**不在这里下**——沿用现有行为，第一次启动时
//! `launch::prepare_with` 会补。这里只管整合包自己声明的那些文件。

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{OverrideSet, Pack, PackKind};
use crate::core::config::{Config, Paths, atomic_write};
use crate::core::download::{DownloadItem, Downloader};
use crate::core::instance::{self, CreateOptions, LoaderKind};
use crate::core::paths::safe_join;
use crate::core::platform::Platform;
use crate::core::progress::Stage;

/// 实例目录里的整合包来源信息。
pub const MODPACK_FILE: &str = "modpack.json";

/// 写进实例目录的整合包元信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackOrigin {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// 整合包声明的文件总数（只是来源信息，不代表下载进度）。
    #[serde(default)]
    pub total: usize,
}

impl PackOrigin {
    pub fn new(pack: &Pack) -> Self {
        let kind = match pack.kind {
            PackKind::Modrinth => "modrinth",
            PackKind::CurseForge => "curseforge",
            PackKind::Plain => "plain",
            PackKind::MultiMc => "multimc",
        };
        Self {
            kind: kind.to_owned(),
            name: pack.name.clone(),
            version: pack.version.clone(),
            source: None,
            total: pack.files.len(),
        }
    }
}

/// 导入结果，给界面和 CLI 用。
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub instance: String,
    pub version: String,
    pub loader: LoaderKind,
    pub loader_version: Option<String>,
    /// 实际下载（或已存在）的文件数。
    pub files: usize,
    /// 因为校验失败重新下过的文件数。
    pub retried: usize,
    /// 因为目标已存在而跳过的 overrides 文件数。
    pub kept: usize,
    /// 解出来的 overrides 文件数。
    pub overrides: usize,
    /// 被跳过的（存档 / 日志 / options.txt / 服务端专用）。
    pub skipped: usize,
}

/// 导入一个已经解析好的整合包。
///
/// `archive` 是原始 zip（解 overrides 时还要再读一遍）；`instance_name` 已经过
/// 预览弹窗确认，重名会直接报错，不做自动改名——改名是界面层的事。
pub async fn import(
    downloader: &Downloader,
    paths: &Paths,
    _config: &Config,
    platform: Platform,
    pack: &Pack,
    archive: &Path,
    instance_name: &str,
) -> Result<ImportReport> {
    if pack.files.is_empty() && pack.overrides.is_empty() {
        bail!("这个整合包没有任何文件，可能不是完整的整合包");
    }

    let (loader, pinned) = match &pack.loader {
        Some(spec) => (spec.kind, spec.version.clone()),
        None => (LoaderKind::None, None),
    };
    let loader_version = match (loader, pinned) {
        (LoaderKind::None, _) => None,
        (_, Some(version)) => Some(version),
        (kind, None) => {
            info!(loader = %kind.label(), "pinning latest loader version");
            Some(crate::core::loader::latest_stable(downloader, kind, &pack.game_version).await?)
        }
    };

    // 1. 建实例（重名 / 非法名在这里报错）。建目录树 + 写实例配置是同步 fs。
    let paths_for_create = paths.clone();
    let name_for_create = instance_name.to_owned();
    let game_version_for_create = pack.game_version.clone();
    let create_options = CreateOptions {
        loader,
        loader_version: loader_version.clone(),
        ..CreateOptions::default()
    };
    let created = crate::core::run_blocking("创建实例", move || {
        instance::create(
            &paths_for_create,
            &name_for_create,
            &game_version_for_create,
            create_options,
        )
    })
    .await??;
    let dir = instance::instance_dir(paths, &created.name);
    let origin = PackOrigin::new(pack);
    write_origin_blocking(&dir, &origin).await?;

    // 2. 装加载器（把加载器 json 和库准备好；下载失败不影响实例存在）。
    let mut resolved_loader = loader_version.clone();
    if !loader.is_none() {
        let id = crate::core::loader::install(
            downloader,
            paths,
            _config,
            platform,
            loader,
            &pack.game_version,
            loader_version.as_deref(),
        )
        .await?;
        info!(id = %id, "loader installed for modpack");
        if resolved_loader.is_none() {
            resolved_loader = Some(id);
        }
    }

    // 3. 下载整合包声明的文件。
    let items = download_items(&dir, pack)?;
    let total = items.len();
    let summary = downloader
        .stage(Stage::Files)
        .download_all(items)
        .await
        .context("下载整合包文件失败")?;

    // 4. 解 overrides。
    let mut report = ImportReport {
        instance: created.name.clone(),
        version: pack.game_version.clone(),
        loader,
        loader_version: resolved_loader,
        files: total,
        retried: summary.failed,
        ..ImportReport::default()
    };
    for set in &pack.overrides {
        // 解 overrides 是整份 zip 遍历 + 逐文件写盘，放阻塞线程池。
        let archive_for_extract = archive.to_path_buf();
        let dir_for_extract = dir.clone();
        let set_for_extract = set.clone();
        let outcome = crate::core::run_blocking("解压整合包 overrides", move || {
            extract_overrides(&archive_for_extract, &dir_for_extract, &set_for_extract)
        })
        .await??;
        report.overrides += outcome.extracted;
        report.kept += outcome.kept;
        report.skipped += outcome.skipped;
    }
    if pack.files.is_empty() {
        warn!(instance = %created.name, "modpack has no downloadable files");
    }
    Ok(report)
}

/// 把包里的文件清单变成下载任务。`dest` 相对实例目录。
fn download_items(dir: &Path, pack: &Pack) -> Result<Vec<DownloadItem>> {
    let mut items = Vec::with_capacity(pack.files.len());
    for file in &pack.files {
        // `file.path` 来自整合包（远程 manifest / CF 接口），落盘前统一校验。
        let dest = safe_join(dir, &file.path)
            .with_context(|| format!("整合包里的文件路径非法：{}", file.path))?;
        items.push(DownloadItem::new(
            file.url.clone(),
            file.sha1.clone().unwrap_or_default(),
            file.size.unwrap_or(0),
            dest,
        ));
    }
    Ok(items)
}

fn write_origin(dir: &Path, origin: &PackOrigin) -> Result<()> {
    let text = serde_json::to_string_pretty(origin)?;
    let path = dir.join(MODPACK_FILE);
    atomic_write(&path, text.as_bytes()).with_context(|| format!("写 {} 失败", path.display()))?;
    Ok(())
}

/// 异步版 [`write_origin`]：小 JSON 文件，但仍放进阻塞线程池，保持 async 链路里没有同步 fs。
async fn write_origin_blocking(dir: &Path, origin: &PackOrigin) -> Result<()> {
    let dir = dir.to_path_buf();
    let origin = origin.clone();
    crate::core::run_blocking("写整合包来源信息", move || {
        write_origin(&dir, &origin)
    })
    .await?
}

/// 读回实例的整合包来源（界面上显示包名 / 检查更新用）。
pub fn load_origin(dir: &Path) -> Result<Option<PackOrigin>> {
    let path = dir.join(MODPACK_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("读 {} 失败", path.display()))?;
    Ok(Some(serde_json::from_str(&text).with_context(|| {
        format!("{} 不是合法的 JSON", path.display())
    })?))
}

/// overrides 解包统计。
#[derive(Debug, Default)]
struct OverrideOutcome {
    extracted: usize,
    kept: usize,
    skipped: usize,
}

/// 不该被整合包覆盖的路径：用户自己的存档和日志。
fn is_user_data(relative: &str) -> bool {
    const PROTECTED: [&str; 6] = [
        "saves/",
        "logs/",
        "crash-reports/",
        "options.txt",
        "usercache.json",
        "servers.dat",
    ];
    PROTECTED
        .iter()
        .any(|prefix| relative == prefix.trim_end_matches('/') || relative.starts_with(prefix))
}

/// 解开一个 overrides 前缀下的文件。
fn extract_overrides(archive: &Path, dir: &Path, set: &OverrideSet) -> Result<OverrideOutcome> {
    use std::io::Read;

    let file = std::fs::File::open(archive)
        .with_context(|| format!("打开整合包失败：{}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("不是有效的 zip：{}", archive.display()))?;
    let prefix = format!("{}/", set.prefix.trim_end_matches('/'));

    let mut outcome = OverrideOutcome::default();
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .with_context(|| format!("读取 overrides 条目失败：{}", archive.display()))?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.enclosed_name() else {
            warn!(archive = %archive.display(), "skipping suspicious override path");
            outcome.skipped += 1;
            continue;
        };
        let name = name.to_string_lossy().replace('\\', "/");
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        let relative = match super::safe_relative(relative) {
            Ok(relative) => relative,
            Err(_) => {
                outcome.skipped += 1;
                continue;
            }
        };
        if is_user_data(&relative) {
            outcome.skipped += 1;
            continue;
        }
        let target = dir.join(&relative);
        if target.exists() {
            outcome.kept += 1;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建目录失败：{}", parent.display()))?;
        }
        // 先写同目录临时文件再原子改名：中途失败不会留下半截被当成成品的文件。
        let temp = target.with_file_name(format!(
            ".{}.part-{}",
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "override".to_owned()),
            std::process::id()
        ));
        let result = (|| -> Result<()> {
            let mut out = std::fs::File::create(&temp)
                .with_context(|| format!("写入失败：{}", temp.display()))?;
            let mut buffer = Vec::new();
            entry
                .read_to_end(&mut buffer)
                .with_context(|| format!("解压失败：{relative}"))?;
            std::io::Write::write_all(&mut out, &buffer)
                .with_context(|| format!("写入失败：{}", temp.display()))?;
            out.sync_all()
                .with_context(|| format!("刷盘失败：{}", temp.display()))?;
            std::fs::rename(&temp, &target)
                .with_context(|| format!("改名失败：{} -> {}", temp.display(), target.display()))?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        outcome.extracted += 1;
    }
    Ok(outcome)
}

/// 预览用：把文件按顶层目录归类，界面显示「mods 86 · config 12」。
pub fn summarize_by_top_dir(pack: &Pack) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for file in &pack.files {
        let top = file.path.split('/').next().unwrap_or("其它").to_owned();
        *map.entry(top).or_insert(0) += 1;
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn instance_dir(name: &str) -> Paths {
        let root =
            std::env::temp_dir().join(format!("mc-launcher-import-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Paths {
            config_dir: root.clone(),
            data_dir: root,
        }
    }

    fn pack_with_overrides() -> (std::path::PathBuf, Pack) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mc-launcher-pack-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.mrpack");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in [
            ("overrides/config/mod.toml", "config"),
            ("overrides/saves/world/level.dat", "save"),
            ("overrides/options.txt", "keys"),
        ] {
            zip.start_file(name, options).unwrap();
            Write::write_all(&mut zip, body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let pack = Pack {
            kind: PackKind::Modrinth,
            name: "Test Pack".to_owned(),
            summary: None,
            version: Some("1.0".to_owned()),
            game_version: "1.21.1".to_owned(),
            loader: None,
            files: Vec::new(),
            overrides: vec![OverrideSet {
                prefix: "overrides".to_owned(),
            }],
            icon: None,
        };
        (path, pack)
    }

    #[test]
    fn overrides_skip_user_data_and_existing_files() {
        let (archive, pack) = pack_with_overrides();
        let paths = instance_dir("import-skip");
        let dir = paths.data_dir.join("instances/foo");
        std::fs::create_dir_all(&dir).unwrap();
        // 已经存在一个同名配置：不该被覆盖。
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("config/mod.toml"), "mine").unwrap();

        let outcome = extract_overrides(&archive, &dir, &pack.overrides[0]).unwrap();
        assert_eq!(outcome.kept, 1, "existing config is kept");
        assert_eq!(outcome.skipped, 2, "saves/ and options.txt are user data");
        assert_eq!(outcome.extracted, 0);
        assert_eq!(
            std::fs::read_to_string(dir.join("config/mod.toml")).unwrap(),
            "mine"
        );
        assert!(!dir.join("saves").exists());
        assert!(!dir.join("options.txt").exists());
    }

    #[test]
    fn overrides_extract_missing_files() {
        let (archive, pack) = pack_with_overrides();
        let paths = instance_dir("import-extract");
        let dir = paths.data_dir.join("instances/bar");
        std::fs::create_dir_all(&dir).unwrap();

        let outcome = extract_overrides(&archive, &dir, &pack.overrides[0]).unwrap();
        assert_eq!(outcome.extracted, 1);
        assert_eq!(
            std::fs::read_to_string(dir.join("config/mod.toml")).unwrap(),
            "config"
        );
    }

    #[test]
    fn origin_round_trips() {
        let paths = instance_dir("import-origin");
        let dir = paths.data_dir.join("instances/baz");
        std::fs::create_dir_all(&dir).unwrap();
        let (_, pack) = pack_with_overrides();
        let origin = PackOrigin::new(&pack);
        write_origin(&dir, &origin).unwrap();
        let loaded = load_origin(&dir).unwrap().unwrap();
        assert_eq!(loaded.name, "Test Pack");
        assert_eq!(loaded.kind, "modrinth");
        assert_eq!(loaded.version.as_deref(), Some("1.0"));
    }

    #[test]
    fn summarize_counts_top_level_dirs() {
        let (_, mut pack) = pack_with_overrides();
        pack.files = vec![
            super::super::PackFile {
                path: "mods/a.jar".to_owned(),
                url: "https://example.invalid/a.jar".to_owned(),
                sha1: None,
                size: None,
                required: true,
            },
            super::super::PackFile {
                path: "mods/b.jar".to_owned(),
                url: "https://example.invalid/b.jar".to_owned(),
                sha1: None,
                size: None,
                required: true,
            },
            super::super::PackFile {
                path: "config/c.toml".to_owned(),
                url: "https://example.invalid/c.toml".to_owned(),
                sha1: None,
                size: None,
                required: true,
            },
        ];
        let map = summarize_by_top_dir(&pack);
        assert_eq!(map.get("mods"), Some(&2));
        assert_eq!(map.get("config"), Some(&1));
    }
}
