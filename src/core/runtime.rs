//! 下载 Mojang 官方 Java 运行时（launchermeta 的 java-runtime 清单）。
//!
//! 两条网络线索：
//!
//! 1. `.../java-runtime/<哈希>/all.json`：平台 → 组件 → 条目列表，条目里带
//!    该平台该组件的文件清单 URL（每个组件一份）；
//! 2. 文件清单 json：`{"files": {"bin/java": {"type": "file", "executable": true,
//!    "downloads": {"raw": {...}, "lzma": {...}}}, ...}}`。
//!
//! 下载到 `<data>/runtimes/<component>/<平台>-<架构>/`，java 探测模块会自动扫到。
//! 只用 `raw` 包（lzma 解压省那点带宽不值得）。

use std::collections::HashMap;
use std::path::{Component as PathComponent, Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::core::config::{Paths, atomic_write};
use crate::core::download::{DownloadItem, Downloader};
use crate::core::paths::safe_component;
use crate::core::platform::Platform;
use crate::core::progress::Stage;

/// java-runtime 清单地址（Mojang 的哈希前缀是固定的版本）。
pub const RUNTIME_MANIFEST_URL: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";
/// 清单缓存文件名。
pub const RUNTIME_MANIFEST_FILE: &str = "java-runtime-all.json";
/// 清单缓存有效期：一天。
pub const RUNTIME_MANIFEST_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// 布局（目录 / 软链 / 可执行位）已经应用过的标记文件。
const LAYOUT_MARKER: &str = ".layout-ok";

/// `all.json`：平台 → 组件 → 条目。
#[derive(Debug, Clone, Deserialize)]
pub struct AllManifest {
    #[serde(flatten)]
    pub platforms: HashMap<String, HashMap<String, Vec<RuntimeEntry>>>,
}

/// 某个平台某个组件的一条记录（通常只有一个）。
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeEntry {
    pub manifest: RuntimeFileRef,
    #[serde(default)]
    pub version: RuntimeVersion,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeFileRef {
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RuntimeVersion {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub released: String,
}

/// 单个组件的文件清单。
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeFiles {
    pub files: HashMap<String, RuntimeFile>,
}

/// 清单里的一个文件 / 目录 / 链接。
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeFile {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub downloads: Option<RuntimeDownloads>,
    #[serde(default)]
    pub executable: bool,
    /// 链接目标（相对路径）。
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RuntimeDownloads {
    #[serde(default)]
    pub raw: Option<RuntimeDownload>,
    #[serde(default)]
    pub lzma: Option<RuntimeDownload>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeDownload {
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub size: u64,
    pub url: String,
}

/// 平台在清单里的键名。
pub fn platform_key(platform: Platform) -> &'static str {
    match (platform.os_name(), platform.arch_name()) {
        // Mojang 清单里 64 位 Windows 的键是 `windows-x64`，不是 `windows`。
        ("windows", "x86") => "windows-x86",
        ("windows", "arm64") => "windows-arm64",
        ("windows", _) => "windows-x64",
        ("osx", "arm64") => "mac-os-arm64",
        ("osx", _) => "mac-os",
        // 32 位 Linux 在清单里是 `linux-i386`；Mojang 没有公开的 linux-arm64 运行时。
        ("linux", "x86") => "linux-i386",
        _ => "linux",
    }
}

/// 运行时安装目录：`<data>/runtimes/<component>/<平台>-<架构>`。
///
/// `component` 来自远程清单 / 版本 json，必须是干净的单段目录名；
/// 不合法时返回错误，绝不静默换成别的目录。
pub fn runtime_dir(paths: &Paths, component: &str, platform: Platform) -> Result<PathBuf> {
    let component = safe_component(component)?;
    Ok(paths.runtimes_dir().join(component).join(format!(
        "{}-{}",
        platform.os_name(),
        platform.arch_name()
    )))
}

/// 已经装好（`release` 和 `bin/java` 都在）。
pub fn is_installed(dir: &Path, platform: Platform) -> bool {
    dir.join("release").is_file() && dir.join("bin").join(platform.java_exe()).is_file()
}

/// 读清单：一天内直接用缓存，过期重新拉。
pub async fn load_manifest(downloader: &Downloader, paths: &Paths) -> Result<AllManifest> {
    let path = paths.meta_dir().join(RUNTIME_MANIFEST_FILE);
    let stale = match tokio::fs::metadata(&path)
        .await
        .and_then(|meta| meta.modified())
    {
        Ok(modified) => modified
            .elapsed()
            .map(|age| age > RUNTIME_MANIFEST_TTL)
            .unwrap_or(true),
        Err(_) => true,
    };
    if !stale
        && let Ok(bytes) = tokio::fs::read(&path).await
        && let Ok(manifest) = serde_json::from_slice::<AllManifest>(&bytes)
    {
        debug!(path = %path.display(), "java runtime manifest cache hit");
        return Ok(manifest);
    }

    info!(
        url = RUNTIME_MANIFEST_URL,
        "downloading java runtime manifest"
    );
    let bytes = downloader
        .fetch_bytes(RUNTIME_MANIFEST_URL)
        .await
        .context("failed to download java runtime manifest")?;
    let manifest: AllManifest =
        serde_json::from_slice(&bytes).context("failed to parse java runtime manifest")?;
    atomic_write(&path, &bytes).with_context(|| {
        format!(
            "failed to write java runtime manifest cache: {}",
            path.display()
        )
    })?;
    Ok(manifest)
}

/// 某个平台有哪些运行时组件，给「找不到组件」时的提示用。
pub fn available_components(manifest: &AllManifest, platform: Platform) -> Vec<&str> {
    let key = platform_key(platform);
    let mut names: Vec<&str> = manifest
        .platforms
        .get(key)
        .map(|components| components.keys().map(String::as_str).collect())
        .unwrap_or_default();
    names.sort_unstable();
    names
}

/// 从版本 json 推运行时组件名；老 json 没有字段时用 `jre-legacy`。
pub fn component_for_version(json: &crate::core::version::VersionJson) -> String {
    json.java_version
        .as_ref()
        .map(|java| java.component.trim())
        .filter(|component| !component.is_empty())
        .unwrap_or("jre-legacy")
        .to_owned()
}

/// 确保某个组件已下载并解压到本地，返回安装目录。
/// Java 主版本 → Mojang 运行时组件名。
///
/// 版本 json 里的 `javaVersion.component` 才是权威值，这个表只是兜底
/// （老 json 没有 component 字段，或者调用方只知道主版本）。
pub fn component_for_major(major: u32) -> Option<&'static str> {
    match major {
        8 => Some("jre-legacy"),
        16 => Some("java-runtime-alpha"),
        17 => Some("java-runtime-beta"),
        21 => Some("java-runtime-delta"),
        25 => Some("java-runtime-epsilon"),
        _ => None,
    }
}

pub async fn ensure_runtime(
    downloader: &Downloader,
    paths: &Paths,
    component: &str,
    platform: Platform,
) -> Result<PathBuf> {
    let manifest = load_manifest(downloader, paths).await?;
    let key = platform_key(platform);
    let Some(entries) = manifest.platforms.get(key).and_then(|m| m.get(component)) else {
        let available = available_components(&manifest, platform);
        bail!(
            "runtime manifest has no {key} / {component}; available components for this platform: {}",
            available.join(", ")
        );
    };
    let entry = entries
        .first()
        .with_context(|| format!("{key} / {component} has no entries"))?;

    let dir = runtime_dir(paths, component, platform)?;
    if is_installed(&dir, platform) && dir.join(LAYOUT_MARKER).is_file() {
        info!(component, dir = %dir.display(), "runtime already installed, skipping");
        return Ok(dir);
    }

    info!(
        component,
        version = %entry.version.name,
        released = %entry.version.released,
        "downloading java runtime"
    );
    let bytes = downloader
        .fetch_bytes(&entry.manifest.url)
        .await
        .with_context(|| {
            format!("failed to download runtime file manifest: {key} / {component}")
        })?;
    let files: RuntimeFiles = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse runtime file manifest: {component}"))?;

    let items = build_items(&dir, &files);
    info!(
        component,
        files = items.len(),
        "runtime file count to download"
    );
    downloader.stage(Stage::Runtime).download_all(items).await?;

    apply_layout(&dir, &files, platform).await?;
    // 记一笔布局已应用，下次就不用再费劲判断哪些软链缺了。
    tokio::fs::write(dir.join(LAYOUT_MARKER), b"1")
        .await
        .with_context(|| format!("failed to write layout marker: {}", dir.display()))?;
    if !is_installed(&dir, platform) {
        bail!(
            "runtime downloaded but directory is incomplete: {} (missing release or bin/java)",
            dir.display()
        );
    }
    info!(component, dir = %dir.display(), "java runtime installed");
    Ok(dir)
}

/// 文件清单 → 下载任务；只取 `raw` 包，并且拒绝越界路径。
pub fn build_items(dir: &Path, files: &RuntimeFiles) -> Vec<DownloadItem> {
    let mut items = Vec::new();
    for (relative, file) in &files.files {
        if file.kind != "file" {
            continue;
        }
        let Some(relative) = safe_relative(relative) else {
            warn!(
                path = relative,
                "suspicious path in runtime file manifest, skipping"
            );
            continue;
        };
        let Some(download) = file.downloads.as_ref().and_then(|d| d.raw.as_ref()) else {
            continue;
        };
        items.push(DownloadItem::new(
            download.url.clone(),
            download.sha1.clone(),
            download.size,
            dir.join(relative),
        ));
    }
    items
}

/// 建目录、建软链、加可执行位（下载本身已经把文件落盘）。
pub async fn apply_layout(dir: &Path, files: &RuntimeFiles, platform: Platform) -> Result<()> {
    for (relative, file) in &files.files {
        let Some(relative) = safe_relative(relative) else {
            continue;
        };
        let path = dir.join(relative);
        match file.kind.as_str() {
            "directory" => {
                tokio::fs::create_dir_all(&path)
                    .await
                    .with_context(|| format!("failed to create directory: {}", path.display()))?;
            }
            "file" => {
                if file.executable {
                    Platform::make_executable(&path).with_context(|| {
                        format!("failed to set executable bit: {}", path.display())
                    })?;
                }
            }
            "link" => {
                let Some(target) = &file.target else {
                    continue;
                };
                let raw_target = Path::new(target);
                let Some(resolved) = resolve_link(dir, &path, raw_target) else {
                    warn!(
                        path = %path.display(),
                        target,
                        "runtime link escapes install directory, skipping"
                    );
                    continue;
                };
                link_file(raw_target, &path, &resolved, platform).await?;
            }
            other => {
                debug!(kind = other, path = %relative.display(), "ignoring unknown runtime entry type")
            }
        }
    }
    Ok(())
}

/// 相对于运行时的目录创建软链（Windows 上退化成复制）。
///
/// `raw_target` 是清单里的原样写法（可能带 `..`，例如
/// `lib/amd64/server/libjsig.so → ../libjsig.so`），软链要按它原样创建；
/// `resolved` 是算好的、确认没跑出安装目录的绝对路径，Windows 复制用。
async fn link_file(
    raw_target: &Path,
    link: &Path,
    resolved: &Path,
    platform: Platform,
) -> Result<()> {
    if let Some(parent) = link.parent() {
        tokio::fs::create_dir_all(parent).await.with_context(|| {
            format!(
                "failed to create link parent directory: {}",
                parent.display()
            )
        })?;
    }
    let _ = tokio::fs::remove_file(link).await;
    #[cfg(unix)]
    {
        let _ = (resolved, platform);
        std::os::unix::fs::symlink(raw_target, link).with_context(|| {
            format!(
                "failed to create symlink: {} -> {}",
                link.display(),
                raw_target.display()
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = (raw_target, platform);
        tokio::fs::copy(resolved, link)
            .await
            .with_context(|| format!("failed to copy link target: {}", link.display()))?;
    }
    Ok(())
}

/// 把链接目标按「相对于链接所在目录」解析，并确认没有跑出安装目录。
fn resolve_link(dir: &Path, link: &Path, raw_target: &Path) -> Option<PathBuf> {
    let parent = link.parent()?;
    let resolved = normalize_path(&parent.join(raw_target))?;
    if resolved.starts_with(dir) {
        Some(resolved)
    } else {
        None
    }
}

/// 消掉路径里的 `.` 和 `..`；越到根之前还继续 `..` 就返回 None。
fn normalize_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            PathComponent::Prefix(_) | PathComponent::RootDir => {
                out.push(component.as_os_str());
            }
            PathComponent::CurDir => {}
            PathComponent::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            PathComponent::Normal(part) => out.push(part),
        }
    }
    Some(out)
}

/// 只接受普通相对路径（拒绝绝对路径、`..`、盘符）。
fn safe_relative(path: &str) -> Option<&Path> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() {
        return None;
    }
    for component in path.components() {
        match component {
            PathComponent::Normal(_) => {}
            _ => return None,
        }
    }
    Some(path)
}

/// 本机运行时的「新鲜度」：给 CLI 打印用。
pub fn cache_age(paths: &Paths) -> Option<Duration> {
    let path = paths.meta_dir().join(RUNTIME_MANIFEST_FILE);
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    SystemTime::now().duration_since(modified).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &str = r#"{
        "linux": {
            "jre-legacy": [
                {"manifest": {"sha1": "abc", "size": 12, "url": "https://example.invalid/jre-legacy.json"},
                 "version": {"name": "8u202", "released": "2020-01-01T00:00:00+00:00"}}
            ]
        },
        "windows-x86": {
            "jre-legacy": [
                {"manifest": {"sha1": "def", "size": 13, "url": "https://example.invalid/win.json"},
                 "version": {"name": "8u202", "released": "2020-01-01T00:00:00+00:00"}}
            ]
        }
    }"#;

    const FILES: &str = r#"{
        "files": {
            "bin": {"type": "directory"},
            "bin/java": {"type": "file", "executable": true,
                "downloads": {"raw": {"sha1": "aa", "size": 3, "url": "https://example.invalid/java"}}},
            "lib/modules": {"type": "file",
                "downloads": {"raw": {"sha1": "bb", "size": 4, "url": "https://example.invalid/modules"}}},
            "lib/conf": {"type": "link", "target": "lib/modules"},
            "lib/sub/thing": {"type": "link", "target": "../target"},
            "release": {"type": "file", "executable": false,
                "downloads": {"raw": {"sha1": "cc", "size": 5, "url": "https://example.invalid/release"}}}
        }
    }"#;

    #[test]
    fn platform_keys_match_manifest_layout() {
        let key = |os: &str, arch: &str| platform_key(Platform::detect(os, arch).unwrap());
        assert_eq!(key("linux", "x86_64"), "linux");
        assert_eq!(key("linux", "x86"), "linux-i386");
        assert_eq!(key("windows", "x86_64"), "windows-x64");
        assert_eq!(key("windows", "x86"), "windows-x86");
        assert_eq!(key("windows", "arm64"), "windows-arm64");
        assert_eq!(key("osx", "x86_64"), "mac-os");
        assert_eq!(key("osx", "arm64"), "mac-os-arm64");
    }

    #[test]
    fn parses_all_manifest_and_lists_components() {
        let manifest: AllManifest = serde_json::from_str(ALL).unwrap();
        assert_eq!(manifest.platforms.len(), 2);
        let linux = Platform::detect("linux", "x86_64").unwrap();
        assert_eq!(available_components(&manifest, linux), vec!["jre-legacy"]);
        let win = Platform::detect("windows", "x86").unwrap();
        assert_eq!(available_components(&manifest, win), vec!["jre-legacy"]);
        let osx = Platform::detect("osx", "arm64").unwrap();
        assert!(available_components(&manifest, osx).is_empty());

        let entry = &manifest.platforms["linux"]["jre-legacy"][0];
        assert_eq!(entry.version.name, "8u202");
        assert_eq!(
            entry.manifest.url,
            "https://example.invalid/jre-legacy.json"
        );
    }

    #[test]
    fn builds_download_items_for_files_only() {
        let files: RuntimeFiles = serde_json::from_str(FILES).unwrap();
        let dir = PathBuf::from("/tmp/mc-runtime-test");
        let items = build_items(&dir, &files);
        assert_eq!(items.len(), 3);
        let java = items
            .iter()
            .find(|item| item.dest == dir.join("bin/java"))
            .unwrap();
        assert_eq!(java.url, "https://example.invalid/java");
        assert_eq!(java.sha1, "aa");
        // 目录和链接不产生下载任务。
        assert!(!items.iter().any(|item| item.dest.ends_with("conf")));
    }

    #[test]
    fn resolves_parent_dir_link_targets_inside_the_runtime() {
        let dir = PathBuf::from("/tmp/rt");
        let link = dir.join("lib/amd64/server/libjsig.so");
        assert_eq!(
            resolve_link(&dir, &link, Path::new("../libjsig.so")).unwrap(),
            dir.join("lib/amd64/libjsig.so")
        );
        assert_eq!(
            resolve_link(&dir, &link, Path::new("jcontrol")).unwrap(),
            dir.join("lib/amd64/server/jcontrol")
        );
        // 跑出安装目录的要拒绝。
        assert!(resolve_link(&dir, &link, Path::new("../../../../etc/passwd")).is_none());
        assert!(resolve_link(&dir, &dir.join("x"), Path::new("/etc/passwd")).is_none());
    }

    #[test]
    fn rejects_escaping_paths() {
        assert!(safe_relative("bin/java").is_some());
        assert!(safe_relative("../evil").is_none());
        assert!(safe_relative("/etc/passwd").is_none());
        assert!(safe_relative("a/../../b").is_none());
        assert!(safe_relative("").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn apply_layout_creates_dirs_links_and_exec_bits() {
        let root =
            std::env::temp_dir().join(format!("mc_launcher_runtime_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let files: RuntimeFiles = serde_json::from_str(FILES).unwrap();
        let dir = root.join("jre");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("bin/java"), b"x").unwrap();
        std::fs::write(dir.join("lib/target"), b"t").unwrap();
        std::fs::write(dir.join("lib/modules"), b"m").unwrap();
        std::fs::write(dir.join("release"), b"r").unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime
            .block_on(apply_layout(
                &dir,
                &files,
                Platform::detect("linux", "x86_64").unwrap(),
            ))
            .unwrap();

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("bin/java"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "bin/java should be executable");
        let link = std::fs::symlink_metadata(dir.join("lib/conf")).unwrap();
        assert!(link.file_type().is_symlink());

        // 带 `..` 的目标要按「链接所在目录」解析，并且原样建成软链。
        let nested = std::fs::symlink_metadata(dir.join("lib/sub/thing")).unwrap();
        assert!(nested.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(dir.join("lib/sub/thing")).unwrap(),
            PathBuf::from("../target")
        );
        assert_eq!(
            std::fs::canonicalize(dir.join("lib/sub/thing")).unwrap(),
            std::fs::canonicalize(dir.join("lib/target")).unwrap()
        );
    }

    #[test]
    fn runtime_dir_is_under_data_dir() {
        let paths = Paths {
            config_dir: PathBuf::from("/tmp/c"),
            data_dir: PathBuf::from("/tmp/d"),
        };
        let dir = runtime_dir(
            &paths,
            "jre-legacy",
            Platform::detect("linux", "x86_64").unwrap(),
        )
        .unwrap();
        assert_eq!(
            dir,
            PathBuf::from("/tmp/d/runtimes/jre-legacy/linux-x86_64")
        );
    }

    #[test]
    fn runtime_dir_rejects_unsafe_component() {
        let paths = Paths {
            config_dir: PathBuf::from("/tmp/c"),
            data_dir: PathBuf::from("/tmp/d"),
        };
        let platform = Platform::detect("linux", "x86_64").unwrap();
        for component in [
            "",
            ".",
            "..",
            "../jre",
            "jre/legacy",
            "jre\\legacy",
            "jre legacy",
        ] {
            assert!(
                runtime_dir(&paths, component, platform).is_err(),
                "{component:?} should be rejected"
            );
        }
    }
}
