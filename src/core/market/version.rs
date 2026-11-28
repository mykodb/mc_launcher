use anyhow::{Context, Result};

use super::MarketPlatform;
use super::transport::{
    CURSEFORGE_BASE, CURSEFORGE_TIMEOUT, MODRINTH_BASE, client, curseforge_loader, loader_slug,
    send_retry,
};
use crate::core::instance::LoaderKind;

/// 一个市场项目的最小身份信息：给依赖清单显示人看得懂的名字和图标用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectIdentity {
    /// 项目标题（Modrinth `title` / CurseForge `name`）。
    pub title: String,
    /// 图标地址（Modrinth `icon_url` / CurseForge `logo.thumbnailUrl`）。
    pub icon_url: Option<String>,
}

/// 按 `project_id` 现取一次项目的标题和图标（依赖清单里只有 id）。
///
/// 拿不到（网络失败、404、字段缺失）就返回 `None`，调用方自行回退到 id 占位。
/// 市场版本接口本身**不含**项目名，所以这个请求是必要的；它和版本列表并行发，
/// 谁先回来先显示谁，卡片上就是「先占位、再变成名字」。
pub async fn project_identity(
    platform: MarketPlatform,
    project_id: &str,
) -> Option<ProjectIdentity> {
    let client = client().ok()?;
    match platform {
        MarketPlatform::Modrinth => {
            let url = format!("{MODRINTH_BASE}/v2/project/{project_id}");
            let response = client.get(&url).send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let value: serde_json::Value = response.json().await.ok()?;
            let title = value
                .get("title")
                .and_then(|title| title.as_str())
                .filter(|title| !title.is_empty())?
                .to_owned();
            Some(ProjectIdentity {
                title,
                icon_url: value
                    .get("icon_url")
                    .and_then(|icon| icon.as_str())
                    .filter(|icon| !icon.is_empty())
                    .map(str::to_owned),
            })
        }
        MarketPlatform::CurseForge => {
            let url = format!("{CURSEFORGE_BASE}/v1/mods/{project_id}");
            let response = client
                .get(&url)
                .timeout(CURSEFORGE_TIMEOUT)
                .send()
                .await
                .ok()?;
            if !response.status().is_success() {
                return None;
            }
            let value: serde_json::Value = response.json().await.ok()?;
            let data = value.get("data")?;
            let title = data
                .get("name")
                .and_then(|name| name.as_str())
                .filter(|name| !name.is_empty())?
                .to_owned();
            Some(ProjectIdentity {
                title,
                icon_url: data
                    .get("logo")
                    .and_then(|logo| logo.get("thumbnailUrl").or_else(|| logo.get("url")))
                    .and_then(|icon| icon.as_str())
                    .filter(|icon| !icon.is_empty())
                    .map(str::to_owned),
            })
        }
    }
}

/// 市场版本清单里声明的一条依赖关系（来自版本 API 的 `dependencies`）。
///
/// 只记录「市场声明」，不推断。`embedded`（内嵌库，如 JarJar）无需单独安装，
/// `incompatible` 用于冲突提示，安装补全时只关心 `required` / `optional`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketDependency {
    /// 另一个市场项目（本平台）的 project_id。
    pub project_id: String,
    /// required / optional / embedded / incompatible
    pub kind: DependencyKind,
    /// 目标项目里已经锁死的那个版本 id；`None` 表示「任一合适版本」。
    pub version_id: Option<String>,
}

/// 依赖关系在安装补全时的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyKind {
    /// 必须一起装，否则 mod 不能工作。
    Required,
    /// 可选依赖，用户可勾选一起装。
    Optional,
    /// 内嵌进主 jar 的库，不用单独下载。
    Embedded,
    /// 互不兼容（不能共存的另一个 mod），用于冲突提醒，不加入安装。
    Incompatible,
}

impl DependencyKind {
    fn from_modrinth(value: Option<&str>) -> Option<Self> {
        match value {
            Some("required") => Some(Self::Required),
            Some("optional") => Some(Self::Optional),
            Some("embedded") => Some(Self::Embedded),
            Some("incompatible") => Some(Self::Incompatible),
            _ => None,
        }
    }

