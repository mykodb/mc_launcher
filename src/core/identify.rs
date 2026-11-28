//! 通过文件哈希把本地 jar 认成 Modrinth / CurseForge 上的项目。
//!
//! 两步走：
//! 1. sha1 → Modrinth `version_files`（覆盖大多数 mod）；
//! 2. 剩下的用 CurseForge 的 fingerprint（Murmur2）反查（覆盖 CF 独有的老 mod）。
//!
//! 只上传哈希，不上传文件内容；结果按 sha1 缓存在 `cache/mods/` 里，同一批 jar
//! 第二次打开直接命中，不再联网。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use image::ImageEncoder;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

/// CurseForge 那套接口的根地址（MCIM 镜像，不需要 key）。
const CURSEFORGE_BASE: &str = "https://mod.mcimirror.top/curseforge";
/// Modrinth v2 的根地址（同一个镜像）。
const MODRINTH_BASE: &str = "https://mod.mcimirror.top/modrinth";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
/// 缓存有效期：项目改名/发新版都不影响「这个文件属于哪个项目」，可以放长一点。
const CACHE_TTL_SECS: u64 = 14 * 24 * 60 * 60;
/// 查不到的项目记 7 天，避免每次重查。
const MISS_TTL_SECS: u64 = 7 * 24 * 60 * 60;
/// 「查不到」记录的格式版本，认领规则一改就升，旧记录自动失效。
///
/// v4 起记录时间改存在文件内容里（见 [`MissRecord`]）；v3 及更早的纯文本记录
/// 读不出时间戳，一律视为过期重查一次——它们的 mtime 会被旧代码在每次扫描时
/// 重写刷新，本身已经不可信（正是负缓存永不过期的原因）。
const MISS_VERSION: u32 = 4;

/// 一个 jar 对应的上游项目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    /// `modrinth` 或 `curseforge`。
    pub source: String,
    pub project_id: String,
    /// 项目显示名（Modrinth 的 `title`、CurseForge 的 `name`）。
    pub name: String,
    /// 这个文件自己的版本号。
    pub version: String,
    /// 项目图标地址（镜像的 CDN），没有就是 None。
    #[serde(default)]
    pub icon_url: Option<String>,
    /// 缓存写入时的标记：早期缓存没有这个字段，据此判断要不要补查一次。
    #[serde(default)]
    pub enriched: bool,
}

/// 给界面用的一句话来源，例如 `Modrinth`。
impl Identity {
    pub fn source_label(&self) -> &'static str {
        match self.source.as_str() {
            "modrinth" => "Modrinth",
            _ => "CurseForge",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Cached {
    sha1: String,
    identity: Identity,
}

/// 「上游确认没有这个文件」的负缓存记录。
///
/// 时间戳必须存在文件内容里：旧实现靠文件 mtime 判 TTL，但每次扫描都会重写
/// 这个文件、刷新 mtime，导致 7 天有效期永远不到期。
#[derive(Debug, Serialize, Deserialize)]
struct MissRecord {
    /// 规则版本；和 [`MISS_VERSION`] 不一致就视为过期。
    version: u32,
    /// 最后确认「上游没有」的时间（Unix 秒）。
    at: u64,
}

/// 进程内共享的 HTTP 客户端。`reqwest::Client` 自带连接池，每次新建等于把
/// 连接池和 TLS 会话全部丢掉；市场图标一连就是几十张，必须复用同一个。
static SHARED_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();

/// 客户端：超时比默认可疑的长一点，镜像冷查询慢。
///
/// 返回的是共享客户端的克隆（`reqwest::Client` 克隆很便宜，内部 Arc 同一份
/// 连接池），可以放心在多个任务里各持一份。
///
/// 访问的是境内镜像 `mod.mcimirror.top`，所以走 [`Proxy::Bypass`] 绕过系统代理
/// ——这里原先漏了 `.no_proxy()`，和市场那边对同一个镜像的策略不一致。
pub fn client() -> Result<reqwest::Client> {
    if let Some(client) = SHARED_CLIENT.get() {
        return Ok(client.clone());
    }
    let built = crate::core::http::client(crate::core::http::Proxy::Bypass, REQUEST_TIMEOUT)?;
    // 并发初始化时后到的 set 会失败，用先到的那个即可（配置完全一样）。
    let _ = SHARED_CLIENT.set(built);
    SHARED_CLIENT
        .get()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("shared http client was not initialized"))
}

/// 整个文件算 sha1（小写十六进制）。
pub fn sha1_file(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// CurseForge 用的 Murmur2 指纹（32 位，seed = 1）。
pub fn fingerprint_file(path: &Path) -> Result<u32> {
    let mut file =
        File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let length = file.metadata()?.len();
    let mut state = Murmur2::new(length as u32);
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        state.update(&buffer[..read]);
    }
    Ok(state.finish())
}

/// 一次读取同时算 sha1 和 CurseForge 指纹（省一遍全文件读取）。
fn digests_file(path: &Path) -> Option<(String, u32)> {
    let file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let mut file = std::io::BufReader::with_capacity(256 * 1024, file);
    let mut hasher = Sha1::new();
    let mut state = Murmur2::new(length as u32);
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        state.update(&buffer[..read]);
    }
    Some((
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        state.finish(),
    ))
}

/// 流式的大文件 Murmur2：和一次性算整块等价。
struct Murmur2 {
    hash: u32,
    tail: Vec<u8>,
}

impl Murmur2 {
    fn new(length: u32) -> Self {
        Self {
            hash: 1 ^ length,
            tail: Vec::with_capacity(4),
        }
    }

    fn update(&mut self, mut bytes: &[u8]) {
        const M: u32 = 0x5bd1_e995;
        const R: u32 = 24;
        if !self.tail.is_empty() {
            let take = (4 - self.tail.len()).min(bytes.len());
            self.tail.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.tail.len() == 4 {
                let mut k =
                    u32::from_le_bytes([self.tail[0], self.tail[1], self.tail[2], self.tail[3]]);
                k = k.wrapping_mul(M);
                k ^= k >> R;
                k = k.wrapping_mul(M);
                self.hash = self.hash.wrapping_mul(M) ^ k;
                self.tail.clear();
            }
        }
        let chunks = bytes.len() / 4;
        for index in 0..chunks {
            let start = index * 4;
            let mut k = u32::from_le_bytes([
                bytes[start],
                bytes[start + 1],
                bytes[start + 2],
                bytes[start + 3],
            ]);
            k = k.wrapping_mul(M);
            k ^= k >> R;
            k = k.wrapping_mul(M);
            self.hash = self.hash.wrapping_mul(M) ^ k;
        }
        self.tail.extend_from_slice(&bytes[chunks * 4..]);
    }

    fn finish(mut self) -> u32 {
        const M: u32 = 0x5bd1_e995;
        let mut hash = self.hash;
        match self.tail.len() {
            3 => {
                hash ^= (self.tail[2] as u32) << 16;
                hash ^= (self.tail[1] as u32) << 8;
                hash ^= self.tail[0] as u32;
                hash = hash.wrapping_mul(M);
            }
            2 => {
                hash ^= (self.tail[1] as u32) << 8;
                hash ^= self.tail[0] as u32;
                hash = hash.wrapping_mul(M);
            }
            1 => {
                hash ^= self.tail[0] as u32;
                hash = hash.wrapping_mul(M);
            }
            _ => {}
        }
        hash ^= hash >> 13;
        hash = hash.wrapping_mul(M);
        hash ^= hash >> 15;
        self.tail.clear();
        hash
    }
}

