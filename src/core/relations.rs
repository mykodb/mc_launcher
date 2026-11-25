//! 实例内「本地文件 ↔ 平台项目/版本」的关系缓存。
//!
//! 这个文件是**可随时重建的索引**，不是权威数据：权威永远是 `mods/` 里那些
//! 文件的 sha1。安装成功之后写、扫描到新文件时补、删除文件时从索引层摘掉，
//! 记录写坏了直接当空缓存重建即可。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::market::{MarketPlatform, MarketVersion};

/// 只读这个版本的缓存；版本不符时丢弃重建，不做迁移。
pub const SCHEMA_VERSION: u32 = 1;

/// 平台在缓存里的稳定键。
pub fn platform_key(platform: MarketPlatform) -> &'static str {
    match platform {
        MarketPlatform::Modrinth => "modrinth",
        MarketPlatform::CurseForge => "curseforge",
    }
}

/// 某个平台项目的缓存键：`platform:project_id`。
pub fn project_key(platform: MarketPlatform, project_id: &str) -> String {
    format!("{}:{project_id}", platform_key(platform))
}

/// 一条依赖关系（关系云的基础数据）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationDependency {
    /// 依赖的项目 id（Modrinth 的 base62 / CurseForge 的数字 id）。
    pub project_id: String,
    /// 依赖锁定到的具体版本；`None` 表示只知道项目。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
}

/// 一个本地安装文件对应的平台身份。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationEntry {
    /// `modrinth` / `curseforge`。
    pub platform: String,
    pub project_id: String,
    pub version_id: String,
    /// 展示用版本名，例如 `0.8.13-neoforge`。
    pub version_name: String,
    /// 项目标题。
    pub title: String,
    /// `mods/` 里的文件名（含 `.disabled` 时是改名后的）。
    pub file_name: String,
    /// 文件内容 sha1，缓存真正的键。
    pub sha1: String,
    /// 本文件带来的依赖关系。
    #[serde(default)]
    pub dependencies: Vec<RelationDependency>,
    /// 另一个平台上「名称 + 作者完全一致」的对应项目。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cross: Option<crate::core::market::CrossLink>,
    /// 是否已经查过跨平台对应；查过（无论找没找到）就不再重复请求。
    #[serde(default)]
    pub cross_checked: bool,
    /// 平台项目详情页地址；CurseForge 要先查到 slug 才能拼出来。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl RelationEntry {
    /// 从市场版本信息构造一条关系记录。
    pub fn from_version(
        platform: MarketPlatform,
        title: &str,
        version: &MarketVersion,
        file_name: &str,
    ) -> Self {
        Self {
            platform: platform_key(platform).to_owned(),
            project_id: String::new(),
            version_id: version.id.clone(),
            version_name: version.name.clone(),
            title: title.to_owned(),
            file_name: file_name.to_owned(),
            sha1: version.sha1.clone().unwrap_or_default(),
            dependencies: Vec::new(),
            cross: None,
            cross_checked: false,
            url: None,
        }
    }
}

/// 整个实例的关系缓存。
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Relations {
    #[serde(default)]
    pub schema_version: u32,
    /// `sha1 → 身份`。
    #[serde(default)]
    pub files: BTreeMap<String, RelationEntry>,
}

impl Relations {
    fn empty() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            files: BTreeMap::new(),
        }
    }

    /// `<instance>/.mc_launcher/cache/relations.json`。
    pub fn path(instance_dir: &Path) -> PathBuf {
        instance_dir
            .join(".mc_launcher")
            .join("cache")
            .join("relations.json")
    }

    /// 读缓存；文件不存在、JSON 坏、版本不符都当空缓存。
    pub fn load(instance_dir: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(Self::path(instance_dir)) else {
            return Self::empty();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(relations) if relations.schema_version == SCHEMA_VERSION => relations,
            _ => Self::empty(),
        }
    }

    /// 原子写回：先写 `.tmp` 再 rename，写一半断电也不会毁掉旧文件。
    pub fn save(&self, instance_dir: &Path) -> Result<()> {
        let path = Self::path(instance_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// 记一条关系（按 sha1 去重）。
    pub fn record(&mut self, entry: RelationEntry) {
        self.files.insert(entry.sha1.clone(), entry);
    }

    /// 按 `platform:project_id` 建索引，市场卡片用它判断「已安装」。
    pub fn by_project(&self) -> BTreeMap<String, &RelationEntry> {
        let mut map = BTreeMap::new();
        for entry in self.files.values() {
            let key = format!("{}:{}", entry.platform, entry.project_id);
            map.entry(key).or_insert(entry);
        }
        map
    }
}
