use anyhow::{Context, Result};

use super::MarketPlatform;
use super::transport::{CURSEFORGE_BASE, MODRINTH_BASE, client, send_retry};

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
        // 优先用 slug：Modrinth 的 `project_id` 是随机串，拼进地址就是 404
        // （`modrinth.com/mod/XxWD5pD3` 打不开，`modrinth.com/mod/ae2` 才行）。
        "modrinth" => Some(format!(
            "https://modrinth.com/mod/{}",
            slug.unwrap_or(project_id)
        )),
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

/// 取 CurseForge 项目的全部作者（团队项目会有好几个：AE2 就是 thetechnici4n / shartte /
/// TeamAppliedEnergistics），只比第一个必然漏判。
async fn curseforge_authors_of(client: &reqwest::Client, project_id: &str) -> Result<Vec<String>> {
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
        .map(|authors| {
            authors
                .iter()
                .filter_map(|author| author["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// 两组作者里只要有一对能对上就算同一个项目（团队项目作者列表常不一致）。
fn authors_match(left: &[String], right: &[&str]) -> bool {
    left.iter()
        .any(|a| right.iter().any(|b| author_matches(a, b)))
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
    // 两边都尽量凑出「作者集合」再比交集：团队项目作者不止一个，只比某一个会漏判。
    let authors: Vec<String> = match platform {
        MarketPlatform::Modrinth => modrinth_author_of(client, project_id, title)
            .await?
            .into_iter()
            .collect(),
        MarketPlatform::CurseForge => curseforge_authors_of(client, project_id).await?,
    };
    if authors.is_empty() {
        return Ok(None);
    }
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
                let item_authors: Vec<&str> = item["authors"]
                    .as_array()
                    .map(|authors| {
                        authors
                            .iter()
                            .filter_map(|author| author["name"].as_str())
                            .collect()
                    })
                    .unwrap_or_default();
                if name.eq_ignore_ascii_case(title)
                    && authors_match(&authors, &item_authors)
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
                    && authors_match(&authors, &[hit_author])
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
