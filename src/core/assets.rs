//! 资源（assets）：索引 + 对象文件，以及老版本的 virtual / resources 目录。
//!
//! 资源是纯客户端素材（贴图、音效、语言文件）。缺了游戏不一定崩，但界面会花、
//! 没声音，所以算进「启动前就绪」的一部分。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::core::config::Paths;
use crate::core::download::{DownloadItem, Downloader};
use crate::core::paths::{safe_file_name, safe_join};
use crate::core::progress::Stage;
use crate::core::version::VersionJson;

/// 对象文件的基本地址；镜像映射由 `download::Source` 负责。
pub const OBJECTS_BASE: &str = "https://resources.download.minecraft.net";

/// 资源索引里的一条对象。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    pub size: u64,
}

/// 资源索引文件（`assets/indexes/<id>.json`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndexFile {
    #[serde(default)]
    pub objects: HashMap<String, AssetObject>,
    /// 极老版本（alpha 时代）：资源要摆进游戏目录的 `resources/`。
    #[serde(default)]
    pub map_to_resources: bool,
    /// 1.6 时代：资源要平铺到 `virtual/<id>/`，游戏读的是那个目录。
    #[serde(default, rename = "virtual")]
    pub virtual_: bool,
}

/// 索引文件路径：`<data>/assets/indexes/<id>.json`。
pub fn index_path(paths: &Paths, id: &str) -> PathBuf {
    paths
        .assets_dir()
        .join("indexes")
        .join(format!("{id}.json"))
}

/// 对象文件路径：`<data>/assets/objects/<前两位>/<hash>`。
pub fn object_path(paths: &Paths, hash: &str) -> PathBuf {
    let (prefix, _) = hash.split_at(2.min(hash.len()));
    paths.assets_dir().join("objects").join(prefix).join(hash)
}

/// 老版本的游戏虚拟资源目录：`<data>/assets/virtual/<id>`。
pub fn virtual_dir(paths: &Paths, id: &str) -> PathBuf {
    paths.assets_dir().join("virtual").join(id)
}

/// 下载资源索引（如果还没有），返回解析后的索引。
pub async fn load_index(
    downloader: &Downloader,
    paths: &Paths,
    json: &VersionJson,
) -> Result<Option<(String, AssetIndexFile)>> {
    let Some(index) = &json.asset_index else {
        // 1.6 之前根本没有 assetIndex，只有一个 `assets: "legacy"`。
        if json.assets.as_deref() == Some("legacy") || json.is_legacy_assets() {
            warn!(version = %json.id, "no asset index for this version (pre-1.6), skipping asset download");
        }
        return Ok(None);
    };
    if index.url.is_empty() {
        bail!("asset index {} has no url", index.id);
    }

    // `assetIndex.id` 会拼成 `assets/indexes/<id>.json`，只允许单段文件名。
    let index_id =
        safe_file_name(&index.id).with_context(|| format!("asset index id 非法：{}", index.id))?;
    let path = index_path(paths, &index_id);
    if let Ok(bytes) = tokio::fs::read(&path).await
        && let Ok(parsed) = parse_index(bytes).await
    {
        return Ok(Some((index_id.clone(), parsed)));
    }

    downloader
        .download_file(&DownloadItem::new(
            index.url.clone(),
            index.sha1.clone(),
            index.size,
            path.clone(),
        ))
        .await?;
    let bytes = tokio::fs::read(&path)
        .await
        .with_context(|| format!("failed to read asset index: {}", path.display()))?;
    let parsed = parse_index(bytes)
        .await
        .with_context(|| format!("failed to parse asset index: {}", index_id))?;
    Ok(Some((index_id, parsed)))
}

