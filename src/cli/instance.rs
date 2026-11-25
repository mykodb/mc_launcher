//! 实例命令：创建、列出、查看、修改、克隆、删除、登记。

use crate::core::{download, instance, loader};
use crate::tr;
use crate::{Config, Paths};

use super::InstanceAction;
use super::render::{duration_label, loader_label, require_paths};

pub(crate) async fn run(paths: Option<Paths>, action: InstanceAction) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    match action {
        InstanceAction::Create {
            name,
            version,
            memory,
            java,
            loader,
            loader_version,
        } => {
            let mut options = instance::CreateOptions {
                memory_mb: memory,
                ..instance::CreateOptions::default()
            };
            if let Some(value) = java {
                match value.parse::<u32>() {
                    Ok(major) => options.java_major = Some(major),
                    Err(_) => options.java_path = Some(std::path::PathBuf::from(value)),
                }
            }
            if let Some(value) = loader {
                options.loader = instance::LoaderKind::parse(&value)
                    .ok_or_else(|| anyhow::anyhow!(tr!("loader-unknown", kind = value)))?;
            }
            options.loader_version = loader_version;
            // 加载器版本没指定就现在定下来:以后启动不会跟着「最新稳定版」漂。
            if options.loader_version.is_none() && !options.loader.is_none() {
                let downloader = download::Downloader::new(&config)?;
                let pinned = loader::latest_stable(&downloader, options.loader, &version).await?;
                println!("{}", tr!("loader-pinned", version = pinned));
                options.loader_version = Some(pinned);
            }
            let instance = instance::create(&paths, &name, &version, options)?;
            println!(
                "{}",
                tr!(
                    "instance-created",
                    name = instance.name,
                    version = instance.version
                )
            );
            println!(
                "{}",
                tr!(
                    "instance-dir",
                    dir = instance::instance_dir(&paths, &name).display()
                )
            );
        }
        InstanceAction::List => {
            let entries = instance::list(&paths)?;
            if entries.is_empty() {
                println!("{}", tr!("instance-none"));
            }
            for entry in entries {
                match &entry.instance {
                    Some(instance) => {
                        let java = instance
                            .java_path
                            .as_ref()
                            .filter(|path| !path.as_os_str().is_empty())
                            .map(|path| path.display().to_string())
                            .or_else(|| instance.java_major.map(|major| format!("Java {major}")))
                            .unwrap_or_else(|| tr!("instance-java-auto"));
                        let memory = instance
                            .memory_mb
                            .map(|mb| format!("{mb}M"))
                            .unwrap_or_else(|| tr!("instance-memory-inherit"));
                        println!(
                            "{:<24} {:<18} {:<8} {}",
                            entry.name, instance.version, memory, java
                        );
                    }
                    None => println!(
                        "{:<24} {:<18} {:<8} {}",
                        entry.name,
                        tr!("instance-unregistered"),
                        "-",
                        tr!("instance-unregistered-hint")
                    ),
                }
            }
        }
        InstanceAction::Show { name } => {
            let instance = instance::find(&paths, &name)?;
            let dir = instance::instance_dir(&paths, &name);
            let resolved = instance.resolve(&config, &dir);
            println!("{}", tr!("instance-show-name", name = instance.name));
            println!("{}", tr!("instance-show-dir", dir = dir.display()));
            println!(
                "{}",
                tr!("instance-show-version", version = resolved.version)
            );
            println!(
                "{}",
                tr!(
                    "instance-show-loader",
                    loader = loader_label(resolved.loader)
                )
            );
            if let Some(loader_version) = &resolved.loader_version {
                println!(
                    "{}",
                    tr!("instance-show-loader-version", version = loader_version)
                );
            }
            let memory = resolved
                .memory_mb
                .map(|mb| format!("{mb} MB"))
                .unwrap_or_else(|| "不设置".to_owned());
            println!("{}", tr!("instance-show-memory", mb = memory));
            match (&resolved.java_path, resolved.java_major) {
                (Some(path), _) => println!("{}", tr!("launch-java", path = path.display())),
                (None, Some(major)) => println!("Java        = Java {major}"),
                (None, None) => println!("{}", tr!("instance-show-java-auto")),
            }
            println!(
                "{}",
                tr!(
                    "instance-show-jvm-args",
                    args = format!("{:?}", resolved.extra_jvm_args)
                )
            );
            println!(
                "{}",
                tr!(
                    "instance-show-game-args",
                    args = format!("{:?}", resolved.extra_game_args)
                )
            );
            match resolved.resolution() {
                Some((width, height)) => println!(
                    "{}",
                    tr!("instance-show-resolution", width = width, height = height)
                ),
                None => println!("{}", tr!("instance-show-resolution-default")),
            }
            println!(
                "{}",
                tr!("instance-show-game-dir", dir = resolved.game_dir.display())
            );
            println!("{}", tr!("instance-show-created", time = instance.created));
            match instance.last_played {
                Some(at) => println!("{}", tr!("instance-show-last-played", time = at)),
                None => println!("{}", tr!("instance-show-never-played")),
            }
            println!(
                "{}",
                tr!(
                    "instance-show-playtime",
                    duration = duration_label(instance.playtime_secs)
                )
            );
        }
        InstanceAction::Set { name, edits } => {
            let edits = instance::parse_edits(&edits)?;
            let instance = instance::edit(&paths, &name, &edits)?;
            println!("{}", tr!("instance-updated", name = instance.name));
        }
        InstanceAction::Clone {
            source,
            target,
            copy,
        } => {
            let instance = instance::clone(&paths, &source, &target, !copy)?;
            println!(
                "{}",
                tr!("instance-cloned", name = instance.name, source = source)
            );
        }
        InstanceAction::Remove { name, yes } => {
            if !yes {
                anyhow::bail!(tr!("cli-remove-confirm"));
            }
            instance::remove(&paths, &name)?;
            println!("{}", tr!("instance-removed", name = name));
        }
        InstanceAction::Adopt { name, version } => {
            let instance = instance::adopt(&paths, &name, version.as_deref())?;
            println!(
                "{}",
                tr!(
                    "instance-adopted",
                    name = instance.name,
                    version = instance.version
                )
            );
        }
    }
    Ok(())
}