/// 把 slug / mod id 归一成同一个键：只留字母数字、转小写。
/// CurseForge 侧按 mod id 归一化查询：slug 或名称与 id 归一化后相等才认（避免误配）。
async fn curseforge_identity(client: &reqwest::Client, id: &str) -> Option<Identity> {
    let want = normalize_key(id);
    let mut candidates: Vec<String> = Vec::new();
    for slug in [id.to_owned(), id.replace('_', "-"), id.replace('-', "_")] {
        if !candidates.contains(&slug) {
            candidates.push(slug);
        }
    }
    for slug in &candidates {
        let params = [("gameId", "432"), ("slug", slug.as_str())];
        if let Some(found) = curseforge_search(client, &params, &want).await {
            return Some(found);
        }
    }
    let params = [
        ("gameId", "432"),
        ("classId", "6"),
        ("pageSize", "50"),
        ("searchFilter", id),
    ];
    curseforge_search(client, &params, &want).await
}

/// 搜 CurseForge 的项目列表，网络抖动就重试三次。
async fn curseforge_items(
    client: &reqwest::Client,
    params: &[(&str, &str)],
) -> Option<Vec<serde_json::Value>> {
    let mut body: Option<serde_json::Value> = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(400 * attempt)).await;
        }
        let Ok(response) = client
            .get(format!("{CURSEFORGE_BASE}/v1/mods/search"))
            .query(params)
            .send()
            .await
        else {
            continue;
        };
        if let Ok(parsed) = response.json::<serde_json::Value>().await {
            body = Some(parsed);
            break;
        }
    }
    body?.get("data")?.as_array().cloned()
}

/// 搜索结果里我们真正要用的几个字段。
struct CurseProject {
    id: i64,
    slug: String,
    name: String,
    icon: Option<String>,
}

fn project_of(item: &serde_json::Value) -> Option<CurseProject> {
    Some(CurseProject {
        id: item.get("id")?.as_i64()?,
        slug: item
            .get("slug")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned(),
        name: item
            .get("name")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned(),
        icon: item
            .get("logo")
            .and_then(|logo| {
                logo.get("thumbnailUrl")
                    .and_then(|value| value.as_str())
                    .or_else(|| logo.get("url").and_then(|value| value.as_str()))
            })
            .map(|value| value.to_owned()),
    })
}

async fn curseforge_search(
    client: &reqwest::Client,
    params: &[(&str, &str)],
    want: &str,
) -> Option<Identity> {
    for item in curseforge_items(client, params).await? {
        let Some(project) = project_of(&item) else {
            continue;
        };
        if normalize_key(&project.slug) != want && normalize_key(&project.name) != want {
            continue;
        }
        return Some(Identity {
            source: "curseforge".to_owned(),
            project_id: project.id.to_string(),
            name: project.name,
            version: String::new(),
            icon_url: project.icon,
            enriched: true,
        });
    }
    None
}

/// 由 jar 里的显示名猜项目 slug：小写、非字母数字折成连字符，再去掉结尾的版本数字。
///
/// `Building Gadgets 2` → `building-gadgets`，`BuildingGadgets2` → `buildinggadgets`。
/// 只用来找候选项目，认不认最后靠 sha1 说话。
fn display_slugs(display: &str) -> Vec<String> {
    let mut base = String::new();
    let mut gap = false;
    for ch in display.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            gap = false;
        } else if matches!(ch, '\'' | '\u{2019}') {
            // 撇号直接丢掉："Farmer's Delight" → farmers-delight，而不是 farmer-s-delight。
            continue;
        } else if !gap && !base.is_empty() {
            base.push('-');
            gap = true;
        }
    }
    let base = base.trim_end_matches('-').to_owned();
    let stripped = base
        .trim_end_matches(|ch: char| ch.is_ascii_digit())
        .trim_end_matches('-')
        .to_owned();
    let mut out: Vec<String> = Vec::new();
    for candidate in [base.clone(), stripped] {
        if candidate.is_empty() || out.contains(&candidate) {
            continue;
        }
        out.push(candidate.clone());
    }
    // CF 上不少模组按加载器分项目，slug 带 -forge / -neoforge 后缀（FTB 系全是这样）。
    let plain = out.clone();
    for candidate in plain {
        // 也有项目 slug 干脆不带连字符（joyofpainting、farmersdelight）。
        let packed: String = candidate.chars().filter(|ch| *ch != '-').collect();
        if !packed.is_empty() && !out.contains(&packed) {
            out.push(packed);
        }
        for suffix in ["-forge", "-neoforge"] {
            let variant = format!("{candidate}{suffix}");
            if !out.contains(&variant) {
                out.push(variant);
            }
        }
    }
    out
}

/// CF 的文件 displayName 常是「模组名-版本」，取最后一段像版本号的当版本。
fn version_from_label(label: &str) -> String {
    let last = label.split(['-', '_', ' ', '(']).rev().find(|part| {
        part.chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit())
            && part.contains('.')
    });
    match last {
        Some(part) => part.trim_end_matches(&[')', ' '][..]).to_owned(),
        None => label.to_owned(),
    }
}

/// 项目的文件列表里有没有这个 sha1，有就返回文件自己的版本名。
async fn curseforge_file_version(
    client: &reqwest::Client,
    project: i64,
    sha1: &str,
) -> Option<String> {
    for page in 0..3 {
        let index = page.to_string();
        let params = [("pageSize", "50"), ("index", index.as_str())];
        let Ok(response) = client
            .get(format!("{CURSEFORGE_BASE}/v1/mods/{project}/files"))
            .query(&params)
            .send()
            .await
        else {
            return None;
        };
        let Ok(body) = response.json::<serde_json::Value>().await else {
            return None;
        };
        let files = body.get("data").and_then(|data| data.as_array())?;
        if files.is_empty() {
            return None;
        }
        for file in files {
            let seen = file
                .get("hashes")
                .and_then(|value| value.as_array())
                .map(|hashes| {
                    hashes.iter().any(|hash| {
                        hash.get("algo").and_then(|value| value.as_i64()) == Some(1)
                            && hash.get("value").and_then(|value| value.as_str()) == Some(sha1)
                    })
                })
                .unwrap_or(false);
            if seen {
                let label = file
                    .get("displayName")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                return Some(version_from_label(label));
            }
        }
    }
    None
}

/// 按显示名找项目，再用 sha1 确认这个 jar 确实是它的文件。
async fn curseforge_by_display(
    client: &reqwest::Client,
    display: &str,
    sha1: &str,
) -> Option<Identity> {
    for slug in display_slugs(display) {
        let want = normalize_key(&slug);
        let params = [("gameId", "432"), ("classId", "6"), ("slug", slug.as_str())];
        let Some(items) = curseforge_items(client, &params).await else {
            continue;
        };
        for item in items {
            let Some(project) = project_of(&item) else {
                continue;
            };
            if normalize_key(&project.slug) != want && normalize_key(&project.name) != want {
                continue;
            }
            let Some(version) = curseforge_file_version(client, project.id, sha1).await else {
                continue;
            };
            return Some(Identity {
                source: "curseforge".to_owned(),
                project_id: project.id.to_string(),
                name: project.name,
                version,
                icon_url: project.icon,
                enriched: true,
            });
        }
    }
    None
}

