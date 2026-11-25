//! 配置与目录布局。
//!
//! 目录解析规则：环境变量 `MC_LAUNCHER_HOME` 优先（便携模式，配置和数据都落在同一个根目录
//! 下，便于整个目录打包带走）；没设时用系统标准位置：
//!
//! | 平台    | 配置目录                       | 数据目录                            |
//! |---------|--------------------------------|-------------------------------------|
//! | Linux   | `$XDG_CONFIG_HOME/mc_launcher` | `$XDG_DATA_HOME/mc_launcher`        |
//! | Windows | `%APPDATA%\mc_launcher`        | `%LOCALAPPDATA%\mc_launcher`        |
//! | macOS   | `~/Library/Application Support/mc_launcher` | 同上              |
//!
//! 配置一律「临时文件 + rename」原子落盘：写到一半崩溃不会留下半个 config.toml。

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::Platform;

/// 系统目录下的应用子目录名。
pub const APP_DIR: &str = "mc_launcher";
/// 当前配置文件格式版本，不匹配时走迁移逻辑。
pub const CONFIG_VERSION: u32 = 1;

/// 目录布局。字段对外只读（通过方法取具体路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    /// 按当前环境解析目录。
    pub fn resolve() -> Result<Self> {
        let home = std::env::var_os("MC_LAUNCHER_HOME").map(PathBuf::from);
        Self::resolve_with(home.as_deref())
    }

    /// 显式指定便携根目录，便于单测（避免在测试里改环境变量）。
    pub fn resolve_with(home: Option<&Path>) -> Result<Self> {
        if let Some(root) = home {
            return Ok(Self {
                config_dir: root.to_path_buf(),
                data_dir: root.to_path_buf(),
            });
        }

        let dirs = directories::BaseDirs::new()
            .context("cannot determine system directories (HOME / APPDATA env vars missing)")?;
        Ok(Self {
            config_dir: dirs.config_dir().join(APP_DIR),
            data_dir: dirs.data_local_dir().join(APP_DIR),
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn accounts_file(&self) -> PathBuf {
        self.config_dir.join("accounts.toml")
    }

    pub fn meta_dir(&self) -> PathBuf {
        self.data_dir.join("meta")
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.data_dir.join("versions")
    }

    pub fn libraries_dir(&self) -> PathBuf {
        self.data_dir.join("libraries")
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.data_dir.join("assets")
    }

    pub fn runtimes_dir(&self) -> PathBuf {
        self.data_dir.join("runtimes")
    }

    /// 可以随时删掉的缓存目录（Java 扫描结果等）。
    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache")
    }

    pub fn instances_dir(&self) -> PathBuf {
        self.data_dir.join("instances")
    }

    /// 数据写锁文件：CLI 与 GUI 的写操作共用这一把。
    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join(".lock")
    }

    /// GUI 单实例锁文件。
    pub fn gui_lock_file(&self) -> PathBuf {
        self.data_dir.join(".gui.lock")
    }

    /// GUI 唤醒用的 Unix socket。
    pub fn gui_socket(&self) -> PathBuf {
        self.data_dir.join("gui.sock")
    }

    /// 界面自身的状态文件（窗口大小、最后页面等）。
    pub fn ui_file(&self) -> PathBuf {
        self.config_dir.join("ui.toml")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// 目录清单，供 `ensure` 和诊断用。
    pub fn all_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.config_dir.clone(),
            self.data_dir.clone(),
            self.meta_dir(),
            self.versions_dir(),
            self.libraries_dir(),
            self.assets_dir(),
            self.runtimes_dir(),
            self.instances_dir(),
            self.logs_dir(),
        ]
    }

    /// 建好所有目录。幂等，已有目录不会报错。
    pub fn ensure(&self) -> std::io::Result<()> {
        for dir in self.all_dirs() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

/// 下载源选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// 官方源优先，失败自动回退镜像。
    #[default]
    Auto,
    /// 只用官方源。
    Official,
    /// 只用 BMCLAPI 镜像。
    Bmclapi,
    /// 用 `custom_source` 里指定的基地址。
    Custom,
}