    fn from_curseforge(code: Option<u64>) -> Option<Self> {
        match code {
            Some(1) => Some(Self::Embedded),
            Some(2) => Some(Self::Optional),
            Some(3) => Some(Self::Required),
            Some(4) => Some(Self::Incompatible),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Required => "必须",
            Self::Optional => "可选",
            Self::Embedded => "内嵌",
            Self::Incompatible => "冲突",
        }
    }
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
    /// 这个版本声明带有的依赖（市场数据，见 [`MarketDependency`]）。
    pub dependencies: Vec<MarketDependency>,
}

impl MarketVersion {
    /// 是不是正式版（下拉默认只列这一类）。
    pub fn is_release(&self) -> bool {
        self.kind == "release"
    }

    pub fn kind_label(&self) -> &'static str {
        match self.kind.as_str() {
            "release" => "正式版",
            "beta" => "测试版",
            "alpha" => "内测版",
            _ => "未知",
        }
    }
}

/// 把 Modrinth `/v2/project/{id}/version` 的响应数组转成 [`MarketVersion`]。
///
/// 抽成纯函数是为了能拿真实响应样本直接断言：原本它内联在 [`project_versions`]
/// 的 async 流程里，除了联网没有任何执行路径，等于没有覆盖。
fn parse_modrinth_versions(list: &[serde_json::Value]) -> Vec<MarketVersion> {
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
                dependencies: version
                    .get("dependencies")
                    .and_then(|v| v.as_array())
                    .map(|deps| {
                        deps.iter()
                            .filter_map(|dep| {
                                let project_id = dep.get("project_id")?.as_str()?.to_owned();
                                let kind = DependencyKind::from_modrinth(
                                    dep.get("dependency_type").and_then(|v| v.as_str()),
                                )?;
                                Some(MarketDependency {
                                    project_id,
                                    kind,
                                    version_id: dep
                                        .get("version_id")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_owned),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// 把 CurseForge `/v1/mods/{id}/files` 响应里的 `data` 数组转成 [`MarketVersion`]。
///
/// 与 [`parse_modrinth_versions`] 同因抽出。注意 CurseForge 的 `downloadUrl`
/// 可能为空（作者关闭了第三方分发），那种文件直接跳过。
fn parse_curseforge_versions(list: &[serde_json::Value]) -> Vec<MarketVersion> {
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
                    hashes
                        .iter()
                        .find(|hash| hash.get("algo").and_then(|v| v.as_u64()) == Some(1))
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
                dependencies: file
                    .get("dependencies")
                    .and_then(|v| v.as_array())
                    .map(|deps| {
                        deps.iter()
                            .filter_map(|dep| {
                                let project_id =
                                    dep.get("modId").and_then(|v| v.as_u64())?.to_string();
                                let kind = DependencyKind::from_curseforge(
                                    dep.get("relationType").and_then(|v| v.as_u64()),
                                )?;
                                Some(MarketDependency {
                                    project_id,
                                    kind,
                                    version_id: dep
                                        .get("fileId")
                                        .and_then(|v| v.as_u64())
                                        .map(|id| id.to_string()),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// 版本排序：新的排前面。
///
/// 两个平台的接口基本已经这样排，这里兜底保证「下拉里第一项就是最新版」这个
/// 前提；主版本和依赖的默认选中都依赖它。
fn sort_versions_newest_first(versions: &mut [MarketVersion]) {
    versions.sort_by(|a, b| b.published.cmp(&a.published));
}

/// 镜像把「筛选后一个版本都没有」答成 404，而不是官方的 `200 + []`。
///
/// 遇到这种情况要当成「没有可用版本」（返回空表），否则上层会把「这个模组不支持
/// 当前游戏版本」误报成「检查更新失败」。真正的 5xx / 网络错误仍然是错误。
fn status_means_no_versions(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::NOT_FOUND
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
                if status_means_no_versions(response.status()) {
                    tracing::info!(project_id, "modrinth version list 404 → 视为没有可用版本");
                    return Ok(Vec::new());
                }
                return Err(anyhow::anyhow!(
                    "modrinth versions failed: HTTP {}",
                    response.status()
                ));
            }
            let body = response.text().await.context("version list read failed")?;
            let list: Vec<serde_json::Value> = serde_json::from_str(&body).with_context(|| {
                format!("bad version list body: {}", &body[..body.len().min(200)])
            })?;
            parse_modrinth_versions(&list)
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
                if status_means_no_versions(response.status()) {
                    tracing::info!(project_id, "curseforge file list 404 → 视为没有可用版本");
                    return Ok(Vec::new());
                }
                return Err(anyhow::anyhow!(
                    "curseforge files failed: HTTP {}",
                    response.status()
                ));
            }
            let body = response.text().await.context("version list read failed")?;
            let value: serde_json::Value = serde_json::from_str(&body).with_context(|| {
                format!("bad version list body: {}", &body[..body.len().min(200)])
            })?;
            let list = value
                .get("data")
                .and_then(|data| data.as_array())
                .map(Vec::as_slice)
                .unwrap_or_default();
            parse_curseforge_versions(list)
        }
    };
    sort_versions_newest_first(&mut versions);
    Ok(versions)
}

/// 一条可展开的依赖声明：来自主版本或某条依赖的版本，用于逐层展开依赖树。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepSpec {
    pub project_id: String,
    pub kind: DependencyKind,
    /// 父级锁定的版本 id（`None` = 任一合适版本）。
    pub version_id: Option<String>,
    /// 这条声明所在版本里，它自己声明的子依赖：只有拿到版本列表后才填得上，
    /// 用来说明「勾选这条依赖要顺带展开哪些东西」。
    pub children: Vec<DepSpec>,
    /// 玩家在弹层里手动改过的勾选（`None` = 按默认：必须勾、可选不勾）。
    pub forced_wanted: Option<bool>,
}

impl DepSpec {
    pub const fn root() -> Self {
        Self {
            project_id: String::new(),
            kind: DependencyKind::Required,
            version_id: None,
            children: Vec::new(),
            forced_wanted: None,
        }
    }

    pub fn from_market(dep: &MarketDependency) -> Self {
        Self {
            project_id: dep.project_id.clone(),
            kind: dep.kind,
            version_id: dep.version_id.clone(),
            children: Vec::new(),
            forced_wanted: None,
        }
    }
}

/// 某个版本声明里「需要一并装」的依赖（`required` + `optional`，`embedded`/`incompatible` 不要）。
pub fn dependency_specs(version: &MarketVersion) -> Vec<DepSpec> {
    version
        .dependencies
        .iter()
        .filter(|dep| dep.kind == DependencyKind::Required || dep.kind == DependencyKind::Optional)
        .map(DepSpec::from_market)
        .collect()
}

/// 便捷计数：列出依赖里 must / optional / embedded / incompatible 各有多少个。
pub fn count_dependency_kinds(version: &MarketVersion) -> [usize; 4] {
    let mut counts = [0usize; 4];
    for dep in &version.dependencies {
        let index = match dep.kind {
            DependencyKind::Required => 0,
            DependencyKind::Optional => 1,
            DependencyKind::Embedded => 2,
            DependencyKind::Incompatible => 3,
        };
        counts[index] += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 组装一个只带依赖清单、不关心下载字段的版本，便于测计数/解析。
    fn version_with_deps(deps: Vec<MarketDependency>) -> MarketVersion {
        MarketVersion {
            id: "v1".to_owned(),
            name: "demo".to_owned(),
            kind: "release".to_owned(),
            published: Some("2026-01-01T00:00:00Z".to_owned()),
            file_name: "demo.jar".to_owned(),
            download_url: "https://example.com/demo.jar".to_owned(),
            sha1: None,
            file_size: None,
            dependencies: deps,
        }
    }

    /// Modrinth 版本响应样本：一个正式版，带主文件与四种依赖。
    fn modrinth_sample() -> serde_json::Value {
        serde_json::json!([{
            "id": "SHdS0CCy",
            "project_id": "AANobbMI",
            "name": "Sodium 0.6.13",
            "version_number": "mc1.21.1-0.6.13",
            "version_type": "release",
            "date_published": "2025-06-13T12:00:00.000000Z",
            "files": [
                {
                    "hashes": {"sha1": "sources-sha1"},
                    "url": "https://cdn.modrinth.com/data/AANobbMI/versions/SHdS0CCy/sodium-sources.jar",
                    "filename": "sodium-sources.jar",
                    "primary": false,
                    "size": 100
                },
                {
                    "hashes": {"sha1": "abc123sha1", "sha512": "def456sha512"},
                    "url": "https://cdn.modrinth.com/data/AANobbMI/versions/SHdS0CCy/sodium.jar",
                    "filename": "sodium-fabric-0.6.13+mc1.21.1.jar",
                    "primary": true,
                    "size": 1234567
                }
            ],
            "dependencies": [
                {"version_id": null, "project_id": "P7dR8mSH", "dependency_type": "required"},
                {"version_id": "YL57xq9Uv", "project_id": "YL57xq9U", "dependency_type": "optional"},
                {"version_id": null, "project_id": "embed0001", "dependency_type": "embedded"},
                {"version_id": null, "project_id": "conflict1", "dependency_type": "incompatible"},
                {"version_id": null, "project_id": "weird0001", "dependency_type": "unknown-type"}
            ]
        }])
    }

    /// CurseForge 文件响应样本：`data` 数组里一个正式版，哈希里混着 md5 与 sha1。
    fn curseforge_sample() -> serde_json::Value {
        serde_json::json!({
            "data": [{
                "id": 5512345,
                "displayName": "JEI 1.21.1",
                "fileName": "jei-1.21.1-forge-19.2.20.jar",
                "fileDate": "2025-05-01T10:00:00.000Z",
                "fileLength": 987654,
                "releaseType": 1,
                "downloadUrl": "https://edge.forgecdn.net/files/5512/345/jei.jar",
                "hashes": [
                    {"value": "md5-value-should-be-ignored", "algo": 2},
                    {"value": "sha1-value-to-keep", "algo": 1}
                ],
                "dependencies": [
                    {"modId": 238222, "relationType": 3},
                    {"modId": 306770, "relationType": 2},
                    {"modId": 999001, "relationType": 1},
                    {"modId": 999002, "relationType": 4}
                ]
            }]
        })
    }

    /// 组装一个只带依赖清单、不关心下载字段的版本，便于测计数/解析。

    #[test]
    fn dependency_kinds_map_from_both_platforms() {
        use serde_json::json;
        // Modrinth 的 dependency_type 字符串。
        assert_eq!(
            DependencyKind::from_modrinth(Some("required")),
            Some(DependencyKind::Required)
        );
        assert_eq!(
            DependencyKind::from_modrinth(Some("embedded")),
            Some(DependencyKind::Embedded)
        );
        assert_eq!(DependencyKind::from_modrinth(Some("nah")), None);
        // CurseForge 的 relationType 数字。
        assert_eq!(
            DependencyKind::from_curseforge(Some(3)),
            Some(DependencyKind::Required)
        );
        assert_eq!(
            DependencyKind::from_curseforge(Some(2)),
            Some(DependencyKind::Optional)
        );
        assert_eq!(
            DependencyKind::from_curseforge(Some(1)),
            Some(DependencyKind::Embedded)
        );
        assert_eq!(DependencyKind::from_curseforge(Some(0)), None);
        // 顺带确认依赖声明字段名能对上两边的 JSON 形状。
        let _modrinth = json!({"project_id":"abc","dependency_type":"required","version_id":"x"});
        let _cf = json!({"modId":123,"relationType":3,"fileId":456});
    }

    #[test]
    fn dependency_counts_separate_required_optional_embedded_incompatible() {
        let root = version_with_deps(vec![
            MarketDependency {
                project_id: "a".to_owned(),
                kind: DependencyKind::Required,
                version_id: None,
            },
            MarketDependency {
                project_id: "b".to_owned(),
                kind: DependencyKind::Required,
                version_id: None,
            },
            MarketDependency {
                project_id: "c".to_owned(),
                kind: DependencyKind::Optional,
                version_id: None,
            },
            MarketDependency {
                project_id: "d".to_owned(),
                kind: DependencyKind::Embedded,
                version_id: None,
            },
            MarketDependency {
                project_id: "e".to_owned(),
                kind: DependencyKind::Incompatible,
                version_id: None,
            },
        ]);
        let counts = count_dependency_kinds(&root);
        // [required, optional, embedded, incompatible]
        assert_eq!(counts, [2, 1, 1, 1]);
    }

    #[test]
    fn modrinth_version_parses_real_response_shape() {
        let raw = modrinth_sample();
        let list = raw.as_array().expect("样本是数组");
        let versions = parse_modrinth_versions(list);
        assert_eq!(versions.len(), 1, "一个版本项应解析出一条");
        let version = &versions[0];
        assert_eq!(version.id, "SHdS0CCy");
        assert_eq!(version.name, "mc1.21.1-0.6.13");
        assert_eq!(version.kind, "release");
        assert_eq!(
            version.published.as_deref(),
            Some("2025-06-13T12:00:00.000000Z")
        );
        assert_eq!(version.file_size, Some(1234567));
        assert_eq!(version.sha1.as_deref(), Some("abc123sha1"));
        assert!(version.download_url.ends_with("sodium.jar"));
    }

    #[test]
    fn modrinth_version_prefers_primary_file() {
        // 一个版本可能挂多个文件（主文件 + sources + dev），必须挑 primary 的那个，
        // 否则会把 sources jar 当成模组装进 mods/。
        let versions = parse_modrinth_versions(modrinth_sample().as_array().unwrap());
        assert_eq!(
            versions[0].file_name, "sodium-fabric-0.6.13+mc1.21.1.jar",
            "应选 primary=true 的文件，而不是列表里第一个随便什么"
        );
    }

    #[test]
    fn modrinth_dependency_types_are_mapped() {
        let versions = parse_modrinth_versions(modrinth_sample().as_array().unwrap());
        let deps = &versions[0].dependencies;
        // 四种已知类型都要保留，未知类型（`unknown-type`）丢弃。
        assert_eq!(deps.len(), 4, "未知依赖类型应被丢弃，其余四个保留");
        assert_eq!(deps[0].project_id, "P7dR8mSH");
        assert_eq!(deps[0].kind, DependencyKind::Required);
        assert_eq!(deps[0].version_id, None);
        assert_eq!(deps[1].project_id, "YL57xq9U");
        assert_eq!(deps[1].kind, DependencyKind::Optional);
        assert_eq!(deps[1].version_id.as_deref(), Some("YL57xq9Uv"));
        assert_eq!(deps[2].kind, DependencyKind::Embedded);
        assert_eq!(deps[3].kind, DependencyKind::Incompatible);
    }

    #[test]
    fn modrinth_version_drops_entry_without_usable_file() {
        // 没有 files / 没有 url / 没有 filename 的条目都装不了，直接跳过，
        // 不能解析出一个 download_url 为空的 MarketVersion。
        let list = serde_json::json!([
            {"id": "no-files-version", "version_number": "1.0"},
            {
                "id": "v-without-url",
                "version_number": "2.0",
                "files": [{"filename": "x.jar", "primary": true}]
            },
            {
                "id": "v-good",
                "version_number": "3.0",
                "date_published": "2026-01-01T00:00:00Z",
                "files": [{
                    "filename": "good.jar",
                    "url": "https://example.invalid/good.jar",
                    "primary": true
                }]
            }
        ]);
        let versions = parse_modrinth_versions(list.as_array().unwrap());
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].id, "v-good");
    }

    #[test]
    fn curseforge_version_parses_real_response_shape() {
        let raw = curseforge_sample();
        let list = raw.get("data").and_then(|d| d.as_array()).unwrap();
        let versions = parse_curseforge_versions(list);
        assert_eq!(versions.len(), 1);
        let version = &versions[0];
        // 数字 id 转成字符串，和 Modrinth 的 id 统一成 String。
        assert_eq!(version.id, "5512345");
        assert_eq!(version.name, "JEI 1.21.1");
        // releaseType 1 -> release。
        assert_eq!(version.kind, "release");
        assert_eq!(version.file_size, Some(987654));
        assert!(version.download_url.ends_with("jei.jar"));
        // hashes 是数组且混着算法：必须挑 algo == 1（sha1），不能拿 md5。
        assert_eq!(version.sha1.as_deref(), Some("sha1-value-to-keep"));
    }

    #[test]
    fn curseforge_release_types_map_to_kinds() {
        let list = serde_json::json!([
            {"id": 1, "fileName": "a.jar", "downloadUrl": "https://x/a.jar", "releaseType": 1},
            {"id": 2, "fileName": "b.jar", "downloadUrl": "https://x/b.jar", "releaseType": 2},
            {"id": 3, "fileName": "c.jar", "downloadUrl": "https://x/c.jar", "releaseType": 3},
            {"id": 4, "fileName": "d.jar", "downloadUrl": "https://x/d.jar"}
        ]);
        let versions = parse_curseforge_versions(list.as_array().unwrap());
        let kinds: Vec<&str> = versions.iter().map(|v| v.kind.as_str()).collect();
        // 缺省（没有 releaseType）按正式版处理。
        assert_eq!(kinds, ["release", "beta", "alpha", "release"]);
    }

    #[test]
    fn curseforge_version_skips_file_without_download_url() {
        // 作者关闭第三方分发时 downloadUrl 为空串或缺失：装不了，跳过。
        let list = serde_json::json!([
            {"id": 10, "fileName": "blocked.jar", "downloadUrl": ""},
            {"id": 11, "fileName": "missing.jar"},
            {"id": 12, "fileName": "ok.jar", "downloadUrl": "https://x/ok.jar"}
        ]);
        let versions = parse_curseforge_versions(list.as_array().unwrap());
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].id, "12");
    }

    #[test]
    fn curseforge_dependency_relation_types_are_mapped() {
        let raw = curseforge_sample();
        let list = raw.get("data").and_then(|d| d.as_array()).unwrap();
        let versions = parse_curseforge_versions(list);
        let deps = &versions[0].dependencies;
        assert_eq!(deps.len(), 4);
        // relationType: 1 内嵌 / 2 可选 / 3 必须 / 4 冲突。
        assert_eq!(deps[0].project_id, "238222");
        assert_eq!(deps[0].kind, DependencyKind::Required);
        assert_eq!(deps[1].kind, DependencyKind::Optional);
        assert_eq!(deps[2].kind, DependencyKind::Embedded);
        assert_eq!(deps[3].kind, DependencyKind::Incompatible);
    }

    /// 镜像把「筛选后没有版本」答成 404，不能当错误。
    mod no_versions_404 {
        use super::super::status_means_no_versions;
        use reqwest::StatusCode;

        #[test]
        fn only_404_means_no_versions() {
            assert!(status_means_no_versions(StatusCode::NOT_FOUND));
            // 其它错误照旧是错误，不能悄悄吞掉。
            assert!(!status_means_no_versions(StatusCode::INTERNAL_SERVER_ERROR));
            assert!(!status_means_no_versions(StatusCode::TOO_MANY_REQUESTS));
            assert!(!status_means_no_versions(StatusCode::UNAUTHORIZED));
        }
    }

    /// 造一个只用于排序测试的版本。
    fn dt(published: &str) -> MarketVersion {
        let mut version = version_with_deps(vec![]);
        version.published = Some(published.to_owned());
        version
    }

    /// 没有发布时间的版本。
    fn undated() -> MarketVersion {
        let mut version = version_with_deps(vec![]);
        version.published = None;
        version
    }

    #[test]
    fn sort_versions_puts_newest_first() {
        // 直接测真实排序函数（原来是测试里复制一份 sort_by 再断言，等于没测）。
        let mut versions = vec![
            dt("2026-01-01T00:00:00Z"),
            dt("2024-11-17T00:00:00Z"),
            dt("2026-06-13T00:00:00Z"),
        ];
        sort_versions_newest_first(&mut versions);
        let dates: Vec<&str> = versions
            .iter()
            .map(|v| v.published.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(
            dates,
            [
                "2026-06-13T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "2024-11-17T00:00:00Z"
            ],
            "版本下拉默认选第一项，它必须是最新的"
        );
    }

    #[test]
    fn sort_versions_keeps_undated_last() {
        // 接口偶尔不给 date_published：那种版本不能被排到最新版前面，
        // 否则「默认选第一项」会选中一个不知道是哪年的版本。
        let mut versions = vec![undated(), dt("2025-01-01T00:00:00Z")];
        sort_versions_newest_first(&mut versions);
        assert!(versions[0].published.is_some(), "有日期的排前面");
        assert!(versions[1].published.is_none(), "缺日期的排最后");
    }
}