/// 单个文件的「显示名 → 项目 → sha1 确认」，整条链路限时，超时就当没查到。
fn spawn_display_lookup(
    set: &mut tokio::task::JoinSet<(String, String, Option<Identity>)>,
    client: &reqwest::Client,
    name: String,
    sha1: String,
    path: PathBuf,
) {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(20);
    let client = client.clone();
    set.spawn(async move {
        // 读 jar 里的 mods.toml / fabric.mod.json 是同步 zip 解析，放阻塞线程池。
        let inspect_path = path;
        let display = match crate::core::run_blocking("读取模组显示名", move || {
            crate::core::mods::inspect(&inspect_path, false).name
        })
        .await
        {
            Ok(display) => display,
            Err(err) => {
                tracing::warn!(error = %err, "failed to read mod display name");
                return (name, sha1, None);
            }
        };
        if display.trim().is_empty() {
            return (name, sha1, None);
        }
        let hit = tokio::time::timeout(LIMIT, curseforge_by_display(&client, &display, &sha1))
            .await
            .ok()
            .flatten();
        (name, sha1, hit)
    });
}

fn normalize_key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn cache_dir(dir: &Path) -> PathBuf {
    dir.join("mods")
}

fn load_cached(dir: &Path, sha1: &str) -> Option<Identity> {
    let path = cache_dir(dir).join(format!("{sha1}.json"));
    let text = std::fs::read_to_string(&path).ok()?;
    let cached: Cached = serde_json::from_str(&text).ok()?;
    let modified = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()?;
    let age = modified.elapsed().ok()?.as_secs();
    if age > CACHE_TTL_SECS {
        return None;
    }
    Some(cached.identity)
}

