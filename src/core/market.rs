//! 模组市场：在 Modrinth / CurseForge 上按当前实例的版本和加载器搜索项目。
//!
//! 这里只做「发现问题」的部分（搜索、分类、项目条目），下载安装由调用方决定。
//! 两个平台的参数体系不一样：Modrinth 用 facets 组合多选，CurseForge 只接受
//! 单个 categoryId / modLoaderType，所以查询结构里分类是列表，CF 只取第一个。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;

use crate::core::download::hex_lower;
use crate::core::instance::LoaderKind;
use crate::core::paths::{safe_component, safe_file_name};

/// CurseForge 那套接口的根地址（MCIM 镜像，不需要 key）。
const CURSEFORGE_BASE: &str = "https://mod.mcimirror.top/curseforge";
/// Modrinth v2 的根地址（同一个镜像）。
const MODRINTH_BASE: &str = "https://mod.mcimirror.top/modrinth";
const USER_AGENT: &str = concat!("mc_launcher/", env!("CARGO_PKG_VERSION"));
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// CurseForge 的「模组」类目。
const CURSEFORGE_CLASS_MODS: u32 = 6;
/// 每页条数，两个平台都给 20。
pub const PAGE_SIZE: usize = 50;
/// CurseForge 的搜索响应体比 Modrinth 大得多（带简介/logo/链接），
/// 经镜像传 30 条都经常读超时，压回 20 条（之前的稳定值）。
pub const CURSEFORGE_PAGE_SIZE: usize = 20;
/// CurseForge 单请求给它更长的读超时（镜像传 CF 的大响应比较慢）。
const CURSEFORGE_TIMEOUT: Duration = Duration::from_secs(40);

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

fn client() -> Result<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .pool_idle_timeout(std::time::Duration::from_secs(60))
        .build()
        .context("failed to build http client")?;
    Ok(CLIENT.get_or_init(|| client))
}

/// 发请求，遇到传输层错误重试两次（镜像偶尔会断连接），错误里去掉超长 URL。
async fn send_retry<F>(build: F, attempts: u64) -> Result<reqwest::Response>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let mut last: Option<String> = None;
    for attempt in 0..attempts.max(1) {
        match build().send().await {
            Ok(response) => {
                let status = response.status();
                // 镜像偶尔 5xx / 429，退一步再试；其余状态交给调用方判断。
                let retryable =
                    status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
                if retryable && attempt < 1 {
                    last = Some(format!("HTTP {status}"));
                    tokio::time::sleep(std::time::Duration::from_millis(250 * (attempt + 1))).await;
                    continue;
                }
                return Ok(response);
            }
            Err(err) => {
                last = Some(format!("{}", err.without_url()));
                tokio::time::sleep(std::time::Duration::from_millis(250 * (attempt + 1))).await;
            }
        }
    }
    Err(anyhow::anyhow!(
        "网络请求失败：{}",
        last.unwrap_or_else(|| "未知原因".to_owned())
    ))
}

fn loader_slug(loader: LoaderKind) -> Option<&'static str> {
    match loader {
        LoaderKind::None => None,
        LoaderKind::Fabric => Some("fabric"),
        LoaderKind::Quilt => Some("quilt"),
        LoaderKind::NeoForge => Some("neoforge"),
        LoaderKind::Forge => Some("forge"),
    }
}

fn curseforge_loader(loader: LoaderKind) -> Option<&'static str> {
    // 1=Forge，4=Fabric，5=Quilt，6=NeoForge
    match loader {
        LoaderKind::None => None,
        LoaderKind::Forge => Some("1"),
        LoaderKind::Fabric => Some("4"),
        LoaderKind::Quilt => Some("5"),
        LoaderKind::NeoForge => Some("6"),
    }
}

/// 按查询参数搜一页。
pub async fn search(query: &MarketQuery) -> Result<MarketPage> {
    let client = client()?;
    let limit = match query.platform {
        MarketPlatform::Modrinth => query.limit,
        MarketPlatform::CurseForge => query.limit.min(CURSEFORGE_PAGE_SIZE),
    };
    let query = MarketQuery {
        limit,
        ..query.clone()
    };
    match query.platform {
        MarketPlatform::Modrinth => search_modrinth(client, &query).await,
        MarketPlatform::CurseForge => search_curseforge(client, &query).await,
    }
}

