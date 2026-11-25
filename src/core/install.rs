//! 把版本 json 变成「要下载哪些文件」，并负责版本 json 自身的缓存。
//!
//! 这里只管「下哪些文件、存到哪」，不负责解压 natives、拼 classpath、启动进程
//! ——那些在 launch 模块。

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use crate::core::config::{Paths, atomic_write};
use crate::core::download::{DownloadItem, DownloadSummary, Downloader, sha1_hex};
use crate::core::meta::VersionManifest;
use crate::core::paths::safe_join;
use crate::core::platform::Platform;
use crate::core::progress::Stage;
use crate::core::version::{Features, VersionJson};

/// 版本 json 的缓存路径：`<data>/versions/<id>/<id>.json`。
pub fn version_json_path(paths: &Paths, id: &str) -> PathBuf {
    paths.versions_dir().join(id).join(format!("{id}.json"))
}

/// 客户端 jar 的路径：`<data>/versions/<id>/<id>.jar`。
pub fn client_jar_path(paths: &Paths, id: &str) -> PathBuf {
    paths.versions_dir().join(id).join(format!("{id}.jar"))
}

/// 取版本 json：本地缓存 sha1 对得上就直接读，否则下载并缓存。
///
/// 加载器版本（`fabric-loader-…`、`neoforge-…`）不在官方清单里，json 是 loader 模块
/// 写进磁盘的；碰到 `inheritsFrom` 会递归合并父版本。
pub async fn load_version_json(
    downloader: &Downloader,
    paths: &Paths,
    manifest: &VersionManifest,
    id: &str,
) -> Result<VersionJson> {
    let mut json = load_one(downloader, paths, manifest, id).await?;
    let mut depth = 0;
    while let Some(parent_id) = json.inherits_from.clone() {
        depth += 1;
        if depth > 8 {
            bail!("`inheritsFrom` nested too deep (>{depth} levels): {id}");
        }
        let parent = load_one(downloader, paths, manifest, &parent_id).await?;
        json = crate::core::version::merge_inherited(&json, &parent);
    }
    Ok(json)
}

/// 读单个版本 json（不处理继承）：先看磁盘，官方清单里有就校验 sha1。
async fn load_one(
    downloader: &Downloader,
    paths: &Paths,
    manifest: &VersionManifest,
    id: &str,
) -> Result<VersionJson> {
    let path = version_json_path(paths, id);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        // 版本 json 是不可变的，sha1 一致就能一直用，不需要 TTL。
        let summary = manifest.get(id);
        let sha1_ok = summary.is_none_or(|summary| {
            summary.sha1.is_empty() || sha1_hex(&bytes).eq_ignore_ascii_case(&summary.sha1)
        });
        if sha1_ok {
            match serde_json::from_slice(&bytes) {
                Ok(json) => return Ok(json),
                Err(error) => {
                    warn!(version = id, path = %path.display(), error = %error, "cached version json failed to parse, re-downloading")
                }
            }
        } else {
            warn!(version = id, path = %path.display(), "cached version json sha1 mismatch, re-downloading");
        }
    }

    let summary = manifest.get(id).with_context(|| {
        format!(
            "version {id} not in the manifest and no usable local copy at {}",
            path.display()
        )
    })?;
    info!(version = id, url = %summary.url, "downloading version json");
    let bytes = downloader
        .fetch_bytes(&summary.url)
        .await
        .with_context(|| format!("failed to download version json: {id}"))?;
    if !summary.sha1.is_empty() {
        let actual = sha1_hex(&bytes);
        if !actual.eq_ignore_ascii_case(&summary.sha1) {
            bail!(
                "version json sha1 mismatch: {id} (expected {}, got {actual})",
                summary.sha1
            );
        }
    }
    let json: VersionJson = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse version json: {id}"))?;
    atomic_write(&path, &bytes)
        .with_context(|| format!("failed to write version json cache: {}", path.display()))?;
    Ok(json)
}

/// 客户端 jar 用哪个版本 id：加载器版本 json 的 `jar` 指向父版本。
pub fn client_jar_id(json: &VersionJson) -> &str {
    json.jar.as_deref().unwrap_or(&json.id)
}

/// 客户端 jar 的路径（考虑 `jar` 指向）。
pub fn client_jar_path_for(paths: &Paths, json: &VersionJson) -> PathBuf {
    client_jar_path(paths, client_jar_id(json))
}

