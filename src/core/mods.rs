//! `mods/` 目录扫描：读 jar 里的元数据，打标签，给出可读的观察结果。
//!
//! 这个模块只做「事实采集 + 属性标注」，不下「能不能启动」的结论：
//! 同一份元数据里 id 重复、强制依赖确实缺失这种加载器自己会拒绝的情况才记成错误，
//! 其余一律是提示或注意。启动器不会因为这里的扫描结果拒绝启动。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::core::config::Paths;
use crate::core::instance::LoaderKind;

/// 被禁用的 mod 文件后缀（`foo.jar` ↔ `foo.jar.disabled`）。
pub const DISABLED_SUFFIX: &str = ".disabled";

/// 一个 jar 声明自己支持哪个加载器。渲染成标签展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Platform {
    Fabric,
    Quilt,
    Forge,
    NeoForge,
    LegacyForge,
}

impl Platform {
    pub fn label(self) -> &'static str {
        match self {
            Platform::Fabric => "Fabric",
            Platform::Quilt => "Quilt",
            Platform::Forge => "Forge",
            Platform::NeoForge => "NeoForge",
            Platform::LegacyForge => "LegacyForge",
        }
    }
}

/// mod 声明需要哪一侧的代码。只记录「声明」，不推断：
/// Fabric 的 `environment`、1.12.2 `mcmod.info` 的 `clientSideOnly`/`serverSideOnly`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    ClientOnly,
    ServerOnly,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::ClientOnly => "Client only (declared)",
            Side::ServerOnly => "Server only (declared)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModFile {
    /// 文件名（含 `.jar` 或 `.jar.disabled`）。
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModTag {
    Platform(Platform),
    Disabled,
    Coremod,
    Nested,
    ClientOnly,
    ServerOnly,
    /// 启发式推断出来的侧别（不是元数据里声明的），见 [`SideInferer`]。
    InferredSide(Side),
    Unknown,
}