/// 下载资源对象，并按需要摆好 virtual / resources 目录。
pub async fn ensure_assets(
    downloader: &Downloader,
    paths: &Paths,
    json: &VersionJson,
) -> Result<usize> {
    let Some((id, index)) = load_index(downloader, paths, json).await? else {
        return Ok(0);
    };
    // 索引里可能有上万个对象；后面布置老格式目录只是借用，不必为了闭包克隆整份索引。
    let index = Arc::new(index);
    if index.objects.is_empty() {
        info!(assets = %id, "asset index is empty, skipping");
        return Ok(0);
    }

    // hash 也是远程数据：object_path 会拿前两位当目录、整个 hash 当文件名，
    // 非十六进制（带 `/`、`..`）的 hash 能拼出越界路径，直接拒绝整份索引。
    for (name, object) in &index.objects {
        if !is_hex_hash(&object.hash) {
            bail!("资源索引里的 sha1 非法：{name} -> {}", object.hash);
        }
    }

    let mut items = Vec::with_capacity(index.objects.len());
    for object in index.objects.values() {
        let name = &object.hash;
        if name.len() < 2 {
            warn!(assets = %id, "asset object hash too short, skipping: {name}");
            continue;
        }
        let prefix = &name[0..2];
        items.push(DownloadItem::new(
            format!("{OBJECTS_BASE}/{prefix}/{name}"),
            object.hash.clone(),
            object.size,
            object_path(paths, name),
        ));
    }
    let total_bytes: u64 = items.iter().map(|item| item.size).sum();
    info!(
        assets = %id,
        objects = items.len(),
        total_mb = total_bytes / (1024 * 1024),
        "preparing asset files"
    );
    downloader.stage(Stage::Assets).download_all(items).await?;

    if index.virtual_ || index.map_to_resources {
        // 数万个对象逐个建目录 + 建链，是整条 assets 步骤里唯一的同步重活：
        // 放到阻塞线程池里跑，别卡住 runtime 上的下载/界面任务。
        let paths_for_layout = paths.clone();
        let index_for_layout = Arc::clone(&index);
        let id_for_layout = id.clone();
        let version_id = json.id.clone();
        let (virtual_files, virtual_path, resources_path) =
            crate::core::run_blocking("布置老版本资源目录", move || {
                layout_legacy_dirs(
                    &paths_for_layout,
                    &index_for_layout,
                    &id_for_layout,
                    &version_id,
                )
            })
            .await??;
        if let Some(dir) = virtual_path {
            info!(assets = %id, dir = %dir.display(), files = virtual_files, "virtual assets dir ready");
        }
        if let Some(dir) = resources_path {
            info!(assets = %id, dir = %dir.display(), "resources dir ready");
        }
    }

    Ok(index.objects.len())
}

/// 解析资源索引 JSON。索引文件可能有几 MB（上万个对象），解析放到阻塞线程池里做。
async fn parse_index(bytes: Vec<u8>) -> Result<AssetIndexFile> {
    crate::core::run_blocking("解析资源索引", move || {
        serde_json::from_slice::<AssetIndexFile>(&bytes)
    })
    .await?
    .map_err(|err| anyhow::anyhow!("failed to parse asset index: {err}"))
}

/// 布置老版本的 `virtual/<id>/` 和 `resources/` 目录。
///
/// 纯同步实现，由 [`ensure_assets`] 放进 `spawn_blocking`：每个对象都要建父目录
/// 再建链，对象上万时是明显的阻塞活。返回（virtual 文件数, virtual 目录, resources 目录）。
fn layout_legacy_dirs(
    paths: &Paths,
    index: &AssetIndexFile,
    id: &str,
    version_id: &str,
) -> Result<(usize, Option<PathBuf>, Option<PathBuf>)> {
    let mut virtual_files = 0;
    let mut virtual_path = None;
    if index.virtual_ {
        let dir = virtual_dir(paths, id);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create virtual assets dir: {}", dir.display()))?;
        for (name, object) in &index.objects {
            let target = object_path(paths, &object.hash);
            // 键名允许 `minecraft/sounds/...`，但不能绝对路径或含 `..`。
            let link =
                safe_join(&dir, name).with_context(|| format!("资源索引对象路径非法：{name}"))?;
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!(
                        "failed to create virtual assets subdir: {}",
                        parent.display()
                    )
                })?;
            }
            link_into(&target, &link)?;
            virtual_files += 1;
        }
        virtual_path = Some(dir);
    }
    let mut resources_path = None;
    if index.map_to_resources {
        let dir = paths.instances_dir().join(version_id).join("resources");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create resources dir: {}", dir.display()))?;
        for (name, object) in &index.objects {
            let link =
                safe_join(&dir, name).with_context(|| format!("资源索引对象路径非法：{name}"))?;
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent)?;
            }
            link_into(&object_path(paths, &object.hash), &link)?;
        }
        resources_path = Some(dir);
    }
    Ok((virtual_files, virtual_path, resources_path))
}

/// sha1 只允许十六进制（Mojang 给的是小写 40 位，这里不强制长度）。
fn is_hex_hash(hash: &str) -> bool {
    !hash.is_empty() && hash.chars().all(|c| c.is_ascii_hexdigit())
}

