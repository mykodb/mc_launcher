//! 版本清单（version_manifest_v2.json）的获取与缓存。
//!
//! 缓存策略：
//!
//! - 磁盘上存原始 JSON（`<data>/meta/version_manifest_v2.json`）和一份元信息
//!   （`.meta.json`，记 `fetched_at` / `ETag` / `Last-Modified`）；
//! - TTL 1 小时：没过期就直接用缓存，**不联网**；
//! - 过期后带条件请求（If-None-Match / If-Modified-Since）去问服务器：
//!   200 就更新缓存，304 只刷新时间戳；
//! - 网络失败时，有旧缓存就退回过期缓存并警告，同时把这次回退记成新的抓取
//!   时间（1 小时 TTL 内不再重试，避免每次调用都重新打满一遍超时）；没有缓存才报错。
//!
//! `Auto` 源会依次尝试官方与 BMCLAPI。

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::core::config::{Config, Paths, atomic_write};
use crate::core::download::{Source, candidates};

/// 官方版本清单地址（v2 格式，带 sha1 与 complianceLevel）。
pub const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
/// 缓存文件名。
pub const MANIFEST_FILE: &str = "version_manifest_v2.json";
/// 缓存有效期：1 小时。
pub const CACHE_TTL: Duration = Duration::from_secs(60 * 60);

const USER_AGENT: &str = concat!("mc_launcher/", env!("CARGO_PKG_VERSION"));

/// 版本清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionManifest {
    pub latest: Latest,
    pub versions: Vec<VersionSummary>,
}

/// 清单里的「最新版本」指针。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    pub release: String,
    pub snapshot: String,
}

/// 清单里的一条版本记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionSummary {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: VersionKind,
    pub url: String,
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub time: String,
    #[serde(default, rename = "releaseTime")]
    pub release_time: String,
    #[serde(default, rename = "complianceLevel")]
    pub compliance_level: Option<u32>,
}

// 版本类型统一放在 version 模块里，这里重导出，保持 `meta::VersionKind` 可用。
pub use crate::core::version::VersionKind;

impl VersionManifest {
    /// 版本总数。
    pub fn len(&self) -> usize {
        self.versions.len()
    }

    /// 清单是否为空。
    pub fn is_empty(&self) -> bool {
        self.versions.is_empty()
    }

    /// 某一类版本的数量。
    pub fn count(&self, kind: VersionKind) -> usize {
        self.versions.iter().filter(|v| v.kind == kind).count()
    }

    /// 按 id 查一条版本。
    pub fn get(&self, id: &str) -> Option<&VersionSummary> {
        self.versions.iter().find(|v| v.id == id)
    }
}

/// 缓存元信息，和清单正文分两个文件存。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CacheMeta {
    #[serde(default)]
    fetched_at: u64,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    last_modified: Option<String>,
}

/// 本次获取的结果状态，CLI 会打印出来，也方便测试判断有没有联网。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheState {
    /// 缓存未过期，直接命中（附带缓存年龄）。
    Fresh(Duration),
    /// 缓存过期，重新下载了。
    Downloaded,
    /// 缓存过期，服务器回 304，只刷新了时间戳。
    Revalidated,
    /// 网络失败，用了过期缓存。
    StaleFallback,
}

impl fmt::Display for CacheState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fresh(age) => write!(f, "cache hit (fetched {} minutes ago)", age.as_secs() / 60),
            Self::Downloaded => write!(f, "updated from network"),
            Self::Revalidated => write!(f, "not modified (304)"),
            Self::StaleFallback => write!(f, "network failed, using stale cache"),
        }
    }
}

/// 获取清单的结果。
#[derive(Debug, Clone)]
pub struct ManifestOutcome {
    pub manifest: VersionManifest,
    pub state: CacheState,
}

