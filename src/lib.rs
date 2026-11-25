//! mc_launcher 库入口。
//!
//! 分成两层：`core` 是启动器核心（业务逻辑与 IO），`cli` 是命令行展示层；
//! 以后的 `gui` 会和 `cli` 平级。
//!
//! 现在有 `platform`（平台抽象）、`config`（目录与配置）、`logging`（日志）、
//! `download`（下载源与 URL 映射）、`meta`（版本清单与缓存）、`version`（版本 json
//! 解析与 rules 求值）、`install`（按版本 json 生成文件清单并下载）、`java`（Java
//! 探测与选择）、`runtime`（Mojang 官方 Java 运行时下载）、`launch`（启动计划与进程）、
//! `instance`（实例目录与实例配置）、`loader`（Fabric/Quilt/NeoForge/Forge 加载器）、
//! `mods`（mod 列表与检查）、`i18n`（界面本地化）、`cli`（命令行界面，包在库外层的薄壳）；
//! 后续 modpack / server 依次加 `pub mod`。

pub mod cli;
pub mod core;
#[cfg(feature = "gui")]
pub mod gui;

pub use core::auth::{Account, CLIENT_ID};
pub use core::config::{Config, Paths, SourceKind, atomic_write, atomic_write_private};
pub use core::download::{DownloadItem, DownloadSummary, Downloader, FileState, Source};
pub use core::i18n::{I18n, Language, init as init_i18n, text as tr_text};
pub use core::instance::{CreateOptions, Instance, LoaderKind};
pub use core::java::{JavaInstall, Pick, detect_all, pick, required_major};
pub use core::launch::{GameProcess, LaunchPlan, offline_uuid, prepare, prepare_with, run};
pub use core::loader::LoaderVersion;
pub use core::lock::{LockGuard, acquire as acquire_data_lock, try_acquire as try_data_lock};
pub use core::logging::LogGuard;
pub use core::meta::{CacheState, VersionKind, VersionManifest, load_manifest};
pub use core::mods::{Level, ModEntry, ModMetadata, ModTag, ModsReport, Note, Side, Target};
pub use core::platform::{Arch, Os, Platform};
pub use core::progress::{Cancel, GameStream, Progress, Reporter, Stage};
pub use core::runtime::ensure_runtime;
pub use core::version::{Argument, Features, Rule, VersionJson};
