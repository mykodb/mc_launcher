//! 展示层公共工具：路径兜底、mod 报告数据、终端表格与标签文案。
//!
//! 这里只做「核心类型 → 给人看的文本」的转换，真正的渲染入口在
//! [`render_report`]、各命令模块里调用。

use crate::core::{instance, meta, mods};
use crate::tr;
use crate::{Config, Paths, VersionKind};

/// 目录解析失败时重试一次（`Paths::resolve` 只有在极端环境下才失败）。
pub(crate) fn require_paths(paths: Option<Paths>) -> anyhow::Result<Paths> {
    match paths {
        Some(paths) => Ok(paths),
        None => Paths::resolve(),
    }
}

/// 读实例、按实例配置解析出启动目标，再扫描 mods。
pub(crate) fn mods_report(
    paths: &Paths,
    config: &Config,
    name: &str,
) -> anyhow::Result<mods::ModsReport> {
    let instance = instance::find(paths, name)?;
    let dir = instance::instance_dir(paths, name);
    let resolved = instance.resolve(config, &dir);
    let target = mods::Target {
        minecraft: resolved.version,
        loader: resolved.loader,
        loader_version: resolved.loader_version,
    };
    mods::scan(paths, &instance.name, &dir, target)
}

/// 把报告转成 JSON（字段名用小写蛇形，给 GUI / 脚本用）。
pub(crate) fn mods_json(report: &mods::ModsReport) -> serde_json::Value {
    use serde_json::json;
    let entries: Vec<_> = report
        .entries
        .iter()
        .map(|entry| {
            json!({
                "file": entry.file.name,
                "enabled": entry.file.enabled,
                "size": entry.file.size,
                "id": entry.display_id(),
                "name": entry.display_name(),
                "version": entry.display_version(),
                "tags": entry.tags.iter().map(mods::ModTag::label).collect::<Vec<_>>(),
                "metadata": entry
                    .metadata
                    .iter()
                    .map(|meta| json!({
                        "platform": meta.platform.label(),
                        "id": meta.id,
                        "name": meta.name,
                        "version": meta.version,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "instance": report.instance,
        "minecraft": report.target.minecraft,
        "loader": report.target.loader.label(),
        "loader_version": report.target.loader_version,
        "entries": entries,
        "notes": report
            .notes
            .iter()
            .map(|note| json!({ "level": note.level.label(), "message": note.message }))
            .collect::<Vec<_>>(),
    })
}

/// 启用/禁用一个 mod 并打印结果。
pub(crate) fn set_mod_enabled(
    paths: &Paths,
    instance: &str,
    file: &str,
    enable: bool,
) -> anyhow::Result<()> {
    let path = mod_file_path(paths, instance, file)?;
    let target = mods::set_enabled(&path, enable)?;
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if enable {
        println!("{}", tr!("mods-enabled", file = name));
    } else {
        println!("{}", tr!("mods-disabled", file = name));
    }
    Ok(())
}

/// 定位实例 mods 目录里的一个 mod 文件。
fn mod_file_path(paths: &Paths, name: &str, file: &str) -> anyhow::Result<std::path::PathBuf> {
    if file.contains('/') || file.contains('\\') || file == "." || file == ".." {
        anyhow::bail!(tr!("mods-file-name-invalid", file = file));
    }
    let path = instance::instance_dir(paths, name).join("mods").join(file);
    if !path.is_file() {
        anyhow::bail!(tr!("mods-file-missing", path = path.display()));
    }
    if !mods::is_mod_file(&path) {
        anyhow::bail!(tr!("mods-not-mod-file", path = path.display()));
    }
    Ok(path)
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn cache_state_text(state: &meta::CacheState) -> String {
    match state {
        meta::CacheState::Fresh(age) => {
            tr!("cache-fresh", minutes = (age.as_secs() / 60).to_string())
        }
        meta::CacheState::Downloaded => tr!("cache-downloaded"),
        meta::CacheState::Revalidated => tr!("cache-revalidated"),
        meta::CacheState::StaleFallback => tr!("cache-stale"),
    }
}

pub(crate) fn duration_label(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    if hours > 0 {
        tr!("duration-hours", hours = hours, minutes = minutes)
    } else if minutes > 0 {
        tr!("duration-minutes", minutes = minutes)
    } else {
        tr!("duration-seconds", seconds = secs)
    }
}

pub(crate) fn version_kind_label(kind: VersionKind) -> String {
    let key = match kind {
        VersionKind::Release => "version-kind-release",
        VersionKind::Snapshot => "version-kind-snapshot",
        VersionKind::OldAlpha => "version-kind-old-alpha",
        VersionKind::OldBeta => "version-kind-old-beta",
    };
    tr!(key)
}

pub(crate) fn loader_label(loader: instance::LoaderKind) -> String {
    let key = match loader {
        instance::LoaderKind::None => "loader-kind-none",
        instance::LoaderKind::Fabric => "loader-kind-fabric",
        instance::LoaderKind::Quilt => "loader-kind-quilt",
        instance::LoaderKind::NeoForge => "loader-kind-neoforge",
        instance::LoaderKind::Forge => "loader-kind-forge",
    };
    tr!(key)
}

pub(crate) fn level_label(level: mods::Level) -> String {
    let key = match level {
        mods::Level::Info => "mods-level-info",
        mods::Level::Warn => "mods-level-warn",
        mods::Level::Error => "mods-level-error",
    };
    tr!(key)
}

fn tag_label(tag: &mods::ModTag) -> String {
    match tag {
        mods::ModTag::Platform(platform) => platform.label().to_owned(),
        mods::ModTag::Disabled => tr!("mods-tag-disabled"),
        mods::ModTag::Coremod => tr!("mods-tag-coremod"),
        mods::ModTag::Nested => tr!("mods-tag-nested"),
        mods::ModTag::ClientOnly => tr!("mods-tag-client-only"),
        mods::ModTag::ServerOnly => tr!("mods-tag-server-only"),
        mods::ModTag::InferredSide(mods::Side::ClientOnly) => tr!("mods-tag-client-only-inferred"),
        mods::ModTag::InferredSide(mods::Side::ServerOnly) => tr!("mods-tag-server-only-inferred"),
        mods::ModTag::Unknown => tr!("mods-tag-unknown"),
    }
}

/// 终端宽度：CJK 字符按 2 计。
fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| {
            let code = ch as u32;
            if (0x1100..=0x115F).contains(&code)
                || (0x2E80..=0xA4CF).contains(&code)
                || (0xAC00..=0xD7A3).contains(&code)
                || (0xF900..=0xFAFF).contains(&code)
                || (0xFE30..=0xFE4F).contains(&code)
                || (0xFF00..=0xFF60).contains(&code)
                || (0xFFE0..=0xFFE6).contains(&code)
            {
                2
            } else {
                1
            }
        })
        .sum()
}

fn pad(text: &str, width: usize) -> String {
    let current = display_width(text);
    if current >= width {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(width - current))
    }
}

/// 渲染 mod 表格：状态、名称、id、版本、标签，末尾跟错误/注意。
pub(crate) fn render_report(report: &mods::ModsReport) -> String {
    if report.entries.is_empty() {
        return tr!("mods-report-empty");
    }

    let mut rows: Vec<(&mods::ModEntry, String, String, String, String)> = Vec::new();
    for entry in &report.entries {
        let selected = entry.selected(report.target.loader);
        let id = selected
            .map(|meta| meta.id.clone())
            .unwrap_or_else(|| entry.display_id().to_owned());
        let name = selected
            .map(|meta| meta.name.clone())
            .unwrap_or_else(|| entry.display_name().to_owned());
        let version = selected
            .map(|meta| meta.version.clone())
            .unwrap_or_else(|| entry.display_version().to_owned());
        let tags = entry
            .tags
            .iter()
            .map(|tag| format!("[{}]", tag_label(tag)))
            .collect::<Vec<_>>()
            .join(" ");
        rows.push((entry, name, id, version, tags));
    }
    rows.sort_by_key(|(entry, name, ..)| (!entry.file.enabled, name.to_ascii_lowercase()));

    let name_width = rows
        .iter()
        .map(|row| display_width(&row.1))
        .max()
        .unwrap_or(0)
        .max(4);
    let id_width = rows
        .iter()
        .map(|row| display_width(&row.2))
        .max()
        .unwrap_or(0)
        .max(2);
    let version_width = rows
        .iter()
        .map(|row| display_width(&row.3))
        .max()
        .unwrap_or(0)
        .max(4);
    let enabled = tr!("mods-status-enabled");
    let disabled = tr!("mods-status-disabled");
    let status_width = display_width(&enabled).max(display_width(&disabled));

    let mut out = String::new();
    out.push_str(&format!(
        "{} {} {} {} {}\n",
        pad(&tr!("mods-col-status"), status_width),
        pad(&tr!("mods-col-name"), name_width),
        pad(&tr!("mods-col-id"), id_width),
        pad(&tr!("mods-col-version"), version_width),
        tr!("mods-col-tags"),
    ));
    for (entry, name, id, version, tags) in rows {
        let status = if entry.file.enabled {
            enabled.clone()
        } else {
            disabled.clone()
        };
        out.push_str(&format!(
            "{} {} {} {} {}\n",
            pad(&status, status_width),
            pad(&name, name_width),
            pad(&id, id_width),
            pad(&version, version_width),
            tags
        ));
    }

    let notes: Vec<&mods::Note> = report
        .notes
        .iter()
        .filter(|note| note.level != mods::Level::Info)
        .collect();
    if !notes.is_empty() {
        out.push('\n');
        for level in [mods::Level::Error, mods::Level::Warn] {
            for note in notes.iter().filter(|note| note.level == level) {
                out.push_str(&tr!(
                    "mods-report-note",
                    level = level_label(level),
                    message = note.message
                ));
                out.push('\n');
            }
        }
    }
    out.trim_end().to_owned()
}