impl ModTag {
    pub fn label(&self) -> String {
        match self {
            ModTag::Platform(platform) => platform.label().to_owned(),
            ModTag::Disabled => "Disabled".to_owned(),
            ModTag::Coremod => "Coremod".to_owned(),
            ModTag::Nested => "Nested".to_owned(),
            ModTag::ClientOnly => Side::ClientOnly.label().to_owned(),
            ModTag::ServerOnly => Side::ServerOnly.label().to_owned(),
            ModTag::InferredSide(side) => format!(
                "{} (inferred)",
                match side {
                    Side::ClientOnly => "Client only",
                    Side::ServerOnly => "Server only",
                }
            ),
            ModTag::Unknown => "Unknown".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub id: String,
    pub mandatory: bool,
    pub version_range: Option<String>,
    pub side: Option<Side>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModMetadata {
    pub platform: Platform,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub authors: Vec<String>,
    pub side: Option<Side>,
    pub depends: Vec<Dependency>,
    pub breaks: Vec<Dependency>,
    pub provides: Vec<String>,
    pub loader: Option<String>,
    pub loader_version_range: Option<String>,
    /// 元数据文件的原始文本，排查别人做的奇怪 jar 时用。
    pub raw: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Info => "Info",
            Level::Warn => "Warning",
            Level::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub level: Level,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ModEntry {
    pub file: ModFile,
    pub tags: Vec<ModTag>,
    pub metadata: Vec<ModMetadata>,
    /// 这个 jar 里内嵌的 mod（Fabric jar-in-jar、NeoForge JarJar）。
    pub nested: Vec<ModMetadata>,
    pub notes: Vec<Note>,
}

impl ModEntry {
    /// 按加载器自己的读取规则挑出会被加载的那份元数据。
    pub fn selected(&self, loader: LoaderKind) -> Option<&ModMetadata> {
        let prefer = |platform: Platform| self.metadata.iter().find(|m| m.platform == platform);
        match loader {
            LoaderKind::Fabric => prefer(Platform::Fabric),
            LoaderKind::Quilt => prefer(Platform::Quilt).or_else(|| prefer(Platform::Fabric)),
            LoaderKind::Forge => prefer(Platform::Forge).or_else(|| prefer(Platform::LegacyForge)),
            LoaderKind::NeoForge => prefer(Platform::NeoForge).or_else(|| prefer(Platform::Forge)),
            LoaderKind::None => None,
        }
    }

    pub fn display_id(&self) -> &str {
        self.metadata
            .first()
            .map(|meta| meta.id.as_str())
            .unwrap_or_else(|| self.file.name.as_str())
    }

    pub fn display_name(&self) -> &str {
        self.metadata
            .first()
            .map(|meta| meta.name.as_str())
            .unwrap_or_else(|| self.file.name.as_str())
    }

    pub fn display_version(&self) -> &str {
        self.metadata
            .first()
            .map(|meta| meta.version.as_str())
            .unwrap_or("-")
    }
}

/// 侧别推断的扩展点。
///
/// 默认实现什么都不推断，只认元数据里声明的事实。以后做内置服务器、
/// 想按字节码/入口点猜「只装客户端还是只装服务端」时，实现这个 trait
/// 传给 [`scan_with`] 就行，扫描器的数据模型和 CLI 都不用改。
pub trait SideInferer {
    /// 返回推断出的侧别；`None` 表示不判断（保持未知）。
    ///
    /// `jar` 是 mod 文件路径，`metadata` 是这个 jar 已解析出的全部元数据
    /// （可能有多套）。需要看字节码的实现可以自己再打开文件。
    fn infer(&self, jar: &Path, metadata: &[ModMetadata]) -> Option<Side>;
}

/// 默认的侧别推断实现：不推断。
pub struct NoInference;

impl SideInferer for NoInference {
    fn infer(&self, _jar: &Path, _metadata: &[ModMetadata]) -> Option<Side> {
        None
    }
}

/// 扫描时要知道的实例信息。
#[derive(Debug, Clone)]
pub struct Target {
    pub minecraft: String,
    pub loader: LoaderKind,
    pub loader_version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ModsReport {
    pub instance: String,
    pub target: Target,
    pub entries: Vec<ModEntry>,
    pub notes: Vec<Note>,
    /// 已提供的 mod id（含系统 id、`provides`、内嵌 jar）；依赖检查用。
    pub provided: BTreeSet<String>,
}

impl ModsReport {
    pub fn enabled_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.file.enabled)
            .count()
    }

    pub fn disabled_count(&self) -> usize {
        self.entries.len() - self.enabled_count()
    }

    pub fn nested_count(&self) -> usize {
        self.entries.iter().map(|entry| entry.nested.len()).sum()
    }

    pub fn error_count(&self) -> usize {
        self.count_notes(Level::Error)
    }

    pub fn count_notes(&self, level: Level) -> usize {
        self.notes.iter().filter(|note| note.level == level).count()
    }
}

/// 加载器或游戏自带的 id，不在 `mods/` 里但一定存在。
const SYSTEM_IDS: &[&str] = &[
    "minecraft",
    "java",
    "forge",
    "neoforge",
    "fml",
    "fabric",
    "fabricloader",
    "fabric-loader",
    "quilt",
    "quilt_loader",
    "quilt-loader",
    "modlauncher",
    "securejarhandler",
];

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

/// 扫描实例的 `mods/` 目录（不做任何侧别推断）。
pub fn scan(paths: &Paths, instance_name: &str, dir: &Path, target: Target) -> Result<ModsReport> {
    scan_with(paths, instance_name, dir, target, &NoInference)
}

/// 扫描实例的 `mods/` 目录，允许传入自定义的侧别推断器。
pub fn scan_with(
    paths: &Paths,
    instance_name: &str,
    dir: &Path,
    target: Target,
    inferer: &dyn SideInferer,
) -> Result<ModsReport> {
    let _ = paths;
    let mods_dir = dir.join("mods");
    let mut report = ModsReport {
        instance: instance_name.to_owned(),
        target: target.clone(),
        entries: Vec::new(),
        notes: Vec::new(),
        provided: BTreeSet::new(),
    };
    for id in system_ids(&target) {
        report.provided.insert(id.to_owned());
    }

    if !mods_dir.is_dir() {
        report.notes.push(Note {
            level: Level::Info,
            message: format!("instance has no mods directory: {}", mods_dir.display()),
        });
        return Ok(report);
    }

    let mut files: Vec<PathBuf> = std::fs::read_dir(&mods_dir)
        .with_context(|| format!("failed to read mods directory: {}", mods_dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_mod_file(path))
        .collect();
    files.sort_by_key(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    });

    for path in files {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let enabled = !name.ends_with(DISABLED_SUFFIX);
        let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        let file = ModFile {
            name: name.clone(),
            path: path.clone(),
            enabled,
            size,
        };

        let scan_result = File::open(&path)
            .map_err(|error| error.to_string())
            .and_then(|file| read_jar(file, &name).map_err(|error| format!("{error:#}")));

        let mut entry = match scan_result {
            Ok(jar) => {
                let mut tags = Vec::new();
                for platform in platforms(&jar.metadata) {
                    tags.push(ModTag::Platform(platform));
                }
                if !enabled {
                    tags.push(ModTag::Disabled);
                }
                if jar.coremod {
                    tags.push(ModTag::Coremod);
                }
                if jar.metadata.is_empty() {
                    tags.push(ModTag::Unknown);
                }
                let mut notes = Vec::new();
                if jar.metadata.is_empty() {
                    notes.push(Note {
                        level: Level::Info,
                        message: "no mod metadata found; falling back to file name".to_owned(),
                    });
                }
                ModEntry {
                    file,
                    tags,
                    metadata: jar.metadata,
                    nested: jar.nested,
                    notes,
                }
            }
            Err(error) => {
                let mut tags = Vec::new();
                if !enabled {
                    tags.push(ModTag::Disabled);
                }
                tags.push(ModTag::Unknown);
                ModEntry {
                    file,
                    tags,
                    metadata: Vec::new(),
                    nested: Vec::new(),
                    notes: vec![Note {
                        level: Level::Warn,
                        message: format!("failed to open jar: {error}"),
                    }],
                }
            }
        };

        // 声明的侧别做成标签。
        let sides: BTreeSet<Side> = entry.metadata.iter().filter_map(|meta| meta.side).collect();
        let has_declared_side = !sides.is_empty();
        for side in sides {
            entry.tags.push(match side {
                Side::ClientOnly => ModTag::ClientOnly,
                Side::ServerOnly => ModTag::ServerOnly,
            });
        }
        // 预留给以后的内置服务器：没声明侧别时才让推断器补充，且标签要标明来源。
        if !has_declared_side
            && !entry.metadata.is_empty()
            && let Some(side) = inferer.infer(&entry.file.path, &entry.metadata)
        {
            entry.tags.push(ModTag::InferredSide(side));
        }

        // 把「已提供」的 id 记下来：一个 jar 声明了多少个 mod 就算多少个（AnvilLib 那种多模块库），
        // 再算上内嵌 mod。
        for metadata in &entry.metadata {
            report.provided.insert(metadata.id.clone());
            for id in &metadata.provides {
                report.provided.insert(id.clone());
            }
        }
        for nested in &entry.nested {
            report.provided.insert(nested.id.clone());
            for id in &nested.provides {
                report.provided.insert(id.clone());
            }
        }

        report.entries.push(entry);
    }

    // 检查阶段：只拿「实例加载器会读到的那份元数据」来判。
    let mut id_owners: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, entry) in report.entries.iter().enumerate() {
        if !entry.file.enabled {
            continue;
        }
        // 一个 jar 可能在多个平台元数据里声明同一个 id，先按 jar 去重，避免自己跟自己重复。
        let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for metadata in &entry.metadata {
            ids.insert(metadata.id.to_ascii_lowercase());
        }
        for id in ids {
            id_owners.entry(id).or_default().push(index);
        }
    }
    for (id, owners) in &id_owners {
        if owners.len() > 1 {
            let files: Vec<&str> = owners
                .iter()
                .map(|index| report.entries[*index].file.name.as_str())
                .collect();
            let message = format!("duplicate mod id `{id}`: {}", files.join(", "));
            for index in owners {
                report.entries[*index].notes.push(Note {
                    level: Level::Error,
                    message: message.clone(),
                });
            }
        }
    }

    // 版本表：同一个 id 可能被多个 jar 以不同版本提供（各个库自己 JarJar 了不同版本的 API），
    // 只要有一个满足版本范围就算满足，所以每个 id 记一组版本。
    let mut versions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    push_version(&mut versions, "minecraft", &target.minecraft);
    if let Some(version) = &target.loader_version {
        for id in loader_ids(target.loader) {
            push_version(&mut versions, id, version);
        }
    }
    for entry in &report.entries {
        for metadata in &entry.metadata {
            push_version(&mut versions, &metadata.id, &metadata.version);
        }
        for nested in &entry.nested {
            push_version(&mut versions, &nested.id, &nested.version);
        }
    }

    for entry in &mut report.entries {
        if !entry.file.enabled {
            continue;
        }
        // 一份 jar 里可能声明多个 mod（AnvilLib 那种多模块库），每个 [[mods]] 的依赖都要查；
        // 多平台 jar 只查实例加载器能读到的平台。
        let platforms = metadata_platforms(target.loader);
        let mut active: Vec<ModMetadata> = entry
            .metadata
            .iter()
            .filter(|metadata| platforms.contains(&metadata.platform))
            .cloned()
            .collect();
        if active.is_empty()
            && let Some(selected) = entry.selected(target.loader).cloned()
        {
            active.push(selected);
        }
        for metadata in &active {
            for dependency in &metadata.depends {
                check_dependency(entry, dependency, &report.provided, &versions);
            }
            for broken in &metadata.breaks {
                if !report.provided.contains(&broken.id) {
                    continue;
                }
                let hit = match &broken.version_range {
                    Some(range) if !is_placeholder(range) && has_version_restriction(range) => {
                        versions.get(&broken.id).is_none_or(|available| {
                            available.iter().any(|version| {
                                is_placeholder(version)
                                    || version_satisfies(range, version) != Some(false)
                            })
                        })
                    }
                    _ => true,
                };
                if hit {
                    entry.notes.push(Note {
                        level: Level::Warn,
                        message: format!(
                            "declared conflict with `{}`{}",
                            broken.id,
                            broken
                                .version_range
                                .as_ref()
                                .map(|range| format!(" (requires {range})"))
                                .unwrap_or_default()
                        ),
                    });
                }
            }
        }
        // 同一条依赖在多个 [[mods]] 里重复声明时会重复出提示，去重后再给界面。
        let mut unique: Vec<Note> = Vec::with_capacity(entry.notes.len());
        for note in entry.notes.drain(..) {
            if !unique
                .iter()
                .any(|kept| kept.level == note.level && kept.message == note.message)
            {
                unique.push(note);
            }
        }
        entry.notes = unique;
    }

    // 错误、注意往报告顶层汇总一份，方便 `mods check` 直接打印。
    let mut top: Vec<Note> = Vec::new();
    for entry in &report.entries {
        for note in &entry.notes {
            let text = format!("{}: {}", entry.file.name, note.message);
            top.push(Note {
                level: note.level,
                message: text,
            });
        }
    }
    for note in report.notes.clone() {
        top.push(note);
    }
    report.notes = top;

    Ok(report)
}

/// 实例加载器能从哪些平台的元数据里读 mod。
fn metadata_platforms(loader: LoaderKind) -> &'static [Platform] {
    match loader {
        LoaderKind::Fabric => &[Platform::Fabric],
        LoaderKind::Quilt => &[Platform::Quilt, Platform::Fabric],
        LoaderKind::Forge => &[Platform::Forge, Platform::LegacyForge],
        LoaderKind::NeoForge => &[Platform::NeoForge, Platform::Forge],
        LoaderKind::None => &[],
    }
}

/// 同一个 mod id 可能有多个提供者，各自版本不同。
fn push_version(versions: &mut BTreeMap<String, Vec<String>>, id: &str, version: &str) {
    let slot = versions.entry(id.to_owned()).or_default();
    if !slot.iter().any(|known| known == version) {
        slot.push(version.to_owned());
    }
}

/// Maven 版本范围有没有真正的区间约束；裸版本号（`1.0`、`26.1.10-beta`）只是推荐版本。
fn has_version_restriction(spec: &str) -> bool {
    matches!(spec.trim_start().chars().next(), Some('[' | '(' | '{'))
}

/// Forge 元数据里的 `${file.jarVersion}` 之类占位符，静态扫描解不出来。
fn is_placeholder(text: &str) -> bool {
    text.contains("${")
}

fn check_dependency(
    entry: &mut ModEntry,
    dependency: &Dependency,
    provided: &BTreeSet<String>,
    versions: &BTreeMap<String, Vec<String>>,
) {
    if provided.contains(&dependency.id) {
        if let (Some(range), Some(available)) =
            (&dependency.version_range, versions.get(&dependency.id))
        {
            // Forge 系的 `${file.jarVersion}` 这类占位符要等游戏加载时才展开，
            // 静态扫描解不出来，记一条提示，不当作版本冲突。
            if is_placeholder(range) || available.iter().any(|version| is_placeholder(version)) {
                entry.notes.push(Note {
                    level: Level::Info,
                    message: format!(
                        "cannot verify version of `{}` (provider reports {})",
                        dependency.id,
                        available.join(", ")
                    ),
                });
            } else if !has_version_restriction(range) {
                // 裸版本号（如 `26.1.10-beta`）在 Maven/NeoForge 里只是「推荐版本」，
                // 不限制实际版本；mod 作者常拿它写「我测试用的版本」，别当精确匹配报错。
            } else {
                let mut satisfied = false;
                let mut unknown = false;
                for version in available {
                    match version_satisfies(range, version) {
                        Some(true) => {
                            satisfied = true;
                            break;
                        }
                        Some(false) => {}
                        None => unknown = true,
                    }
                }
                if !satisfied {
                    if unknown {
                        entry.notes.push(Note {
                            level: Level::Info,
                            message: format!(
                                "cannot verify version of `{}` (provider reports {})",
                                dependency.id,
                                available.join(", ")
                            ),
                        });
                    } else {
                        entry.notes.push(Note {
                            level: if dependency.mandatory {
                                Level::Error
                            } else {
                                Level::Warn
                            },
                            message: format!(
                                "dependency `{}` requires {range}, found {}",
                                dependency.id,
                                available.join(", ")
                            ),
                        });
                    }
                }
            }
        }
        return;
    }

    if dependency.mandatory {
        entry.notes.push(Note {
            level: Level::Error,
            message: format!(
                "missing mandatory dependency `{}`{}",
                dependency.id,
                dependency
                    .version_range
                    .as_ref()
                    .map(|range| format!(" (requires {range})"))
                    .unwrap_or_default()
            ),
        });
    } else {
        entry.notes.push(Note {
            level: Level::Info,
            message: format!("optional dependency `{}` is not installed", dependency.id),
        });
    }
}

fn system_ids(target: &Target) -> Vec<&'static str> {
    let mut ids = SYSTEM_IDS.to_vec();
    ids.extend(loader_ids(target.loader));
    ids
}

