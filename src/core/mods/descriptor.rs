use anyhow::{Context, Result, bail};

use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Read, Seek};

use serde::Deserialize;
use serde_json::Value;

use super::{Dependency, ModMetadata, Platform, Side};

#[derive(Debug, Default)]
pub(super) struct JarScan {
    pub(super) metadata: Vec<ModMetadata>,
    pub(super) nested: Vec<ModMetadata>,
    pub(super) coremod: bool,
}

pub(super) fn read_jar<R: Read + Seek>(reader: R, jar_name: &str) -> Result<JarScan> {
    let mut zip =
        zip::ZipArchive::new(reader).with_context(|| format!("failed to open jar: {jar_name}"))?;
    let index = index_entries(&mut zip);
    Ok(scan_archive(&mut zip, &index, jar_name))
}

/// 一次性把小写 entry 名映射到 zip 下标；同一份索引给元数据、中文名、图标复用。
pub(super) fn index_entries<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
) -> HashMap<String, usize> {
    let mut index = HashMap::new();
    for i in 0..zip.len() {
        if let Ok(entry) = zip.by_index_raw(i)
            && let Ok(name) = entry.name()
        {
            index.insert(name.to_ascii_lowercase(), i);
        }
    }
    index
}

pub(super) fn scan_archive<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    index: &HashMap<String, usize>,
    jar_name: &str,
) -> JarScan {
    let mut metadata = Vec::new();
    let mut coremod = false;

    let read_named = |zip: &mut zip::ZipArchive<R>, names: &[&str]| -> Vec<(String, Vec<u8>)> {
        let mut found = Vec::new();
        for name in names {
            let Some(&i) = index.get(*name) else {
                continue;
            };
            let Ok(mut entry) = zip.by_index(i) else {
                continue;
            };
            let mut bytes = Vec::new();
            if entry.read_to_end(&mut bytes).is_ok() {
                found.push(((*name).to_owned(), bytes));
            }
        }
        found
    };

    if let Some((_, bytes)) = read_named(&mut *zip, &["fabric.mod.json"]).first()
        && let Ok(parsed) = parse_fabric(bytes, jar_name)
    {
        metadata.push(parsed);
    }
    if let Some((_, bytes)) = read_named(&mut *zip, &["quilt.mod.json"]).first()
        && let Ok(parsed) = parse_quilt(bytes, jar_name)
    {
        metadata.push(parsed);
    }
    if let Some((_, bytes)) = read_named(&mut *zip, &["meta-inf/neoforge.mods.toml"]).first()
        && let Ok(parsed) = parse_mods_toml(bytes, jar_name, Platform::NeoForge)
    {
        metadata.extend(parsed);
    }
    if let Some((_, bytes)) = read_named(&mut *zip, &["meta-inf/mods.toml"]).first()
        && let Ok(parsed) = parse_mods_toml(bytes, jar_name, Platform::Forge)
    {
        metadata.extend(parsed);
    }
    if let Some((_, bytes)) = read_named(&mut *zip, &["mcmod.info"]).first()
        && let Ok(parsed) = parse_mcmod_info(bytes, jar_name)
    {
        metadata.push(parsed);
    }
    if let Some((_, bytes)) = read_named(&mut *zip, &["meta-inf/manifest.mf"]).first() {
        let text = String::from_utf8_lossy(bytes).into_owned();
        if text.contains("FMLModType") {
            coremod = true;
        }
        if metadata.is_empty()
            && let Some(parsed) = parse_manifest(&text, jar_name)
        {
            metadata.push(parsed);
        }
    }

    // 内嵌 jar：Fabric 的 META-INF/jars、NeoForge 的 META-INF/jarjar。
    let mut nested = Vec::new();
    let nested_indexes: Vec<(String, usize)> = index
        .iter()
        .filter(|(name, _)| {
            (name.starts_with("meta-inf/jars/") || name.starts_with("meta-inf/jarjar/"))
                && name.ends_with(".jar")
        })
        .map(|(name, index)| (name.clone(), *index))
        .collect();
    for (name, i) in nested_indexes {
        let Ok(mut entry) = zip.by_index(i) else {
            continue;
        };
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_err() {
            continue;
        }
        if let Ok(inner) = read_jar(Cursor::new(bytes), &name) {
            // 内嵌 jar 自己还可以再套 jar（AnvilCraft → AnvilLib → anvillib_math 这种两层），
            // 递归拿到的 nested 已经是压平过的。
            nested.extend(inner.metadata);
            nested.extend(inner.nested);
        }
    }

    JarScan {
        metadata,
        nested,
        coremod,
    }
}

