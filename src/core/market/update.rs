use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::install::install_version;
use super::version::project_versions;
use super::{MarketPlatform, MarketVersion};
use crate::core::instance::LoaderKind;
use crate::core::paths::{safe_component, safe_file_name};

/// 「检查更新」用的一条已安装记录。
#[derive(Debug, Clone)]
pub struct UpdateItem {
    /// 列表行的稳定键（文件名，可能带 `.disabled`）。
    pub key: String,
    pub platform: MarketPlatform,
    pub project_id: String,
    /// relations.json 里记的版本 id / 版本名 / sha1，用来判断是否有新版本。
    pub version_id: Option<String>,
    pub version_name: Option<String>,
    pub sha1: Option<String>,
}

/// 一条可更新的模组。
#[derive(Debug, Clone)]
pub struct ModUpdate {
    /// 列表行的稳定键（文件名，可能带 `.disabled`）。
    pub key: String,
    pub platform: MarketPlatform,
    pub project_id: String,
    pub current_version: Option<String>,
    pub latest: MarketVersion,
}

/// 一条待执行的更新任务。
#[derive(Debug, Clone)]
pub struct UpdateJob {
    /// 旧的列表键：文件名（可能带 `.disabled`）。
    pub key: String,
    pub update: ModUpdate,
}

/// 更新一份已安装的模组：备份旧文件 → 下载新版本 → 落盘 → 更新关系记录。
///
/// `key` 是旧文件名（可能带 `.disabled`）；原来禁用的，更新完仍然保持禁用。
/// 返回（新文件名，sha1）。
pub async fn update_one(
    job: &UpdateJob,
    mods_dir: &Path,
    instance_dir: &Path,
    tmp_dir: &Path,
) -> Result<(String, String)> {
    let update = &job.update;
    let old_path = mods_dir.join(safe_file_name(&job.key)?);
    let disabled = job.key.ends_with(crate::core::mods::DISABLED_SUFFIX);
    let old_base = job
        .key
        .strip_suffix(crate::core::mods::DISABLED_SUFFIX)
        .unwrap_or(&job.key)
        .to_owned();

    // 新文件名已存在时，可能就是要替掉的那份文件（同版本重打包），允许覆盖到备份之后。
    let new_file = safe_file_name(&update.latest.file_name)?;
    let target = mods_dir.join(&new_file);
    if target.exists() && target != old_path {
        bail!("同名文件已存在，不能覆盖：{}", new_file);
    }

    // 1. 旧文件先挪进备份目录（留底，不提供回退界面）。
    //    `backup` 记下来：之后下载/改名任何一步失败，都要把它 rename 回 `mods/` 原位置，
    //    不能让用户模组因为一次失败的更新悄悄「消失」。
    let mut backup: Option<PathBuf> = None;
    if old_path.exists() {
        let backup_dir = instance_dir
            .join(".mc_launcher")
            .join("mods_backup")
            .join(safe_component(&update.project_id)?);
        std::fs::create_dir_all(&backup_dir)
            .with_context(|| format!("创建备份目录失败：{}", backup_dir.display()))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let backup_name = format!("{stamp}-{old_base}");
        let backup_path = backup_dir.join(safe_file_name(&backup_name)?);
        std::fs::rename(&old_path, &backup_path)
            .with_context(|| format!("备份旧文件失败：{}", old_path.display()))?;
        let meta = serde_json::json!({
            "file_name": job.key,
            "project_id": update.project_id,
            "platform": crate::core::relations::platform_key(update.platform),
            "version": update.current_version,
            "backup": backup_path.file_name().map(|name| name.to_string_lossy().into_owned()),
            "at": stamp,
        });
        let _ = std::fs::write(
            backup_path.with_extension("json"),
            serde_json::to_vec_pretty(&meta).unwrap_or_default(),
        );
        backup = Some(backup_path);
    }

    // 2. 下载新版本（内部有 tmp → sha1 → rename 的完整校验）。
    //    失败要把旧文件从备份挪回来，避免模组从列表里消失。
    let (installed, sha1) = match install_version(
        &update.latest,
        mods_dir,
        tmp_dir,
        &crate::core::progress::Reporter::silent(),
        &crate::core::progress::Cancel::new(),
    )
    .await
    {
        Ok(result) => result,
        Err(err) => {
            if let Some(backup_path) = &backup {
                restore_backup(backup_path, &old_path);
            }
            return Err(err);
        }
    };
    let installed_name = installed
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    // 3. 原来禁用的，更新后保持禁用。
    if disabled {
        let disabled_path = mods_dir.join(format!(
            "{installed_name}{}",
            crate::core::mods::DISABLED_SUFFIX
        ));
        // 改名失败同样回滚：删掉刚下载的成品，把备份挪回原位置，保持更新前状态。
        if let Err(err) = std::fs::rename(&installed, &disabled_path) {
            let message = format!("改名失败：{}", disabled_path.display());
            let _ = std::fs::remove_file(&installed);
            if let Some(backup_path) = &backup {
                restore_backup(backup_path, &old_path);
            }
            return Err(anyhow::anyhow!("{message}: {err}"));
        }
    }
    let final_name = if disabled {
        format!("{installed_name}{}", crate::core::mods::DISABLED_SUFFIX)
    } else {
        installed_name
    };

    // 4. 更新关系记录：文件真的落地之后才写。
    let mut relations = crate::core::relations::Relations::load(instance_dir);
    relations.record(crate::core::relations::RelationEntry {
        platform: crate::core::relations::platform_key(update.platform).to_owned(),
        project_id: update.project_id.clone(),
        version_id: update.latest.id.clone(),
        version_name: update.latest.name.clone(),
        title: update
            .current_version
            .clone()
            .unwrap_or_else(|| update.latest.name.clone()),
        file_name: final_name.clone(),
        sha1: sha1.clone(),
        dependencies: Vec::new(),
        cross: None,
        cross_checked: false,
        url: None,
    });
    let _ = relations.save(instance_dir);
    Ok((final_name, sha1))
}

