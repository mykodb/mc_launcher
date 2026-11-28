//! 实例内模组的扫描与操作：读 `mods/` 下的 jar、解析元数据、查依赖与冲突。
//!
//! 共用数据结构（`Platform` / `Side` / `ModEntry` / `ModsReport` 等）是这个模块的
//! 对外模型，直接留在 `mod.rs`；其余按职责分成子模块，公开 API 由这里统一
//! re-export，调用方路径不变：
//!
//! - `jar`：jar 内省（读清单、图标、中文名）
//! - `scanner`：扫描编排与依赖判定
//! - `descriptor`：五种格式的元数据描述符解析（纯函数，模块内部）
//! - `files`：用户文件操作（启停 / 删除 / 拖入安装）
//! - `version`：Maven 版本区间与版本比较（纯函数）

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::core::instance::LoaderKind;

mod descriptor;
mod files;
mod jar;
mod scanner;
mod version;

pub use files::*;
pub use jar::*;
pub use scanner::*;
pub use version::*;

/// 被禁用的 mod 文件后缀（`foo.jar` ↔ `foo.jar.disabled`）。
pub const DISABLED_SUFFIX: &str = ".disabled";

/// 一个 jar 声明自己支持哪个加载器。渲染成标签展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Platform {
    Fabric,
    Quilt,
    Forge,
    NeoForge,
    LegacyForge,
}

impl Platform {
    pub fn label(self) -> &'static str {
        match self {
            Platform::Fabric => "Fabric",
            Platform::Quilt => "Quilt",
            Platform::Forge => "Forge",
            Platform::NeoForge => "NeoForge",
            Platform::LegacyForge => "LegacyForge",
        }
    }
}

/// mod 声明需要哪一侧的代码。只记录「声明」，不推断：
/// Fabric 的 `environment`、1.12.2 `mcmod.info` 的 `clientSideOnly`/`serverSideOnly`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    ClientOnly,
    ServerOnly,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::ClientOnly => "Client only (declared)",
            Side::ServerOnly => "Server only (declared)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModFile {
    /// 文件名（含 `.jar` 或 `.jar.disabled`）。
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModTag {
    Platform(Platform),
    Disabled,
    Coremod,
    Nested,
    ClientOnly,
    ServerOnly,
    Unknown,
}

impl ModTag {
    pub fn label(&self) -> String {
        match self {
            ModTag::Platform(platform) => platform.label().to_owned(),
            ModTag::Disabled => "Disabled".to_owned(),
            ModTag::Coremod => "Coremod".to_owned(),
            ModTag::Nested => "Nested".to_owned(),
            ModTag::ClientOnly => Side::ClientOnly.label().to_owned(),
            ModTag::ServerOnly => Side::ServerOnly.label().to_owned(),
            ModTag::Unknown => "Unknown".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub id: String,
    pub mandatory: bool,
    pub version_range: Option<String>,
    pub side: Option<Side>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModMetadata {
    pub platform: Platform,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub authors: Vec<String>,
    pub side: Option<Side>,
    pub depends: Vec<Dependency>,
    pub breaks: Vec<Dependency>,
    pub provides: Vec<String>,
    pub loader: Option<String>,
    pub loader_version_range: Option<String>,
    /// 元数据文件的原始文本，排查别人做的奇怪 jar 时用。
    pub raw: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Info => "Info",
            Level::Warn => "Warning",
            Level::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub level: Level,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ModEntry {
    pub file: ModFile,
    pub tags: Vec<ModTag>,
    pub metadata: Vec<ModMetadata>,
    /// 这个 jar 里内嵌的 mod（Fabric jar-in-jar、NeoForge JarJar）。
    pub nested: Vec<ModMetadata>,
    pub notes: Vec<Note>,
}

impl ModEntry {
    /// 按加载器自己的读取规则挑出会被加载的那份元数据。
    pub fn selected(&self, loader: LoaderKind) -> Option<&ModMetadata> {
        let prefer = |platform: Platform| self.metadata.iter().find(|m| m.platform == platform);
        match loader {
            LoaderKind::Fabric => prefer(Platform::Fabric),
            LoaderKind::Quilt => prefer(Platform::Quilt).or_else(|| prefer(Platform::Fabric)),
            LoaderKind::Forge => prefer(Platform::Forge).or_else(|| prefer(Platform::LegacyForge)),
            LoaderKind::NeoForge => prefer(Platform::NeoForge).or_else(|| prefer(Platform::Forge)),
            LoaderKind::None => None,
        }
    }

    /// 只认真实元数据里的 id；没有就返回空串，不拿文件名顶替。
    pub fn display_id(&self) -> &str {
        self.metadata
            .first()
            .map(|meta| meta.id.as_str())
            .unwrap_or("")
    }

    pub fn display_name(&self) -> &str {
        self.metadata
            .first()
            .map(|meta| meta.name.as_str())
            .unwrap_or_else(|| self.file.name.as_str())
    }

    pub fn display_version(&self) -> &str {
        self.metadata
            .first()
            .map(|meta| meta.version.as_str())
            .unwrap_or("-")
    }
}

/// 扫描时要知道的实例信息。
#[derive(Debug, Clone)]
pub struct Target {
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ModsReport {
    pub instance: String,
    pub target: Target,
    pub entries: Vec<ModEntry>,
    pub notes: Vec<Note>,
    /// 已提供的 mod id（含系统 id、`provides`、内嵌 jar）；依赖检查用。
    pub provided: BTreeSet<String>,
}

impl ModsReport {
    pub fn enabled_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.file.enabled)
            .count()
    }

    pub fn disabled_count(&self) -> usize {
        self.entries.len() - self.enabled_count()
    }

    pub fn nested_count(&self) -> usize {
        self.entries.iter().map(|entry| entry.nested.len()).sum()
    }

    pub fn error_count(&self) -> usize {
        self.count_notes(Level::Error)
    }

    pub fn count_notes(&self, level: Level) -> usize {
        self.notes.iter().filter(|note| note.level == level).count()
    }
}

/// 加载器或游戏自带的 id，不在 `mods/` 里但一定存在。
const SYSTEM_IDS: &[&str] = &[
    "minecraft",
    "java",
    "forge",
    "neoforge",
    "fml",
    "fabric",
    "fabricloader",
    "fabric-loader",
    "quilt",
    "quilt_loader",
    "quilt-loader",
    "modlauncher",
    "securejarhandler",
];
