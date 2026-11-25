//! 下载源与 URL 映射。
//!
//! 设计原则：**不做全局代理**，只把「已知官方主机」按下表改写成镜像地址，
//! 未知地址原样返回（宁可慢，不可错）。
//!
//! BMCLAPI 的映射规则全部来自 2026-11-01 的实测（bmclapi2.bangbang93.com）：
//!
//! | 官方主机                                   | 镜像写法                        |
//! |--------------------------------------------|---------------------------------|
//! | `piston-meta.mojang.com`                   | 同路径换 host                   |
//! | `launchermeta.mojang.com`                  | 同路径换 host                   |
//! | `piston-data.mojang.com`                   | 同路径换 host（最终 302 回官方）|
//! | `libraries.minecraft.net`                  | `/maven` + 原路径               |
//! | `resources.download.minecraft.net`         | `/assets` + 原路径              |
//! | `meta.fabricmc.net`                        | `/fabric-meta` + 原路径         |
//! | `files.minecraftforge.net/maven/...`       | 同路径换 host                   |
//!
//! `Auto` 不是一种具体源：它的语义是「按顺序试，先官方后镜像」，由真正的
//! 下载流程（见 [`crate::core::meta`]）通过 [`candidates`] 展开。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};
use url::Url;

use crate::core::config::{Config, SourceKind};
use crate::core::progress::{Cancel, Progress, Reporter, Stage};

/// HTTP 整体超时（大文件要留够时间，读不动会在重试里换源）。
const HTTP_TIMEOUT: Duration = Duration::from_secs(300);
/// 建连超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 单个源最多重试几次。
const RETRIES: usize = 3;
/// 重试退避的起点。
const INITIAL_BACKOFF: Duration = Duration::from_millis(300);

/// BMCLAPI 镜像根地址。
pub const BMCLAPI: &str = "https://bmclapi2.bangbang93.com";

/// 一次请求实际使用的源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Official,
    Bmclapi,
    /// 自建镜像：把官方 URL 的主机换掉，路径原样拼接。
    Custom {
        base: String,
    },
}

impl Source {
    /// 把官方 URL 改写成该源的 URL；不认识的地址原样返回。
    pub fn map_url(&self, url: &str) -> String {
        match self {
            Self::Official => url.to_owned(),
            Self::Bmclapi => to_bmclapi(url).unwrap_or_else(|| url.to_owned()),
            Self::Custom { base } => to_custom(base, url).unwrap_or_else(|| url.to_owned()),
        }
    }
}

/// 按配置展开要尝试的源序列：`Auto` 会展开成「官方 → BMCLAPI」。
pub fn candidates(config: &Config) -> Vec<Source> {
    match config.source {
        SourceKind::Auto => vec![Source::Official, Source::Bmclapi],
        SourceKind::Official => vec![Source::Official],
        SourceKind::Bmclapi => vec![Source::Bmclapi],
        SourceKind::Custom => match &config.custom_source {
            Some(base) if !base.trim().is_empty() => vec![Source::Custom {
                base: base.trim_end_matches('/').to_owned(),
            }],
            _ => vec![Source::Official],
        },
    }
}

fn to_bmclapi(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let path = parsed.path();
    let rewritten = match parsed.host_str()? {
        // piston-meta 的 /v1/packages/<sha1>/<版本>.json 在镜像上同路径可访问（302 到自身）。
        "piston-meta.mojang.com" | "launchermeta.mojang.com" | "piston-data.mojang.com" => {
            format!("{BMCLAPI}{path}")
        }
        "libraries.minecraft.net" => format!("{BMCLAPI}/maven{path}"),
        "resources.download.minecraft.net" => format!("{BMCLAPI}/assets{path}"),
        "meta.fabricmc.net" => format!("{BMCLAPI}/fabric-meta{path}"),
        "files.minecraftforge.net" if path.starts_with("/maven/") => format!("{BMCLAPI}{path}"),
        _ => return None,
    };
    Some(rewritten)
}

fn to_custom(base: &str, url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    Some(format!("{}{}", base.trim_end_matches('/'), parsed.path()))
}

/// 一个待下载的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadItem {
    /// 官方 URL（源映射在下载时做）。
    pub url: String,
    /// 期望的 sha1 十六进制串；为空表示不校验。
    pub sha1: String,
    /// 期望大小，仅在有 sha1 时用于提示，缺文件时也可作快速判断。
    pub size: u64,
    /// 下载到哪。
    pub dest: PathBuf,
    /// 失败是否致命：库、客户端 jar 是必需的，资源索引里的散文件不是。
    pub required: bool,
}

