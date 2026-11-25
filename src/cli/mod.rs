//! 命令行界面：参数解析、语言初始化、命令分发。
//!
//! 结构上把「界面」和「核心」分开：这里只负责解析参数、选语言、打印结果，
//! 真正的逻辑都在 `mc_launcher::` 开头的模块里。

mod account;
mod instance;
mod launch;
mod loader;
mod mods;
mod render;
mod system;

use crate::core::{i18n, logging};
use crate::tr;
use crate::{Config, Language, Paths};
use clap::{ArgAction, CommandFactory, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "mc-launcher", version)]
struct Cli {
    /// Log verbosity: -v for debug, -vv for trace (default: info)
    #[arg(short, long, global = true, action = ArgAction::Count)]
    verbose: u8,

    /// UI language: zh-CN / en-US (default: system locale)
    #[arg(long, global = true)]
    language: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print current platform information
    Platform,
    /// Print config/data directories and create them
    Paths,
    /// Fetch or read the version manifest and print a summary
    Versions {
        /// Print every version id (default: summary only)
        #[arg(long)]
        all: bool,
    },
    /// Detect installed Java runtimes; with --for-version also pick one for that version
    Java {
        /// Version id, e.g. 26.3: resolve its required Java major and show the pick
        #[arg(long)]
        for_version: Option<String>,
    },
    /// Download a Mojang Java runtime
    Runtime {
        /// Runtime component, e.g. jre-legacy / java-runtime-epsilon
        component: Option<String>,
        /// Take the component from a version json (mutually exclusive with component)
        #[arg(long)]
        for_version: Option<String>,
    },
    /// Download client jar and libraries for a version
    Fetch {
        /// Version id, e.g. 26.3 or 1.12.2
        id: String,
    },
    /// Sign in with a Microsoft account (device code flow)
    Login,
    /// List saved accounts
    Accounts,
    /// Launch the game: by instance name, or a bare version with --version
    Launch {
        /// Instance name; a same-named instance is created automatically if missing
        target: Option<String>,
        /// Launch a bare version id instead of an instance
        #[arg(long)]
        version: Option<String>,
        /// Offline username (offline mode only)
        #[arg(long, default_value = "Steve")]
        username: String,
        /// Force offline launch; ignore saved Microsoft accounts
        #[arg(long)]
        offline: bool,
        /// Print the launch command without starting the game
        #[arg(long)]
        dry_run: bool,
    },
    /// Loaders: list versions and install loader json into versions/
    Loader {
        #[command(subcommand)]
        action: LoaderAction,
    },
    /// Manage instances (create, show, set, clone, remove)
    Instance {
        #[command(subcommand)]
        action: InstanceAction,
    },
    /// Instance mods: list, check, enable/disable
    Mods {
        #[command(subcommand)]
        action: ModsAction,
    },
}

#[derive(Subcommand)]
enum LoaderAction {
    /// List loader versions available for a Minecraft version
    List {
        /// fabric / quilt / neoforge / forge
        kind: String,
        /// Minecraft version id, e.g. 26.3
        #[arg(long)]
        for_version: String,
    },
    /// Install a loader (defaults to the latest stable version)
    Install {
        /// fabric / quilt / neoforge / forge
        kind: String,
        /// Minecraft version id, e.g. 26.3
        #[arg(long)]
        for_version: String,
        /// Loader version, e.g. 0.20.1; defaults to the latest stable
        #[arg(long)]
        loader_version: Option<String>,
    },
}

#[derive(Subcommand)]
enum InstanceAction {
    /// Create an instance
    Create {
        /// Instance name (also the directory name); spaces and CJK are allowed
        name: String,
        /// Minecraft version id, e.g. 26.3 or 1.12.2
        #[arg(long)]
        version: String,
        /// Memory in MB; inherits the global value when omitted
        #[arg(long)]
        memory: Option<u32>,
        /// Java: major version (e.g. 8) or a java path
        #[arg(long)]
        java: Option<String>,
        /// Loader: none / fabric / quilt / neoforge / forge
        #[arg(long)]
        loader: Option<String>,
        /// Loader version; defaults to the latest stable
        #[arg(long)]
        loader_version: Option<String>,
    },
    /// List instances
    List,
    /// Show instance details, including inherited values
    Show { name: String },
    /// Edit instance fields as key=value (use clear to restore inheritance)
    Set {
        name: String,
        /// e.g. memory=8192 java=8 jvm-args="-XX:+UseG1GC;" width=1920 height=1080
        #[arg(required = true, num_args = 1..)]
        edits: Vec<String>,
    },
    /// Clone an instance (mods are hard-linked by default; --copy copies everything)
    Clone {
        source: String,
        target: String,
        /// Copy everything instead of hard-linking mods
        #[arg(long)]
        copy: bool,
    },
    /// Delete an instance including saves and mods
    Remove {
        name: String,
        /// Confirm deletion
        #[arg(long)]
        yes: bool,
    },
    /// Register an existing bare version directory as an instance
    Adopt {
        name: String,
        /// Version id; defaults to the directory name
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
enum ModsAction {
    /// List mods in the instance mods directory
    List {
        /// Instance name
        instance: String,
        /// Print JSON (for the future GUI and scripts)
        #[arg(long)]
        json: bool,
    },
    /// Check duplicate ids, dependencies, and declared conflicts
    Check {
        /// Instance name
        instance: String,
    },
    /// Enable a disabled mod (file name)
    Enable { instance: String, file: String },
    /// Disable a mod (file name)
    Disable { instance: String, file: String },
}

/// CLI 入口：解析参数、初始化日志与语言、分发到各命令模块。
pub async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // 目录解析失败也要能打日志，所以用 Option 降级成只有终端输出。
    let paths = Paths::resolve().ok();
    let _log = logging::init(cli.verbose, paths.as_ref())?;

    // 语言优先级：--language > config.toml 的 language > 系统。
    let language = match cli.language.as_deref() {
        Some(tag) => Language::parse(tag)
            .ok_or_else(|| anyhow::anyhow!(tr!("cli-lang-unsupported", tag = tag)))?,
        None => paths
            .as_ref()
            .map(|paths| Config::load(&paths.config_file()))
            .and_then(|config| config.language)
            .as_deref()
            .and_then(Language::parse)
            .unwrap_or_else(Language::detect),
    };
    i18n::init(language);

    tracing::debug!(
        version = env!("CARGO_PKG_VERSION"),
        verbose = cli.verbose,
        language = language.tag(),
        "starting launcher"
    );

    match cli.command {
        Some(Command::Platform) => {
            system::platform();
            Ok(())
        }
        Some(Command::Paths) => system::paths(paths),
        Some(Command::Versions { all }) => system::versions(paths, all).await,
        Some(Command::Java { for_version }) => system::java(paths, for_version).await,
        Some(Command::Runtime {
            component,
            for_version,
        }) => system::runtime(paths, component, for_version).await,
        Some(Command::Fetch { id }) => system::fetch(paths, &id).await,
        Some(Command::Login) => account::login(paths).await,
        Some(Command::Accounts) => account::list(paths),
        Some(Command::Launch {
            target,
            version,
            username,
            offline,
            dry_run,
        }) => launch::run(paths, target, version, username, offline, dry_run).await,
        Some(Command::Loader { action }) => loader::run(paths, action).await,
        Some(Command::Instance { action }) => instance::run(paths, action).await,
        Some(Command::Mods { action }) => mods::run(paths, action),
        None => {
            Cli::command().about(tr!("app-title")).print_help()?;
            println!();
            Ok(())
        }
    }
}
