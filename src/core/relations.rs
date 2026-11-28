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

/// 文件名的「模组身份」：去掉 `.jar` / `.disabled`，再去掉版本号段和加载器后缀，
/// 只留下模组名本身。
///
/// 用来判断「这是不是同一个模组的文件」：
/// - 跨平台重复安装：`sodium-fabric-1.20.1.jar` 与 `Sodium-1.21.1-neoforge.jar` 都是 `sodium`；
/// - 判断某个项目是否已装：`guideme-21.1.22.jar` 对应项目 `guideme`。
///
/// 版本段与加载器段**出现在任意位置**都去掉（`Sodium-neoforge-0.6.13.jar` 的版本在后、
/// `sodium-0.6.13-neoforge.jar` 的版本在中），剩下的词用小写 `-` 连起来。
pub fn file_stem_key(file_name: &str) -> String {
    let mut name = file_name.to_ascii_lowercase();
    if name.ends_with(crate::core::mods::DISABLED_SUFFIX) {
        name.truncate(name.len() - crate::core::mods::DISABLED_SUFFIX.len());
    }
    for suffix in [".jar", ".zip"] {
        if name.ends_with(suffix) {
            name.truncate(name.len() - suffix.len());
            break;
        }
    }
    let mut kept: Vec<String> = Vec::new();
    for part in name.split(['-', '_', ' ', '+']) {
        if part.is_empty() {
            continue;
        }
        // 加载器/网络常见的无意义段。
        if matches!(
            part,
            "fabric" | "forge" | "neoforge" | "quilt" | "common" | "client" | "server" | "v"
        ) {
            continue;
        }
        // `1.21.1`、`0.8.13`、`2.2.43` 这类纯版本段。
        let dotted_version = part.chars().all(|ch| ch.is_ascii_digit() || ch == '.');
        // `mc1.21`、`1.21.2b` 这类带前缀/字母后缀的版本段。
        let mc_version = part
            .strip_prefix("mc")
            .is_some_and(|rest| rest.chars().all(|ch| ch.is_ascii_digit() || ch == '.'));
        let build_version = part.chars().next().is_some_and(|ch| ch.is_ascii_digit())
            && part.chars().all(|ch| {
                ch.is_ascii_digit() || ch == '.' || "abcdefghijklmnopqrstuvwxyz".contains(ch)
            })
            && part.contains(|ch: char| ch == '.' || ch.is_ascii_digit());
        if dotted_version || mc_version || build_version {
            continue;
        }
        kept.push(part.to_owned());
    }
    kept.join("-")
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

    /// 按文件名摘掉关系记录，返回摘掉的条数。
    ///
    /// 模组文件被删除后调用：不摘的话 `by_project()` 还认这个项目，市场卡片就会
    /// 一直显示「已安装」，而 `mods/` 里其实已经没有这个文件了。
    pub fn remove_file_names<S: AsRef<str>>(&mut self, names: &[S]) -> usize {
        let targets: std::collections::HashSet<&str> =
            names.iter().map(|name| name.as_ref()).collect();
        let before = self.files.len();
        self.files
            .retain(|_, entry| !targets.contains(entry.file_name.as_str()));
        before - self.files.len()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用的最小关系记录。
    fn entry(file_name: &str, project_id: &str) -> RelationEntry {
        RelationEntry {
            platform: "modrinth".to_owned(),
            project_id: project_id.to_owned(),
            version_id: "v1".to_owned(),
            version_name: "1.0".to_owned(),
            title: "Demo".to_owned(),
            file_name: file_name.to_owned(),
            sha1: format!("sha1-{file_name}"),
            dependencies: Vec::new(),
            cross: None,
            cross_checked: false,
            url: None,
        }
    }

    #[test]
    fn project_key_uses_project_id_not_version_id() {
        // 市场安装时每条下载都是 `(project_id, MarketVersion)`。关系缓存和「已安装」
        // 索引都按**项目** id 建；版本 id 只存在 `version_id` 字段里。
        // 曾经把 `MarketVersion::id`（版本 id）当成项目 id 上报给界面，导致装完
        // 市场卡片仍显示未安装——这里把这个区分钉死。
        let mut relations = Relations::empty();
        let mut record = entry("sodium.jar", "AANobbMI");
        record.version_id = "SHdS0CCy".to_owned();
        relations.record(record);

        let index = relations.by_project();
        // 市场卡片按项目 id 查得到 → 显示「已安装」。
        assert!(index.contains_key(&project_key(MarketPlatform::Modrinth, "AANobbMI")));
        // 按版本 id 查不到 → 绝不能拿版本 id 建键。
        assert!(!index.contains_key(&project_key(MarketPlatform::Modrinth, "SHdS0CCy")));
    }

    #[test]
    fn file_stem_key_normalizes_versions_and_loaders() {
        // 版本号/加载器出现在哪个位置都要去掉：两个平台的文件名写法差别就这些。
        assert_eq!(file_stem_key("sodium-0.6.13-neoforge.jar"), "sodium");
        assert_eq!(file_stem_key("Sodium-neoforge-0.6.13.jar"), "sodium");
        assert_eq!(file_stem_key("jei-1.21.1-forge-19.2.20.jar"), "jei");
        assert_eq!(file_stem_key("guideme-21.1.22.jar"), "guideme");
        assert_eq!(file_stem_key("Cucumber-1.21.1-8.0.16.jar"), "cucumber");
        // 名字带数字但不全是版本（`ae2`）保留。
        assert_eq!(
            file_stem_key("appliedenergistics2-19.2.20.jar"),
            "appliedenergistics2"
        );
        assert_eq!(file_stem_key("ae2wtlib-19.5.1.jar"), "ae2wtlib");
        // 不同模组不会被误并到一起。
        assert_ne!(
            file_stem_key("sodium-0.6.13-neoforge.jar"),
            file_stem_key("iris-1.8.14-neoforge.jar")
        );
    }

    #[test]
    fn removing_file_names_clears_project_index() {
        let mut relations = Relations::empty();
        relations.record(entry("sodium.jar", "AANobbMI"));
        relations.record(entry("iris.jar", "YL57xq9U"));
        assert!(relations.by_project().contains_key("modrinth:AANobbMI"));

        // `.disabled` 也算同一个文件被删掉。
        let removed = relations.remove_file_names(&["sodium.jar"]);
        assert_eq!(removed, 1);
        assert!(
            !relations.by_project().contains_key("modrinth:AANobbMI"),
            "删掉 sodium.jar 后不应再认 AANobbMI 为已安装"
        );
        assert!(relations.by_project().contains_key("modrinth:YL57xq9U"));

        // 删一个不存在的名字：什么都不摘，返回 0。
        assert_eq!(relations.remove_file_names(&["nope.jar"]), 0);
        assert_eq!(relations.files.len(), 1);
    }
}