fn miss_path(dir: &Path, sha1: &str) -> PathBuf {
    cache_dir(dir).join(format!("{sha1}.miss"))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// 读负缓存里记录的「最后确认时间」（Unix 秒）。
///
/// 旧格式（v3 及更早：文件里只有版本号，时间靠 mtime）解析不出时间戳，这里返回
/// `None` 视为过期。旧格式不能退回用 mtime 判 TTL：那段 mtime 会被旧代码反复
/// 刷新，不可信。
fn read_miss_at(dir: &Path, sha1: &str) -> Option<u64> {
    let text = std::fs::read_to_string(miss_path(dir, sha1)).ok()?;
    let record: MissRecord = serde_json::from_str(&text).ok()?;
    (record.version == MISS_VERSION).then_some(record.at)
}

/// 这个哈希之前是否成功确认上游没有、且还在 7 天有效期内。
///
/// 认领规则改了就升 `MISS_VERSION`，旧的「查不到」记录会自动作废重查。
fn known_missing(dir: &Path, sha1: &str) -> bool {
    known_missing_at(dir, sha1, unix_now())
}

fn known_missing_at(dir: &Path, sha1: &str, now: u64) -> bool {
    let Some(at) = read_miss_at(dir, sha1) else {
        return false;
    };
    now.saturating_sub(at) < MISS_TTL_SECS
}

/// 写负缓存，记录时间用当前时间。只有「本次真的成功查过上游」才允许调用。
fn save_missing_at(dir: &Path, sha1: &str, now: u64) {
    let _ = std::fs::create_dir_all(cache_dir(dir));
    let record = MissRecord {
        version: MISS_VERSION,
        at: now,
    };
    if let Ok(text) = serde_json::to_string(&record) {
        let _ = crate::core::config::atomic_write(&miss_path(dir, sha1), text.as_bytes());
    }
}

/// 文件名 + 大小 + mtime → sha1 的索引，避免每次打开都重新哈希整批 jar。
fn index_path(dir: &Path) -> PathBuf {
    cache_dir(dir).join("index.json")
}

fn load_index(dir: &Path) -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(index_path(dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_index(dir: &Path, index: &std::collections::HashMap<String, String>) {
    let _ = std::fs::create_dir_all(cache_dir(dir));
    if let Ok(text) = serde_json::to_string(index) {
        let _ = crate::core::config::atomic_write(&index_path(dir), text.as_bytes());
    }
}

fn file_key(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!(
        "{}|{}|{secs}",
        path.file_name()?.to_string_lossy(),
        meta.len()
    ))
}

fn save_cached(dir: &Path, sha1: &str, identity: &Identity) {
    let _ = std::fs::create_dir_all(cache_dir(dir));
    let path = cache_dir(dir).join(format!("{sha1}.json"));
    let mut identity = identity.clone();
    identity.enriched = true;
    let body = Cached {
        sha1: sha1.to_owned(),
        identity,
    };
    if let Ok(text) = serde_json::to_string_pretty(&body) {
        let _ = crate::core::config::atomic_write(&path, text.as_bytes());
    }
}
/// 异步版 [`save_cached`]：写一份身份缓存（小 JSON），放进阻塞线程池。
async fn save_cached_blocking(dir: &Path, sha1: &str, identity: &Identity) {
    let dir = dir.to_path_buf();
    let sha1 = sha1.to_owned();
    let identity = identity.clone();
    if let Err(err) = crate::core::run_blocking("写模组身份缓存", move || {
        save_cached(&dir, &sha1, &identity)
    })
    .await
    {
        tracing::warn!(error = %err, "failed to write identity cache");
    }
}

/// 批量写身份缓存：一次线程往返写完一批，避免每个命中都 await 一次。
async fn write_identity_cache(dir: &Path, entries: Vec<(String, Identity)>) {
    let dir = dir.to_path_buf();
    if let Err(err) = crate::core::run_blocking("写模组身份缓存", move || {
        for (sha1, identity) in entries {
            save_cached(&dir, &sha1, &identity);
        }
    })
    .await
    {
        tracing::warn!(error = %err, "failed to write identity caches");
    }
}

/// 异步版 [`save_index`]：写模组索引。
async fn save_index_blocking(dir: &Path, index: &HashMap<String, String>) {
    let dir = dir.to_path_buf();
    let index = index.clone();
    if let Err(err) =
        crate::core::run_blocking("写模组索引缓存", move || save_index(&dir, &index)).await
    {
        tracing::warn!(error = %err, "failed to write mod index cache");
    }
}

/// 异步版 [`finalize`]：写负缓存 + 索引，都是同步小 IO。
async fn finalize_blocking(
    dir: &Path,
    index: &HashMap<String, String>,
    sha1_by_name: &HashMap<String, String>,
    result: &HashMap<String, Identity>,
    report: &LookupReport,
    now: u64,
) {
    let dir = dir.to_path_buf();
    let index = index.clone();
    let sha1_by_name = sha1_by_name.clone();
    let result = result.clone();
    let report = report.clone();
    if let Err(err) = crate::core::run_blocking("整理模组识别缓存", move || {
        finalize(&dir, &index, &sha1_by_name, &result, &report, now)
    })
    .await
    {
        tracing::warn!(error = %err, "failed to persist identity cache");
    }
}

/// 本次识别里每个 sha1 的上游查询结论，交给 [`finalize`] 决定要不要写负缓存。
///
/// 只统计 sha1 / fingerprint 这类**确定性反查**：按项目 id 或 jar 显示名猜的兜底
/// 路径既不能证明上游没有，失败也不代表上游不可达，所以不参与这个判断。
#[derive(Debug, Default, Clone)]
struct LookupReport {
    states: HashMap<String, LookupState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LookupState {
    /// 本次确实成功问过上游，上游明确回答「没有这个文件」。
    NotFound,
    /// 本次没问成：请求失败、超时、HTTP 非 2xx、响应解析失败、本地读文件失败。
    Unavailable,
}

impl LookupReport {
    /// 记「成功问过、上游确认没有」。已经记成 `Unavailable` 的不再升级：
    /// 同一批里只要有一条路径失败，就不能断定上游一定没有。
    fn confirmed_missing(&mut self, sha1: &str) {
        self.states
            .entry(sha1.to_owned())
            .or_insert(LookupState::NotFound);
    }

    /// 记「本次没问成」。网络错误必须压掉同批里别的成功结果，避免一次成功
    /// 掩盖另一条路径的失败。
    fn unavailable(&mut self, sha1: &str) {
        self.states
            .insert(sha1.to_owned(), LookupState::Unavailable);
    }

    fn unavailable_all<'a>(&mut self, sha1s: impl IntoIterator<Item = &'a String>) {
        for sha1 in sha1s {
            self.unavailable(sha1);
        }
    }

    /// 只有「本次真的成功确认上游没有」的 sha1 才允许写/刷新负缓存。
    fn should_cache_miss(&self, sha1: &str) -> bool {
        self.states.get(sha1) == Some(&LookupState::NotFound)
    }
}

fn finalize(
    dir: &Path,
    index: &HashMap<String, String>,
    sha1_by_name: &HashMap<String, String>,
    result: &HashMap<String, Identity>,
    report: &LookupReport,
    now: u64,
) {
    for (name, sha1) in sha1_by_name {
        if result.contains_key(name) {
            continue;
        }
        // 只刷新「本次真的问过上游、确认没有」的记录。网络失败或本轮根本没查的
        // （比如还在 7 天有效期里被跳过的）保持原记录不动，免得一次镜像抖动
        // 就给负缓存续命。
        if report.should_cache_miss(sha1) {
            save_missing_at(dir, sha1, now);
        }
    }
    save_index(dir, index);
}

/// 一批 sha1 的 Modrinth version_files 查询，返回 sha1 →（项目、版本名、版本号）。
///
/// 返回 `None` 表示这次没问成（请求失败、超时、HTTP 非 2xx、响应解析失败），
/// 和「上游明确回答没有这些文件」（`Some(空表)`）必须区分开：前者不能写负缓存。
async fn version_files_chunk(
    client: &reqwest::Client,
    chunk: Vec<(String, String, PathBuf, Option<u32>)>,
) -> Option<HashMap<String, (String, String, String)>> {
    let payload = serde_json::json!({
        "hashes": chunk.iter().map(|(_, sha1, _, _)| sha1.clone()).collect::<Vec<_>>(),
        "algorithm": "sha1",
    });
    let response = client
        .post(format!("{MODRINTH_BASE}/v2/version_files"))
        .json(&payload)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        tracing::warn!(
            status = %response.status(),
            "version_files lookup failed"
        );
        return None;
    }
    let body = response
        .json::<HashMap<String, serde_json::Value>>()
        .await
        .ok()?;
    let mut found = HashMap::new();
    for (sha1, value) in body {
        let project = value
            .get("project_id")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        if project.is_empty() {
            continue;
        }
        let name = value
            .get("name")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        let version = value
            .get("version_number")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        found.insert(sha1, (project, name, version));
    }
    Some(found)
}

/// 一条识别链：先查这批 sha1 的版本，再查这批项目的标题/图标。
/// 返回已认出（文件名、sha1、身份）、没认出的文件，以及这批 sha1 是否真的
/// 成功问过上游（查询失败时 `rest` 里是原样的整批文件，且不能当「确认没有」）。
async fn modrinth_chain(
    client: &reqwest::Client,
    chunk: Vec<(String, String, PathBuf, Option<u32>)>,
) -> (
    Vec<(String, String, Identity)>,
    Vec<(String, String, PathBuf, Option<u32>)>,
    bool,
) {
    let Some(versions) = version_files_chunk(client, chunk.clone()).await else {
        return (Vec::new(), chunk, false);
    };
    if versions.is_empty() {
        return (Vec::new(), chunk, true);
    }
    let mut project_ids: Vec<String> = versions
        .values()
        .map(|(project, _, _)| project.clone())
        .collect();
    project_ids.sort();
    project_ids.dedup();
    let mut pages: std::collections::HashMap<String, (Option<String>, Option<String>)> =
        std::collections::HashMap::new();
    let mut inflight = tokio::task::JoinSet::new();
    for ids in project_ids.chunks(50) {
        let client = client.clone();
        let ids: Vec<String> = ids.to_vec();
        inflight.spawn(async move { fetch_projects(&client, &ids).await });
    }
    while let Some(joined) = inflight.join_next().await {
        let Ok(page) = joined else {
            continue;
        };
        for (id, title, icon) in page {
            pages.insert(id, (title, icon));
        }
    }
    let mut found = Vec::with_capacity(versions.len());
    let mut rest = Vec::new();
    for (name, sha1, path, fingerprint) in chunk {
        let Some((project, version_name, version)) = versions.get(&sha1) else {
            rest.push((name, sha1, path, fingerprint));
            continue;
        };
        let (title, icon) = pages.get(project).cloned().unwrap_or((None, None));
        found.push((
            name,
            sha1.clone(),
            Identity {
                source: "modrinth".to_owned(),
                project_id: project.clone(),
                name: title.unwrap_or_else(|| version_name.clone()),
                version: version.clone(),
                icon_url: icon,
                enriched: true,
            },
        ));
    }
    (found, rest, true)
}

/// 批量拿项目标题和图标地址。响应里的简介等字段直接丢弃。
async fn fetch_projects(
    client: &reqwest::Client,
    ids: &[String],
) -> Vec<(String, Option<String>, Option<String>)> {
    let Ok(ids) = serde_json::to_string(ids) else {
        return Vec::new();
    };
    let Ok(response) = client
        .get(format!("{MODRINTH_BASE}/v2/projects"))
        .query(&[("ids", ids)])
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(list) = response.json::<Vec<serde_json::Value>>().await else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|value| {
            let id = value.get("id").and_then(|id| id.as_str())?.to_owned();
            let title = value
                .get("title")
                .and_then(|title| title.as_str())
                .map(|title| title.to_owned());
            let icon = value
                .get("icon_url")
                .and_then(|icon| icon.as_str())
                .map(|icon| icon.to_owned());
            Some((id, title, icon))
        })
        .collect()
}

