//! 加载器版本列表的磁盘缓存。
//!
//! 版本列表变化很慢（比原版清单还慢），但加载器的元数据服务偶尔会抽风或整个
//! 连不上。这里把 `(加载器, 原版版本) -> 版本列表` 落到 `meta/loader-versions/`，
//! 联网拿不到时还能用旧的，至少让人把实例建起来。
//!
//! 缓存文件是纯 json：`{"fetched": <unix 秒>, "versions": [{"version","stable"}]}`。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::core::config::{Paths, atomic_write};
use crate::core::instance::LoaderKind;
use crate::core::loader::LoaderVersion;

/// 超过这个时间的缓存仍然会给用户看，但会标注更新时间。
pub const FRESH_FOR: u64 = 24 * 3600;

#[derive(Debug, Serialize, Deserialize)]
struct Item {
    version: String,
    stable: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct File {
    fetched: u64,
    versions: Vec<Item>,
}

/// 从磁盘读到的一份列表。
#[derive(Debug, Clone)]
pub struct Hit {
    pub versions: Vec<LoaderVersion>,
    /// 写入缓存的时间（unix 秒）。
    pub fetched: u64,
}

impl Hit {
    pub fn age_secs(&self) -> u64 {
        now_secs().saturating_sub(self.fetched)
    }

    pub fn is_fresh(&self) -> bool {
        self.age_secs() < FRESH_FOR
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn kind_key(kind: LoaderKind) -> &'static str {
    match kind {
        LoaderKind::None => "vanilla",
        LoaderKind::Fabric => "fabric",
        LoaderKind::Quilt => "quilt",
        LoaderKind::NeoForge => "neoforge",
        LoaderKind::Forge => "forge",
    }
}

fn dir(paths: &Paths) -> PathBuf {
    paths.meta_dir().join("loader-versions")
}

fn path_of(paths: &Paths, kind: LoaderKind, minecraft: &str) -> PathBuf {
    // 版本号里有 `.`、`-`，换掉路径分隔符就够了。
    let mc = minecraft.replace(['/', '\\'], "_");
    dir(paths).join(format!("{}-{mc}.json", kind_key(kind)))
}

/// 读缓存，不判断新旧；文件坏了就当没有。
pub fn load(paths: &Paths, kind: LoaderKind, minecraft: &str) -> Option<Hit> {
    let path = path_of(paths, kind, minecraft);
    let text = std::fs::read_to_string(&path).ok()?;
    let file: File = match serde_json::from_str(&text) {
        Ok(file) => file,
        Err(err) => {
            warn!(?path, %err, "loader version cache is corrupt, ignoring");
            return None;
        }
    };
    Some(Hit {
        versions: file
            .versions
            .into_iter()
            .map(|item| LoaderVersion {
                version: item.version,
                stable: item.stable,
            })
            .collect(),
        fetched: file.fetched,
    })
}

pub fn store(
    paths: &Paths,
    kind: LoaderKind,
    minecraft: &str,
    versions: &[LoaderVersion],
) -> Result<()> {
    // 空列表不落盘：一次解析失误不该被写进缓存、然后拖一天。
    if versions.is_empty() {
        return Ok(());
    }
    let path = path_of(paths, kind, minecraft);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let file = File {
        fetched: now_secs(),
        versions: versions
            .iter()
            .map(|v| Item {
                version: v.version.clone(),
                stable: v.stable,
            })
            .collect(),
    };
    let text = serde_json::to_string(&file).context("failed to encode loader version cache")?;
    atomic_write(&path, text.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("mc-launcher-loader-cache-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        }
    }

    #[test]
    fn round_trips_and_reads_back() {
        let paths = temp_paths("roundtrip");
        let versions = vec![
            LoaderVersion {
                version: "26.1.2.127".into(),
                stable: true,
            },
            LoaderVersion {
                version: "26.1.2.99-beta".into(),
                stable: false,
            },
        ];
        store(&paths, LoaderKind::NeoForge, "26.1.2", &versions).unwrap();
        let hit = load(&paths, LoaderKind::NeoForge, "26.1.2").expect("cache hit");
        assert_eq!(hit.versions, versions);
        assert!(hit.is_fresh());
        assert_eq!(hit.age_secs(), 0);
    }

    #[test]
    fn different_loader_or_version_is_a_miss() {
        let paths = temp_paths("miss");
        store(
            &paths,
            LoaderKind::Fabric,
            "26.3",
            &[LoaderVersion {
                version: "0.20.1".into(),
                stable: true,
            }],
        )
        .unwrap();
        assert!(load(&paths, LoaderKind::Fabric, "26.3").is_some());
        assert!(load(&paths, LoaderKind::Fabric, "1.12.2").is_none());
        assert!(load(&paths, LoaderKind::Quilt, "26.3").is_none());
    }

    #[test]
    fn empty_lists_are_not_written() {
        let paths = temp_paths("empty");
        store(&paths, LoaderKind::NeoForge, "1.21.1", &[]).unwrap();
        assert!(load(&paths, LoaderKind::NeoForge, "1.21.1").is_none());
    }

    #[test]
    fn a_broken_file_is_treated_as_absent() {
        let paths = temp_paths("broken");
        let path = path_of(&paths, LoaderKind::Forge, "1.12.2");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&paths, LoaderKind::Forge, "1.12.2").is_none());
    }
}