impl DownloadItem {
    /// 建一个必需文件。
    pub fn new(
        url: impl Into<String>,
        sha1: impl Into<String>,
        size: u64,
        dest: impl Into<PathBuf>,
    ) -> Self {
        Self {
            url: url.into(),
            sha1: sha1.into(),
            size,
            dest: dest.into(),
            required: true,
        }
    }

    /// 标成可选：失败只警告，不中断整体流程。
    pub fn optional(mut self) -> Self {
        self.required = false;
        self
    }
}

/// 单个文件的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// 本地文件已存在且校验通过，跳过。
    Skipped,
    /// 实际下载了这么多字节。
    Downloaded { bytes: u64 },
}

/// 一批文件的结果汇总。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DownloadSummary {
    pub skipped: usize,
    pub downloaded: usize,
    pub failed: usize,
    pub bytes: u64,
}

impl DownloadSummary {
    /// 总数。
    pub fn total(&self) -> usize {
        self.skipped + self.downloaded + self.failed
    }
}

/// 字节序列转小写十六进制。
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 算一段字节的 sha1 十六进制串。
pub fn sha1_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    hex_lower(hasher.finalize().as_slice())
}

async fn sha1_hex_file(path: &Path) -> Result<String> {
    // 大文件（jar/bson）不整份读进内存：分块读、边读边算。
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::Read as _;
        let mut file = std::fs::File::open(&path)
            .with_context(|| format!("failed to open file: {}", path.display()))?;
        let mut hasher = Sha1::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let read = file
                .read(&mut buf)
                .with_context(|| format!("failed to read file: {}", path.display()))?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        Ok(hex_lower(hasher.finalize().as_slice()))
    })
    .await
    .context("hashing task panicked")?
}

/// 并发下载器：源回退、重试、sha1 校验、原子落盘、进度上报、可取消。
#[derive(Clone)]
pub struct Downloader {
    client: reqwest::Client,
    sources: Vec<Source>,
    concurrency: usize,
    reporter: Reporter,
    cancel: Cancel,
    stage: Stage,
}

impl Downloader {
    /// 按配置建下载器（客户端连接池复用）。默认静默、不可取消——CLI 用这个。
    pub fn new(config: &Config) -> Result<Self> {
        Self::build(config, Reporter::silent(), Cancel::new(), Stage::Files)
    }

    /// 带进度回调的下载器。GUI 用它把下载过程画成进度条。
    pub fn with_reporter(config: &Config, reporter: Reporter) -> Result<Self> {
        Self::build(config, reporter, Cancel::new(), Stage::Files)
    }