/// 更新失败时把备份目录里的旧文件挪回 `mods/` 原位置，保持更新前状态。
///
/// 恢复过程本身也尽量别破坏模型：如果原位置已被别的文件占住，就把当前这份留在备份目录，
/// 并把原因记进日志（不往上抛，主错误已经更值得用户看到）。
fn restore_backup(backup_path: &Path, old_path: &Path) {
    match std::fs::rename(backup_path, old_path) {
        Ok(()) => {}
        Err(err) => {
            tracing::error!(
                "更新失败回滚也失败：无法把 {} 挪回 {}：{err}",
                backup_path.display(),
                old_path.display()
            );
        }
    }
}

/// 检查一个项目的更新：拉候选版本，只认正式版，取发布日期最新的一条。
///
/// 返回 `None` 表示已是最新（或该项目没有可用的正式版）。
pub async fn check_update_one(
    item: UpdateItem,
    game_version: &str,
    loader: Option<LoaderKind>,
) -> Result<Option<ModUpdate>> {
    let versions = project_versions(item.platform, &item.project_id, game_version, loader).await?;
    let latest = versions
        .into_iter()
        .filter(|version| version.kind == "release")
        .max_by(|a, b| a.published.cmp(&b.published));
    let Some(latest) = latest else {
        return Ok(None);
    };
    let same_version = item.version_id.as_deref() == Some(latest.id.as_str());
    let same_file = item
        .sha1
        .as_deref()
        .is_some_and(|sha1| latest.sha1.as_deref() == Some(sha1));
    if same_version || same_file {
        return Ok(None);
    }
    Ok(Some(ModUpdate {
        key: item.key,
        platform: item.platform,
        project_id: item.project_id,
        current_version: item.version_name,
        latest,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::version::MarketDependency;
    use super::*;

    /// 每个用例一个独立临时目录（不依赖项目里的测试设施）。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mc-launcher-market-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 组装一个只带依赖清单、不关心下载字段的版本，便于测计数/解析。
    fn version_with_deps(deps: Vec<MarketDependency>) -> MarketVersion {
        MarketVersion {
            id: "v1".to_owned(),
            name: "demo".to_owned(),
            kind: "release".to_owned(),
            published: Some("2026-01-01T00:00:00Z".to_owned()),
            file_name: "demo.jar".to_owned(),
            download_url: "https://example.com/demo.jar".to_owned(),
            sha1: None,
            file_size: None,
            dependencies: deps,
        }
    }

    /// 造一个可用的 [`MarketVersion`]：URL 指向一个必然连不上的端口，
    /// 让下载在「建连」阶段就失败（不依赖外网、也不慢）。
    fn unreachable_version(file_name: &str) -> MarketVersion {
        let mut version = version_with_deps(vec![]);
        version.file_name = file_name.to_owned();
        version.download_url = "http://127.0.0.1:1/cannot-connect.jar".to_owned();
        version.file_size = Some(16);
        version
    }

    fn update_job(key: &str, latest: MarketVersion) -> UpdateJob {
        UpdateJob {
            key: key.to_owned(),
            update: ModUpdate {
                key: key.to_owned(),
                platform: MarketPlatform::Modrinth,
                project_id: "AANobbMI".to_owned(),
                current_version: Some("0.5.0".to_owned()),
                latest,
            },
        }
    }

    #[tokio::test]
    async fn update_one_restores_old_file_when_download_fails() {
        // 最要紧的一条：下载失败时旧文件必须回到 mods/ 原位。
        // 否则用户点一次「更新」，网络一抖模组就从列表里消失了。
        let root = temp_dir("update-rollback");
        let mods = root.join("mods");
        let instance = root.join("inst");
        let tmp = instance.join(".mc_launcher").join("tmp");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&instance).unwrap();

        let old_bytes = b"old sodium jar contents";
        std::fs::write(mods.join("sodium-0.5.0.jar"), old_bytes).unwrap();

        let job = update_job("sodium-0.5.0.jar", unreachable_version("sodium-0.6.0.jar"));
        let result = update_one(&job, &mods, &instance, &tmp).await;

        assert!(result.is_err(), "连不上时下载应失败");
        // 旧文件必须还在，且内容一字不差。
        let restored = mods.join("sodium-0.5.0.jar");
        assert!(restored.exists(), "旧文件必须被放回 mods/");
        assert_eq!(
            std::fs::read(&restored).unwrap(),
            old_bytes,
            "放回的必须是原来那份，不能是空文件或半个新文件"
        );
        // 新文件不能留在 mods/ 里。
        assert!(
            !mods.join("sodium-0.6.0.jar").exists(),
            "失败的更新不应留下新文件"
        );
        // 备份目录里应当有留底（那是「回滚的前置」被真正执行过的证据）。
        let backup_dir = instance
            .join(".mc_launcher")
            .join("mods_backup")
            .join("AANobbMI");
        assert!(backup_dir.is_dir(), "备份目录应已创建");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_one_refuses_to_overwrite_an_unrelated_existing_file() {
        // 新版本的文件名和 mods/ 里另一个**不同**的文件撞名：直接拒绝，
        // 而且不能动旧文件、不能建备份（还没走到那一步）。
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let root = temp_dir("update-collision");
        let mods = root.join("mods");
        let instance = root.join("inst");
        let tmp = instance.join(".mc_launcher").join("tmp");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::create_dir_all(&instance).unwrap();

        std::fs::write(mods.join("old-name.jar"), b"old").unwrap();
        // 另一个已经存在的文件占住了新版本要用的名字。
        std::fs::write(mods.join("sodium-0.6.0.jar"), b"occupier").unwrap();

        let job = update_job("old-name.jar", unreachable_version("sodium-0.6.0.jar"));
        let err = rt
            .block_on(update_one(&job, &mods, &instance, &tmp))
            .expect_err("文件名冲突时必须拒绝");
        assert!(
            format!("{err:#}").contains("同名文件已存在"),
            "错误信息应说明是撞名，实际：{err:#}"
        );

        // 三个文件都保持原样：旧文件没被挪走，占位的也没被覆盖。
        assert_eq!(std::fs::read(mods.join("old-name.jar")).unwrap(), b"old");
        assert_eq!(
            std::fs::read(mods.join("sodium-0.6.0.jar")).unwrap(),
            b"occupier"
        );
        // 撞名检查发生在备份之前，所以备份目录不该存在。
        assert!(
            !instance.join(".mc_launcher").join("mods_backup").exists(),
            "拒绝路径不该产生备份"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