/// 把对象文件链接到目标位置（Windows 上退化成复制）。
fn link_into(target: &Path, link: &Path) -> Result<()> {
    let _ = std::fs::remove_file(link);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
            .with_context(|| format!("failed to create asset symlink: {}", link.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(target, link)
            .with_context(|| format!("failed to copy asset: {}", link.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_INDEX: &str = r#"{
        "objects": {
            "minecraft/sounds/step/grass1.ogg": {"hash": "b62ca8ecbe7b7b7a1c1c2b6b0f5b0d2b1a3c4d5e", "size": 9101},
            "icons/icon_128x128.png": {"hash": "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d", "size": 1024}
        }
    }"#;

    fn paths() -> Paths {
        Paths {
            config_dir: PathBuf::from("/tmp/mc-test-config"),
            data_dir: PathBuf::from("/tmp/mc-test-data"),
        }
    }

    #[test]
    fn parses_index_objects() {
        let index: AssetIndexFile = serde_json::from_str(SAMPLE_INDEX).unwrap();
        assert_eq!(index.objects.len(), 2);
        assert!(!index.virtual_);
        let object = index.objects.get("icons/icon_128x128.png").unwrap();
        assert_eq!(object.size, 1024);
    }

    #[test]
    fn object_path_splits_first_two_chars() {
        let path = object_path(&paths(), "b62ca8ecbe7b7b7a1c1c2b6b0f5b0d2b1a3c4d5e");
        assert!(path.ends_with("objects/b6/b62ca8ecbe7b7b7a1c1c2b6b0f5b0d2b1a3c4d5e"));
        // 短 hash 不 panic。
        let short = object_path(&paths(), "ab");
        assert!(short.ends_with("objects/ab/ab"));
    }

    #[cfg(unix)]
    #[test]
    fn links_virtual_assets() {
        let root = std::env::temp_dir().join(format!("mc_launcher_assets_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("cfg"),
            data_dir: root.join("data"),
        };
        std::fs::create_dir_all(paths.assets_dir().join("virtual/1.6")).unwrap();
        let object = object_path(&paths, "b62ca8ecbe7b7b7a1c1c2b6b0f5b0d2b1a3c4d5e");
        std::fs::create_dir_all(object.parent().unwrap()).unwrap();
        std::fs::write(&object, b"ogg").unwrap();

        let link = virtual_dir(&paths, "1.6").join("minecraft/sounds/step/grass1.ogg");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        link_into(&object, &link).unwrap();
        assert_eq!(std::fs::read(&link).unwrap(), b"ogg");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn layout_legacy_dirs_links_virtual_and_resources() {
        let root =
            std::env::temp_dir().join(format!("mc_launcher_assets_layout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("cfg"),
            data_dir: root.join("data"),
        };
        let mut objects = HashMap::new();
        for (index, hash) in [
            "b62ca8ecbe7b7b7a1c1c2b6b0f5b0d2b1a3c4d5e",
            "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d",
        ]
        .into_iter()
        .enumerate()
        {
            let object = object_path(&paths, hash);
            std::fs::create_dir_all(object.parent().unwrap()).unwrap();
            std::fs::write(&object, format!("body-{index}")).unwrap();
            let key = if index == 0 {
                "minecraft/sounds/step/grass1.ogg"
            } else {
                "icons/icon.png"
            };
            objects.insert(
                key.to_owned(),
                AssetObject {
                    hash: hash.to_owned(),
                    size: 6,
                },
            );
        }
        let index = AssetIndexFile {
            objects,
            map_to_resources: true,
            virtual_: true,
        };

        let (virtual_files, virtual_path, resources_path) =
            layout_legacy_dirs(&paths, &index, "1.6", "1.6.4").unwrap();
        assert_eq!(virtual_files, 2);
        assert_eq!(virtual_path, Some(virtual_dir(&paths, "1.6")));
        assert_eq!(
            resources_path,
            Some(paths.instances_dir().join("1.6.4").join("resources"))
        );
        assert_eq!(
            std::fs::read(virtual_dir(&paths, "1.6").join("minecraft/sounds/step/grass1.ogg"))
                .unwrap(),
            b"body-0"
        );
        assert_eq!(
            std::fs::read(
                paths
                    .instances_dir()
                    .join("1.6.4")
                    .join("resources/icons/icon.png")
            )
            .unwrap(),
            b"body-1"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