    fn build(config: &Config, reporter: Reporter, cancel: Cancel, stage: Stage) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("mc_launcher/", env!("CARGO_PKG_VERSION")))
            .timeout(HTTP_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .context("failed to create HTTP client")?;
        Ok(Self {
            client,
            sources: candidates(config),
            concurrency: config.concurrency.max(1),
            reporter,
            cancel,
            stage,
        })
    }

    /// 换一个取消开关（同一个开关的所有克隆共享状态）。
    pub fn with_cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = cancel;
        self
    }

    /// 给这一批下载打上阶段标签，返回克隆——调用方不用改自己的签名。
    pub fn stage(&self, stage: Stage) -> Self {
        let mut clone = self.clone();
        clone.stage = stage;
        clone
    }

    /// 当前的取消开关。
    pub fn cancel_token(&self) -> &Cancel {
        &self.cancel
    }

    /// 当前的进度接收器。
    pub fn reporter(&self) -> &Reporter {
        &self.reporter
    }

    /// 底层客户端，给需要自定义请求头的地方用（如条件请求）。
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// 当前要尝试的源序列。
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    /// 并发数。
    pub fn concurrency(&self) -> usize {
        self.concurrency
    }

    /// 取一个 URL 的内容：按源顺序尝试，每个源最多 [`RETRIES`] 次（指数退避）。
    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut last_error: Option<anyhow::Error> = None;
        for source in &self.sources {
            let target = source.map_url(url);
            let mut delay = INITIAL_BACKOFF;
            for attempt in 1..=RETRIES {
                // 整个「发请求 + 读完响应体」当作一次可重试的尝试：
                // 大文件读到一半超时也算失败，换源再试。
                self.cancel.check()?;
                let result: Result<Vec<u8>> = async {
                    let response = self.client.get(&target).send().await?;
                    let status = response.status();
                    if !status.is_success() {
                        bail!("{target} returned HTTP {status}");
                    }
                    let bytes = response.bytes().await?;
                    Ok(bytes.to_vec())
                }
                .await;

                match result {
                    Ok(bytes) => return Ok(bytes),
                    Err(error) => {
                        warn!(attempt, url = %target, error = %error, "download request failed");
                        last_error = Some(error);
                    }
                }
                if attempt < RETRIES {
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no download source available")))
    }

    /// 下载单个文件：本地已校验通过就直接跳过。
    ///
    /// 响应体边收边写 `.part`，所以 400MB 的客户端 jar 也能有字节级进度；
    /// sha1 在写入过程中顺手算掉，不额外读一遍文件。
    pub async fn download_file(&self, item: &DownloadItem) -> Result<FileState> {
        if let Some(state) = local_matches(item).await? {
            debug!(path = %item.dest.display(), "local file exists and matches, skipping");
            return Ok(state);
        }

        let display = item.dest.display().to_string();
        let tmp = tmp_path(&item.dest);
        let (bytes, actual) = self
            .fetch_to_file(&item.url, &tmp, &display)
            .await
            .with_context(|| format!("download failed: {}", item.url))?;

        if !item.sha1.is_empty() && !actual.eq_ignore_ascii_case(&item.sha1) {
            let _ = tokio::fs::remove_file(&tmp).await;
            bail!(
                "sha1 mismatch: {} (expected {}, got {actual})",
                item.dest.display(),
                item.sha1
            );
        }

        if let Err(error) = tokio::fs::rename(&tmp, &item.dest).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(error).with_context(|| {
                format!("failed to rename to destination: {}", item.dest.display())
            });
        }

        debug!(path = %item.dest.display(), bytes, "download complete");
        Ok(FileState::Downloaded { bytes })
    }

    /// 按源顺序把 URL 流式写进 `tmp`，返回（字节数，sha1）。
    ///
    /// 任何一次尝试失败（超时、断流、HTTP 错误）都会换源重试；重试前会发一次新的
    /// [`Progress::FileStart`]，界面据它把这一文件的字节计数清零，不会重复累加。
    async fn fetch_to_file(&self, url: &str, tmp: &Path, display: &str) -> Result<(u64, String)> {
        let mut last_error: Option<anyhow::Error> = None;
        for source in &self.sources {
            let target = source.map_url(url);
            let mut delay = INITIAL_BACKOFF;
            for attempt in 1..=RETRIES {
                self.cancel.check()?;
                match self.stream_once(&target, tmp, display).await {
                    Ok(done) => return Ok(done),
                    Err(error) => {
                        warn!(attempt, url = %target, error = %error, "download request failed");
                        last_error = Some(error);
                    }
                }
                if attempt < RETRIES {
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no download source available")))
    }

    /// 一次流式尝试：发请求、边读边写、边算 sha1。
    async fn stream_once(&self, target: &str, tmp: &Path, display: &str) -> Result<(u64, String)> {
        let mut response = self.client.get(target).send().await?;
        let status = response.status();
        if !status.is_success() {
            bail!("{target} returned HTTP {status}");
        }
        let total_bytes = response.content_length();
        self.reporter.send(Progress::FileStart {
            path: display.to_owned(),
            total_bytes,
        });

        if let Some(parent) = tmp.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("failed to create directory: {}", parent.display()))?;
        }
        let mut file = tokio::fs::File::create(tmp)
            .await
            .with_context(|| format!("failed to write temp file: {}", tmp.display()))?;
        let mut hasher = Sha1::new();
        let mut written = 0u64;
        while let Some(chunk) = response.chunk().await? {
            self.cancel.check()?;
            file.write_all(&chunk)
                .await
                .with_context(|| format!("failed to write temp file: {}", tmp.display()))?;
            hasher.update(&chunk);
            written += chunk.len() as u64;
            self.reporter.send(Progress::Bytes {
                delta: chunk.len() as u64,
            });
        }
        file.flush()
            .await
            .with_context(|| format!("failed to flush temp file: {}", tmp.display()))?;
        Ok((written, hex_lower(hasher.finalize().as_slice())))
    }

    /// 并发下载一批文件。必需文件有失败就返回错误，可选文件失败只记警告。
    ///
    /// 同一个目标路径只下一次（旧版本 json 里同一个库确实会出现两次）。
    pub async fn download_all(&self, items: Vec<DownloadItem>) -> Result<DownloadSummary> {
        let mut seen = std::collections::HashSet::new();
        let items: Vec<DownloadItem> = items
            .into_iter()
            .filter(|item| seen.insert(item.dest.clone()))
            .collect();
        let total = items.len();
        if total == 0 {
            return Ok(DownloadSummary::default());
        }
        self.cancel.check()?;
        self.reporter.send(Progress::StageStart {
            stage: self.stage,
            total,
        });

        let semaphore = Arc::new(Semaphore::new(self.concurrency));
        let mut tasks = JoinSet::new();
        for item in items {
            // 已经取消了就不要再派新任务出去。
            if self.cancel.is_cancelled() {
                break;
            }
            let this = self.clone();
            let semaphore = Arc::clone(&semaphore);
            tasks.spawn(async move {
                let permit = match semaphore.acquire_owned().await {
                    Ok(permit) => permit,
                    Err(_) => return (item, Err(anyhow::anyhow!("downloader is closed"))),
                };
                let result = this.download_file(&item).await;
                drop(permit);
                (item, result)
            });
        }

        let mut summary = DownloadSummary::default();
        let mut failures = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            let (item, result) = joined.context("download task exited unexpectedly")?;
            let path = item.dest.display().to_string();
            match result {
                Ok(FileState::Skipped) => {
                    summary.skipped += 1;
                    self.reporter.send(Progress::FileDone {
                        path,
                        ok: true,
                        skipped: true,
                    });
                }
                Ok(FileState::Downloaded { bytes }) => {
                    summary.downloaded += 1;
                    summary.bytes += bytes;
                    self.reporter.send(Progress::FileDone {
                        path,
                        ok: true,
                        skipped: false,
                    });
                }
                Err(error) => {
                    summary.failed += 1;
                    self.reporter.send(Progress::FileDone {
                        path: path.clone(),
                        ok: false,
                        skipped: false,
                    });
                    if item.required {
                        failures.push(format!("{}: {error:#}", item.dest.display()));
                    } else {
                        warn!(path = %item.dest.display(), error = %error, "optional file download failed");
                    }
                }
            }
        }

        if self.cancel.is_cancelled() {
            warn!(
                total,
                finished = summary.total(),
                "batch download cancelled"
            );
            bail!("download cancelled");
        }

        info!(
            total,
            skipped = summary.skipped,
            downloaded = summary.downloaded,
            failed = summary.failed,
            bytes = summary.bytes,
            "batch download complete"
        );
        if !failures.is_empty() {
            bail!(
                "{} required file(s) failed to download:\n{}",
                failures.len(),
                failures.join("\n")
            );
        }
        Ok(summary)
    }
}

