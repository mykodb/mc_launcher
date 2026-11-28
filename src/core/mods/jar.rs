use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use super::descriptor::{index_entries, scan_archive};

/// 只读一个 jar 的元数据（名字 + 版本），给「先出列表、再逐个补全」的界面用。
///
/// 打不开、没有元数据、zip 坏了都返回 `None`，调用方可以原样显示文件名。
/// 列表要用的 jar 信息；一次打开就能全拿到。
#[derive(Debug, Default, Clone)]
pub struct JarInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub chinese: Option<String>,
    pub icon: Option<Vec<u8>>,
}

/// 一次打开 jar，把 id / 名称 / 版本 / 中文名 / 图标一起读出来。
///
/// 这几样原来各开一次 `ZipArchive`、各建一份 entry 索引；一个上百 mod 的实例
/// 首次进列表要多解压两遍目录，现在共用同一份索引。
pub fn inspect(path: &Path, want_icon: bool) -> JarInfo {
    let mut info = JarInfo::default();
    let Some(file_name) = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return info;
    };
    let Ok(file) = File::open(path) else {
        return info;
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return info;
    };
    let index = index_entries(&mut archive);
    let scan = scan_archive(&mut archive, &index, &file_name);
    if let Some(first) = scan.metadata.first() {
        info.id = first.id.clone();
        info.name = first.name.clone();
        info.version = first.version.clone();
        info.chinese = chinese_in(&mut archive, &index, &info.id);
    }
    if want_icon {
        info.icon = icon_in(&mut archive, &index, &info.id);
    }
    info
}

/// 只读元数据（旧接口，保留给 CLIs 用）。
pub fn metadata_of(path: &Path) -> Option<(String, String, String)> {
    let info = inspect(path, false);
    if info.id.is_empty() && info.name.is_empty() {
        return None;
    }
    Some((info.id, info.name, info.version))
}

/// 从 jar 里的 `zh_cn.json` 找这个模组的中文名（`modmenu.nameTranslation.<id>` 等键）。
///
/// 只有模组自带中文语言文件时才拿得到；拿不到返回 `None`，由调用方回退英文名。
pub fn chinese_name(path: &Path, id: &str) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let index = index_entries(&mut archive);
    chinese_in(&mut archive, &index, id)
}

/// 在一份已经建好的 jar 索引里找中文名。
fn chinese_in<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: &HashMap<String, usize>,
    id: &str,
) -> Option<String> {
    const KEYS: [&str; 4] = ["modmenu.nameTranslation.", "mod.", "", "itemGroup."];
    let wanted: Vec<String> = KEYS
        .iter()
        .map(|key| match *key {
            "mod." => format!("mod.{id}.name"),
            "" => format!("{id}.name"),
            prefix => format!("{prefix}{id}"),
        })
        .collect();
    // 先只读模组自己命名空间下的那一份，模组包里通常有几十份 lang，全读会拖慢好几秒。
    let own = format!("assets/{id}/lang/zh_cn.json").to_ascii_lowercase();
    if let Some(&i) = index.get(&own)
        && let Some(found) =
            read_index_text(archive, i).and_then(|text| pick_chinese(&text, &wanted))
    {
        return Some(found);
    }
    let mut candidates: Vec<(String, usize)> = index
        .iter()
        .filter(|(name, _)| name.ends_with("/lang/zh_cn.json") && **name != own)
        .map(|(name, i)| (name.clone(), *i))
        .collect();
    candidates.sort();
    for (_, i) in candidates.into_iter().take(3) {
        if let Some(found) =
            read_index_text(archive, i).and_then(|text| pick_chinese(&text, &wanted))
        {
            return Some(found);
        }
    }
    None
}

fn read_index_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
) -> Option<String> {
    let mut entry = archive.by_index(index).ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut entry, &mut text).ok()?;
    Some(text)
}

fn pick_chinese(text: &str, keys: &[String]) -> Option<String> {
    let map: std::collections::HashMap<String, String> = serde_json::from_str(text).ok()?;
    for key in keys {
        if let Some(value) = map.get(key) {
            return Some(value.clone());
        }
    }
    None
}

/// 从 jar 里取一张图标（`icon.png` / `logo.png` / `pack.png` 等常见位置）。
///
/// 这是上游查不到时的兜底：很多模组会把图标直接打包在 jar 根目录。
pub fn icon_bytes(path: &Path, id: &str) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let index = index_entries(&mut archive);
    icon_in(&mut archive, &index, id)
}

/// 在一份已经建好的 jar 索引里找图标。
fn icon_in<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: &HashMap<String, usize>,
    id: &str,
) -> Option<Vec<u8>> {
    // 常见位置按固定顺序先试，命中率最高。
    let mut candidates: Vec<usize> = [
        "icon.png".to_owned(),
        "logo.png".to_owned(),
        "pack.png".to_owned(),
        format!("assets/{id}/icon.png"),
        format!("assets/{id}/logo.png"),
    ]
    .iter()
    .filter_map(|name| index.get(&name.to_ascii_lowercase()).copied())
    .collect();
    // 根目录下的小图也可能就是图标，但 textures 里的是贴图，跳过。
    for (name, i) in index {
        if !name.ends_with(".png") || name.contains("/textures/") || name.contains("/models/") {
            continue;
        }
        candidates.push(*i);
    }
    for i in candidates {
        if let Some(bytes) = read_index_bytes(archive, i) {
            return Some(bytes);
        }
    }
    None
}

/// 按索引读一个 entry 的字节；图标一般不大，超过 1 MB 的当作不是图标。
fn read_index_bytes<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
) -> Option<Vec<u8>> {
    let mut entry = archive.by_index(index).ok()?;
    if entry.size() > 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    std::io::Read::read_to_end(&mut entry, &mut bytes).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(bytes)
}