pub(super) fn platforms(metadata: &[ModMetadata]) -> BTreeSet<Platform> {
    metadata.iter().map(|meta| meta.platform).collect()
}

fn parse_fabric(bytes: &[u8], jar_name: &str) -> Result<ModMetadata> {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse fabric.mod.json in {jar_name}"))?;
    let id = string_field(&value, "id")
        .with_context(|| format!("fabric.mod.json in {jar_name} has no id"))?;
    let name = string_field(&value, "name").unwrap_or_else(|| id.clone());
    let version = string_field(&value, "version").unwrap_or_else(|| "-".to_owned());
    let side = match string_field(&value, "environment").as_deref() {
        Some("client") => Some(Side::ClientOnly),
        Some("server") => Some(Side::ServerOnly),
        _ => None,
    };
    let authors = string_list(value.get("authors"));
    let depends = object_dependencies(value.get("depends"));
    let breaks = object_dependencies(value.get("breaks"));
    let provides = string_list(value.get("provides"));

    Ok(ModMetadata {
        platform: Platform::Fabric,
        id,
        name,
        version,
        description: string_field(&value, "description"),
        authors,
        side,
        depends,
        breaks,
        provides,
        loader: None,
        loader_version_range: None,
        raw: Some(raw),
    })
}

fn parse_quilt(bytes: &[u8], jar_name: &str) -> Result<ModMetadata> {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse quilt.mod.json in {jar_name}"))?;
    let loader = value.get("quilt_loader").cloned().unwrap_or(Value::Null);
    let id = string_field(&loader, "id")
        .with_context(|| format!("quilt.mod.json in {jar_name} has no quilt_loader.id"))?;
    let version = string_field(&loader, "version").unwrap_or_else(|| "-".to_owned());
    let metadata = loader.get("metadata").cloned().unwrap_or(Value::Null);
    let name = string_field(&metadata, "name").unwrap_or_else(|| id.clone());
    let description = string_field(&metadata, "description");
    let authors = metadata
        .get("contributors")
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    let depends = quilt_dependencies(loader.get("depends"));
    let breaks = quilt_dependencies(loader.get("breaks"));
    let provides = quilt_provides(loader.get("provides"));

    Ok(ModMetadata {
        platform: Platform::Quilt,
        id,
        name,
        version,
        description,
        authors,
        side: None,
        depends,
        breaks,
        provides,
        loader: None,
        loader_version_range: None,
        raw: Some(raw),
    })
}

fn quilt_dependencies(value: Option<&Value>) -> Vec<Dependency> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let id = string_field(item, "id")?;
            let range = match item.get("versions") {
                Some(Value::String(text)) => Some(text.clone()),
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .next()
                    .map(str::to_owned),
                _ => None,
            };
            Some(Dependency {
                id,
                mandatory: true,
                version_range: range,
                side: None,
            })
        })
        .collect()
}

fn quilt_provides(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(id) => Some(id.clone()),
                other => string_field(other, "id"),
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[derive(Debug, Deserialize)]
struct ModsToml {
    #[serde(rename = "modLoader", default)]
    mod_loader: Option<String>,
    #[serde(rename = "loaderVersion", default)]
    loader_version: Option<String>,
    #[serde(default)]
    mods: Vec<ModsTomlEntry>,
    #[serde(default)]
    dependencies: HashMap<String, Vec<ModsTomlDependency>>,
}

#[derive(Debug, Deserialize)]
struct ModsTomlEntry {
    #[serde(rename = "modId")]
    mod_id: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(rename = "displayName", default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    authors: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ModsTomlDependency {
    #[serde(rename = "modId")]
    mod_id: String,
    #[serde(default)]
    mandatory: Option<bool>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(rename = "versionRange", default)]
    version_range: Option<String>,
    #[serde(default)]
    side: Option<String>,
}

fn parse_mods_toml(bytes: &[u8], jar_name: &str, platform: Platform) -> Result<Vec<ModMetadata>> {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let parsed: ModsToml =
        toml::from_str(&raw).with_context(|| format!("failed to parse mods.toml in {jar_name}"))?;
    if parsed.mods.is_empty() {
        bail!("mods.toml in {jar_name} has no [[mods]]");
    }
    // 一份 mods.toml 可以声明多个 mod（AnvilLib 这种把二十来个模块写在一个文件里的），
    // 每个 [[mods]] 都要作为独立的可依赖 id 记下来。
    let mut out = Vec::with_capacity(parsed.mods.len());
    for entry in &parsed.mods {
        let id = entry.mod_id.clone();
        let name = entry.display_name.clone().unwrap_or_else(|| id.clone());
        let version = entry.version.clone().unwrap_or_else(|| "-".to_owned());
        let authors = entry
            .authors
            .as_deref()
            .map(|text| text.split(',').map(|part| part.trim().to_owned()).collect())
            .unwrap_or_default();

        let deps = parsed
            .dependencies
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&id))
            .map(|(_, deps)| deps.as_slice())
            .unwrap_or(&[]);
        let depends = deps
            .iter()
            .map(|dependency| Dependency {
                id: dependency.mod_id.clone(),
                // 有 type 就按 type 判，REQUIRED/没写算强制，OPTIONAL 之类不算。
                mandatory: dependency.mandatory.unwrap_or_else(|| {
                    dependency
                        .kind
                        .as_deref()
                        .is_none_or(|kind| kind.eq_ignore_ascii_case("required"))
                }),
                version_range: dependency.version_range.clone(),
                side: dependency.side.as_deref().map(|side| {
                    match side.to_ascii_lowercase().as_str() {
                        "client" => Side::ClientOnly,
                        "server" => Side::ServerOnly,
                        _ => Side::ClientOnly,
                    }
                }),
            })
            .collect();

        out.push(ModMetadata {
            platform,
            id,
            name,
            version,
            description: entry.description.clone(),
            authors,
            side: None,
            depends,
            breaks: Vec::new(),
            provides: Vec::new(),
            loader: parsed.mod_loader.clone(),
            loader_version_range: parsed.loader_version.clone(),
            raw: None,
        });
    }
    Ok(out)
}

