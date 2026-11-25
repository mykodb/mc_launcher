//! mods 命令：列出、检查、启用/禁用。

use crate::core::mods;
use crate::tr;
use crate::{Config, Paths};

use super::ModsAction;
use super::render::{mods_json, mods_report, render_report, require_paths, set_mod_enabled};

pub(crate) fn run(paths: Option<Paths>, action: ModsAction) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    let config = Config::load(&paths.config_file());
    match action {
        ModsAction::List { instance, json } => {
            let report = mods_report(&paths, &config, &instance)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&mods_json(&report))?);
            } else {
                println!(
                    "{}",
                    tr!(
                        "mods-instance",
                        instance = report.instance,
                        minecraft = report.target.minecraft,
                        loader = super::render::loader_label(report.target.loader)
                    )
                );
                if let Some(version) = &report.target.loader_version {
                    println!("{}", tr!("mods-loader-version", version = version));
                }
                println!(
                    "{}",
                    tr!(
                        "mods-counts",
                        enabled = report.enabled_count(),
                        disabled = report.disabled_count(),
                        nested = report.nested_count(),
                        info = report.count_notes(mods::Level::Info),
                        warn = report.count_notes(mods::Level::Warn),
                        error = report.count_notes(mods::Level::Error)
                    )
                );
                println!("{}", render_report(&report));
            }
        }
        ModsAction::Check { instance } => {
            let report = mods_report(&paths, &config, &instance)?;
            println!("{}", render_report(&report));
            let errors = report.error_count();
            let warnings = report.count_notes(mods::Level::Warn);
            if errors > 0 {
                anyhow::bail!(tr!(
                    "mods-check-failed",
                    errors = errors,
                    warnings = warnings
                ));
            }
            println!("{}", tr!("mods-check-passed", warnings = warnings));
        }
        ModsAction::Enable { instance, file } => {
            set_mod_enabled(&paths, &instance, &file, true)?;
        }
        ModsAction::Disable { instance, file } => {
            set_mod_enabled(&paths, &instance, &file, false)?;
        }
    }
    Ok(())
}