fn loader_ids(loader: LoaderKind) -> &'static [&'static str] {
    match loader {
        LoaderKind::Fabric => &["fabric-loader", "fabricloader", "fabric"],
        LoaderKind::Quilt => &["quilt_loader", "quilt-loader", "quilt"],
        LoaderKind::NeoForge => &["neoforge", "fml"],
        LoaderKind::Forge => &["forge", "fml"],
        LoaderKind::None => &[],
    }
}

pub fn is_mod_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".jar.disabled") && name.len() > ".jar.disabled".len() {
        return true;
    }
    name.ends_with(".jar") && name.len() > ".jar".len()
}

/// 启用/禁用：`foo.jar` ↔ `foo.jar.disabled`。
pub fn set_enabled(path: &Path, enabled: bool) -> Result<PathBuf> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .with_context(|| format!("not a file: {}", path.display()))?;
    let (target_name, target_enabled) = if enabled {
        let stripped = name
            .strip_suffix(DISABLED_SUFFIX)
            .with_context(|| format!("{name} is not disabled; nothing to enable"))?;
        (stripped.to_owned(), true)
    } else {
        if name.ends_with(DISABLED_SUFFIX) {
            bail!("{name} is already disabled");
        }
        (format!("{name}{DISABLED_SUFFIX}"), false)
    };
    let target = path.with_file_name(target_name);
    if target.exists() {
        // 目录里同时存在 foo.jar 和 foo.jar.disabled 时，改名目标已被占用。
        // 之前反复启用/禁用失败就会留下这种副本；内容一致就直接清掉多余那份。
        let same_size = std::fs::metadata(&target)
            .ok()
            .zip(std::fs::metadata(path).ok())
            .is_some_and(|(a, b)| a.len() == b.len());
        if !same_size {
            bail!(
                "同名文件已存在且内容不同，请手动处理：{}",
                target.display()
            );
        }
        std::fs::remove_file(&target).with_context(|| {
            format!("failed to remove duplicate {}", target.display())
        })?;
    }
    std::fs::rename(path, &target).with_context(|| {
        format!(
            "failed to rename {} -> {}",
            path.display(),
            target.display()
        )
    })?;
    let _ = target_enabled;
    Ok(target)
}