/// 本地文件是否已满足要求：有 sha1 就比 sha1，没 sha1 就比大小。
async fn local_matches(item: &DownloadItem) -> Result<Option<FileState>> {
    let metadata = match tokio::fs::metadata(&item.dest).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return Ok(None),
    };
    if !item.sha1.is_empty() {
        let actual = sha1_hex_file(&item.dest).await?;
        if actual.eq_ignore_ascii_case(&item.sha1) {
            return Ok(Some(FileState::Skipped));
        }
    } else if item.size > 0 && metadata.len() == item.size {
        return Ok(Some(FileState::Skipped));
    } else if item.size == 0 {
        // 既没 sha1 也没 size 的库（Fabric 的 profile json 里 fabric-loader 就长这样）
        // 没法校验内容，只能相信「文件在」——写盘是 tmp + rename，不会留下半截文件。
        return Ok(Some(FileState::Skipped));
    }
    Ok(None)
}

fn tmp_path(dest: &Path) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".part");
    dest.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::Config;
    use crate::core::progress::{Cancel, Progress, Reporter};

    #[test]
    fn official_keeps_url_untouched() {
        let url = "https://piston-meta.mojang.com/v1/packages/abc/26.3.json";
        assert_eq!(Source::Official.map_url(url), url);
    }

    #[test]
    fn bmclapi_rewrites_known_hosts() {
        let cases = [
            (
                "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json",
                "https://bmclapi2.bangbang93.com/mc/game/version_manifest_v2.json",
            ),
            (
                "https://piston-meta.mojang.com/v1/packages/5df1/26.3.json",
                "https://bmclapi2.bangbang93.com/v1/packages/5df1/26.3.json",
            ),
            (
                "https://libraries.minecraft.net/at/yawk/lz4/lz4-java/1.10.1/lz4-java-1.10.1.jar",
                "https://bmclapi2.bangbang93.com/maven/at/yawk/lz4/lz4-java/1.10.1/lz4-java-1.10.1.jar",
            ),
            (
                "https://resources.download.minecraft.net/b6/b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356",
                "https://bmclapi2.bangbang93.com/assets/b6/b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356",
            ),
            (
                "https://meta.fabricmc.net/v2/versions/loader",
                "https://bmclapi2.bangbang93.com/fabric-meta/v2/versions/loader",
            ),
            (
                "https://files.minecraftforge.net/maven/net/minecraftforge/forge/maven-metadata.xml",
                "https://bmclapi2.bangbang93.com/maven/net/minecraftforge/forge/maven-metadata.xml",
            ),
        ];
        for (official, mirrored) in cases {
            assert_eq!(
                Source::Bmclapi.map_url(official),
                mirrored,
                "input: {official}"
            );
        }
    }

    #[test]
    fn unknown_hosts_are_left_alone() {
        let url = "https://api.modrinth.com/v2/project/sodium";
        assert_eq!(Source::Bmclapi.map_url(url), url);
        assert_eq!(Source::Bmclapi.map_url("not a url"), "not a url");
    }

    #[test]
    fn custom_base_replaces_host_and_keeps_path() {
        let source = Source::Custom {
            base: "https://mirror.example.com".to_owned(),
        };
        assert_eq!(
            source.map_url("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"),
            "https://mirror.example.com/mc/game/version_manifest_v2.json"
        );
    }

    #[test]
    fn candidates_expand_auto_and_respect_explicit_choice() {
        let auto = Config {
            source: SourceKind::Auto,
            ..Config::default()
        };
        assert_eq!(candidates(&auto), vec![Source::Official, Source::Bmclapi]);

        let official = Config {
            source: SourceKind::Official,
            ..Config::default()
        };
        assert_eq!(candidates(&official), vec![Source::Official]);

        let custom = Config {
            source: SourceKind::Custom,
            custom_source: Some("https://mirror.example.com/".to_owned()),
            ..Config::default()
        };
        assert_eq!(
            candidates(&custom),
            vec![Source::Custom {
                base: "https://mirror.example.com".to_owned()
            }]
        );
    }
    /// 用本机 TCP 假服务器验证流式下载：不联网也能测，靠的是 `chunk()` 那条路径。
    #[tokio::test]
    async fn download_file_streams_body_and_reports_progress() {
        use std::io::{Read as _, Write as _};
        use std::sync::{Arc, Mutex};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // 64 KiB，跨多个 chunk，能验证 Bytes 是累加出来的。
        let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            socket.write_all(header.as_bytes()).unwrap();
            socket.write_all(&served).unwrap();
            socket.flush().unwrap();
        });

        let dir = std::env::temp_dir().join(format!("mc-launcher-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("file.bin");

        let config = Config {
            source: SourceKind::Official,
            ..Config::default()
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let downloader = Downloader::with_reporter(
            &config,
            Reporter::new(move |progress| sink.lock().unwrap().push(progress)),
        )
        .unwrap();

        let item = DownloadItem::new(
            format!("http://{addr}/file.bin"),
            sha1_hex(&body),
            body.len() as u64,
            &dest,
        );
        let state = downloader.download_file(&item).await.unwrap();
        server.join().unwrap();

        assert_eq!(
            state,
            FileState::Downloaded {
                bytes: body.len() as u64
            }
        );
        assert_eq!(std::fs::read(&dest).unwrap(), body);

        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|progress| matches!(progress, Progress::FileStart { .. })),
            "expected a FileStart event, got {seen:?}"
        );
        let streamed: u64 = seen
            .iter()
            .map(|progress| match progress {
                Progress::Bytes { delta } => *delta,
                _ => 0,
            })
            .sum();
        assert_eq!(streamed, body.len() as u64);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelled_download_fails_fast() {
        let cancel = Cancel::new();
        cancel.cancel();
        let downloader = Downloader::new(&Config::default())
            .unwrap()
            .with_cancel(cancel);
        let item = DownloadItem::new(
            "http://127.0.0.1:9/never-served",
            "",
            0,
            std::env::temp_dir().join("mc-launcher-cancel-test.bin"),
        );
        let error = downloader.download_all(vec![item]).await.unwrap_err();
        assert!(
            error.to_string().contains("cancelled"),
            "unexpected error: {error}"
        );
    }
}
