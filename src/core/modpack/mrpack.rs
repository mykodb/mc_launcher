//! Modrinth `.mrpack`：zip + 根目录的 `modrinth.index.json`。
//!
//! 格式说明见 <https://docs.modrinth.com/docs/modpacks/format_definition>。
//! 这里只关心导入需要的东西：MC 版本、加载器、文件清单、overrides 前缀；
//! 不解析作者信息、版本发布说明等展示用字段。

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::{LoaderSpec, OverrideSet, Pack, PackFile, PackKind, read_text, safe_relative};
use crate::core::instance::LoaderKind;

const INDEX: &str = "modrinth.index.json";
const ICONS: [&str; 2] = ["icon.png", "pack.png"];

#[derive(Debug, Deserialize)]
struct Index {
    #[serde(rename = "formatVersion")]
    format_version: u32,
    #[serde(default)]
    game: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(rename = "versionId", default)]
    version_id: Option<String>,
    #[serde(default)]
    files: Vec<Entry>,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct Entry {
    path: String,
    #[serde(default)]
    hashes: BTreeMap<String, String>,
    #[serde(default)]
    downloads: Vec<String>,
    #[serde(default)]
    env: Option<Env>,
    #[serde(rename = "fileSize", default)]
    file_size: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct Env {
    #[serde(default)]
    client: Option<String>,
}

/// 解析一个 `.mrpack`。
pub fn parse(path: &Path) -> Result<Pack> {
    let file =
        std::fs::File::open(path).with_context(|| format!("打开整合包失败：{}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("不是有效的 zip：{}", path.display()))?;

    let text = read_text(&mut archive, INDEX)?;
    let index: Index =
        serde_json::from_str(&text).with_context(|| format!("{} 不是合法的 JSON", INDEX))?;
    if index.format_version != 1 {
        bail!(
            "不支持的 mrpack 格式版本：{}（只认 formatVersion = 1）",
            index.format_version
        );
    }
    if let Some(game) = &index.game
        && game != "minecraft"
    {
        bail!("这不是 Minecraft 整合包（game = {game}）");
    }

    let game_version = index
        .dependencies
        .get("minecraft")
        .cloned()
        .filter(|version| !version.trim().is_empty())
        .with_context(|| format!("{INDEX} 里缺少 minecraft 依赖，推断不出游戏版本"))?;
    let loader = loader_of(&index.dependencies)?;

    let mut files = Vec::new();
    let mut skipped = 0usize;
    for entry in &index.files {
        if entry.client_unsupported() {
            skipped += 1;
            continue;
        }
        let path = safe_relative(&entry.path)?;
        let Some(url) = entry.downloads.first() else {
            skipped += 1;
            continue;
        };
        files.push(PackFile {
            path,
            url: url.clone(),
            sha1: entry.hashes.get("sha1").cloned(),
            size: entry.file_size,
            required: entry.required(),
        });
    }
    if skipped > 0 {
        tracing::info!(skipped, "skipped modpack files");
    }

    let overrides = collect_overrides(&mut archive);
    let icon = read_icon(&mut archive);

    Ok(Pack {
        kind: PackKind::Modrinth,
        name: index.name.unwrap_or_else(|| super::name_from_path(path)),
        summary: index.summary,
        version: index.version_id,
        game_version,
        loader,
        files,
        overrides,
        icon,
    })
}

impl Entry {
    fn client_unsupported(&self) -> bool {
        matches!(
            self.env.as_ref().and_then(|env| env.client.as_deref()),
            Some("unsupported")
        )
    }

    fn required(&self) -> bool {
        // 客户端没写 env 视为必需；写了 unsupported 的已经在外面过滤掉了。
        true
    }
}

/// `dependencies` 里挑加载器。冲突（同时写了 fabric 和 forge）时报错，
/// 因为没法猜用户想要哪个。
fn loader_of(deps: &BTreeMap<String, String>) -> Result<Option<LoaderSpec>> {
    let mut found: Vec<(LoaderKind, &str)> = Vec::new();
    for (key, kind) in [
        ("fabric-loader", LoaderKind::Fabric),
        ("quilt-loader", LoaderKind::Quilt),
        ("neoforge", LoaderKind::NeoForge),
        ("forge", LoaderKind::Forge),
    ] {
        if let Some(version) = deps.get(key) {
            found.push((kind, version.as_str()));
        }
    }
    match found.as_slice() {
        [] => Ok(None),
        [(kind, version)] => Ok(Some(LoaderSpec::new(
            *kind,
            Some((*version).to_owned()).filter(|version| !version.trim().is_empty()),
        ))),
        _ => {
            let names = found
                .iter()
                .map(|(_, key)| *key)
                .collect::<Vec<_>>()
                .join(", ");
            bail!("整合包同时声明了多个加载器：{names}，无法确定用哪个")
        }
    }
}

/// 扫 zip 里有多少文件落在 `overrides/` 与 `client-overrides/` 下。
fn collect_overrides(archive: &mut zip::ZipArchive<std::fs::File>) -> Vec<OverrideSet> {
    let mut sets = BTreeMap::new();
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else {
            continue;
        };
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let name = name.to_string_lossy().replace('\\', "/");
        for prefix in ["overrides", "client-overrides"] {
            if let Some(rest) = name.strip_prefix(prefix)
                && rest.starts_with('/')
                && !rest.trim_end_matches('/').is_empty()
            {
                sets.entry(prefix).or_insert(0usize);
            }
        }
    }
    sets.into_keys()
        .map(|prefix| OverrideSet {
            prefix: prefix.to_owned(),
        })
        .collect()
}

fn read_icon(archive: &mut zip::ZipArchive<std::fs::File>) -> Option<Vec<u8>> {
    use std::io::Read;

    for name in ICONS {
        let Ok(mut entry) = archive.by_name(name) else {
            continue;
        };
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_ok() && !bytes.is_empty() {
            return Some(bytes);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_pack(body: &str, extra: &[(&str, &str)]) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mc-launcher-mrpack-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.mrpack");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(INDEX, options).unwrap();
        Write::write_all(&mut zip, body.as_bytes()).unwrap();
        for (name, data) in extra {
            zip.start_file(*name, options).unwrap();
            Write::write_all(&mut zip, data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    const SAMPLE: &str = r#"{
      "formatVersion": 1,
      "game": "minecraft",
      "name": "Fabulously Optimized",
      "summary": "performance pack",
      "versionId": "6.5.0",
      "dependencies": { "minecraft": "1.21.1", "fabric-loader": "0.16.9" },
      "files": [
        {
          "path": "mods/sodium.jar",
          "hashes": { "sha1": "aa11" },
          "downloads": ["https://cdn.modrinth.com/data/AANobbMI/versions/x/sodium.jar"],
          "fileSize": 1024
        },
        {
          "path": "mods/server-only.jar",
          "env": { "client": "unsupported", "server": "required" },
          "downloads": ["https://example.invalid/server-only.jar"]
        }
      ]
    }"#;

    #[test]
    fn parses_name_version_loader_and_files() {
        let path = write_pack(SAMPLE, &[("overrides/config/mod.toml", "x")]);
        let pack = parse(&path).unwrap();
        assert_eq!(pack.name, "Fabulously Optimized");
        assert_eq!(pack.version.as_deref(), Some("6.5.0"));
        assert_eq!(pack.game_version, "1.21.1");
        assert_eq!(
            pack.loader,
            Some(LoaderSpec::new(LoaderKind::Fabric, Some("0.16.9")))
        );
        assert_eq!(pack.files.len(), 1, "server-only file must be skipped");
        assert_eq!(pack.files[0].path, "mods/sodium.jar");
        assert_eq!(pack.files[0].sha1.as_deref(), Some("aa11"));
        assert_eq!(pack.files[0].size, Some(1024));
        assert_eq!(pack.known_size(), 1024);
        assert_eq!(
            pack.overrides,
            vec![OverrideSet {
                prefix: "overrides".to_owned()
            }]
        );
    }

    #[test]
    fn vanilla_pack_has_no_loader() {
        let body = r#"{
          "formatVersion": 1,
          "dependencies": { "minecraft": "1.20.1" },
          "files": []
        }"#;
        let path = write_pack(body, &[]);
        let pack = parse(&path).unwrap();
        assert!(pack.loader.is_none());
        assert_eq!(pack.game_version, "1.20.1");
        assert_eq!(pack.name, "pack", "falls back to file stem");
    }

    #[test]
    fn rejects_conflicting_loaders_and_missing_version() {
        let both = r#"{
          "formatVersion": 1,
          "dependencies": { "minecraft": "1.20.1", "fabric-loader": "1", "forge": "2" }
        }"#;
        let path = write_pack(both, &[]);
        assert!(parse(&path).unwrap_err().to_string().contains("多个加载器"));

        let none = r#"{ "formatVersion": 1, "dependencies": { "fabric-loader": "1" } }"#;
        let path = write_pack(none, &[]);
        assert!(
            parse(&path)
                .unwrap_err()
                .to_string()
                .contains("minecraft 依赖")
        );
    }

    #[test]
    fn rejects_path_traversal_inside_index() {
        let bad = r#"{
          "formatVersion": 1,
          "dependencies": { "minecraft": "1.20.1" },
          "files": [
            { "path": "../../evil.jar", "downloads": ["https://example.invalid/e.jar"] }
          ]
        }"#;
        let path = write_pack(bad, &[]);
        assert!(parse(&path).unwrap_err().to_string().contains("`..`"));
    }

    #[test]
    fn rejects_newer_format_version() {
        let body = r#"{ "formatVersion": 2, "dependencies": { "minecraft": "1.20.1" } }"#;
        let path = write_pack(body, &[]);
        assert!(
            parse(&path)
                .unwrap_err()
                .to_string()
                .contains("formatVersion")
        );
    }
}
