//! CurseForge 整合包（zip + `manifest.json`）。
//!
//! CF 的 manifest 只有 `projectID` / `fileID`，没有文件名、没有下载地址，所以必须
//! 查一次 API 才能变成 [`PackFile`]。这里走 `mcimirror` 的公开镜像（只读、免 key），
//! 它支持批量查询：一次最多 1000 个 fileID。
//!
//! 失败策略：8 秒超时 + 最多 3 次（指数退避）。全挂就把原因说清楚，不吞掉。

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{OverrideSet, Pack, PackFile, PackKind};
use crate::core::instance::LoaderKind;
use crate::core::paths::safe_file_name;

/// 镜像的批量查询端点（只读、免 key）。
const FILES_ENDPOINT: &str = "https://mod.mcimirror.top/curseforge/v1/mods/files";
/// 317 个 fileID 冷启动要 20 秒以上，热了很快；给足时间，靠缓存避免重复。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const ATTEMPTS: usize = 2;
/// 一次请求最多带多少个 fileID（接口上限 1000，留点余量）。
const BATCH: usize = 900;

#[derive(Debug, Deserialize)]
struct Manifest {
    #[serde(rename = "manifestType")]
    manifest_type: String,
    #[serde(rename = "manifestVersion")]
    manifest_version: u32,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    author: String,
    minecraft: Minecraft,
    #[serde(default)]
    files: Vec<FileEntry>,
    #[serde(default = "default_overrides")]
    overrides: String,
    #[serde(default)]
    image: Option<String>,
}

fn default_overrides() -> String {
    "overrides".to_owned()
}

#[derive(Debug, Deserialize)]
struct Minecraft {
    version: String,
    #[serde(default, rename = "modLoaders")]
    mod_loaders: Vec<ModLoader>,
}

#[derive(Debug, Deserialize)]
struct ModLoader {
    id: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Deserialize)]