/// 全局配置。字段缺失一律回落到默认值，新字段加进来不会让老配置失效。
/// 全局内存分配模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MemoryMode {
    /// 按物理内存和负载自动算（默认）。
    #[default]
    Auto,
    /// 不传 `-Xmx`/`-Xms`，交给 JVM 默认。
    Unset,
    /// 手动指定上限（可选下限）。
    Manual,
}

/// 自动策略的输入：这一局吃不吃内存（带加载器/模组就算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryDemand {
    Vanilla,
    Modded,
}

/// 自动策略：先给系统留四分之一物理内存（至少 2 GB），剩下的按需求量封顶——
/// 原版 4 GB、带加载器/模组 10 GB，下限 2 GB、上限 16 GB；`-Xms` 取上限的一半（1–4 GB）。
///
/// 返回 `(最小堆, 最大堆)`。这样 32 GB 机器上原版拿 4 GB、整合包拿 10 GB，
/// 8 GB 笔记本上原版 2 GB、整合包吃满预算（6 GB），不会像"物理内存一半"那样把原版也顶到 16 GB。
pub fn auto_memory_mb(total_mb: u64, demand: MemoryDemand) -> (u32, u32) {
    let reserve = (total_mb / 4).max(2048);
    let budget = total_mb.saturating_sub(reserve);
    let cap = match demand {
        MemoryDemand::Vanilla => 4096,
        MemoryDemand::Modded => 10240,
    };
    let max = budget.min(cap).clamp(2048, 16384);
    let max = (max / 256 * 256) as u32;
    let min = (max / 2).clamp(1024, 4096);
    let min = min / 256 * 256;
    (min, max)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 配置格式版本。
    pub config_version: u32,
    /// 下载源。
    pub source: SourceKind,
    /// `SourceKind::Custom` 时的镜像基地址，例如 `https://bmclapi2.bangbang93.com`。
    pub custom_source: Option<String>,
    /// 并发下载数。
    pub concurrency: usize,
    /// 默认分配的最大堆（MB）；`0` 表示不传 `-Xmx`。
    pub memory_mb: u32,
    /// 默认分配的最小堆（MB）；`None` 表示不传 `-Xms`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_min_mb: Option<u32>,
    /// 内存模式；老配置没有这个键，按 `Manual` 处理（保持原来的行为）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mode: Option<MemoryMode>,
    /// 手动指定 java 可执行文件；`None` 表示自动探测。
    pub java_path: Option<PathBuf>,
    /// 手动指定 java 主版本（和 `java_path` 一起用）。
    #[serde(default)]
    pub java_major: Option<u32>,
    /// 手动添加、长期参与扫描的 Java 目录（JRE/JDK 根，里面要有 `bin/java`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub java_homes: Vec<PathBuf>,
    /// 启动前的前置命令（例如 `gamemoderun`），会排在 java 前面。
    #[serde(default)]
    pub wrapper: Vec<String>,
    /// 追加的 JVM 参数。
    #[serde(default)]
    pub extra_jvm_args: Vec<String>,
    /// 追加的游戏参数。
    #[serde(default)]
    pub extra_game_args: Vec<String>,
    /// 传给游戏进程的环境变量，形如 `KEY=VALUE`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// 默认窗口宽；0 表示游戏默认。
    #[serde(default)]
    pub width: u32,
    /// 默认窗口高；0 表示游戏默认。
    #[serde(default)]
    pub height: u32,
    /// 默认是否全屏。
    #[serde(default)]
    pub fullscreen: bool,
    /// 界面语言，例如 `zh-CN` / `en-US`；`None` 表示跟随系统。
    pub language: Option<String>,
    /// 界面主题：`system` / `light` / `dark`。CLI 用不到，但和界面共用这份配置。
    pub theme: String,
}

/// 本机物理内存（MB）。Linux 读 `/proc/meminfo`，其他平台返回 `None`。
pub fn total_memory_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