/// 缓存正文与元信息文件的路径。
fn cache_paths(paths: &Paths) -> (PathBuf, PathBuf) {
    let dir = paths.meta_dir();
    let body = dir.join(MANIFEST_FILE);
    let sidecar = dir.join(format!("{MANIFEST_FILE}.meta.json"));
    (body, sidecar)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read_cache(body: &Path, sidecar: &Path) -> Option<(VersionManifest, CacheMeta)> {
    let text = std::fs::read_to_string(body).ok()?;
    let manifest = match serde_json::from_str::<VersionManifest>(&text) {
        Ok(manifest) => manifest,
        Err(err) => {
            warn!(path = %body.display(), error = %err, "failed to parse local version manifest, ignoring cache");
            return None;
        }
    };
    // 元信息缺失时按「很久以前抓的」处理：还能当兜底缓存用，但会触发一次刷新。
    let meta = std::fs::read_to_string(sidecar)
        .ok()
        .and_then(|text| serde_json::from_str::<CacheMeta>(&text).ok())
        .unwrap_or_default();
    Some((manifest, meta))
}

fn write_cache(paths: &Paths, body: &[u8], meta: &CacheMeta) -> Result<()> {
    let (body_path, sidecar) = cache_paths(paths);
    atomic_write(&body_path, body).context("failed to write version manifest cache")?;
    let meta_text =
        serde_json::to_vec_pretty(meta).context("failed to serialize cache metadata")?;
    atomic_write(&sidecar, &meta_text).context("failed to write cache metadata")?;
    Ok(())
}

fn write_cache_meta_only(paths: &Paths, meta: &CacheMeta) -> Result<()> {
    let (_, sidecar) = cache_paths(paths);
    let meta_text =
        serde_json::to_vec_pretty(meta).context("failed to serialize cache metadata")?;
    atomic_write(&sidecar, &meta_text).context("failed to write cache metadata")?;
    Ok(())
}

/// 异步版 [`read_cache`]：清单可能有几 MB，解析别占 async worker。
async fn read_cache_blocking(body: &Path, sidecar: &Path) -> Option<(VersionManifest, CacheMeta)> {
    let body = body.to_path_buf();
    let sidecar = sidecar.to_path_buf();
    match crate::core::run_blocking("读取版本清单缓存", move || {
        read_cache(&body, &sidecar)
    })
    .await
    {
        Ok(cached) => cached,
        Err(err) => {
            // 读缓存失败等同于没有缓存，不能因此让启动失败。
            warn!(error = %err, "failed to read version manifest cache");
            None
        }
    }
}

/// 异步版 [`write_cache`]：写清单 + sidecar 一次包进阻塞线程池。
async fn write_cache_blocking(paths: &Paths, body: Vec<u8>, meta: CacheMeta) -> Result<()> {
    let paths = paths.clone();
    crate::core::run_blocking("写入版本清单缓存", move || {
        write_cache(&paths, &body, &meta)
    })
    .await?
}

/// 异步版 [`write_cache_meta_only`]。
async fn write_cache_meta_only_blocking(paths: &Paths, meta: CacheMeta) -> Result<()> {
    let paths = paths.clone();
    crate::core::run_blocking("写入版本清单缓存时间戳", move || {
        write_cache_meta_only(&paths, &meta)
    })
    .await?
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(30))
        .build()
        .context("failed to build HTTP client")
}

