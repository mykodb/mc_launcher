//! 环境与数据命令：平台、目录、版本清单、Java、运行时、客户端文件。

use crate::core::{download, install, java, meta, runtime};
use crate::tr;
use crate::{Config, Features, Paths, Platform, VersionKind};

use super::render::{cache_state_text, require_paths, version_kind_label};

pub(crate) fn platform() {
    let platform = Platform::current();
    println!(
        "os={} arch={} classpath_sep={:?} java={}",
        platform.os_name(),
        platform.arch_name(),
        platform.classpath_sep(),
        platform.java_exe(),
    );
}

pub(crate) fn paths(paths: Option<Paths>) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    println!("config_dir = {}", paths.config_dir.display());
    println!("data_dir   = {}", paths.data_dir.display());
    println!("config     = {}", paths.config_file().display());
    println!("logs_dir   = {}", paths.logs_dir().display());
    let config = Config::load(&paths.config_file());
    println!("source     = {:?}", config.source);
    Ok(())
}

pub(crate) async fn versions(paths: Option<Paths>, all: bool) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    println!(
        "{}",
        tr!("cli-source", source = format!("{:?}", config.source))
    );

    let outcome = meta::load_manifest(&config, &paths).await?;
    let manifest = &outcome.manifest;

    println!(
        "{}",
        tr!(
            "cli-latest",
            release = manifest.latest.release,
            snapshot = manifest.latest.snapshot
        )
    );
    println!(
        "{}",
        tr!(
            "cli-version-counts",
            total = manifest.len(),
            release = version_kind_label(VersionKind::Release),
            release_count = manifest.count(VersionKind::Release),
            snapshot = version_kind_label(VersionKind::Snapshot),
            snapshot_count = manifest.count(VersionKind::Snapshot),
            old_alpha = version_kind_label(VersionKind::OldAlpha),
            old_alpha_count = manifest.count(VersionKind::OldAlpha),
            old_beta = version_kind_label(VersionKind::OldBeta),
            old_beta_count = manifest.count(VersionKind::OldBeta)
        )
    );
    println!(
        "{}",
        tr!("cli-cache-state", state = cache_state_text(&outcome.state))
    );

    if all {
        for version in &manifest.versions {
            println!(
                "{:<28} {:<8} {}",
                version.id,
                version_kind_label(version.kind),
                version.release_time
            );
        }
    }
    Ok(())
}

pub(crate) async fn java(paths: Option<Paths>, for_version: Option<String>) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    let platform = Platform::current();
    let installs = java::detect_all(platform, &paths, &config);

    if installs.is_empty() {
        println!("{}", tr!("java-none"));
    } else {
        println!("{}", tr!("java-found", count = installs.len()));
        let unknown_vendor = tr!("value-unknown-vendor");
        for install in &installs {
            println!(
                "  Java {:>2}  {:<12} {:<16} {}",
                install.major,
                install.version,
                install.vendor.as_deref().unwrap_or(&unknown_vendor),
                install.home.display()
            );
        }
    }

    if let Some(id) = for_version {
        let downloader = download::Downloader::new(&config)?;
        let outcome = meta::load_manifest(&config, &paths).await?;
        let json = install::load_version_json(&downloader, &paths, &outcome.manifest, &id).await?;
        let required = java::required_major(&json);
        match java::pick(&installs, required) {
            java::Pick::Exact(found) => println!(
                "{}",
                tr!(
                    "java-exact",
                    id = id,
                    required = required,
                    path = found.home.display(),
                    major = found.major,
                    version = found.version
                )
            ),
            java::Pick::Newer(found) => println!(
                "{}",
                tr!(
                    "java-newer",
                    id = id,
                    required = required,
                    major = found.major,
                    path = found.home.display()
                )
            ),
            java::Pick::Missing => {
                println!("{}", tr!("java-missing", id = id, required = required))
            }
        }
    }
    Ok(())
}

pub(crate) async fn runtime(
    paths: Option<Paths>,
    component: Option<String>,
    for_version: Option<String>,
) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    let platform = Platform::current();
    let downloader = download::Downloader::new(&config)?;

    let component = match (component, for_version) {
        (Some(component), None) => component,
        (Some(component), Some(id)) => {
            println!(
                "{}",
                tr!("runtime-both-given", component = component, id = id)
            );
            component
        }
        (None, Some(id)) => {
            let outcome = meta::load_manifest(&config, &paths).await?;
            let json =
                install::load_version_json(&downloader, &paths, &outcome.manifest, &id).await?;
            let component = runtime::component_for_version(&json);
            println!(
                "{}",
                tr!(
                    "runtime-from-version",
                    id = id,
                    required = java::required_major(&json),
                    component = component
                )
            );
            component
        }
        (None, None) => {
            anyhow::bail!(tr!("cli-runtime-arg-missing"));
        }
    };

    let installs = java::detect_all(platform, &paths, &config);
    if let Some(found) = installs
        .iter()
        .find(|install| install.home.starts_with(paths.runtimes_dir()))
    {
        println!(
            "{}",
            tr!(
                "runtime-existing",
                major = found.major,
                path = found.home.display()
            )
        );
    }

    let dir = runtime::ensure_runtime(&downloader, &paths, &component, platform).await?;
    println!("{}", tr!("runtime-dir", dir = dir.display()));
    Ok(())
}

pub(crate) async fn fetch(paths: Option<Paths>, id: &str) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let config = Config::load(&paths.config_file());
    let platform = Platform::current();
    let downloader = download::Downloader::new(&config)?;
    println!(
        "{}",
        tr!("cli-source", source = format!("{:?}", config.source))
    );

    let outcome = meta::load_manifest(&config, &paths).await?;
    let json = install::load_version_json(&downloader, &paths, &outcome.manifest, id).await?;
    println!(
        "{}",
        tr!(
            "fetch-version-line",
            id = json.id,
            kind = json
                .kind
                .map(version_kind_label)
                .unwrap_or_else(|| tr!("value-unknown")),
            libs = json.libraries.len(),
            java = json
                .java_version
                .as_ref()
                .map_or_else(|| tr!("value-unknown"), |j| j.major_version.to_string())
        )
    );
    println!(
        "{}",
        tr!(
            "fetch-main-class",
            main = json.main_class,
            format = if json.is_modern_arguments() {
                tr!("fetch-format-modern")
            } else {
                tr!("fetch-format-legacy")
            }
        )
    );

    let summary =
        install::ensure_version_files(&downloader, &paths, &json, &platform, Features::default())
            .await?;
    println!(
        "{}",
        tr!(
            "fetch-summary",
            skipped = summary.skipped,
            downloaded = summary.downloaded,
            failed = summary.failed,
            bytes = summary.bytes
        )
    );
    Ok(())
}