/// 给 Minecraft 推荐的堆大小：物理内存的一半，夹在 2–16 GB，向下取 256 的倍数。
///
/// 这是个保守值——原版在 4 GB 以内基本够用，整合包才需要往上加，留一半给系统和别的程序。
pub fn suggested_memory_mb() -> u32 {
    let total = total_memory_mb().unwrap_or(8192);
    let half = (total / 2).clamp(2048, 16384);
    (half / 256 * 256) as u32
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            source: SourceKind::Auto,
            custom_source: None,
            concurrency: 8,
            memory_mb: suggested_memory_mb(),
            memory_min_mb: None,
            memory_mode: Some(MemoryMode::Auto),
            java_major: None,
            java_homes: Vec::new(),
            wrapper: Vec::new(),
            extra_game_args: Vec::new(),
            env: Vec::new(),
            width: 0,
            height: 0,
            fullscreen: false,
            java_path: None,
            extra_jvm_args: Vec::new(),
            language: None,
            theme: "system".to_owned(),
        }
    }
}

impl Config {
    /// 当前内存模式；老配置没写这个键时按手动处理。
    pub fn memory_mode(&self) -> MemoryMode {
        self.memory_mode.unwrap_or(MemoryMode::Manual)
    }

    /// 主动选中的最大堆；`0` 当作「不指定分配」（不传 `-Xmx`）。
    pub fn memory_max(&self) -> Option<u32> {
        (self.memory_mb > 0).then_some(self.memory_mb)
    }

    /// 全局模式下这一局实际用的最大堆（自动模式按负载算）。
    pub fn memory_max_for(&self, demand: MemoryDemand) -> Option<u32> {
        self.resolve_memory(demand).1
    }

    /// 全局模式下这一局实际用的最小堆。
    pub fn memory_min_for(&self, demand: MemoryDemand) -> Option<u32> {
        self.resolve_memory(demand).0
    }

    /// 实际要传给 JVM 的 (最小堆, 最大堆)。自动模式下用内置策略。
    pub fn resolve_memory(&self, demand: MemoryDemand) -> (Option<u32>, Option<u32>) {
        match self.memory_mode() {
            MemoryMode::Auto => {
                let (min, max) = auto_memory_mb(total_memory_mb().unwrap_or(8192), demand);
                (Some(min), Some(max))
            }
            MemoryMode::Unset => (None, None),
            MemoryMode::Manual => (self.memory_min(), self.memory_max()),
        }
    }

    /// 全局最小堆；没配就是不传 `-Xms`。
    pub fn memory_min(&self) -> Option<u32> {
        self.memory_min_mb.filter(|value| *value > 0)
    }

    /// 读配置。文件不存在返回默认值；解析失败返回默认值，并把坏文件备份成 `.bak`。
    pub fn load(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to read config, falling back to defaults");
                return Self::default();
            }
        };

        match toml::from_str::<Config>(&text) {
            Ok(config) => {
                if config.config_version > CONFIG_VERSION {
                    warn!(
                        found = config.config_version,
                        supported = CONFIG_VERSION,
                        "config version is newer than supported, possibly written by a newer launcher"
                    );
                }
                config
            }
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to parse config, falling back to defaults");
                let backup = with_suffix(path, ".bak");
                match std::fs::rename(path, &backup) {
                    Ok(()) => info!(backup = %backup.display(), "corrupt config backed up"),
                    Err(err) => warn!(error = %err, "failed to back up corrupt config"),
                }
                Self::default()
            }
        }
    }

    /// 原子写回配置文件。
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("failed to serialize config")?;
        atomic_write(path, text.as_bytes()).context("failed to write config")?;
        Ok(())
    }
}

/// 临时文件名里带上 pid 和一个自增序号：同一个配置文件被两个进程/两个线程
/// 同时保存时，不会互相覆盖写了一半的临时文件。
fn unique_tmp_path(parent: &Path, file_name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()))
}