/// 一次请求的结果。
enum FetchOutcome {
    NotModified,
    Fetched {
        body: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

fn header_string(
    response: &reqwest::Response,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn fetch_from(
    client: &reqwest::Client,
    source: &Source,
    cached: Option<&CacheMeta>,
) -> Result<FetchOutcome> {
    let url = source.map_url(MANIFEST_URL);
    let mut request = client.get(&url);

    if let Some(cached) = cached {
        if let Some(etag) = &cached.etag {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(last_modified) = &cached.last_modified {
            request = request.header(reqwest::header::IF_MODIFIED_SINCE, last_modified);
        }
    }

    let response = request
        .send()
        .await
        .with_context(|| format!("failed to request version manifest: {url}"))?;
    let status = response.status();

    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(FetchOutcome::NotModified);
    }
    if !status.is_success() {
        anyhow::bail!("{url} returned HTTP {status}");
    }

    let etag = header_string(&response, reqwest::header::ETAG);
    let last_modified = header_string(&response, reqwest::header::LAST_MODIFIED);
    let body = response
        .bytes()
        .await
        .with_context(|| format!("failed to read version manifest response: {url}"))?
        .to_vec();

    Ok(FetchOutcome::Fetched {
        body,
        etag,
        last_modified,
    })
}

/// 获取版本清单（优先缓存）。
pub async fn load_manifest(config: &Config, paths: &Paths) -> Result<ManifestOutcome> {
    let client = http_client()?;
    let sources = candidates(config);
    load_manifest_with(paths, &sources, unix_now(), move |source, cached| {
        let client = client.clone();
        async move { fetch_from(&client, &source, cached.as_ref()).await }
    })
    .await
}

/// [`load_manifest`] 的可注入版本：`fetch` 代替真实网络请求，TTL、多源回退、
/// 过期缓存兜底等逻辑和线上完全一致，测试用它模拟超时 / 502 / 坏 JSON。
async fn load_manifest_with<F, Fut>(
    paths: &Paths,
    sources: &[Source],
    now: u64,
    mut fetch: F,
) -> Result<ManifestOutcome>
where
    F: FnMut(Source, Option<CacheMeta>) -> Fut,
    Fut: std::future::Future<Output = Result<FetchOutcome>>,
{
    let (body_path, sidecar) = cache_paths(paths);
    let cached = read_cache_blocking(&body_path, &sidecar).await;

    if let Some((manifest, meta)) = &cached {
        let age = Duration::from_secs(now.saturating_sub(meta.fetched_at));
        if age < CACHE_TTL {
            info!(age_secs = age.as_secs(), "version manifest cache hit");
            return Ok(ManifestOutcome {
                manifest: manifest.clone(),
                state: CacheState::Fresh(age),
            });
        }
        debug!(
            age_secs = age.as_secs(),
            "version manifest cache expired, attempting conditional request"
        );
    }

    let cached_meta = cached.as_ref().map(|(_, meta)| meta.clone());
    let mut last_error: Option<anyhow::Error> = None;

    for source in sources {
        let source = source.clone();
        match fetch(source.clone(), cached_meta.clone()).await {
            Ok(FetchOutcome::NotModified) => {
                if let Some((manifest, mut meta)) = cached.clone() {
                    meta.fetched_at = now;
                    write_cache_meta_only_blocking(paths, meta).await?;
                    info!(source = ?source, "version manifest not modified (304), cache timestamp refreshed");
                    return Ok(ManifestOutcome {
                        manifest,
                        state: CacheState::Revalidated,
                    });
                }
                // 理论上进不来：304 只可能在带缓存条件请求时出现。
                warn!(source = ?source, "server returned 304 but no usable local cache, trying next source");
            }
            Ok(FetchOutcome::Fetched {
                body,
                etag,
                last_modified,
            }) => {
                // 清单正文可能有好几 MB，JSON 解析同样放进阻塞线程池。
                // 解析失败要丢掉正文、成功要接着写缓存，所以把正文一起 move 进出。
                let (parsed, body) = crate::core::run_blocking("解析版本清单", move || {
                    let parsed = serde_json::from_slice::<VersionManifest>(&body);
                    (parsed, body)
                })
                .await?;
                let manifest: VersionManifest = match parsed {
                    Ok(manifest) => manifest,
                    Err(err) => {
                        // 200 但正文不是清单（镜像挂错页、返回错误页等）：当作这个源
                        // 失败，继续试下一个源；全部失败时下面还能回落过期缓存。
                        let url = source.map_url(MANIFEST_URL);
                        warn!(
                            source = ?source,
                            error = %err,
                            "version manifest body is not valid JSON, trying next source"
                        );
                        last_error = Some(
                            anyhow::Error::new(err).context(format!("版本清单解析失败：{url}")),
                        );
                        continue;
                    }
                };
                let meta = CacheMeta {
                    fetched_at: now,
                    etag,
                    last_modified,
                };
                write_cache_blocking(paths, body, meta).await?;
                info!(
                    source = ?source,
                    versions = manifest.versions.len(),
                    "version manifest updated"
                );
                return Ok(ManifestOutcome {
                    manifest,
                    state: CacheState::Downloaded,
                });
            }
            Err(err) => {
                warn!(source = ?source, error = %err, "download source failed");
                last_error = Some(err);
            }
        }
    }

    if let Some((manifest, mut meta)) = cached {
        warn!("all download sources failed, falling back to stale cache");
        // 把「这次回退」记成新的抓取时间：否则同进程里每次调用都会重新打满
        // 30s × 源数 的超时，界面一直转圈。内存里的 meta 和落盘的 sidecar 一起更新。
        meta.fetched_at = now;
        if let Err(err) = write_cache_meta_only_blocking(paths, meta).await {
            // 落盘失败不影响本次返回：下次最多还是重试一遍网络。
            warn!(error = %err, "failed to persist refreshed cache timestamp");
        }
        return Ok(ManifestOutcome {
            manifest,
            state: CacheState::StaleFallback,
        });
    }

    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("没有可用的下载源")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> Paths {
        let home =
            std::env::temp_dir().join(format!("mc_launcher_meta_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        Paths::resolve_with(Some(&home)).unwrap()
    }

    const SAMPLE: &str = r#"{
        "latest": { "release": "26.3", "snapshot": "26.4-snapshot-6" },
        "versions": [
            { "id": "26.3", "type": "release", "url": "https://piston-meta.mojang.com/v1/packages/aa/26.3.json",
              "sha1": "aa", "time": "2026-09-15T10:00:00+00:00", "releaseTime": "2026-09-15T10:00:00+00:00",
              "complianceLevel": 1 },
            { "id": "26.4-snapshot-6", "type": "snapshot", "url": "https://piston-meta.mojang.com/v1/packages/bb/s.json",
              "sha1": "bb", "time": "2026-10-30T10:00:00+00:00", "releaseTime": "2026-10-30T10:00:00+00:00" },
            { "id": "c0.30_01c", "type": "old_alpha", "url": "https://piston-meta.mojang.com/v1/packages/cc/a.json",
              "sha1": "cc", "time": "2009-05-01T10:00:00+00:00", "releaseTime": "2009-05-01T10:00:00+00:00" }
        ]
    }"#;

    #[test]
    fn parses_manifest_and_counts_kinds() {
        let manifest: VersionManifest = serde_json::from_str(SAMPLE).unwrap();
        assert_eq!(manifest.latest.release, "26.3");
        assert_eq!(manifest.latest.snapshot, "26.4-snapshot-6");
        assert_eq!(manifest.len(), 3);
        assert_eq!(manifest.count(VersionKind::Release), 1);
        assert_eq!(manifest.count(VersionKind::Snapshot), 1);
        assert_eq!(manifest.count(VersionKind::OldAlpha), 1);
        assert_eq!(manifest.count(VersionKind::OldBeta), 0);
        assert_eq!(manifest.get("26.3").unwrap().sha1, "aa");
        assert_eq!(manifest.get("26.3").unwrap().compliance_level, Some(1));
        assert_eq!(
            manifest.versions[0].kind.label(),
            VersionKind::Release.label()
        );
    }

    #[test]
    fn cache_roundtrip_keeps_body_and_meta() {
        let paths = temp_paths("roundtrip");
        let body = SAMPLE.as_bytes();
        let meta = CacheMeta {
            fetched_at: 1_700_000_000,
            etag: Some("W/\"abc\"".to_owned()),
            last_modified: Some("Tue, 27 Oct 2026 15:00:54 GMT".to_owned()),
        };
        write_cache(&paths, body, &meta).unwrap();

        let (body_path, sidecar) = cache_paths(&paths);
        let (manifest, read_meta) = read_cache(&body_path, &sidecar).unwrap();
        assert_eq!(manifest.len(), 3);
        assert_eq!(read_meta.fetched_at, meta.fetched_at);
        assert_eq!(read_meta.etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(
            read_meta.last_modified.as_deref(),
            Some("Tue, 27 Oct 2026 15:00:54 GMT")
        );

        std::fs::remove_dir_all(&paths.data_dir).unwrap();
    }

    #[test]
    fn corrupt_cache_is_ignored() {
        let paths = temp_paths("corrupt");
        let (body_path, sidecar) = cache_paths(&paths);
        std::fs::create_dir_all(body_path.parent().unwrap()).unwrap();
        std::fs::write(&body_path, "{ not json").unwrap();
        assert!(read_cache(&body_path, &sidecar).is_none());
        std::fs::remove_dir_all(&paths.data_dir).unwrap();
    }

    /// 回归 P1：一个源 200 但正文不是清单（镜像挂错页/错误页）时，换下一个源，
    /// 不能 `?` 直接冒泡把整次获取打断。
    #[tokio::test]
    async fn invalid_json_from_one_source_falls_back_to_next() {
        let paths = temp_paths("parse_fallback");
        let sources = [Source::Official, Source::Bmclapi];
        let now = 1_800_000_000;
        let outcome = load_manifest_with(&paths, &sources, now, |source, _| async move {
            match source {
                Source::Official => Ok(FetchOutcome::Fetched {
                    body: b"<html>502 Bad Gateway</html>".to_vec(),
                    etag: None,
                    last_modified: None,
                }),
                _ => Ok(FetchOutcome::Fetched {
                    body: SAMPLE.as_bytes().to_vec(),
                    etag: Some("\"v2\"".to_owned()),
                    last_modified: None,
                }),
            }
        })
        .await
        .unwrap();

        assert_eq!(outcome.state, CacheState::Downloaded);
        assert_eq!(outcome.manifest.len(), 3);
        let (body_path, sidecar) = cache_paths(&paths);
        let (cached, meta) = read_cache(&body_path, &sidecar).unwrap();
        assert_eq!(cached.len(), 3);
        assert_eq!(meta.fetched_at, now);

        std::fs::remove_dir_all(&paths.data_dir).unwrap();
    }

    /// 回归 P1：所有源都失败、回退过期缓存时，要把这次回退的时间写进 sidecar，
    /// 之后 TTL 内再调用不再打网络（旧实现每次调用都重新打满超时）。
    #[tokio::test]
    async fn stale_fallback_refreshes_fetched_at_and_stops_retrying() {
        let paths = temp_paths("stale_backoff");
        let now = 1_800_000_000u64;
        let expired = CacheMeta {
            fetched_at: now - CACHE_TTL.as_secs() - 60,
            etag: Some("W/\"old\"".to_owned()),
            last_modified: None,
        };
        write_cache(&paths, SAMPLE.as_bytes(), &expired).unwrap();

        let sources = [Source::Official];
        let mut calls = 0usize;
        let outcome = load_manifest_with(&paths, &sources, now, |_, _| {
            calls += 1;
            async { Err(anyhow::anyhow!("模拟超时")) }
        })
        .await
        .unwrap();
        assert_eq!(outcome.state, CacheState::StaleFallback);
        assert_eq!(calls, 1);

        let (body_path, sidecar) = cache_paths(&paths);
        let (cached, meta) = read_cache(&body_path, &sidecar).unwrap();
        assert_eq!(cached.len(), 3);
        assert_eq!(meta.fetched_at, now);
        // 旧 ETag 保留，网络恢复后还能带条件请求。
        assert_eq!(meta.etag.as_deref(), Some("W/\"old\""));

        // 同进程里的下一次调用：TTL 内直接命中，不再联网。
        let mut calls_after = 0usize;
        let outcome = load_manifest_with(&paths, &sources, now + 30, |_, _| {
            calls_after += 1;
            async { Err(anyhow::anyhow!("不应该联网")) }
        })
        .await
        .unwrap();
        assert_eq!(calls_after, 0);
        assert!(matches!(
            outcome.state,
            CacheState::Fresh(age) if age == Duration::from_secs(30)
        ));

        std::fs::remove_dir_all(&paths.data_dir).unwrap();
    }

    /// 没有缓存、所有源正文都无效时，返回中文解析错误（不是英文冒泡）。
    #[tokio::test]
    async fn invalid_manifest_without_cache_reports_chinese_error() {
        let paths = temp_paths("parse_error");
        let sources = [Source::Official];
        let err = load_manifest_with(&paths, &sources, 1_800_000_000, |_, _| async {
            Ok(FetchOutcome::Fetched {
                body: b"{ not a manifest }".to_vec(),
                etag: None,
                last_modified: None,
            })
        })
        .await
        .unwrap_err();

        let text = format!("{err:#}");
        assert!(text.contains("版本清单解析失败"), "错误文案不对：{text}");

        std::fs::remove_dir_all(&paths.data_dir).ok();
    }
}