/// 批量操作的结果：成功几项 + 失败的文件和原因。
#[derive(Debug, Default)]
pub struct BatchOutcome {
    /// 成功（含本来就已是目标状态的幂等项）。
    pub done: usize,
    /// `(文件名, 原因)`；失败项不中断后面的操作。
    pub failed: Vec<(String, String)>,
}

/// 按文件名找实际文件：批量操作拿到的是完整文件名（含 `.disabled`）。
pub fn resolve_mod_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = dir.join(name);
    path.is_file().then_some(path)
}

/// 按文件名批量启用/禁用；已经是目标状态的算成功，不报错。
pub fn set_enabled_many(dir: &Path, names: &[String], enabled: bool) -> BatchOutcome {
    let mut outcome = BatchOutcome::default();
    for name in names {
        let Some(path) = resolve_mod_file(dir, name) else {
            outcome.failed.push((name.clone(), "文件不存在".to_owned()));
            continue;
        };
        let currently_enabled = !name.ends_with(DISABLED_SUFFIX);
        if currently_enabled == enabled {
            outcome.done += 1;
            continue;
        }
        match set_enabled(&path, enabled) {
            Ok(_) => outcome.done += 1,
            Err(err) => outcome.failed.push((name.clone(), format!("{err:#}"))),
        }
    }
    outcome
}

/// 按文件名批量删除；单项失败不影响其他项。
pub fn remove_many(dir: &Path, names: &[String]) -> BatchOutcome {
    let mut outcome = BatchOutcome::default();
    for name in names {
        let Some(path) = resolve_mod_file(dir, name) else {
            outcome.failed.push((name.clone(), "文件不存在".to_owned()));
            continue;
        };
        match std::fs::remove_file(&path) {
            Ok(()) => outcome.done += 1,
            Err(err) => outcome.failed.push((name.clone(), err.to_string())),
        }
    }
    outcome
}

/// 拆分文件名，返回 `(不含后缀的主体, 后缀)`；`.disabled` 算后缀的一部分。
fn split_name(name: &str) -> (String, String) {
    if let Some(inner) = name.strip_suffix(DISABLED_SUFFIX)
        && let Some((stem, ext)) = inner.rsplit_once('.')
    {
        return (
            stem.to_owned(),
            format!(".{ext}{DISABLED_SUFFIX}"),
        );
    }
    if let Some((stem, ext)) = name.rsplit_once('.') {
        return (stem.to_owned(), format!(".{ext}"));
    }
    (name.to_owned(), String::new())
}

