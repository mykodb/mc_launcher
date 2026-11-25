//! 加载器命令：列出可用版本、安装加载器。

use crate::core::{download, install, instance, loader};
use crate::tr;
use crate::{Config, Paths, Platform};

use super::render::{loader_label, require_paths};

pub(crate) async fn run(paths: Option<Paths>, action: super::LoaderAction) -> anyhow::Result<()> {
    use super::LoaderAction;

    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    let downloader = download::Downloader::new(&config)?;
    match action {
        LoaderAction::List { kind, for_version } => {
            let kind = instance::LoaderKind::parse(&kind)
                .ok_or_else(|| anyhow::anyhow!(tr!("loader-unknown", kind = kind)))?;
            let versions = loader::list_versions(&downloader, kind, &for_version).await?;
            println!(
                "{}",
                tr!(
                    "loader-list-header",
                    kind = loader_label(kind),
                    version = for_version,
                    count = versions.len()
                )
            );
            for version in versions {
                if version.stable {
                    println!("  {}{}", version.version, tr!("loader-stable"));
                } else {
                    println!("  {}", version.version);
                }
            }
        }
        LoaderAction::Install {
            kind,
            for_version,
            loader_version,
        } => {
            let kind = instance::LoaderKind::parse(&kind)
                .ok_or_else(|| anyhow::anyhow!(tr!("loader-unknown", kind = kind)))?;
            let id = loader::install(
                &downloader,
                &paths,
                &config,
                Platform::current(),
                kind,
                &for_version,
                loader_version.as_deref(),
            )
            .await?;
            println!("{}", tr!("loader-ready", id = id));
            println!(
                "{}",
                tr!(
                    "loader-json-path",
                    path = install::version_json_path(&paths, &id).display()
                )
            );
        }
    }
    Ok(())
}