/// 同目录写临时文件再 rename，保证要么是旧内容要么是新内容。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = unique_tmp_path(parent, &file_name);
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// 原子写入并把权限收到仅属主可读写（账号文件用）。
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = unique_tmp_path(parent, &file_name);
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    Platform::restrict_private(&tmp)?;

    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// `config.toml` → `config.toml.bak`，不依赖 `with_extension` 的替换语义。
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_owned();
    raw.push(suffix);
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mc_launcher_test_{tag}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn portable_home_uses_single_root() {
        let home = temp_home("portable");
        let paths = Paths::resolve_with(Some(&home)).unwrap();

        assert_eq!(paths.config_dir, home);
        assert_eq!(paths.data_dir, home);
        assert_eq!(paths.config_file(), home.join("config.toml"));
        assert_eq!(paths.instances_dir(), home.join("instances"));

        paths.ensure().unwrap();
        assert!(paths.instances_dir().is_dir());
        assert!(paths.logs_dir().is_dir());

        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn system_layout_appends_app_dir() {
        // 只验证形状，不验证具体系统路径（那取决于跑测试的机器）。
        let paths = Paths::resolve_with(None).unwrap();
        assert!(paths.config_dir.ends_with(APP_DIR));
        assert!(paths.data_dir.ends_with(APP_DIR));
    }

    #[test]
    fn missing_config_gives_defaults() {
        let home = temp_home("missing");
        let path = Paths::resolve_with(Some(&home)).unwrap().config_file();
        assert_eq!(Config::load(&path), Config::default());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn config_roundtrip() {
        let home = temp_home("roundtrip");
        let path = Paths::resolve_with(Some(&home)).unwrap().config_file();

        let config = Config {
            concurrency: 4,
            source: SourceKind::Custom,
            custom_source: Some("https://example.com/mirror".into()),
            ..Config::default()
        };
        config.save(&path).unwrap();

        assert_eq!(Config::load(&path), config);

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("source = \"custom\""),
            "actual content:\n{text}"
        );

        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn corrupt_config_is_backed_up() {
        let home = temp_home("corrupt");
        let path = Paths::resolve_with(Some(&home)).unwrap().config_file();
        std::fs::write(&path, "this is not TOML [[[").unwrap();

        assert_eq!(Config::load(&path), Config::default());
        assert!(!path.exists());
        assert!(with_suffix(&path, ".bak").exists());

        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn atomic_write_replaces_and_cleans_tmp() {
        let home = temp_home("atomic");
        let path = home.join("config.toml");

        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        let leftovers: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        std::fs::remove_dir_all(&home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_write_sets_mode() {
        use std::os::unix::fs::PermissionsExt;

        let home = temp_home("private");
        let path = home.join("accounts.toml");
        atomic_write_private(&path, b"token").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn auto_memory_fits_the_machine_and_the_load() {
        use super::{MemoryDemand, auto_memory_mb};

        // 32 GB：原版 4 GB、模组 10 GB，最小堆各取一半（封顶 4 GB）。
        assert_eq!(auto_memory_mb(32_661, MemoryDemand::Vanilla), (2048, 4096));
        assert_eq!(auto_memory_mb(32_661, MemoryDemand::Modded), (4096, 10240));

        // 8 GB：给系统留 2 GB，模组只能拿 6 GB，最小堆 3 GB。
        assert_eq!(auto_memory_mb(8192, MemoryDemand::Modded), (3072, 6144));
        // 4 GB：预算 2 GB，原版就顶到 2 GB。
        assert_eq!(auto_memory_mb(4096, MemoryDemand::Vanilla), (1024, 2048));
        // 极小内存也不会算出 0 或负数。
        assert_eq!(auto_memory_mb(1024, MemoryDemand::Vanilla), (1024, 2048));
    }

    #[test]
    fn memory_mode_resolves_what_gets_passed_to_the_jvm() {
        use super::{Config, MemoryDemand, MemoryMode};

        let mut config = Config {
            memory_mode: Some(MemoryMode::Unset),
            ..Config::default()
        };
        assert_eq!(config.resolve_memory(MemoryDemand::Vanilla), (None, None));

        config.memory_mode = Some(MemoryMode::Manual);
        config.memory_mb = 6144;
        config.memory_min_mb = Some(2048);
        assert_eq!(
            config.resolve_memory(MemoryDemand::Vanilla),
            (Some(2048), Some(6144))
        );
        // 手动模式写 0 = 等于「不指定分配」。
        config.memory_mb = 0;
        config.memory_min_mb = Some(0);
        assert_eq!(config.resolve_memory(MemoryDemand::Vanilla), (None, None));

        // 老配置没有 mode 键，按手动读。
        config.memory_mode = None;
        assert_eq!(config.memory_mode(), MemoryMode::Manual);
    }
}