/// 本地扫描的产出：能直接用的身份、待联网确认的哈希、以及刷新后的索引。
struct LocalScan {
    /// 缓存里已经有身份的（先把界面刷出来）。
    result: HashMap<String, Identity>,
    /// 还需要联网确认的：(名字, sha1, 路径, 已算出的指纹)。
    hashes: Vec<(String, String, PathBuf, Option<u32>)>,
    /// 更新后的 `文件名|大小|mtime` → sha1 索引。
    index: HashMap<String, String>,
    /// 文件名 → sha1（CurseForge 兜底用）。
    sha1_by_name: HashMap<String, String>,
}

/// 纯同步的本地扫描：读索引、整文件算 sha1、查身份缓存和负缓存。
///
/// 交给 [`crate::core::run_blocking`] 执行；这里不做网络请求。
fn scan_local(dir: &Path, files: &[(String, PathBuf, String)]) -> LocalScan {
    let mut scan = LocalScan {
        result: HashMap::new(),
        hashes: Vec::new(),
        index: load_index(dir),
        sha1_by_name: HashMap::new(),
    };
    for (name, path, _id) in files {
        let key = file_key(path);
        let known = key.as_ref().and_then(|key| scan.index.get(key).cloned());
        let mut fingerprint_hint = None;
        let sha1 = match known {
            Some(sha1) => sha1,
            None => match digests_file(path) {
                Some((sha1, fingerprint)) => {
                    fingerprint_hint = Some(fingerprint);
                    sha1
                }
                None => continue,
            },
        };
        if let Some(key) = key {
            scan.index.insert(key, sha1.clone());
        }
        scan.sha1_by_name.insert(name.clone(), sha1.clone());
        if known_missing(dir, &sha1) {
            continue;
        }
        if let Some(identity) = load_cached(dir, &sha1) {
            // 旧缓存（没有 enriched 标记、也没有图标地址）补查一次，之后就一直用缓存。
            // 早期版本按 id 拼过 CDN 图标地址，全是 400，这类缓存要重认一次。
            let broken_icon = identity
                .icon_url
                .as_deref()
                .is_some_and(|url| url.ends_with("/icon.png"));
            if (identity.enriched || identity.icon_url.is_some()) && !broken_icon {
                scan.result.insert(name.clone(), identity);
                continue;
            }
        }
        // 指纹不在这里算：冷启动时大部分文件会被 Modrinth 认出来，没必要先全量读一遍磁盘。
        scan.hashes
            .push((name.clone(), sha1, path.clone(), fingerprint_hint));
    }
    scan
}

