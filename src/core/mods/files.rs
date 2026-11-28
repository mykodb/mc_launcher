use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::DISABLED_SUFFIX;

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
            bail!("同名文件已存在且内容不同，请手动处理：{}", target.display());
        }
        std::fs::remove_file(&target)
            .with_context(|| format!("failed to remove duplicate {}", target.display()))?;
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
        return (stem.to_owned(), format!(".{ext}{DISABLED_SUFFIX}"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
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
}
