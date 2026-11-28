use anyhow::{Context, Result};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};

use super::descriptor::{platforms, read_jar};
use super::version::version_satisfies;
use super::{
    DISABLED_SUFFIX, Dependency, Level, ModEntry, ModFile, ModMetadata, ModTag, ModsReport, Note,
    Platform, SYSTEM_IDS, Side, Target,
};
use crate::core::config::Paths;
use crate::core::instance::LoaderKind;

/// 扫描实例的 `mods/` 目录（不做任何侧别推断）。
pub fn scan(paths: &Paths, instance_name: &str, dir: &Path, target: Target) -> Result<ModsReport> {
    scan_with(paths, instance_name, dir, target)
}

/// 扫描实例的 `mods/` 目录，允许传入自定义的侧别推断器。
pub fn scan_with(
    paths: &Paths,
    instance_name: &str,
    dir: &Path,
    target: Target,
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
        for side in sides {
            entry.tags.push(match side {
                Side::ClientOnly => ModTag::ClientOnly,
                Side::ServerOnly => ModTag::ServerOnly,
            });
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use serde_json::Value;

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
        write_jar(&inner_jar, &[("META-INF/neoforge.mods.toml", lib)]);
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
}