/// 把一个外部文件复制进 `mods/`；重名时依次加 ` (2)`、` (3)`……
pub fn install_file(source: &Path, dir: &Path) -> Result<PathBuf> {
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .with_context(|| format!("not a file: {}", source.display()))?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create mods directory: {}", dir.display()))?;
    let (stem, ext) = split_name(&name);
    let mut target = dir.join(&name);
    let mut suffix = 2;
    while target.exists() {
        target = dir.join(format!("{stem} ({suffix}){ext}"));
        suffix += 1;
    }
    std::fs::copy(source, &target).with_context(|| {
        format!(
            "failed to copy {} -> {}",
            source.display(),
            target.display()
        )
    })?;
    Ok(target)
}

// ---------------------------------------------------------------------------
// jar 解析
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct JarScan {
    metadata: Vec<ModMetadata>,
    nested: Vec<ModMetadata>,
    coremod: bool,
}

fn read_jar<R: Read + Seek>(reader: R, jar_name: &str) -> Result<JarScan> {
    let mut zip =
        zip::ZipArchive::new(reader).with_context(|| format!("failed to open jar: {jar_name}"))?;
    let index = index_entries(&mut zip);
    Ok(scan_archive(&mut zip, &index, jar_name))
}

/// 一次性把小写 entry 名映射到 zip 下标；同一份索引给元数据、中文名、图标复用。
fn index_entries<R: Read + Seek>(zip: &mut zip::ZipArchive<R>) -> HashMap<String, usize> {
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

fn scan_archive<R: Read + Seek>(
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

fn platforms(metadata: &[ModMetadata]) -> BTreeSet<Platform> {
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
        let depends =
            deps.iter()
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
        id: jar_name
            .trim_end_matches(".jar")
            .trim_end_matches(DISABLED_SUFFIX)
            .to_owned(),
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

/// 判断 `version` 是否满足 `range`。返回 `None` 表示这个写法不认识，无法判断。
///
/// 支持 Maven 区间（`[1.20,1.21)`、`[1.12.2]`、`[1.20,)`）和比较表达式
/// （`>=1.20.1 <1.21`、`~1.20`），以及 `*` 和裸版本号。
pub fn version_satisfies(range: &str, version: &str) -> Option<bool> {
    let range = range.trim();
    if range.is_empty() || range == "*" {
        return Some(true);
    }
    if range.starts_with('[') || range.starts_with('(') {
        // Maven 的并集写法 `[46,47.1.3],[47.1.43,)`：任一段满足就算满足。
        let parts = split_union_ranges(range)?;
        let mut unknown = false;
        for part in parts {
            match maven_range(part, version) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => unknown = true,
            }
        }
        return if unknown { None } else { Some(false) };
    }
    if range
        .chars()
        .any(|ch| matches!(ch, '>' | '<' | '=' | '~' | '^'))
    {
        return comparator_range(range, version);
    }
    // 裸版本号：`1.12.2` 当精确，`1.12` 当前缀。带别的字符就当不认识。
    let wanted = normalize_version(range);
    if !wanted
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '+'))
    {
        return None;
    }
    let actual = normalize_version(version);
    if actual == wanted {
        return Some(true);
    }
    Some(actual.starts_with(&(wanted.clone() + ".")))
}

fn maven_range(range: &str, version: &str) -> Option<bool> {
    let lower_inclusive = range.starts_with('[');
    let upper_inclusive = range.ends_with(']');
    let inner = range
        .trim_start_matches(['[', '('])
        .trim_end_matches([']', ')']);
    let fields: Vec<&str> = inner.split(',').map(str::trim).collect();
    match fields.as_slice() {
        // `[1.12.2]` 这种单值当精确匹配（1.0 与 1.0.0 视为同一个版本）。
        [single] if !single.is_empty() => Some(
            compare_versions(
                &normalize_version(version),
                &normalize_version(single),
            ) == std::cmp::Ordering::Equal,
        ),
        // 正常的 `[a,b)` / `(,b]` / `[a,)`。
        [lower, upper] => {
            let actual = normalize_version(version);
            if !lower.is_empty() {
                let cmp = compare_versions(&actual, &normalize_version(lower));
                if cmp == std::cmp::Ordering::Less
                    || (cmp == std::cmp::Ordering::Equal && !lower_inclusive)
                {
                    return Some(false);
                }
            }
            if !upper.is_empty() {
                let cmp = compare_versions(&actual, &normalize_version(upper));
                if cmp == std::cmp::Ordering::Greater
                    || (cmp == std::cmp::Ordering::Equal && !upper_inclusive)
                {
                    return Some(false);
                }
            }
            Some(true)
        }
        // `[1.20,1.20.1,1.20.2]` 这种作者手写坏了的区间：判断不了，别当错误。
        _ => None,
    }
}