/// 认一批 jar。返回「文件名 → 项目」，查不到的文件不会出现在结果里。
pub async fn identify_many(
    client: &reqwest::Client,
    dir: &Path,
    files: &[(String, PathBuf, String)],
    mut sink: impl FnMut(&str, &Identity),
) -> Result<HashMap<String, Identity>> {
    let hash_started = std::time::Instant::now();
    // 本地扫描全是同步磁盘活：读 index.json、整文件算 sha1、查身份/负缓存。
    // 冷启动时可能要把几十个 jar 整份读一遍，必须放阻塞线程池，别占 async worker。
    let dir_for_scan = dir.to_path_buf();
    let files_for_scan = files.to_vec();
    let scan = crate::core::run_blocking("扫描本地模组文件", move || {
        scan_local(&dir_for_scan, &files_for_scan)
    })
    .await?;
    let LocalScan {
        mut result,
        hashes,
        index,
        sha1_by_name,
    } = scan;
    // 本轮扫描的统一时间戳：负缓存只在「本次确认上游没有」时按它落盘。
    let scanned_at = unix_now();
    let mut report = LookupReport::default();
    let mut emitted: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    tracing::info!(
        ms = hash_started.elapsed().as_millis(),
        hashed = hashes.len(),
        cached = result.len(),
        "mod local hashing done"
    );
    // 缓存里已经有的先交给界面，列表不用等网络。
    flush_results(files, &result, &mut emitted, &mut sink);

    if hashes.is_empty() {
        save_index_blocking(dir, &index).await;
        return Ok(result);
    }

    // 1. Modrinth：sha1 → version → 项目标题/图标。
    //    只开 3 条链，每条「一批 version_files → 该批 projects」；
    //    镜像扛不住更多并发，3 条链既能让第一批身份早点出来，又不会把吞吐拖死。
    let chains = 3usize.min(hashes.len().max(1));
    let chunk = hashes.len().div_ceil(chains).max(1);
    let mut inflight = tokio::task::JoinSet::new();
    for slice in hashes.chunks(chunk) {
        let client = client.clone();
        let slice: Vec<(String, String, PathBuf, Option<u32>)> = slice.to_vec();
        inflight.spawn(async move { modrinth_chain(&client, slice).await });
    }
    let mut missing: Vec<(String, String, PathBuf, Option<u32>)> = Vec::new();
    while let Some(joined) = inflight.join_next().await {
        let Ok((found, rest, queried)) = joined else {
            // 任务 panic：这一批等于没查过，交给 finalize 时不能写负缓存。
            continue;
        };
        if !found.is_empty() {
            let writes: Vec<(String, Identity)> = found
                .iter()
                .map(|(_, sha1, identity)| (sha1.clone(), identity.clone()))
                .collect();
            write_identity_cache(dir, writes).await;
        }
        for (name, _, identity) in found {
            result.insert(name, identity);
        }
        for (_, sha1, _, _) in &rest {
            if queried {
                // version_files 成功：上游明确回答「这批 sha1 都没有」。
                report.confirmed_missing(sha1.as_str());
            } else {
                // 请求失败/超时/HTTP 非 2xx：网络问题不能当成「确认没有」。
                report.unavailable(sha1.as_str());
            }
        }
        missing.extend(rest);
        flush_results(files, &result, &mut emitted, &mut sink);
    }
    flush_results(files, &result, &mut emitted, &mut sink);

    // 1.5 CurseForge 按 jar 里的 mod id 找项目：只在 Modrinth 没认出来时才做，
    //     这一步每个文件要连好几次网，不能对全量跑。
    //     它是按名字猜的兜底，没认出也不代表上游没有，所以不参与负缓存判定。
    let skip: std::collections::HashSet<String> = files
        .iter()
        .filter(|(name, _, _)| result.contains_key(name))
        .map(|(name, _, _)| name.clone())
        .collect();
    if !skip.is_empty() {
        by_curseforge_slug(
            client,
            dir,
            files,
            &skip,
            &sha1_by_name,
            &mut result,
            &mut sink,
        )
        .await;
        flush_results(files, &result, &mut emitted, &mut sink);
    }

    // 2. CurseForge：剩下的文件用 fingerprint 再试一次。
    // 指纹只给 Modrinth 没认出来的文件算，并分成几路并行读。
    let unresolved: Vec<(&String, &String, &PathBuf, Option<u32>)> = missing
        .iter()
        .map(|(name, sha1, path, fingerprint)| (name, sha1, path, *fingerprint))
        .collect();
    if unresolved.is_empty() {
        finalize_blocking(dir, &index, &sha1_by_name, &result, &report, scanned_at).await;
        return Ok(result);
    }
    // 算指纹要把 jar 整份读一遍；4 路并行只是把耗时压到 1/4，仍然是阻塞活，
    // 把路径收集成 owned 后整段放进阻塞线程池。
    let fingerprint_inputs: Vec<(PathBuf, Option<u32>)> = unresolved
        .iter()
        .map(|(_, _, path, hint)| ((*path).clone(), *hint))
        .collect();
    let numbers = crate::core::run_blocking("计算模组指纹", move || -> Vec<u32> {
        let mut numbers = vec![0u32; fingerprint_inputs.len()];
        let workers = 4usize.min(fingerprint_inputs.len()).max(1);
        let chunk = fingerprint_inputs.len().div_ceil(workers).max(1);
        std::thread::scope(|scope| {
            for (out, slice) in numbers
                .chunks_mut(chunk)
                .zip(fingerprint_inputs.chunks(chunk))
            {
                scope.spawn(move || {
                    for (slot, (path, hint)) in out.iter_mut().zip(slice) {
                        *slot = hint.unwrap_or_else(|| fingerprint_file(path).unwrap_or(0));
                    }
                });
            }
        });
        numbers
    })
    .await?;
    let mut rest: Vec<(&String, &String, &PathBuf, u32)> = Vec::with_capacity(unresolved.len());
    for ((name, sha1, path, _), fingerprint) in unresolved.into_iter().zip(numbers) {
        if fingerprint == 0 {
            // 本地读不出指纹（文件被删/读失败）：这条兜底路径没查成，不能写负缓存。
            report.unavailable(sha1);
            continue;
        }
        rest.push((name, sha1, path, fingerprint));
    }
    if rest.is_empty() {
        finalize_blocking(dir, &index, &sha1_by_name, &result, &report, scanned_at).await;
        return Ok(result);
    }
    let payload = serde_json::json!({
        "fingerprints": rest.iter().map(|(_, _, _, fingerprint)| *fingerprint).collect::<Vec<_>>(),
    });
    let mut curse: HashMap<u32, (i64, String)> = HashMap::new(); // fingerprint → (modId, fileName)
    // 指纹库这一次是不是真的查成功了；失败时整批文件都不能写负缓存。
    let mut fingerprints_checked = false;
    if let Ok(response) = client
        .post(format!("{CURSEFORGE_BASE}/v1/fingerprints"))
        .json(&payload)
        .send()
        .await
    {
        if !response.status().is_success() {
            tracing::warn!(
                status = %response.status(),
                "curseforge fingerprint lookup failed"
            );
        } else if let Ok(body) = response.json::<serde_json::Value>().await
            && let Some(matches) = body
                .get("data")
                .and_then(|data| data.get("exactMatches"))
                .and_then(|matches| matches.as_array())
        {
            fingerprints_checked = true;
            for item in matches {
                let Some(file) = item.get("file") else {
                    continue;
                };
                let mod_id = file.get("modId").and_then(|value| value.as_i64());
                let file_name = file
                    .get("fileName")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let hashes = file
                    .get("hashes")
                    .and_then(|value| value.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut fingerprint = 0;
                for hash in hashes {
                    if hash.get("algo").and_then(|value| value.as_i64()) == Some(2)
                        && let Some(value) = hash.get("value").and_then(|value| value.as_str())
                        && let Ok(parsed) = u32::from_str_radix(value, 16)
                    {
                        fingerprint = parsed;
                    }
                }
                if let Some(mod_id) = mod_id
                    && fingerprint != 0
                {
                    curse.insert(fingerprint, (mod_id, file_name));
                }
            }
        }
    }
    if fingerprints_checked {
        // 上游指纹库里没有的 sha1 = 确认没有。
        for (_, sha1, _, fingerprint) in &rest {
            if !curse.contains_key(fingerprint) {
                report.confirmed_missing(sha1.as_str());
            }
        }
    } else {
        report.unavailable_all(rest.iter().map(|(_, sha1, _, _)| *sha1));
    }
    if !curse.is_empty() {
        // 项目名：一次批量。
        let mod_ids: Vec<i64> = curse.values().map(|(id, _)| *id).collect();
        let mut names: HashMap<i64, String> = HashMap::new();
        let mut cf_icons: HashMap<i64, String> = HashMap::new();
        if let Ok(response) = client
            .post(format!("{CURSEFORGE_BASE}/v1/mods"))
            .json(&serde_json::json!({ "modIds": mod_ids }))
            .send()
            .await
            && let Ok(items) = response.json::<Vec<serde_json::Value>>().await
        {
            for item in items {
                let id = item.get("id").and_then(|value| value.as_i64());
                let name = item
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let icon = item
                    .get("logo")
                    .and_then(|logo| logo.get("thumbnailUrl").or_else(|| logo.get("url")))
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned();
                if let Some(id) = id {
                    if !name.is_empty() {
                        names.insert(id, name);
                    }
                    if !icon.is_empty() {
                        cf_icons.insert(id, icon);
                    }
                }
            }
        }

        let mut cache_writes: Vec<(String, Identity)> = Vec::new();
        for (name, sha1, path, fingerprint) in &rest {
            let Some((mod_id, _file_name)) = curse.get(fingerprint) else {
                continue;
            };
            let display = names.get(mod_id).cloned().unwrap_or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| (*name).clone())
            });
            let identity = Identity {
                source: "curseforge".to_owned(),
                project_id: mod_id.to_string(),
                name: display,
                version: String::new(),
                icon_url: cf_icons.get(mod_id).cloned(),
                enriched: true,
            };
            cache_writes.push(((*sha1).clone(), identity.clone()));
            result.insert((*name).clone(), identity);
        }
        if !cache_writes.is_empty() {
            write_identity_cache(dir, cache_writes).await;
        }
    }

    flush_results(files, &result, &mut emitted, &mut sink);

    // 3. 指纹这条路对 jar 基本不灵（上游存的值不是原始字节的 murmur2），
    //    最后用 jar 里的显示名猜项目 slug，再靠 sha1 对项目文件列表确认归属。
    //    同 1.5：猜不中不是「上游没有」，不参与负缓存判定。
    let leftovers: Vec<(String, String, PathBuf)> = rest
        .iter()
        .filter(|(name, _, _, _)| !result.contains_key(*name))
        .map(|(name, sha1, path, _)| ((*name).clone(), (*sha1).clone(), (*path).clone()))
        .collect();
    if !leftovers.is_empty() {
        // 这条路每个文件要连好几次网，限并发并加个上限，慢请求不许拖住整批。
        const CONCURRENCY: usize = 4;
        let mut pending = leftovers.into_iter();
        let mut set: tokio::task::JoinSet<(String, String, Option<Identity>)> =
            tokio::task::JoinSet::new();
        while set.len() < CONCURRENCY {
            let Some((name, sha1, path)) = pending.next() else {
                break;
            };
            spawn_display_lookup(&mut set, client, name, sha1, path);
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((name, sha1, Some(identity))) = joined {
                save_cached_blocking(dir, &sha1, &identity).await;
                result.insert(name, identity);
                flush_results(files, &result, &mut emitted, &mut sink);
            }
            if let Some((name, sha1, path)) = pending.next() {
                spawn_display_lookup(&mut set, client, name, sha1, path);
            }
        }
    }

    flush_results(files, &result, &mut emitted, &mut sink);
    finalize_blocking(dir, &index, &sha1_by_name, &result, &report, scanned_at).await;
    Ok(result)
}

