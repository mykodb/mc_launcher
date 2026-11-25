//! 启动命令：按实例或裸版本准备并拉起游戏。

use crate::core::{auth, download, instance, launch, loader, meta};
use crate::tr;
use crate::{Config, Paths, Platform};

use super::render::{loader_label, now_secs, require_paths};

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    paths: Option<Paths>,
    target: Option<String>,
    version: Option<String>,
    username: String,
    offline: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    let downloader = download::Downloader::new(&config)?;
    let account = if offline {
        None
    } else {
        auth::ensure_account(&paths).await?
    };
    match &account {
        Some(account) => {
            println!("{}", tr!("launch-account-online", name = account.name))
        }
        None => println!("{}", tr!("launch-account-offline", username = username)),
    }

    if target.is_some() && version.is_some() {
        anyhow::bail!(tr!("cli-target-conflict"));
    }

    let started = now_secs();
    let mut instance_name = None;
    let plan = if let Some(target) = target {
        // 有实例就用实例；是旧目录就地登记；都没有就按版本自动建一个。
        let dir = instance::instance_dir(&paths, &target);
        let loaded = match instance::load_dir(&dir)? {
            Some(instance) => instance,
            None if dir.is_dir() => {
                let instance = instance::adopt(&paths, &target, Some(&target))?;
                println!("{}", tr!("launch-adopted", target = target));
                instance
            }
            None => {
                let outcome = meta::load_manifest(&config, &paths).await?;
                if !outcome.manifest.versions.iter().any(|v| v.id == target) {
                    anyhow::bail!(tr!("cli-instance-not-found", target = target));
                }
                let options = instance::CreateOptions::default();
                let instance = instance::create(&paths, &target, &target, options)?;
                println!("{}", tr!("launch-auto-created", target = target));
                instance
            }
        };
        let resolved = loaded.resolve(&config, &dir);
        println!(
            "{}",
            tr!(
                "launch-instance-line",
                target = target,
                version = resolved.version,
                loader = loader_label(resolved.loader)
            )
        );
        // 有加载器就先保证它的版本 json 就位，启动时用加载器那一层的 id。
        let version_id = if resolved.loader.is_none() {
            resolved.version.clone()
        } else {
            let id = loader::install(
                &downloader,
                &paths,
                &config,
                Platform::current(),
                resolved.loader,
                &resolved.version,
                resolved.loader_version.as_deref(),
            )
            .await?;
            println!("{}", tr!("launch-loader-version", id = id));
            id
        };
        let log = paths
            .logs_dir()
            .join("instances")
            .join(format!("{target}.log"));
        instance_name = Some(target);
        launch::prepare_with(
            &downloader,
            &paths,
            &config,
            launch::LaunchRequest {
                version_id: &version_id,
                username: &username,
                account: account.as_ref(),
                memory_mb: resolved.memory_mb,
                memory_min_mb: resolved.memory_min_mb,
                wrapper: resolved.wrapper.clone(),
                extra_jvm_args: resolved.extra_jvm_args.clone(),
                extra_game_args: resolved.extra_game_args.clone(),
                env: resolved.env.clone(),
                resolution: resolved.resolution(),
                java: resolved.java_path.clone(),
                java_major: resolved.java_major,
                working_dir: Some(resolved.game_dir.clone()),
                log_file: Some(log),
            },
        )
        .await?
    } else {
        let version_id = match version {
            Some(version) => version,
            None => anyhow::bail!(tr!("cli-launch-target-missing")),
        };
        launch::prepare(
            &downloader,
            &paths,
            &config,
            &version_id,
            &username,
            account.as_ref(),
        )
        .await?
    };

    println!("{}", tr!("launch-java", path = plan.java.display()));
    println!(
        "{}",
        tr!("launch-working-dir", dir = plan.working_dir.display())
    );
    println!("{}", tr!("launch-log-file", file = plan.log_file.display()));
    if dry_run {
        println!("{}", tr!("launch-args-count", count = plan.args.len()));
        println!("  {}", plan.java.display());
        for arg in &plan.args {
            println!("  {arg}");
        }
    } else {
        println!("{}", tr!("launch-running"));
        let status = launch::run(&plan).await?;
        println!("{}", tr!("launch-exited", status = status));
        if let Some(name) = &instance_name
            && let Err(err) = instance::record_launch(&paths, name, started)
        {
            tracing::warn!(error = %err, "failed to update instance playtime");
        }
    }
    Ok(())
}