/// 把 Maven 的并集写法按顶层逗号拆成若干段。
fn split_union_ranges(range: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in range.char_indices() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                if index == start {
                    return None;
                }
                parts.push(range[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let last = range[start..].trim();
    if last.is_empty() {
        return None;
    }
    parts.push(last);
    Some(parts)
}

fn comparator_range(range: &str, version: &str) -> Option<bool> {
    let actual = normalize_version(version);
    let mut matched_any = false;
    for token in range.split_whitespace() {
        let (operator, value) = split_operator(token)?;
        let wanted = normalize_version(value);
        let ordering = compare_versions(&actual, &wanted);
        let ok = match operator {
            ">=" => ordering != std::cmp::Ordering::Less,
            ">" => ordering == std::cmp::Ordering::Greater,
            "<=" => ordering != std::cmp::Ordering::Greater,
            "<" => ordering == std::cmp::Ordering::Less,
            "=" | "" => ordering == std::cmp::Ordering::Equal,
            "~" => ordering != std::cmp::Ordering::Less && actual.starts_with(&wanted),
            _ => return None,
        };
        matched_any = true;
        if !ok {
            return Some(false);
        }
    }
    if matched_any { Some(true) } else { None }
}

fn split_operator(token: &str) -> Option<(&str, &str)> {
    for operator in [">=", "<=", "~", "^", ">", "<", "="] {
        if let Some(rest) = token.strip_prefix(operator) {
            return Some((operator, rest.trim()));
        }
    }
    if token.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        return Some(("=", token));
    }
    None
}

fn normalize_version(version: &str) -> String {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    version.to_ascii_lowercase()
}

/// 比较两个版本号，按 Maven 的顺序：数字段按数值比，数字大于任何限定词，
/// 限定词按 alpha < beta < milestone < rc < snapshot < release < sp 排。
fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let lhs = version_segments(left);
    let rhs = version_segments(right);
    let len = lhs.len().max(rhs.len());
    for index in 0..len {
        let ordering = match (lhs.get(index), rhs.get(index)) {
            (None, None) => Ordering::Equal,
            (Some(a), Some(b)) => compare_segments(a, b),
            // 一方先结束：剩下的段按「相对 release」比较，1.0 == 1.0.0，1.0-beta < 1.0。
            (Some(a), None) => compare_rest(a),
            (None, Some(b)) => compare_rest(b).reverse(),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_segments(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        // 数字段比限定词段新：26.1.2 > 26.1-alpha。
        (Ok(_), Err(_)) => Ordering::Greater,
        (Err(_), Ok(_)) => Ordering::Less,
        (Err(_), Err(_)) => qualifier_rank(left)
            .cmp(&qualifier_rank(right))
            .then_with(|| left.cmp(right)),
    }
}

fn compare_rest(segment: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match segment.parse::<u64>() {
        Ok(0) => Ordering::Equal,
        Ok(_) => Ordering::Greater,
        Err(_) => {
            if qualifier_rank(segment) < 6 {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
    }
}

fn qualifier_rank(qualifier: &str) -> u8 {
    match qualifier {
        "alpha" | "a" => 1,
        "beta" | "b" => 2,
        "milestone" | "m" => 3,
        "rc" | "cr" => 4,
        "snapshot" => 5,
        "ga" | "final" | "release" => 6,
        "sp" => 7,
        // 未知限定词排在 snapshot 和 release 之间。
        _ => 5,
    }
}

fn version_segments(version: &str) -> Vec<String> {
    version
        .split(['.', '-', '+', '_'])
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_home(tag: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mc_launcher_mods_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_jar(path: &Path, files: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, bytes) in files {
            zip.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn fabric_json(id: &str, environment: &str, depends: &[(&str, &str)]) -> Vec<u8> {
        let depends: serde_json::Map<String, Value> = depends
            .iter()
            .map(|(id, range)| ((*id).to_owned(), Value::String((*range).to_owned())))
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "id": id,
            "name": format!("{id} mod"),
            "version": "1.2.3",
            "environment": environment,
            "depends": depends,
        }))
        .unwrap()
    }

    fn scan_dir(dir: &Path, target: Target) -> ModsReport {
        let paths = crate::core::config::Paths::resolve_with(Some(dir)).unwrap();
        scan(&paths, "test-instance", dir, target).unwrap()
    }

    fn fabric_target() -> Target {
        Target {
            minecraft: "26.3".to_owned(),
            loader: LoaderKind::Fabric,
            loader_version: Some("0.20.1".to_owned()),
        }
    }

    #[test]
    fn scans_fabric_metadata_and_tags_declared_side() {
        let dir = temp_home("fabric");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        write_jar(
            &mods.join("sodium.jar"),
            &[("fabric.mod.json", &fabric_json("sodium", "client", &[]))],
        );
        write_jar(
            &mods.join("lib.jar"),
            &[("fabric.mod.json", &fabric_json("lib", "*", &[]))],
        );

        let report = scan_dir(&dir, fabric_target());
        assert_eq!(report.entries.len(), 2);
        let sodium = report
            .entries
            .iter()
            .find(|entry| entry.file.name == "sodium.jar")
            .unwrap();
        assert!(sodium.tags.contains(&ModTag::Platform(Platform::Fabric)));
        assert!(sodium.tags.contains(&ModTag::ClientOnly));
        assert_eq!(sodium.metadata[0].id, "sodium");
    }

    #[test]
    fn reports_missing_mandatory_dependency() {
        let dir = temp_home("missing_dep");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        write_jar(
            &mods.join("needs_fabric_api.jar"),
            &[(
                "fabric.mod.json",
                &fabric_json("needs_api", "*", &[("fabric-api", "*")]),
            )],
        );

        let report = scan_dir(&dir, fabric_target());
        assert!(
            report.entries[0]
                .notes
                .iter()
                .any(|note| note.level == Level::Error)
        );
        assert!(
            report.entries[0]
                .notes
                .iter()
                .any(|note| note.message.contains("fabric-api"))
        );
    }

    #[test]
    fn dependency_satisfied_by_installed_mod() {
        let dir = temp_home("satisfied");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        write_jar(
            &mods.join("api.jar"),
            &[("fabric.mod.json", &fabric_json("fabric-api", "*", &[]))],
        );
        write_jar(
            &mods.join("app.jar"),
            &[(
                "fabric.mod.json",
                &fabric_json("app", "*", &[("fabric-api", "*")]),
            )],
        );

        let report = scan_dir(&dir, fabric_target());
        assert!(
            !report.entries[1]
                .notes
                .iter()
                .any(|note| note.level == Level::Error)
        );
    }

    #[test]
    fn duplicate_ids_are_errors_for_selected_metadata_only() {
        let dir = temp_home("duplicate");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        write_jar(
            &mods.join("a.jar"),
            &[("fabric.mod.json", &fabric_json("same", "*", &[]))],
        );
        write_jar(
            &mods.join("b.jar"),
            &[("fabric.mod.json", &fabric_json("same", "*", &[]))],
        );

        let report = scan_dir(&dir, fabric_target());
        assert_eq!(report.count_notes(Level::Error), 2);
    }

    #[test]
    fn disabled_jar_is_tagged_and_not_checked() {
        let dir = temp_home("disabled");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        write_jar(
            &mods.join("off.jar.disabled"),
            &[(
                "fabric.mod.json",
                &fabric_json("off", "*", &[("missing-lib", "*")]),
            )],
        );

        let report = scan_dir(&dir, fabric_target());
        assert_eq!(report.entries.len(), 1);
        assert!(!report.entries[0].file.enabled);
        assert!(report.entries[0].tags.contains(&ModTag::Disabled));
        assert!(report.entries[0].notes.is_empty());
    }

    #[test]
    fn enable_and_disable_rename_roundtrip() {
        let dir = temp_home("toggle");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let path = mods.join("x.jar");
        write_jar(&path, &[("fabric.mod.json", &fabric_json("x", "*", &[]))]);

        let disabled = set_enabled(&path, false).unwrap();
        assert_eq!(disabled.file_name().unwrap(), "x.jar.disabled");
        let enabled = set_enabled(&disabled, true).unwrap();
        assert_eq!(enabled.file_name().unwrap(), "x.jar");
        assert!(enabled.is_file());
    }

    #[test]
    fn multi_platform_jar_keeps_all_metadata_and_picks_by_loader() {
        let dir = temp_home("multi");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let mods_toml = br#"
modLoader = "javafml"
loaderVersion = "[1,)"
[[mods]]
modId = "hybrid_forge"
version = "2.0.0"
displayName = "Hybrid Forge"
"#;
        write_jar(
            &mods.join("hybrid.jar"),
            &[
                ("fabric.mod.json", &fabric_json("hybrid_fabric", "*", &[])),
                ("META-INF/mods.toml", mods_toml),
            ],
        );

        let fabric = scan_dir(&dir, fabric_target());
        assert_eq!(fabric.entries[0].metadata.len(), 2);
        assert!(
            fabric.entries[0]
                .tags
                .contains(&ModTag::Platform(Platform::Fabric))
        );
        assert!(
            fabric.entries[0]
                .tags
                .contains(&ModTag::Platform(Platform::Forge))
        );
        assert_eq!(
            fabric.entries[0].selected(LoaderKind::Fabric).unwrap().id,
            "hybrid_fabric"
        );

        let forge = scan_dir(
            &dir,
            Target {
                minecraft: "26.3".to_owned(),
                loader: LoaderKind::Forge,
                loader_version: Some("66.1.0".to_owned()),
            },
        );
        assert_eq!(
            forge.entries[0].selected(LoaderKind::Forge).unwrap().id,
            "hybrid_forge"
        );
    }

    #[test]
    fn nested_jars_contribute_ids() {
        let dir = temp_home("nested");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let inner = temp_home("nested_inner");
        let inner_jar = inner.join("inner.jar");
        write_jar(
            &inner_jar,
            &[("fabric.mod.json", &fabric_json("bundled-lib", "*", &[]))],
        );
        let inner_bytes = std::fs::read(&inner_jar).unwrap();
        write_jar(
            &mods.join("outer.jar"),
            &[
                (
                    "fabric.mod.json",
                    &fabric_json("outer", "*", &[("bundled-lib", "*")]),
                ),
                ("META-INF/jars/inner.jar", &inner_bytes),
            ],
        );

        let report = scan_dir(&dir, fabric_target());
        assert!(report.provided.contains("bundled-lib"));
        assert_eq!(report.nested_count(), 1);
        assert!(
            !report.entries[0]
                .notes
                .iter()
                .any(|note| note.level == Level::Error)
        );
    }

    #[test]
    fn multi_mod_toml_and_nested_modules_satisfy_dependencies() {
        let dir = temp_home("multi_mod");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let neo_target = Target {
            minecraft: "26.1.2".to_owned(),
            loader: LoaderKind::NeoForge,
            loader_version: Some("26.1.2.125".to_owned()),
        };

        // AnvilLib 风格：一份 mods.toml 声明多个模块 id。
        let lib = br#"
modLoader = "javafml"
loaderVersion = "[4,)"
[[mods]]
modId = "anvillib"
version = "2.0.0+snapshot.553"
displayName = "AnvilLib"
[[mods]]
modId = "anvillib_math"
version = "2.0.0+snapshot.553"
displayName = "AnvilLib Math"
[[dependencies.anvillib_math]]
modId = "minecraft"
mandatory = true
versionRange = "[26.1.2,)"
"#;
        let inner_home = temp_home("multi_mod_inner");
        let inner_jar = inner_home.join("anvillib.jar");
        write_jar(
            &inner_jar,
            &[("META-INF/neoforge.mods.toml", lib)],
        );
        let inner_bytes = std::fs::read(&inner_jar).unwrap();

        let outer = br#"
modLoader = "javafml"
loaderVersion = "[4,)"
[[mods]]
modId = "anvilcraft"
version = "1.6.0"
displayName = "AnvilCraft"
[[dependencies.anvilcraft]]
modId = "anvillib_math"
mandatory = true
versionRange = "[2.0.0+snapshot.533,)"
"#;
        write_jar(
            &mods.join("anvilcraft.jar"),
            &[
                ("META-INF/neoforge.mods.toml", outer),
                ("META-INF/jarjar/anvillib.jar", &inner_bytes),
            ],
        );

        let report = scan_dir(&dir, neo_target);
        assert!(report.provided.contains("anvillib"));
        assert!(report.provided.contains("anvillib_math"));
        assert!(
            !report.entries[0]
                .notes
                .iter()
                .any(|note| note.level == Level::Error),
            "{:?}",
            report.entries[0].notes
        );
    }

    #[test]
    fn unknown_jar_falls_back_to_manifest() {
        let dir = temp_home("unknown");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let manifest =
            b"Manifest-Version: 1.0\nImplementation-Title: Mystery\nImplementation-Version: 0.1\n";
        write_jar(
            &mods.join("mystery.jar"),
            &[("META-INF/MANIFEST.MF", manifest)],
        );

        let report = scan_dir(&dir, fabric_target());
        assert_eq!(report.entries[0].display_name(), "Mystery");
        assert!(
            report.entries[0]
                .tags
                .contains(&ModTag::Platform(Platform::LegacyForge))
        );
    }

    #[test]
    fn version_ranges_are_parsed() {
        assert_eq!(version_satisfies("[1.20,1.21)", "1.20.1"), Some(true));
        assert_eq!(version_satisfies("[1.20,1.21)", "26.3"), Some(false));
        assert_eq!(version_satisfies("[1.12.2]", "1.12.2"), Some(true));
        assert_eq!(version_satisfies("[1.12.2]", "1.12.2-forge"), Some(false));
        assert_eq!(version_satisfies(">=1.20.1", "26.3"), Some(true));
        assert_eq!(version_satisfies(">=1.20.1 <1.21", "1.20.4"), Some(true));
        assert_eq!(version_satisfies(">=1.20.1 <1.21", "26.3"), Some(false));
        assert_eq!(version_satisfies("*", "26.3"), Some(true));
        assert_eq!(version_satisfies("[1.20,)", "1.20.1"), Some(true));
        assert_eq!(version_satisfies("~1.20", "1.20.4"), Some(true));
        assert_eq!(version_satisfies("???", "1.0"), None);
        // 并集：任一段满足即可。
        assert_eq!(version_satisfies("[46,47.1.3],[47.1.43,)", "47.4.0"), Some(true));
        assert_eq!(version_satisfies("[46,47.1.3],[47.1.43,)", "46.5"), Some(true));
        assert_eq!(version_satisfies("[46,47.1.3],[47.1.43,)", "47.1.20"), Some(false));
        // 作者写坏的多元素区间：判断不了，返回 None（记提示，不报错）。
        assert_eq!(version_satisfies("[1.20,1.20.1,1.20.2]", "1.20.1"), None);
    }

    #[test]
    fn batch_enable_disable_is_idempotent_and_keyed_by_file_name() {
        let dir = temp_home("batch");
        std::fs::write(dir.join("a.jar"), b"a").unwrap();
        std::fs::write(dir.join("b.jar.disabled"), b"b").unwrap();

        // b 已经是禁用状态：禁用算成功；a 要改名。
        let outcome = set_enabled_many(
            &dir,
            &["a.jar".to_owned(), "b.jar.disabled".to_owned()],
            false,
        );
        assert_eq!(outcome.done, 2);
        assert!(outcome.failed.is_empty());
        assert!(dir.join("a.jar.disabled").is_file());
        assert!(dir.join("b.jar.disabled").is_file());

        // 文件不在：报失败，但不影响别的项。
        let outcome = set_enabled_many(
            &dir,
            &["a.jar.disabled".to_owned(), "missing.jar".to_owned()],
            true,
        );
        assert_eq!(outcome.done, 1);
        assert_eq!(outcome.failed.len(), 1);
        assert_eq!(outcome.failed[0].0, "missing.jar");
        assert!(dir.join("a.jar").is_file());

        let outcome = remove_many(&dir, &["a.jar".to_owned(), "a.jar".to_owned()]);
        assert_eq!(outcome.done, 1);
        assert_eq!(outcome.failed.len(), 1);
        assert!(!dir.join("a.jar").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn enabling_clears_identical_duplicate_copy() {
        let dir = temp_home("dup");
        std::fs::write(dir.join("a.jar"), b"same").unwrap();
        std::fs::write(dir.join("a.jar.disabled"), b"same").unwrap();

        // 名称里带 .disabled 的那份要启用，但 a.jar 已存在且内容一致 → 清掉多余副本后改名。
        let outcome = set_enabled_many(&dir, &["a.jar.disabled".to_owned()], true);
        assert_eq!(outcome.done, 1);
        assert!(outcome.failed.is_empty());
        assert!(dir.join("a.jar").is_file());
        assert!(!dir.join("a.jar.disabled").exists());

        // 内容不同时不能替用户决定，报错。
        std::fs::write(dir.join("b.jar"), b"one").unwrap();
        std::fs::write(dir.join("b.jar.disabled"), b"other!").unwrap();
        let outcome = set_enabled_many(&dir, &["b.jar.disabled".to_owned()], true);
        assert_eq!(outcome.done, 0);
        assert_eq!(outcome.failed.len(), 1);
        assert!(dir.join("b.jar.disabled").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn install_file_dedupes_names() {
        let dir = temp_home("install");
        let source = dir.join("x.jar");
        std::fs::write(&source, b"x").unwrap();
        let mods = dir.join("mods");
        let first = install_file(&source, &mods).unwrap();
        let second = install_file(&source, &mods).unwrap();
        assert_eq!(first.file_name().unwrap(), "x.jar");
        assert_eq!(second.file_name().unwrap(), "x (2).jar");
        let third = install_file(&source, &mods).unwrap();
        assert_eq!(third.file_name().unwrap(), "x (3).jar");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prerelease_qualifiers_sort_before_release() {
        // 数字段比限定词新
        assert_eq!(version_satisfies("[26.1-alpha,)", "26.1.2.125"), Some(true));
        assert_eq!(version_satisfies("[26.1-alpha,26.2)", "26.1.2"), Some(true));
        assert_eq!(version_satisfies("[26.1-beta,)", "26.1.2"), Some(true));
        // release 比预发布新
        assert_eq!(version_satisfies("[1.0-alpha,)", "1.0"), Some(true));
        assert_eq!(version_satisfies("[1.0,)", "1.0-beta"), Some(false));
        // 补零段等价
        assert_eq!(version_satisfies("[1.0]", "1.0.0"), Some(true));
        assert_eq!(version_satisfies("[1.0.6]", "1.0.6.1"), Some(false));
        assert_eq!(version_satisfies("[1.0.5,)", "1.0.6.1"), Some(true));
    }
}