fn parse_mcmod_info(bytes: &[u8], jar_name: &str) -> Result<ModMetadata> {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse mcmod.info in {jar_name}"))?;
    let item = match &value {
        Value::Array(items) => items.first().cloned().unwrap_or(Value::Null),
        Value::Object(_) => value
            .get("modList")
            .and_then(|list| list.get(0))
            .cloned()
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let id = string_field(&item, "modid")
        .with_context(|| format!("mcmod.info in {jar_name} has no modid"))?;
    let name = string_field(&item, "name").unwrap_or_else(|| id.clone());
    let version = string_field(&item, "version").unwrap_or_else(|| "-".to_owned());
    let side = if item.get("clientSideOnly").and_then(Value::as_bool) == Some(true) {
        Some(Side::ClientOnly)
    } else if item.get("serverSideOnly").and_then(Value::as_bool) == Some(true) {
        Some(Side::ServerOnly)
    } else {
        None
    };
    let mut authors = string_list(item.get("authorList"));
    if authors.is_empty() {
        authors = string_list(item.get("authors"));
    }
    let depends = item
        .get("dependencies")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|text| {
                    let (id, range) = match text.split_once('@') {
                        Some((id, range)) => (id.to_owned(), Some(range.to_owned())),
                        None => (text.to_owned(), None),
                    };
                    Dependency {
                        id,
                        mandatory: true,
                        version_range: range,
                        side: None,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(ModMetadata {
        platform: Platform::LegacyForge,
        id,
        name,
        version,
        description: string_field(&item, "description"),
        authors,
        side,
        depends,
        breaks: Vec::new(),
        provides: Vec::new(),
        loader: None,
        loader_version_range: None,
        raw: Some(raw),
    })
}

fn parse_manifest(text: &str, jar_name: &str) -> Option<ModMetadata> {
    let title = manifest_value(text, "Implementation-Title").unwrap_or_else(|| jar_name.to_owned());
    Some(ModMetadata {
        platform: Platform::LegacyForge,
        // MANIFEST 不是模组声明，只有标题/版本能参考；别用文件名冒充 mod id。
        id: String::new(),
        name: title,
        version: manifest_value(text, "Implementation-Version").unwrap_or_else(|| "-".to_owned()),
        description: None,
        authors: Vec::new(),
        side: None,
        depends: Vec::new(),
        breaks: Vec::new(),
        provides: Vec::new(),
        loader: None,
        loader_version_range: None,
        raw: None,
    })
}

fn manifest_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case(key) {
            Some(value.trim().to_owned())
        } else {
            None
        }
    })
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                other => string_field(other, "name"),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn object_dependencies(value: Option<&Value>) -> Vec<Dependency> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    map.iter()
        .map(|(id, range)| Dependency {
            id: id.clone(),
            mandatory: true,
            version_range: match range {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                Value::Array(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .next()
                    .map(str::to_owned),
                _ => None,
            },
            side: None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 版本范围
// ---------------------------------------------------------------------------
