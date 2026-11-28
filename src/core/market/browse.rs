use anyhow::{Context, Result};

use super::transport::{
    CURSEFORGE_BASE, CURSEFORGE_TIMEOUT, MODRINTH_BASE, client, curseforge_loader, loader_slug,
    send_retry,
};
use super::{MarketCategory, MarketItem, MarketPage, MarketPlatform, MarketQuery};

/// 每页条数，两个平台都给 20。
pub const PAGE_SIZE: usize = 50;

/// CurseForge 的搜索响应体比 Modrinth 大得多（带简介/logo/链接），
/// 经镜像传 30 条都经常读超时，压回 20 条（之前的稳定值）。
pub const CURSEFORGE_PAGE_SIZE: usize = 20;

/// CurseForge 的「模组」类目。
const CURSEFORGE_CLASS_MODS: u32 = 6;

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