/// 把新认出来的项目按列表顺序交给界面（只交一次）。
fn flush_results(
    order: &[(String, PathBuf, String)],
    result: &HashMap<String, Identity>,
    emitted: &mut std::collections::HashMap<String, String>,
    sink: &mut impl FnMut(&str, &Identity),
) {
    for (name, _, _) in order {
        let Some(identity) = result.get(name) else {
            continue;
        };
        // 名字变了（版本名 → 项目标题）要再交一次，界面就地更新标题。
        if emitted.get(name) == Some(&identity.name) {
            continue;
        }
        emitted.insert(name.clone(), identity.name.clone());
        sink(name, identity);
    }
}

/// CurseForge 侧按 mod id 精确查：归一化后等于 slug 或名称才算命中。
async fn by_curseforge_slug(
    client: &reqwest::Client,
    dir: &Path,
    files: &[(String, PathBuf, String)],
    skip: &std::collections::HashSet<String>,
    sha1_by_name: &HashMap<String, String>,
    result: &mut HashMap<String, Identity>,
    sink: &mut impl FnMut(&str, &Identity),
) {
    let pending: Vec<(String, String)> = files
        .iter()
        .filter(|(name, _, id)| !id.is_empty() && !skip.contains(name))
        .map(|(name, _, id)| (name.clone(), id.clone()))
        .collect();
    if pending.is_empty() {
        return;
    }
    // 每个文件最多要走 4 次请求，全都同时发会把镜像打爆，限一下并发。
    const CONCURRENCY: usize = 6;
    let mut pending = pending.into_iter();
    let mut set: tokio::task::JoinSet<(String, Option<Identity>)> = tokio::task::JoinSet::new();
    while set.len() < CONCURRENCY {
        let Some((name, id)) = pending.next() else {
            break;
        };
        let client = client.clone();
        set.spawn(async move {
            let hit = curseforge_identity(&client, &id).await;
            (name, hit)
        });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok((name, Some(identity))) = joined {
            if let Some(sha1) = sha1_by_name.get(&name) {
                save_cached_blocking(dir, sha1, &identity).await;
            }
            sink(&name, &identity);
            result.insert(name, identity);
        }
        if let Some((name, id)) = pending.next() {
            let client = client.clone();
            set.spawn(async move {
                let hit = curseforge_identity(&client, &id).await;
                (name, hit)
            });
        }
    }
}

/// 图标缓存文件（`cache/mods/icons/<key>.img`，key 一般是项目 id）。
pub fn icon_path(dir: &Path, key: &str) -> std::path::PathBuf {
    dir.join("icons").join(format!("{key}.img"))
}

/// 图标缓存边长。列表里只画 32px，64 已经够 2x 屏，再大就是白烧显存和解码时间。
pub const ICON_EDGE: u32 = 64;

/// 旧缓存是原尺寸 PNG（单张能到 900 KB、2500px），超过这个字节数就顺手换成缩好的。
const ICON_CACHE_MAX_BYTES: usize = 24 * 1024;

/// 已经裁成正方形、缩到 [`ICON_EDGE`] 的图标；界面只负责把它传成纹理。
#[derive(Debug, Clone)]
pub struct IconImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl IconImage {
    /// 从任意图片字节（png / webp / jpeg）生成：居中裁成正方形，再缩到 64×64。
    ///
    /// 这是纯 CPU 活，2500px 的 PNG 要几十毫秒，只能在后台线程做。
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let image = image::load_from_memory(bytes).ok()?.to_rgba8();
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return None;
        }
        let side = width.min(height);
        let cropped =
            image::imageops::crop_imm(&image, (width - side) / 2, (height - side) / 2, side, side)
                .to_image();
        let small = image::imageops::thumbnail(&cropped, ICON_EDGE, ICON_EDGE);
        Some(Self {
            width: ICON_EDGE as usize,
            height: ICON_EDGE as usize,
            rgba: small.into_raw(),
        })
    }

    fn to_png(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &self.rgba,
                self.width as u32,
                self.height as u32,
                image::ExtendedColorType::Rgba8,
            )
            .ok()?;
        Some(bytes)
    }
}

/// 读本地图标缓存；顺手把旧的大图换成 64×64 的小图。
pub fn load_icon(dir: &Path, key: &str) -> Option<IconImage> {
    let bytes = std::fs::read(icon_path(dir, key)).ok()?;
    let icon = IconImage::decode(&bytes)?;
    if bytes.len() > ICON_CACHE_MAX_BYTES {
        save_icon(dir, key, &icon);
    }
    Some(icon)
}

/// 下载一张图标（镜像 CDN 会 302 到 CDN）。
pub async fn fetch_icon(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to fetch icon {url}"))?;
    if !response.status().is_success() {
        anyhow::bail!("icon request failed: HTTP {}", response.status());
    }
    Ok(response.bytes().await?.to_vec())
}