struct FileEntry {
    /// 只用于诊断输出（镜像按 fileID 查，不需要 projectID）。
    #[serde(rename = "projectID", default)]
    #[allow(dead_code)]
    project_id: u64,
    #[serde(rename = "fileID")]
    file_id: u64,
    #[serde(default = "yes")]
    required: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct FilesResponse {
    #[serde(default)]
    data: Vec<ApiFile>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
struct ApiFile {
    id: u64,
    #[serde(rename = "fileName")]
    file_name: String,
    #[serde(rename = "downloadUrl")]
    download_url: Option<String>,
    #[serde(default)]
    hashes: Vec<ApiHash>,
    #[serde(rename = "fileLength", default)]
    file_length: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
struct ApiHash {
    value: String,
    algo: u8,
}

/// 读一个 CF 整合包：解析 manifest，再批量问 API 要文件名 / 直链 / sha1。
pub async fn parse(
    path: &Path,
    client: &reqwest::Client,
    cache_dir: Option<&Path>,
) -> Result<Pack> {
    // manifest.json 是同步读 zip，放阻塞线程池。
    let path_for_manifest = path.to_path_buf();
    let manifest: Manifest = crate::core::run_blocking("读取 CurseForge manifest", move || {
        read_manifest(&path_for_manifest)
    })
    .await??;
    if manifest.manifest_type != "minecraftModpack" {
        bail!(
            "不是 CurseForge 整合包：manifestType = {}",
            manifest.manifest_type
        );
    }
    if manifest.manifest_version != 1 {
        bail!(
            "CurseForge manifest 版本 {} 暂不支持",
            manifest.manifest_version
        );
    }
    if manifest.minecraft.version.trim().is_empty() {
        bail!("manifest.json 里没有游戏版本");
    }

    let loader = loader_of(&manifest.minecraft.mod_loaders);
    let ids: Vec<u64> = manifest
        .files
        .iter()
        .filter(|file| file.required)
        .map(|file| file.file_id)
        .collect();
    let resolved = resolve(&ids, client, cache_dir).await?;
    let skipped = manifest.files.len().saturating_sub(ids.len());
    if skipped > 0 {
        info!(skipped, "skipping optional curseforge files");
    }

    let mut files = Vec::with_capacity(ids.len());
    let mut missing = Vec::new();
    for entry in manifest.files.iter().filter(|file| file.required) {
        let Some(api) = resolved.get(&entry.file_id) else {
            missing.push(format!("fileID {}", entry.file_id));
            continue;
        };
        // 作者禁止第三方分发时 CF 会把 downloadUrl 置空 —— 只能让用户手动补。
        let Some(url) = api.download_url.clone() else {
            missing.push(api.file_name.clone());
            continue;
        };
        // CF 返回的 `file_name` 是远程数据，只允许当单个文件名，不能带路径分隔符。
        let file_name = safe_file_name(&api.file_name)
            .with_context(|| format!("CurseForge 返回的文件名非法：{}", api.file_name))?;
        files.push(PackFile {
            path: format!("mods/{file_name}"),
            url,
            sha1: api
                .hashes
                .iter()
                .find(|hash| hash.algo == 1)
                .map(|hash| hash.value.to_ascii_lowercase()),
            size: api.file_length,
            required: true,
        });
    }
    if !missing.is_empty() {
        warn!(
            count = missing.len(),
            files = ?missing.iter().take(5).collect::<Vec<_>>(),
            "curseforge files without download url (author opted out)"
        );
    }

    let mut summary = summary_of(&manifest);
    if !missing.is_empty() {
        let text = format!(
            "{} 个文件禁止第三方下载，需要手动放进 mods/：{}",
            missing.len(),
            missing
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(" / ")
        );
        summary = Some(match summary {
            Some(existing) => format!("{existing} · {text}"),
            None => text,
        });
    }
    Ok(Pack {
        kind: PackKind::CurseForge,
        name: manifest.name,
        summary,
        version: Some(manifest.version).filter(|version| !version.trim().is_empty()),
        game_version: manifest.minecraft.version,
        loader,
        files,
        overrides: vec![OverrideSet {
            prefix: manifest.overrides.trim_end_matches('/').to_owned(),
        }],
        icon: None,
    })
}

fn summary_of(manifest: &Manifest) -> Option<String> {
    let author = manifest.author.trim();
    let mut parts = vec![format!(
        "CurseForge 整合包，{} 个文件",
        manifest.files.len()
    )];
    if !author.is_empty() {
        parts.push(format!("作者 {author}"));
    }
    if manifest.image.is_some() {
        parts.push("有封面图".to_owned());
    }
    Some(parts.join(" · "))
}

fn read_manifest(path: &Path) -> Result<Manifest> {
    let file =
        std::fs::File::open(path).with_context(|| format!("打开整合包失败：{}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("不是有效的 zip：{}", path.display()))?;
    let text = super::read_text(&mut zip, "manifest.json")?;
    serde_json::from_str(&text)
        .with_context(|| format!("manifest.json 解析失败：{}", path.display()))
}

/// `forge-47.4.0` / `neoforge-21.1.0` / `fabric-0.16.5` / `quilt-0.23.1`。
fn loader_of(loaders: &[ModLoader]) -> Option<super::LoaderSpec> {
    let chosen = loaders
        .iter()
        .find(|loader| loader.primary)
        .or_else(|| loaders.first())?;
    let (name, version) = match chosen.id.split_once('-') {
        Some((name, version)) => (name, Some(version.to_owned())),
        None => (chosen.id.as_str(), None),
    };
    let kind = match name.to_ascii_lowercase().as_str() {
        "forge" => LoaderKind::Forge,
        "neoforge" => LoaderKind::NeoForge,
        "fabric" => LoaderKind::Fabric,
        "quilt" => LoaderKind::Quilt,
        _ => {
            warn!(loader = %chosen.id, "unknown curseforge loader");
            return None;
        }
    };
    Some(super::LoaderSpec::new(kind, version))
}

/// 批量查文件信息；失败会重试，结果按 id 集合缓存 24 小时。
async fn resolve(
    ids: &[u64],
    client: &reqwest::Client,
    cache_dir: Option<&Path>,
) -> Result<BTreeMap<u64, ApiFile>> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let cached = match cache_dir {
        Some(dir) => {
            let dir = dir.to_path_buf();
            let ids_for_cache = ids.to_vec();
            match crate::core::run_blocking("读 CurseForge 文件缓存", move || {
                load_cache(&dir, &ids_for_cache)
            })
            .await
            {
                Ok(cached) => cached,
                Err(err) => {
                    warn!(error = %err, "failed to read curseforge cache");
                    None
                }
            }
        }
        None => None,
    };
    if let Some(cache) = cached {
        info!(files = cache.len(), "curseforge file list from cache");
        return Ok(cache);
    }

    let mut resolved = BTreeMap::new();
    for chunk in ids.chunks(BATCH) {
        let mut last_error = None;
        for attempt in 1..=ATTEMPTS {
            match fetch(chunk, client).await {
                Ok(files) => {
                    for file in files {
                        resolved.insert(file.id, file);
                    }
                    last_error = None;
                    break;
                }
                Err(err) => {
                    if attempt < ATTEMPTS {
                        let wait = Duration::from_millis(400 * attempt as u64);
                        warn!(attempt, error = %err, "curseforge lookup failed, retrying");
                        tokio::time::sleep(wait).await;
                    }
                    last_error = Some(err);
                }
            }
        }
        if let Some(err) = last_error {
            bail!(
                "查 CurseForge 文件信息失败（已重试 {ATTEMPTS} 次）：{err:#}\n\
                 这个接口走的是 mcimirror 镜像，需要能访问 https://mod.mcimirror.top"
            );
        }
    }
    if let Some(dir) = cache_dir {
        let dir = dir.to_path_buf();
        let ids_for_cache = ids.to_vec();
        let files_for_cache = resolved.clone();
        if let Err(err) = crate::core::run_blocking("写 CurseForge 文件缓存", move || {
            save_cache(&dir, &ids_for_cache, &files_for_cache)
        })
        .await
        {
            warn!(error = %err, "failed to write curseforge cache");
        }
    }
    Ok(resolved)
}

/// 缓存文件名：id 集合的 hash，24 小时内有效。
fn cache_path(dir: &Path, ids: &[u64]) -> std::path::PathBuf {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    ids.hash(&mut hasher);
    dir.join("modpack")
        .join(format!("cf-{:016x}.json", hasher.finish()))
}

fn load_cache(dir: &Path, ids: &[u64]) -> Option<BTreeMap<u64, ApiFile>> {
    let path = cache_path(dir, ids);
    let text = std::fs::read_to_string(&path).ok()?;
    let cache: CacheFile = serde_json::from_str(&text).ok()?;
    let age = now_secs().checked_sub(cache.fetched_at)?;
    if age > CACHE_TTL_SECS {
        return None;
    }
    Some(
        cache
            .files
            .into_iter()
            .map(|file| (file.id, file))
            .collect(),
    )
}

fn save_cache(dir: &Path, ids: &[u64], files: &BTreeMap<u64, ApiFile>) {
    let path = cache_path(dir, ids);
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        warn!(error = %err, "cannot create modpack cache dir");
        return;
    }
    let cache = CacheFile {
        fetched_at: now_secs(),
        files: files.values().cloned().collect(),
    };
    match serde_json::to_vec(&cache) {
        Ok(bytes) => {
            if let Err(err) = crate::core::config::atomic_write(&path, &bytes) {
                warn!(error = %err, path = %path.display(), "cannot write modpack cache");
            }
        }
        Err(err) => warn!(error = %err, "cannot serialize modpack cache"),
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct CacheFile {
    fetched_at: u64,
    files: Vec<ApiFile>,
}

/// 缓存有效期：24 小时。
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

async fn fetch(ids: &[u64], client: &reqwest::Client) -> Result<Vec<ApiFile>> {
    let body = serde_json::json!({ "fileIds": ids });
    let response = client
        .post(FILES_ENDPOINT)
        .timeout(REQUEST_TIMEOUT)
        // 服务端声明 gzip 就压缩，而 reqwest 没开 gzip feature 会解不出来 —— 明确要明文。
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .json(&body)
        .send()
        .await
        .context("请求 mcimirror 失败")?;
    if !response.status().is_success() {
        bail!("mcimirror 返回 HTTP {}", response.status());
    }
    let parsed: FilesResponse = response.json().await.context("mcimirror 返回的不是 JSON")?;
    Ok(parsed.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_ids_map_to_kinds() {
        let loader = ModLoader {
            id: "forge-47.4.0".to_owned(),
            primary: true,
        };
        let spec = loader_of(&[loader]).unwrap();
        assert_eq!(spec.kind, LoaderKind::Forge);
        assert_eq!(spec.version.as_deref(), Some("47.4.0"));

        let loader = ModLoader {
            id: "neoforge-21.1.0".to_owned(),
            primary: false,
        };
        let spec = loader_of(&[loader]).unwrap();
        assert_eq!(spec.kind, LoaderKind::NeoForge);
        assert_eq!(spec.version.as_deref(), Some("21.1.0"));

        let loader = ModLoader {
            id: "fabric-0.16.5".to_owned(),
            primary: true,
        };
        let spec = loader_of(&[loader]).unwrap();
        assert_eq!(spec.kind, LoaderKind::Fabric);
        assert_eq!(spec.version.as_deref(), Some("0.16.5"));
    }

    #[test]
    fn unknown_loader_is_ignored() {
        let loader = ModLoader {
            id: "liteloader-1.12".to_owned(),
            primary: true,
        };
        assert!(loader_of(&[loader]).is_none());
    }

    #[test]
    fn manifest_defaults_are_sane() {
        let manifest: Manifest = serde_json::from_str(
            r#"{
                "manifestType": "minecraftModpack",
                "manifestVersion": 1,
                "name": "Demo",
                "version": "1.0",
                "minecraft": { "version": "1.20.1", "modLoaders": [] },
                "files": [ { "projectID": 1, "fileID": 2 } ]
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.overrides, "overrides");
        assert!(manifest.files[0].required);
        assert_eq!(manifest.files[0].file_id, 2);
    }
}
