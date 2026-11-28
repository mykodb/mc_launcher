//! 模组市场：在 Modrinth / CurseForge 上按当前实例的版本和加载器搜索、安装模组。
//!
//! 两个平台的参数体系不一样：Modrinth 用 facets 组合多选，CurseForge 只接受
//! 单个 categoryId / modLoaderType，所以查询结构里分类是列表，CF 只取第一个。
//!
//! 按职责分成子模块（公开 API 由这里统一 re-export，调用方路径不变）：
//!
//! - [`transport`]：镜像地址、超时、共享 HTTP 客户端与重试
//! - [`browse`]：搜索、分类、游戏版本列表
//! - [`version`]：版本 / 依赖模型、两个平台响应的解析、依赖展开与计数
//! - [`install`]：单个版本的下载落盘（临时文件、sha1 校验、取消）
//! - [`cross`]：跨平台对应关系（同一项目在两边各有一份发布）
//! - [`update`]：已安装模组的更新检查与执行
//!
//! 两个 HTTP 客户端都显式绕过系统代理：Clash / v2ray 这类客户端默认会把「没匹配到
//! 规则」的域名丢给国外节点「加速」，`mod.mcimirror.top`（国内镜像）和
//! `forgecdn.net`（源站直连就够快）一旦被这么绕一圈，速度只会更慢、还更容易被
//! 中途断 TLS。要代理的（GitHub、登录等）仍走系统代理。

use crate::core::instance::LoaderKind;

mod browse;
mod cross;
mod install;
mod transport;
mod update;
mod version;

pub use browse::*;
pub use cross::*;
pub use install::*;
pub use update::*;
pub use version::*;

/// 市场来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarketPlatform {
    #[default]
    Modrinth,
    CurseForge,
}

impl MarketPlatform {
    pub const ALL: [Self; 2] = [Self::Modrinth, Self::CurseForge];

    pub fn label(self) -> &'static str {
        match self {
            Self::Modrinth => "Modrinth",
            Self::CurseForge => "CurseForge",
        }
    }

    /// 从 `relations.json` 里记的 `platform` 字符串还原来源。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "modrinth" => Some(Self::Modrinth),
            "curseforge" => Some(Self::CurseForge),
            _ => None,
        }
    }

    /// 图标缓存的键：Modrinth 项目 id 和模组识别共用，CF 加前缀避免和数字 id 混淆。
    pub fn icon_key(self, project_id: &str) -> String {
        match self {
            Self::Modrinth => project_id.to_owned(),
            Self::CurseForge => format!("cf-{project_id}"),
        }
    }
}

/// 排序方式，两个平台各自映射。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarketSort {
    /// 相关度（CF 没这个顺序，用热度代替）。
    #[default]
    Relevance,
    /// 下载量。
    Downloads,
    /// 最近更新。
    Updated,
    /// 最新发布。
    Newest,
}

impl MarketSort {
    pub const ALL: [Self; 4] = [
        Self::Relevance,
        Self::Downloads,
        Self::Updated,
        Self::Newest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "相关度",
            Self::Downloads => "下载量",
            Self::Updated => "最近更新",
            Self::Newest => "最新发布",
        }
    }

    fn modrinth_index(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Downloads => "downloads",
            Self::Updated => "updated",
            Self::Newest => "newest",
        }
    }

    fn curseforge_field(self) -> &'static str {
        match self {
            Self::Relevance => "2",
            Self::Downloads => "6",
            Self::Updated | Self::Newest => "3",
        }
    }
}

/// 一次搜索的全部参数。
#[derive(Debug, Clone)]
pub struct MarketQuery {
    pub platform: MarketPlatform,
    /// 关键词，空串表示不带关键词只看分类/热门。
    pub search: String,
    /// 分类标识：Modrinth 是 slug，CurseForge 是数字 id 的字符串。
    pub categories: Vec<String>,
    /// 游戏版本，空串表示不限。
    pub game_version: String,
    /// 加载器，`None` 表示不限。
    pub loader: Option<LoaderKind>,
    /// 是否要客户端可用的模组（Modrinth 用 client_side facet；CF 不支持）。
    pub client_side: bool,
    /// 是否要服务端可用的模组。
    pub server_side: bool,
    pub sort: MarketSort,
    pub offset: usize,
    pub limit: usize,
}

/// 搜索结果里的一行。
#[derive(Debug, Clone)]
pub struct MarketItem {
    pub platform: MarketPlatform,
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub icon_url: Option<String>,
    pub downloads: u64,
    pub categories: Vec<String>,
    /// 最近更新时间（原样文案，界面不强求解析）。
    pub updated: Option<String>,
}

/// 一页搜索结果。
#[derive(Debug, Clone, Default)]
pub struct MarketPage {
    pub items: Vec<MarketItem>,
    /// 平台给出的总数（有就给，没有就只靠 `has_more`）。
    pub total: Option<u64>,
    pub has_more: bool,
}

/// 一个可选分类。
#[derive(Debug, Clone)]
pub struct MarketCategory {
    pub id: String,
    pub label: String,
}