/// 按项目 id 现取一次图标地址（老的缓存条目没有 icon_url 时兜底用）。
pub async fn project_icon_url(client: &reqwest::Client, project_id: &str) -> Option<String> {
    let url = format!("{MODRINTH_BASE}/v2/project/{project_id}");
    let response = client.get(&url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: serde_json::Value = response.json().await.ok()?;
    value
        .get("icon_url")
        .and_then(|icon| icon.as_str())
        .map(|icon| icon.to_owned())
}

/// 把缩好的图标写进缓存；父目录不存在就建。
pub fn save_icon(dir: &Path, key: &str, icon: &IconImage) {
    let Some(bytes) = icon.to_png() else {
        return;
    };
    let path = icon_path(dir, key);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = crate::core::config::atomic_write(&path, &bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint(bytes: &[u8]) -> u32 {
        let mut hash = Murmur2::new(bytes.len() as u32);
        hash.update(bytes);
        hash.finish()
    }

    #[test]
    fn murmur2_matches_the_known_values() {
        assert_eq!(
            fingerprint(b"The quick brown fox jumps over the lazy dog"),
            504_383_975
        );
        assert_eq!(
            fingerprint(b"abcdefghijklmnopqrstuvwxyz0123456789"),
            3_026_742_571
        );
    }

    #[test]
    fn murmur2_handles_chunk_boundaries() {
        let data = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let mut split = Murmur2::new(data.len() as u32);
        split.update(&data[..3]);
        split.update(&data[3..7]);
        split.update(&data[7..]);
        assert_eq!(split.finish(), fingerprint(data));
    }

    #[test]
    fn display_slugs_cover_the_usual_shapes() {
        let slugs = display_slugs("Building Gadgets 2");
        assert_eq!(slugs[0], "building-gadgets-2");
        assert!(slugs.contains(&"building-gadgets".to_owned()));
        assert!(slugs.contains(&"building-gadgets-2-forge".to_owned()));
        let ftb = display_slugs("FTB Chunks");
        assert_eq!(ftb[0], "ftb-chunks");
        assert!(ftb.contains(&"ftb-chunks-forge".to_owned()));
        assert!(display_slugs("Farmer's Delight")[0] == "farmers-delight");
        assert!(display_slugs("Joy of Painting").contains(&"joyofpainting".to_owned()));
        assert_eq!(display_slugs("  ?! "), Vec::<String>::new());
    }

    #[test]
    fn version_comes_out_of_the_file_label() {
        assert_eq!(version_from_label("BuildingGadgets2-1.4.6"), "1.4.6");
        assert_eq!(version_from_label("Foo Bar 2.0.1 (beta)"), "2.0.1");
        assert_eq!(version_from_label("1.20.1-forge"), "1.20.1");
        assert_eq!(version_from_label("release"), "release");
    }

    #[test]
    fn sha1_matches_the_reference() {
        let dir = std::env::temp_dir().join(format!("mc-launcher-identify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.jar");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha1_file(&file).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 每个用例一个独立临时目录，并行跑测试不会互相踩。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mc_launcher_identify_{tag}_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 抽出阻塞线程后的扫描逻辑要和原来的逐文件哈希结果完全一致。
    #[test]
    fn scan_local_hashes_match_the_streaming_helpers() {
        let dir = temp_dir("scan_local");
        let first = dir.join("alpha.jar");
        let second = dir.join("beta.jar");
        std::fs::write(&first, b"abc").unwrap();
        std::fs::write(&second, b"alpha beta gamma").unwrap();
        let files = vec![
            ("alpha.jar".to_owned(), first.clone(), String::new()),
            ("beta.jar".to_owned(), second.clone(), String::new()),
        ];

        let scan = scan_local(&dir, &files);

        assert!(scan.result.is_empty());
        assert_eq!(scan.hashes.len(), 2);
        for (name, sha1, path, hint) in &scan.hashes {
            assert_eq!(*sha1, sha1_file(path).unwrap(), "{name} 的 sha1 变了");
            assert_eq!(
                *hint,
                Some(fingerprint_file(path).unwrap()),
                "{name} 的指纹变了"
            );
            assert!(scan.sha1_by_name.get(name) == Some(sha1));
        }
        assert_eq!(scan.index.len(), 2);
        assert_eq!(
            sha1_file(&first).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 索引命中时不再整份读文件，但 sha1 必须和第一次扫描一致。
    #[test]
    fn scan_local_reuses_index_cache() {
        let dir = temp_dir("scan_local_index");
        let jar = dir.join("gamma.jar");
        std::fs::write(&jar, b"gamma").unwrap();
        let files = vec![("gamma.jar".to_owned(), jar.clone(), String::new())];

        let first = scan_local(&dir, &files);
        assert_eq!(first.hashes.len(), 1);
        assert!(first.hashes[0].3.is_some());
        save_index(&dir, &first.index);

        let second = scan_local(&dir, &files);
        assert_eq!(second.hashes.len(), 1);
        assert_eq!(second.hashes[0].1, first.hashes[0].1);
        // 走索引缓存时不用再读文件算指纹。
        assert!(second.hashes[0].3.is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 负缓存 TTL 读文件里记录的时间，不读 mtime：
    /// 文件刚被写过（mtime 是现在），只要记录的时间超过 7 天就必须过期。
    #[test]
    fn miss_ttl_uses_recorded_timestamp_not_mtime() {
        let dir = temp_dir("miss_ttl");
        let sha1 = "a".repeat(40);
        let old = 1_000_000;

        save_missing_at(&dir, &sha1, old);
        // 文件是刚写的，mtime 很新，但记录时间已经过期。
        let modified = std::fs::metadata(miss_path(&dir, &sha1))
            .unwrap()
            .modified()
            .unwrap();
        assert!(modified.elapsed().unwrap().as_secs() < 60);
        assert!(!known_missing_at(&dir, &sha1, old + MISS_TTL_SECS));
        // 没过 7 天则仍然有效。
        assert!(known_missing_at(&dir, &sha1, old + MISS_TTL_SECS - 1));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 旧格式（v3 及更早：文件里只存版本号、时间靠 mtime）一律当过期，
    /// 不能退回用 mtime 判——那段 mtime 会被旧代码每次扫描重写刷新。
    #[test]
    fn legacy_miss_record_is_treated_as_expired() {
        let dir = temp_dir("miss_legacy");
        let sha1 = "b".repeat(40);
        std::fs::create_dir_all(cache_dir(&dir)).unwrap();
        std::fs::write(miss_path(&dir, &sha1), b"v3").unwrap();

        assert_eq!(read_miss_at(&dir, &sha1), None);
        assert!(!known_missing(&dir, &sha1));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 回归 P0：网络失败的那一轮 finalize 既不能新建 miss，也不能给旧记录续命
    /// （旧代码每次 finalize 都重写所有未识别文件，导致 7 天 TTL 永不到期）。
    #[test]
    fn finalize_does_not_write_miss_after_network_failure() {
        let dir = temp_dir("miss_net_fail");
        let sha1 = "c".repeat(40);
        let fresh_sha1 = "d".repeat(40);
        let old = 1_000_000;
        save_missing_at(&dir, &sha1, old);

        let mut report = LookupReport::default();
        report.unavailable(&sha1);
        report.unavailable(&fresh_sha1);
        let mut sha1_by_name = HashMap::new();
        sha1_by_name.insert("cached.jar".to_owned(), sha1.clone());
        sha1_by_name.insert("new.jar".to_owned(), fresh_sha1.clone());
        finalize(
            &dir,
            &HashMap::new(),
            &sha1_by_name,
            &HashMap::new(),
            &report,
            old + 10 * MISS_TTL_SECS,
        );

        // 旧记录时间戳没被刷新，仍然按老时间过期。
        assert_eq!(read_miss_at(&dir, &sha1), Some(old));
        assert!(!known_missing_at(&dir, &sha1, old + MISS_TTL_SECS));
        // 从没确认过的文件不会因为一次失败就留下负缓存。
        assert!(!miss_path(&dir, &fresh_sha1).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 成功确认「上游没有」才会写 miss；满 7 天后重新可查。
    #[test]
    fn confirmed_miss_is_recorded_and_expires_after_ttl() {
        let dir = temp_dir("miss_confirmed");
        let sha1 = "e".repeat(40);
        let now = 5_000_000;
        let mut report = LookupReport::default();
        report.confirmed_missing(&sha1);
        let mut sha1_by_name = HashMap::new();
        sha1_by_name.insert("bar.jar".to_owned(), sha1.clone());
        finalize(
            &dir,
            &HashMap::new(),
            &sha1_by_name,
            &HashMap::new(),
            &report,
            now,
        );

        assert_eq!(read_miss_at(&dir, &sha1), Some(now));
        assert!(known_missing_at(&dir, &sha1, now + MISS_TTL_SECS - 1));
        // TTL 到期后可重查（旧实现因为 mtime 被反复刷新，这一步永远到不了）。
        assert!(!known_missing_at(&dir, &sha1, now + MISS_TTL_SECS));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 同一批里只要有一条路径失败，失败状态就不能被别的成功结果盖掉。
    #[test]
    fn unavailable_is_not_upgraded_by_later_confirmation() {
        let mut report = LookupReport::default();
        report.unavailable("abc");
        report.confirmed_missing("abc");
        assert!(!report.should_cache_miss("abc"));

        report.confirmed_missing("def");
        assert!(report.should_cache_miss("def"));
    }
}