async fn search_modrinth(client: &reqwest::Client, query: &MarketQuery) -> Result<MarketPage> {
    let mut facets: Vec<Vec<String>> = vec![vec!["project_type:mod".to_owned()]];
    if !query.game_version.is_empty() {
        facets.push(vec![format!("versions:{}", query.game_version)]);
    }
    if let Some(slug) = query.loader.and_then(loader_slug) {
        facets.push(vec![format!("categories:{slug}")]);
    }
    // 多个类别是「满足任意一个」：Modrinth 的外层数组是 AND、内层是 OR，
    // 所以类别必须放进同一个内层数组，否则多选就变成互相与、必然筛不出东西。
    if !query.categories.is_empty() {
        facets.push(
            query
                .categories
                .iter()
                .map(|category| format!("categories:{category}"))
                .collect(),
        );
    }
    // 只勾一侧时，才把「只在这侧可用」的模组也排除掉；两侧都勾 = 不限制。
    match (query.client_side, query.server_side) {
        (true, false) => facets.push(vec![
            "client_side:required".to_owned(),
            "client_side:optional".to_owned(),
        ]),
        (false, true) => facets.push(vec![
            "server_side:required".to_owned(),
            "server_side:optional".to_owned(),
        ]),
        _ => {}
    }
    let facets = serde_json::to_string(&facets).context("invalid facets")?;
    let limit = query.limit.to_string();
    let offset = query.offset.to_string();

    let response = send_retry(
        || {
            client.get(format!("{MODRINTH_BASE}/v2/search")).query(&[
                ("query", query.search.as_str()),
                ("facets", facets.as_str()),
                ("index", query.sort.modrinth_index()),
                ("limit", limit.as_str()),
                ("offset", offset.as_str()),
            ])
        },
        2,
    )
    .await?;
    if !response.status().is_success() {
        anyhow::bail!("modrinth search failed: HTTP {}", response.status());
    }
    let body: serde_json::Value = response.json().await.context("bad modrinth search body")?;
    let hits = body
        .get("hits")
        .and_then(|hits| hits.as_array())
        .cloned()
        .unwrap_or_default();
    let total = body.get("total_hits").and_then(|total| total.as_u64());
    let items: Vec<MarketItem> = hits
        .iter()
        .filter_map(|hit| {
            Some(MarketItem {
                platform: MarketPlatform::Modrinth,
                project_id: hit.get("project_id")?.as_str()?.to_owned(),
                slug: hit
                    .get("slug")
                    .and_then(|slug| slug.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                title: hit
                    .get("title")
                    .and_then(|title| title.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                description: hit
                    .get("description")
                    .and_then(|description| description.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                icon_url: hit
                    .get("icon_url")
                    .and_then(|icon| icon.as_str())
                    .map(|icon| icon.to_owned()),
                downloads: hit
                    .get("downloads")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0),
                categories: hit
                    .get("display_categories")
                    .and_then(|value| value.as_array())
                    .map(|list| {
                        list.iter()
                            .filter_map(|value| value.as_str().map(|value| value.to_owned()))
                            .collect()
                    })
                    .unwrap_or_default(),
                updated: hit
                    .get("date_modified")
                    .and_then(|value| value.as_str())
                    .map(|value| value.to_owned()),
            })
        })
        .collect();
    let has_more = match total {
        Some(total) => ((query.offset + items.len()) as u64) < total,
        None => items.len() >= query.limit,
    };
    Ok(MarketPage {
        items,
        total,
        has_more,
    })
}

async fn search_curseforge(client: &reqwest::Client, query: &MarketQuery) -> Result<MarketPage> {
    let mut params: Vec<(String, String)> = vec![
        ("gameId".to_owned(), "432".to_owned()),
        ("classId".to_owned(), CURSEFORGE_CLASS_MODS.to_string()),
        (
            "sortField".to_owned(),
            query.sort.curseforge_field().to_owned(),
        ),
        ("sortOrder".to_owned(), "desc".to_owned()),
        ("pageSize".to_owned(), query.limit.to_string()),
        ("index".to_owned(), query.offset.to_string()),
    ];
    if !query.search.trim().is_empty() {
        params.push(("searchFilter".to_owned(), query.search.trim().to_owned()));
    }
    if !query.game_version.is_empty() {
        params.push(("gameVersion".to_owned(), query.game_version.clone()));
    }
    if let Some(loader) = query.loader.and_then(curseforge_loader) {
        params.push(("modLoaderType".to_owned(), loader.to_owned()));
    }
    // CF 只支持单个分类。
    if let Some(category) = query.categories.first() {
        params.push(("categoryId".to_owned(), category.clone()));
    }
    let borrowed: Vec<(&str, &str)> = params
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();

    let response = send_retry(
        || {
            client
                .get(format!("{CURSEFORGE_BASE}/v1/mods/search"))
                .query(&borrowed)
                .timeout(CURSEFORGE_TIMEOUT)
        },
        1,
    )
    .await?;
    if !response.status().is_success() {
        anyhow::bail!("curseforge search failed: HTTP {}", response.status());
    }
    let body: serde_json::Value = response
        .json()
        .await
        .context("bad curseforge search body")?;
    let list = body
        .get("data")
        .and_then(|data| data.as_array())
        .cloned()
        .unwrap_or_default();
    let total = body
        .get("pagination")
        .and_then(|pagination| pagination.get("totalCount"))
        .and_then(|value| value.as_u64());
    let items: Vec<MarketItem> = list
        .iter()
        .filter_map(|hit| {
            Some(MarketItem {
                platform: MarketPlatform::CurseForge,
                project_id: hit.get("id")?.as_i64()?.to_string(),
                slug: hit
                    .get("slug")
                    .and_then(|slug| slug.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                title: hit
                    .get("name")
                    .and_then(|name| name.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                description: hit
                    .get("summary")
                    .and_then(|summary| summary.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                icon_url: hit
                    .get("logo")
                    .and_then(|logo| {
                        logo.get("thumbnailUrl")
                            .and_then(|value| value.as_str())
                            .or_else(|| logo.get("url").and_then(|value| value.as_str()))
                    })
                    .map(|value| value.to_owned()),
                downloads: hit
                    .get("downloadCount")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0),
                categories: hit
                    .get("categories")
                    .and_then(|value| value.as_array())
                    .map(|list| {
                        list.iter()
                            .filter_map(|value| {
                                value
                                    .get("name")
                                    .and_then(|name| name.as_str())
                                    .map(|name| name.to_owned())
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                updated: hit
                    .get("dateModified")
                    .and_then(|value| value.as_str())
                    .map(|value| value.to_owned()),
            })
        })
        .collect();
    let has_more = match total {
        Some(total) => ((query.offset + items.len()) as u64) < total,
        None => items.len() >= query.limit,
    };
    Ok(MarketPage {
        items,
        total,
        has_more,
    })
}

/// 统一类别：面板里只显示这一套中文名，查询时按平台映射到各自的分类 id。
pub struct UnifiedCategory {
    /// 统一显示名。
    pub label: &'static str,
    /// Modrinth 的 category id。
    pub modrinth: &'static str,
    /// CurseForge 的分类 id。
    pub curseforge: i64,
}

/// 统一类别表，顺序就是面板里的展示顺序。
pub const UNIFIED_CATEGORIES: [UnifiedCategory; 11] = [
    UnifiedCategory {
        label: "科技",
        modrinth: "technology",
        curseforge: 412,
    },
    UnifiedCategory {
        label: "魔法",
        modrinth: "magic",
        curseforge: 419,
    },
    UnifiedCategory {
        label: "冒险",
        modrinth: "adventure",
        curseforge: 422,
    },
    UnifiedCategory {
        label: "装备",
        modrinth: "equipment",
        curseforge: 434,
    },
    UnifiedCategory {
        label: "食物",
        modrinth: "food",
        curseforge: 436,
    },
    UnifiedCategory {
        label: "装饰",
        modrinth: "decoration",
        curseforge: 424,
    },
    UnifiedCategory {
        label: "存储",
        modrinth: "storage",
        curseforge: 420,
    },
    UnifiedCategory {
        label: "世界",
        modrinth: "worldgen",
        curseforge: 406,
    },
    UnifiedCategory {
        label: "实用",
        modrinth: "utility",
        curseforge: 5191,
    },
    UnifiedCategory {
        label: "优化",
        modrinth: "optimization",
        curseforge: 6814,
    },
    UnifiedCategory {
        label: "前置库",
        modrinth: "library",
        curseforge: 421,
    },
];

/// 某个平台支持的全部统一类别。
pub fn categories(platform: MarketPlatform) -> Vec<MarketCategory> {
    UNIFIED_CATEGORIES
        .iter()
        .map(|category| MarketCategory {
            id: match platform {
                MarketPlatform::Modrinth => category.modrinth.to_owned(),
                MarketPlatform::CurseForge => category.curseforge.to_string(),
            },
            label: category.label.to_owned(),
        })
        .collect()
}

/// 拉 Modrinth 的正式版列表（CurseForge 也用这一份，接口接受任意 gameVersion）。
pub async fn game_versions() -> Result<Vec<String>> {
    let client = client()?;
    let response = send_retry(
        || client.get(format!("{MODRINTH_BASE}/v2/tag/game_version")),
        2,
    )
    .await?;
    if !response.status().is_success() {
        anyhow::bail!("game versions failed: HTTP {}", response.status());
    }
    let body = response.text().await.context("game version read failed")?;
    let mut list: Vec<(String, String)> = serde_json::from_str::<Vec<serde_json::Value>>(&body)
        .with_context(|| format!("bad game version body: {}", &body[..body.len().min(200)]))?
        .into_iter()
        .filter_map(|value| {
            if value.get("version_type").and_then(|kind| kind.as_str()) != Some("release") {
                return None;
            }
            let version = value.get("version")?.as_str()?.to_owned();
            let date = value
                .get("date")
                .and_then(|date| date.as_str())
                .unwrap_or_default()
                .to_owned();
            Some((version, date))
        })
        .collect();
    list.sort_by(|a, b| b.1.cmp(&a.1));
    Ok(list.into_iter().map(|(version, _)| version).collect())
}

/// 反查统一类别名，已选筛选项的 chip 用。
pub fn category_label(platform: MarketPlatform, id: &str) -> Option<&'static str> {
    UNIFIED_CATEGORIES.iter().find_map(|category| {
        let matched = match platform {
            MarketPlatform::Modrinth => category.modrinth == id,
            MarketPlatform::CurseForge => category.curseforge.to_string() == id,
        };
        matched.then_some(category.label)
    })
}

/// 安装用的一个具体版本（已经挑好文件）。
#[derive(Debug, Clone)]
pub struct MarketVersion {
    pub id: String,
    pub name: String,
    /// release / beta / alpha
    pub kind: String,
    pub published: Option<String>,
    pub file_name: String,
    pub download_url: String,
    pub sha1: Option<String>,
    pub file_size: Option<u64>,
}

impl MarketVersion {
    pub fn kind_label(&self) -> &'static str {
        match self.kind.as_str() {
            "release" => "正式版",
            "beta" => "测试版",
            "alpha" => "内测版",
            _ => "未知",
        }
    }
}

/// 拉一个项目在当前实例版本 + 加载器下可用的版本列表。
pub async fn project_versions(
    platform: MarketPlatform,
    project_id: &str,
    game_version: &str,
    loader: Option<LoaderKind>,
) -> Result<Vec<MarketVersion>> {
    let client = client()?;
    let mut versions = match platform {
        MarketPlatform::Modrinth => {
            let mut params: Vec<(String, String)> =
                vec![("game_versions".to_owned(), format!("[\"{game_version}\"]"))];
            if let Some(slug) = loader.and_then(loader_slug) {
                params.push(("loaders".to_owned(), format!("[\"{slug}\"]")));
            }
            let response = send_retry(
                || {
                    client
                        .get(format!("{MODRINTH_BASE}/v2/project/{project_id}/version"))
                        .query(&params)
                },
                2,
            )
            .await?;
            if !response.status().is_success() {
                return Err(anyhow::anyhow!(
                    "modrinth versions failed: HTTP {}",
                    response.status()
                ));
            }
            let body = response.text().await.context("version list read failed")?;
            let list: Vec<serde_json::Value> = serde_json::from_str(&body).with_context(|| {
                format!("bad version list body: {}", &body[..body.len().min(200)])
            })?;
            list.iter()
                .filter_map(|version| {
                    let files = version.get("files")?.as_array()?;
                    let file = files
                        .iter()
                        .find(|file| file.get("primary").and_then(|v| v.as_bool()) == Some(true))
                        .or_else(|| files.first())?;
                    Some(MarketVersion {
                        id: version.get("id")?.as_str()?.to_owned(),
                        name: version
                            .get("version_number")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_owned(),
                        kind: version
                            .get("version_type")
                            .and_then(|v| v.as_str())
                            .unwrap_or("release")
                            .to_owned(),
                        published: version
                            .get("date_published")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned),
                        file_name: file.get("filename")?.as_str()?.to_owned(),
                        download_url: file.get("url")?.as_str()?.to_owned(),
                        sha1: file
                            .get("hashes")
                            .and_then(|hashes| hashes.get("sha1"))
                            .and_then(|v| v.as_str())
                            .map(str::to_owned),
                        file_size: file.get("size").and_then(|v| v.as_u64()),
                    })
                })
                .collect::<Vec<_>>()
        }
        MarketPlatform::CurseForge => {
            let mut params: Vec<(String, String)> = vec![
                ("gameVersion".to_owned(), game_version.to_owned()),
                ("pageSize".to_owned(), "50".to_owned()),
            ];
            if let Some(kind) = loader.and_then(curseforge_loader) {
                params.push(("modLoaderType".to_owned(), kind.to_owned()));
            }
            let response = send_retry(
                || {
                    client
                        .get(format!("{CURSEFORGE_BASE}/v1/mods/{project_id}/files"))
                        .query(&params)
                        .timeout(CURSEFORGE_TIMEOUT)
                },
                1,
            )
            .await?;
            if !response.status().is_success() {
                return Err(anyhow::anyhow!(
                    "curseforge files failed: HTTP {}",
                    response.status()
                ));
            }
            let body = response.text().await.context("version list read failed")?;
            let value: serde_json::Value = serde_json::from_str(&body).with_context(|| {
                format!("bad version list body: {}", &body[..body.len().min(200)])
            })?;
            value
                .get("data")
                .and_then(|data| data.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|file| {
                            let kind = match file.get("releaseType").and_then(|v| v.as_u64()) {
                                Some(2) => "beta",
                                Some(3) => "alpha",
                                _ => "release",
                            };
                            let sha1 = file
                                .get("hashes")
                                .and_then(|hashes| hashes.as_array())
                                .and_then(|hashes| {
                                    hashes.iter().find(|hash| {
                                        hash.get("algo").and_then(|v| v.as_u64()) == Some(1)
                                    })
                                })
                                .and_then(|hash| hash.get("value"))
                                .and_then(|v| v.as_str())
                                .map(str::to_owned);
                            Some(MarketVersion {
                                id: file.get("id")?.as_u64()?.to_string(),
                                name: file
                                    .get("displayName")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or_default()
                                    .to_owned(),
                                kind: kind.to_owned(),
                                published: file
                                    .get("fileDate")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_owned),
                                file_name: file.get("fileName")?.as_str()?.to_owned(),
                                download_url: file
                                    .get("downloadUrl")
                                    .and_then(|v| v.as_str())
                                    .filter(|url| !url.is_empty())?
                                    .to_owned(),
                                sha1,
                                file_size: file.get("fileLength").and_then(|v| v.as_u64()),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        }
    };
    // 新的排前面（两个平台的接口基本已经这样排，这里兜底）。
    versions.sort_by(|a, b| b.published.cmp(&a.published));
    Ok(versions)
}

/// 下载一个版本并落进实例的 `mods/`，返回落盘路径和实际 sha1。
///
/// 响应体边收边写 `tmp_dir` 下的 `<文件名>.part`，顺带增量算 sha1，不整份读进
/// 内存；写完 `sync_all`、和版本声明的 sha1 比对通过后才 rename 进 `mods/`。
/// `tmp_dir` 传实例的 `<instance>/.mc_launcher/tmp`，和 `mods/` 同文件系统，
/// rename 才是原子的。并发保护由调用方负责（先拿 mods 数据锁）。
pub async fn install_version(
    version: &MarketVersion,
    mods_dir: &Path,
    tmp_dir: &Path,
) -> Result<(PathBuf, String)> {
    // 平台返回的文件名只能当单个文件名用，不能借 `/`、`..` 写到 mods/ 外面。
    let file_name = safe_file_name(&version.file_name)
        .with_context(|| format!("下载文件名非法：{}", version.file_name))?;
    std::fs::create_dir_all(mods_dir)
        .with_context(|| format!("创建目录失败：{}", mods_dir.display()))?;
    let target = mods_dir.join(&file_name);
    // 先查一次：目标已存在就没必要把几十 MB 下下来。
    ensure_target_absent(&target, &file_name)?;
    std::fs::create_dir_all(tmp_dir)
        .with_context(|| format!("创建临时目录失败：{}", tmp_dir.display()))?;
    // 临时文件放在实例目录的 .mc_launcher/tmp 下，不要污染 mods/（那里会被当成模组扫描，
    // 下载失败时还会留下垃圾）。
    let temp = tmp_dir.join(format!("{file_name}.part"));
    // 报错返回、任务被取消（future 被 drop）都靠它清掉半截文件。
    let mut guard = TempGuard::new(temp.clone());

    let client = download_client()?;
    let response = client
        .get(&version.download_url)
        .send()
        .await
        .with_context(|| format!("下载模组失败：{}", version.download_url))?;
    let status = response.status();
    if !status.is_success() {
        bail!("下载模组失败：{file_name} 返回 HTTP {status}，请稍后重试。");
    }
    let (_, actual) = stream_to_temp(response.bytes_stream(), &temp)
        .await
        .with_context(|| format!("下载模组失败：{file_name}"))?;
    verify_sha1(&actual, version.sha1.as_deref(), &file_name)?;

    // 下载期间目标可能被别的操作创建出来（虽然调用方持锁，仍再查一次兜底）：
    // rename 之前确认不存在，不能悄悄覆盖用户已有的同名文件。
    ensure_target_absent(&target, &file_name)?;
    tokio::fs::rename(&temp, &target)
        .await
        .with_context(|| format!("改名失败：{} -> {}", temp.display(), target.display()))?;
    guard.disarm();
    Ok((target, actual))
}

/// 目标已存在时报一条能直接指导用户处理的错误。
fn ensure_target_absent(target: &Path, file_name: &str) -> Result<()> {
    if target.exists() {
        bail!("安装失败：{file_name} 已存在同名文件，先删除或改名再装。");
    }
    Ok(())
}

/// 和版本声明的 sha1 比对；版本没声明就跳过校验。
fn verify_sha1(actual: &str, expected: Option<&str>, file_name: &str) -> Result<()> {
    if let Some(expected) = expected
        && !actual.eq_ignore_ascii_case(expected)
    {
        bail!("文件校验失败（sha1 不一致），可能下载不完整，请重试：{file_name}");
    }
    Ok(())
}

/// 把响应体分块写进 `temp` 并增量算 sha1，返回（字节数，sha1 十六进制串）。
///
/// 泛型是为了单测能直接喂一个内存里的块流，不必起 HTTP 服务。
async fn stream_to_temp<S, B, E>(stream: S, temp: &Path) -> Result<(u64, String)>
where
    S: futures_util::Stream<Item = std::result::Result<B, E>>,
    B: AsRef<[u8]>,
    E: std::error::Error + Send + Sync + 'static,
{
    let mut file = tokio::fs::File::create(temp)
        .await
        .with_context(|| format!("创建临时文件失败：{}", temp.display()))?;
    let mut hasher = Sha1::new();
    let mut written = 0u64;
    let mut stream = std::pin::pin!(stream);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(anyhow::Error::new)
            .context("下载响应读取失败")?;
        let bytes = chunk.as_ref();
        file.write_all(bytes)
            .await
            .with_context(|| format!("写临时文件失败：{}", temp.display()))?;
        hasher.update(bytes);
        written += bytes.len() as u64;
    }
    file.flush()
        .await
        .with_context(|| format!("刷新临时文件失败：{}", temp.display()))?;
    // 落盘后再校验/rename：进程现在就崩，mods/ 里也不会出现半截 jar。
    file.sync_all()
        .await
        .with_context(|| format!("临时文件刷盘失败：{}", temp.display()))?;
    Ok((written, hex_lower(hasher.finalize().as_slice())))
}

/// 临时文件守卫：正常 rename 进 `mods/` 后 [`disarm`](TempGuard::disarm)，
/// 其余路径（报错返回、future 被取消 drop）都在 Drop 里把半截文件删掉。
struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            // Drop 里不能 await；删一个小文件用同步接口，代价可以忽略。
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 下载文件用的大超时客户端（模组 jar 可能上百 MB）。
fn download_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    match CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|err| format!("http client init failed: {err}"))
    }) {
        Ok(client) => Ok(client),
        Err(message) => Err(anyhow::anyhow!("{message}")),
    }
}

// ---------------------------------------------------------------------------
// 跨平台对应关系：同一项目在 Modrinth 与 CurseForge 各有一份发布时，
// 名称和作者都完全一致才认为是同一个项目。找不到或不确定就返回 None。
// ---------------------------------------------------------------------------

/// 另一个平台上的对应项目。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CrossLink {
    /// `modrinth` / `curseforge`。
    pub platform: String,
    pub project_id: String,
    /// 另一平台的 slug，用来拼详情页地址；拿不到就没有链接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// 查项目详情页地址：Modrinth 由 id 直接拼；CurseForge 要先查一次 slug。
pub async fn project_page(platform: &str, project_id: &str) -> Result<Option<String>> {
    if platform == "modrinth" {
        return Ok(project_page_url(platform, project_id, None));
    }
    let client = client()?;
    let response = send_retry(
        || client.get(format!("{CURSEFORGE_BASE}/v1/mods/{project_id}")),
        1,
    )
    .await?;
    let text = response.text().await.context("读取 CurseForge 项目失败")?;
    let json: serde_json::Value =
        serde_json::from_str(&text).context("解析 CurseForge 项目失败")?;
    let slug = json["data"]["slug"].as_str();
    Ok(project_page_url("curseforge", project_id, slug))
}

/// 平台项目详情页地址。Modrinth 用项目 id 就能打开；CurseForge 需要 slug。
pub fn project_page_url(platform: &str, project_id: &str, slug: Option<&str>) -> Option<String> {
    match platform {
        "modrinth" => Some(format!("https://modrinth.com/mod/{project_id}")),
        "curseforge" => {
            slug.map(|slug| format!("https://www.curseforge.com/minecraft/mc-mods/{slug}"))
        }
        _ => None,
    }
}

/// 取 Modrinth 项目的作者：搜索结果里有 `author` 字段，按标题搜一遍再按项目 id 对上。
async fn modrinth_author_of(
    client: &reqwest::Client,
    project_id: &str,
    title: &str,
) -> Result<Option<String>> {
    let response = send_retry(
        || {
            client
                .get(format!("{MODRINTH_BASE}/v2/search"))
                .query(&[("query", title), ("limit", "10")])
        },
        2,
    )
    .await?;
    let text = response
        .text()
        .await
        .context("读取 Modrinth 搜索结果失败")?;
    let json: serde_json::Value =
        serde_json::from_str(&text).context("解析 Modrinth 搜索结果失败")?;
    let hits = json["hits"].as_array();
    Ok(hits.and_then(|hits| {
        hits.iter()
            .find(|hit| hit["project_id"].as_str() == Some(project_id))
            .and_then(|hit| hit["author"].as_str())
            .map(str::to_owned)
    }))
}

/// 取 CurseForge 项目的作者。
async fn curseforge_author_of(
    client: &reqwest::Client,
    project_id: &str,
) -> Result<Option<String>> {
    let response = send_retry(
        || client.get(format!("{CURSEFORGE_BASE}/v1/mods/{project_id}")),
        1,
    )
    .await?;
    let text = response.text().await.context("读取 CurseForge 项目失败")?;
    let json: serde_json::Value =
        serde_json::from_str(&text).context("解析 CurseForge 项目失败")?;
    Ok(json["data"]["authors"]
        .as_array()
        .and_then(|authors| authors.first())
        .and_then(|author| author["name"].as_str())
        .map(str::to_owned))
}

/// 作者名比较：两边大小写、空格下划线写法常常不同（`JellySquid` / `jellysquid3`），
/// 统一成小写字母数字，再去掉结尾数字后再比。
fn author_matches(left: &str, right: &str) -> bool {
    fn normalize(text: &str) -> String {
        text.chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(|ch| ch.to_lowercase())
            .collect()
    }
    fn trim_digits(text: &str) -> &str {
        text.trim_end_matches(|ch: char| ch.is_ascii_digit())
    }
    let left = normalize(left);
    let right = normalize(right);
    left == right || trim_digits(&left) == trim_digits(&right)
}

/// 在另一个平台按「名称 + 作者一致」找同一个项目。
pub async fn cross_link(
    platform: MarketPlatform,
    project_id: &str,
    title: &str,
) -> Result<Option<CrossLink>> {
    let client = client()?;
    let author = match platform {
        MarketPlatform::Modrinth => modrinth_author_of(client, project_id, title).await?,
        MarketPlatform::CurseForge => curseforge_author_of(client, project_id).await?,
    };
    let Some(author) = author else {
        return Ok(None);
    };
    match platform {
        // 去 CurseForge 找同名同作者的。
        MarketPlatform::Modrinth => {
            let response = send_retry(
                || {
                    client
                        .get(format!("{CURSEFORGE_BASE}/v1/mods/search"))
                        .query(&[
                            ("gameId", "432"),
                            ("classId", "6"),
                            ("searchFilter", title),
                            ("pageSize", "20"),
                            // 镜像/CF 不传排序时 searchFilter 会被忽略，返回一堆无关项目。
                            ("sortField", "2"),
                            ("sortOrder", "desc"),
                        ])
                },
                1,
            )
            .await?;
            let text = response
                .text()
                .await
                .context("读取 CurseForge 搜索结果失败")?;
            let json: serde_json::Value =
                serde_json::from_str(&text).context("解析 CurseForge 搜索结果失败")?;
            let Some(items) = json["data"].as_array() else {
                return Ok(None);
            };
            for item in items {
                let name = item["name"].as_str().unwrap_or_default();
                let item_author = item["authors"]
                    .as_array()
                    .and_then(|authors| authors.first())
                    .and_then(|author| author["name"].as_str())
                    .unwrap_or_default();
                if name.eq_ignore_ascii_case(title)
                    && author_matches(item_author, &author)
                    && let Some(id) = item["id"].as_u64()
                {
                    return Ok(Some(CrossLink {
                        platform: "curseforge".to_owned(),
                        project_id: id.to_string(),
                        slug: item["slug"].as_str().map(str::to_owned),
                    }));
                }
            }
            Ok(None)
        }
        // 去 Modrinth 找同名同作者的。
        MarketPlatform::CurseForge => {
            let response = send_retry(
                || {
                    client
                        .get(format!("{MODRINTH_BASE}/v2/search"))
                        .query(&[("query", title), ("limit", "10")])
                },
                2,
            )
            .await?;
            let text = response
                .text()
                .await
                .context("读取 Modrinth 搜索结果失败")?;
            let json: serde_json::Value =
                serde_json::from_str(&text).context("解析 Modrinth 搜索结果失败")?;
            let Some(hits) = json["hits"].as_array() else {
                return Ok(None);
            };
            for hit in hits {
                let name = hit["title"].as_str().unwrap_or_default();
                let hit_author = hit["author"].as_str().unwrap_or_default();
                if name.eq_ignore_ascii_case(title)
                    && author_matches(hit_author, &author)
                    && let Some(id) = hit["project_id"].as_str()
                {
                    return Ok(Some(CrossLink {
                        platform: "modrinth".to_owned(),
                        project_id: id.to_owned(),
                        slug: hit["slug"].as_str().map(str::to_owned),
                    }));
                }
            }
            Ok(None)
        }
    }
}

/// 「检查更新」用的一条已安装记录。
#[derive(Debug, Clone)]
pub struct UpdateItem {
    /// 列表行的稳定键（文件名，可能带 `.disabled`）。
    pub key: String,
    pub platform: MarketPlatform,
    pub project_id: String,
    /// relations.json 里记的版本 id / 版本名 / sha1，用来判断是否有新版本。
    pub version_id: Option<String>,
    pub version_name: Option<String>,
    pub sha1: Option<String>,
}

/// 一条可更新的模组。
#[derive(Debug, Clone)]
pub struct ModUpdate {
    /// 列表行的稳定键（文件名，可能带 `.disabled`）。
    pub key: String,
    pub platform: MarketPlatform,
    pub project_id: String,
    pub current_version: Option<String>,
    pub latest: MarketVersion,
}

/// 一条待执行的更新任务。
#[derive(Debug, Clone)]
pub struct UpdateJob {
    /// 旧的列表键：文件名（可能带 `.disabled`）。
    pub key: String,
    pub update: ModUpdate,
}

/// 更新一份已安装的模组：备份旧文件 → 下载新版本 → 落盘 → 更新关系记录。
///
/// `key` 是旧文件名（可能带 `.disabled`）；原来禁用的，更新完仍然保持禁用。
/// 返回（新文件名，sha1）。
pub async fn update_one(
    job: &UpdateJob,
    mods_dir: &Path,
    instance_dir: &Path,
    tmp_dir: &Path,
) -> Result<(String, String)> {
    let update = &job.update;
    let old_path = mods_dir.join(safe_file_name(&job.key)?);
    let disabled = job.key.ends_with(crate::core::mods::DISABLED_SUFFIX);
    let old_base = job
        .key
        .strip_suffix(crate::core::mods::DISABLED_SUFFIX)
        .unwrap_or(&job.key)
        .to_owned();

    // 新文件名已存在时，可能就是要替掉的那份文件（同版本重打包），允许覆盖到备份之后。
    let new_file = safe_file_name(&update.latest.file_name)?;
    let target = mods_dir.join(&new_file);
    if target.exists() && target != old_path {
        bail!("同名文件已存在，不能覆盖：{}", new_file);
    }

    // 1. 旧文件先挪进备份目录（留底，不提供回退界面）。
    //    `backup` 记下来：之后下载/改名任何一步失败，都要把它 rename 回 `mods/` 原位置，
    //    不能让用户模组因为一次失败的更新悄悄「消失」。
    let mut backup: Option<PathBuf> = None;
    if old_path.exists() {
        let backup_dir = instance_dir
            .join(".mc_launcher")
            .join("mods_backup")
            .join(safe_component(&update.project_id)?);
        std::fs::create_dir_all(&backup_dir)
            .with_context(|| format!("创建备份目录失败：{}", backup_dir.display()))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let backup_name = format!("{stamp}-{old_base}");
        let backup_path = backup_dir.join(safe_file_name(&backup_name)?);
        std::fs::rename(&old_path, &backup_path)
            .with_context(|| format!("备份旧文件失败：{}", old_path.display()))?;
        let meta = serde_json::json!({
            "file_name": job.key,
            "project_id": update.project_id,
            "platform": crate::core::relations::platform_key(update.platform),
            "version": update.current_version,
            "backup": backup_path.file_name().map(|name| name.to_string_lossy().into_owned()),
            "at": stamp,
        });
        let _ = std::fs::write(
            backup_path.with_extension("json"),
            serde_json::to_vec_pretty(&meta).unwrap_or_default(),
        );
        backup = Some(backup_path);
    }

    // 2. 下载新版本（内部有 tmp → sha1 → rename 的完整校验）。
    //    失败要把旧文件从备份挪回来，避免模组从列表里消失。
    let (installed, sha1) = match install_version(&update.latest, mods_dir, tmp_dir).await {
        Ok(result) => result,
        Err(err) => {
            if let Some(backup_path) = &backup {
                restore_backup(backup_path, &old_path);
            }
            return Err(err);
        }
    };
    let installed_name = installed
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    // 3. 原来禁用的，更新后保持禁用。
    if disabled {
        let disabled_path = mods_dir.join(format!(
            "{installed_name}{}",
            crate::core::mods::DISABLED_SUFFIX
        ));
        // 改名失败同样回滚：删掉刚下载的成品，把备份挪回原位置，保持更新前状态。
        if let Err(err) = std::fs::rename(&installed, &disabled_path) {
            let message = format!("改名失败：{}", disabled_path.display());
            let _ = std::fs::remove_file(&installed);
            if let Some(backup_path) = &backup {
                restore_backup(backup_path, &old_path);
            }
            return Err(anyhow::anyhow!("{message}: {err}"));
        }
    }
    let final_name = if disabled {
        format!("{installed_name}{}", crate::core::mods::DISABLED_SUFFIX)
    } else {
        installed_name
    };

    // 4. 更新关系记录：文件真的落地之后才写。
    let mut relations = crate::core::relations::Relations::load(instance_dir);
    relations.record(crate::core::relations::RelationEntry {
        platform: crate::core::relations::platform_key(update.platform).to_owned(),
        project_id: update.project_id.clone(),
        version_id: update.latest.id.clone(),
        version_name: update.latest.name.clone(),
        title: update
            .current_version
            .clone()
            .unwrap_or_else(|| update.latest.name.clone()),
        file_name: final_name.clone(),
        sha1: sha1.clone(),
        dependencies: Vec::new(),
        cross: None,
        cross_checked: false,
        url: None,
    });
    let _ = relations.save(instance_dir);
    Ok((final_name, sha1))
}

/// 更新失败时把备份目录里的旧文件挪回 `mods/` 原位置，保持更新前状态。
///
/// 恢复过程本身也尽量别破坏模型：如果原位置已被别的文件占住，就把当前这份留在备份目录，
/// 并把原因记进日志（不往上抛，主错误已经更值得用户看到）。
fn restore_backup(backup_path: &Path, old_path: &Path) {
    match std::fs::rename(backup_path, old_path) {
        Ok(()) => {}
        Err(err) => {
            tracing::error!(
                "更新失败回滚也失败：无法把 {} 挪回 {}：{err}",
                backup_path.display(),
                old_path.display()
            );
        }
    }
}

/// 检查一个项目的更新：拉候选版本，只认正式版，取发布日期最新的一条。
///
/// 返回 `None` 表示已是最新（或该项目没有可用的正式版）。
pub async fn check_update_one(
    item: UpdateItem,
    game_version: &str,
    loader: Option<LoaderKind>,
) -> Result<Option<ModUpdate>> {
    let versions = project_versions(item.platform, &item.project_id, game_version, loader).await?;
    let latest = versions
        .into_iter()
        .filter(|version| version.kind == "release")
        .max_by(|a, b| a.published.cmp(&b.published));
    let Some(latest) = latest else {
        return Ok(None);
    };
    let same_version = item.version_id.as_deref() == Some(latest.id.as_str());
    let same_file = item
        .sha1
        .as_deref()
        .is_some_and(|sha1| latest.sha1.as_deref() == Some(sha1));
    if same_version || same_file {
        return Ok(None);
    }
    Ok(Some(ModUpdate {
        key: item.key,
        platform: item.platform,
        project_id: item.project_id,
        current_version: item.version_name,
        latest,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个用例一个独立临时目录（不依赖项目里的测试设施）。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mc-launcher-market-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn stream_to_temp_hashes_chunk_by_chunk() {
        let dir = temp_dir("stream");
        let temp = dir.join("demo.jar.part");
        let whole: &[u8] = b"modrinth jar bytes, split into uneven chunks";
        // 不等长分块：验证写盘内容完整、增量 sha1 和整段两次算一致。
        let chunks: Vec<std::result::Result<&[u8], std::io::Error>> =
            vec![Ok(&whole[..3]), Ok(&whole[3..10]), Ok(&whole[10..])];
        let (written, actual) = stream_to_temp(futures_util::stream::iter(chunks), &temp)
            .await
            .unwrap();
        assert_eq!(written, whole.len() as u64);
        assert_eq!(std::fs::read(&temp).unwrap(), whole);
        assert_eq!(actual, crate::core::download::sha1_hex(whole));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_target_is_rejected_with_clear_message() {
        let dir = temp_dir("exists");
        let target = dir.join("sodium.jar");
        std::fs::write(&target, b"old").unwrap();
        let err = ensure_target_absent(&target, "sodium.jar").unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("已存在同名文件，先删除或改名"),
            "unexpected message: {message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha1_verification_handles_mismatch_and_missing() {
        assert!(verify_sha1("aaaa", Some("bbbb"), "demo.jar").is_err());
        // 大小写不同算一致；版本没声明 sha1 就不校验。
        assert!(verify_sha1("ABCD", Some("abcd"), "demo.jar").is_ok());
        assert!(verify_sha1("anything", None, "demo.jar").is_ok());
    }

    #[test]
    fn temp_guard_cleans_up_unless_disarmed() {
        let dir = temp_dir("guard");
        let path = dir.join("demo.jar.part");
        std::fs::write(&path, b"half").unwrap();
        drop(TempGuard::new(path.clone()));
        assert!(!path.exists(), "armed guard should remove the temp file");

        std::fs::write(&path, b"done").unwrap();
        let mut guard = TempGuard::new(path.clone());
        guard.disarm();
        drop(guard);
        assert!(path.exists(), "disarmed guard must keep the file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