/// 当前平台要下载的客户端文件清单：客户端 jar + 生效的库。
///
/// 旧格式（1.12.2 及更早）的 natives 分类器包不在这里——它们要先解压，
/// 由 launch 模块处理；这里只下载那个库本体的 artifact。
pub fn build_items(
    paths: &Paths,
    json: &VersionJson,
    platform: &Platform,
    features: Features,
) -> Vec<DownloadItem> {
    let mut items = Vec::new();

    match &json.downloads.client {
        Some(client) => items.push(DownloadItem::new(
            client.url.clone(),
            client.sha1.clone(),
            client.size,
            client_jar_path_for(paths, json),
        )),
        None => warn!(version = %json.id, "version json has no client jar download entry"),
    }

    for library in &json.libraries {
        if !library.allows(platform, features) {
            continue;
        }
        let Some(artifact) = library.artifact_for_classpath() else {
            // 只有分类器（natives 解压包）的库在旧格式里很常见。
            continue;
        };
        let Some(relative) = artifact
            .path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| library.maven_path(None))
        else {
            warn!(name = %library.name, "library has no path and no resolvable maven coordinate, skipping");
            continue;
        };
        let url = if artifact.url.is_empty() {
            // 少数第三方库只给坐标，URL 要按 maven 根拼。
            let base = library
                .url
                .as_deref()
                .unwrap_or("https://libraries.minecraft.net")
                .trim_end_matches('/');
            format!("{base}/{}", relative.to_string_lossy())
        } else {
            artifact.url.clone()
        };
        // `artifact.path` 来自远程版本 json，拼盘前必须校验，不能让它用
        // `..` / 绝对路径 / 盘符把文件写到 libraries/ 外面。
        let dest = match safe_join(&paths.libraries_dir(), &relative.to_string_lossy()) {
            Ok(dest) => dest,
            Err(err) => {
                warn!(name = %library.name, "library path is unsafe, skipping: {err}");
                continue;
            }
        };
        items.push(DownloadItem::new(
            url,
            artifact.sha1.clone(),
            artifact.size,
            dest,
        ));
    }

    items
}

/// 下载版本需要的客户端文件（jar + 库）。
pub async fn ensure_version_files(
    downloader: &Downloader,
    paths: &Paths,
    json: &VersionJson,
    platform: &Platform,
    features: Features,
) -> Result<DownloadSummary> {
    let items = build_items(paths, json, platform, features);
    downloader.stage(Stage::Version).download_all(items).await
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

    #[test]
    fn modern_items_cover_client_and_platform_libraries() {
        let json: VersionJson = serde_json::from_str(V26).unwrap();
        let items = build_items(&paths(), &json, &linux(), Features::default());

        // 客户端 jar + Linux 上生效且有本体 artifact 的库。26.3 一共 114 个库，
        // 其中一部分是各平台专属的 natives 库（在 Linux 上被 rules 过滤掉）。
        assert!(items.len() > 50, "actual {}", items.len());
        assert!(
            items
                .iter()
                .any(|item| item.dest.to_string_lossy().contains("/org/lwjgl/lwjgl/")),
            "should include lwjgl itself"
        );
        assert!(
            items
                .iter()
                .any(|item| item.dest.ends_with("versions/26.3/26.3.jar"))
        );
        for item in &items {
            assert!(
                item.dest.starts_with(paths().libraries_dir())
                    || item.dest.starts_with(paths().versions_dir()),
                "unexpected file destination: {}",
                item.dest.display()
            );
            assert!(
                item.sha1.len() == 40,
                "sha1 should be present: {}",
                item.dest.display()
            );
            assert!(item.url.starts_with("https://"), "{}", item.url);
        }
    }

    #[test]
    fn legacy_items_include_natives_bodies_but_not_classifiers() {
        let json: VersionJson = serde_json::from_str(V1122).unwrap();
        let items = build_items(&paths(), &json, &linux(), Features::default());

        // 39 个库 + 客户端 jar，按 Linux 规则筛完仍应接近这个数。
        assert!(items.len() > 25, "actual {}", items.len());
        // 本体 jar 要下；natives-linux 分类器包不在这一批里（留给 launch 解压）。
        assert!(
            !items
                .iter()
                .any(|item| item.dest.to_string_lossy().contains("natives-linux"))
        );
    }

    #[test]
    fn maven_coordinate_is_used_when_path_is_absent() {
        let mut json: VersionJson = serde_json::from_str(V26).unwrap();
        json.downloads.client = None;
        json.libraries
            .retain(|lib| lib.name.starts_with("com.mojang:authlib"));
        let library = json.libraries.first().cloned().unwrap();
        let artifact_path = library.downloads.artifact.as_ref().map(|a| a.path.clone());
        if let Some(artifact) = json.libraries[0].downloads.artifact.as_mut() {
            artifact.path = None;
        }
        let items = build_items(&paths(), &json, &linux(), Features::default());
        assert_eq!(items.len(), 1);
        assert!(
            items[0]
                .dest
                .ends_with("com/mojang/authlib/10.0.77/authlib-10.0.77.jar"),
            "{}",
            items[0].dest.display()
        );
        assert!(
            artifact_path.is_some(),
            "authlib in 26.3 should already have a path"
        );
    }
}
