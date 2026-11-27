//! 实例管理：一个实例就是 `<data>/instances/<名字>/` 这个目录，目录本身是 gameDir
//! （存档、mods、options.txt 都在里面），元数据存在目录里的 `mc_launcher.toml`。
//!
//! 继承规则：toml 里所有可配置字段都是 `Option`，没写（缺字段）就回落到全局
//! `config.toml`。所以「动态」是默认行为：改全局会影响到所有没覆盖的实例；
//! 想固定下来就在实例里显式写一份。
//!
//! 目录名就是实例名，不加哈希：实例是用户自己维护的目录，数量少，名字要可读。
//! 创建时会做名称校验（路径分隔符、Windows 保留名、长度、大小写重名）。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::core::config::{Config, Paths, atomic_write};

/// 实例元数据文件名，放在实例目录（也就是 gameDir）里。
pub const INSTANCE_FILE: &str = "mc_launcher.toml";
/// 实例配置格式版本。
pub const INSTANCE_VERSION: u32 = 1;
/// 实例名最大字符数（按字符计，不按字节）。
pub const MAX_NAME_LEN: usize = 64;

/// 加载器类型。M4 之前只认 `None`，其余先占位，避免以后改格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoaderKind {
    #[default]
    None,
    Fabric,
    Quilt,
    NeoForge,
    Forge,
}

impl LoaderKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Vanilla",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::NeoForge => "NeoForge",
            Self::Forge => "Forge",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "vanilla" => Some(Self::None),
            "fabric" => Some(Self::Fabric),
            "quilt" => Some(Self::Quilt),
            "neoforge" | "neo-forge" => Some(Self::NeoForge),
            "forge" => Some(Self::Forge),
            _ => None,
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

fn default_instance_version() -> u32 {
    INSTANCE_VERSION
}

/// 实例元数据。所有可继承字段都是 `Option`，`None` = 用全局配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    #[serde(default = "default_instance_version")]
    pub instance_version: u32,
    /// 实例名。和目录名保持一致，读出来时以目录名为准。
    #[serde(default)]
    pub name: String,
    /// 原版版本 id，例如 `26.3` / `1.12.2`。
    pub version: String,
    #[serde(default, skip_serializing_if = "LoaderKind::is_none")]
    pub loader: LoaderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_version: Option<String>,

    /// 直接指定 java 可执行文件或 JRE 根目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_path: Option<PathBuf>,
    /// 锁定 Java 主版本（8 / 17 / 21 / 25），不写就按版本要求自动挑。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_major: Option<u32>,

    /// 实例显式选择「自动分配」：按本实例的加载器情况自动算，不跟随全局的具体数值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    /// 手动模式下的最小堆（-Xms）。`memory_mb == Some(0)` 表示"不设置"，即不传 -Xms/-Xmx。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_min_mb: Option<u32>,
    /// 前置命令（`gamemoderun` / `mangohud` 之类），会排在 java 前面。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_jvm_args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_game_args: Option<Vec<String>>,
    /// 实例自己的环境变量（`KEY=VALUE`）；`None` = 跟随全局。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<String>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fullscreen: Option<bool>,

    /// 覆盖 gameDir（导入外部 `.minecraft` 时用）；不写就是实例目录本身。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_dir: Option<PathBuf>,

    /// 创建时间（Unix 秒）。
    #[serde(default)]
    pub created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played: Option<u64>,
    #[serde(default)]
    pub playtime_secs: u64,
}

/// 把实例配置和全局配置合起来算出的实际启动参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub version: String,
    pub loader: LoaderKind,
    pub loader_version: Option<String>,
    pub java_path: Option<PathBuf>,
    pub java_major: Option<u32>,
    /// 最大堆；`None` 表示不传 `-Xmx`（"不设置"）。
    pub memory_mb: Option<u32>,
    pub memory_min_mb: Option<u32>,
    /// 前置命令（可能为空）。
    pub wrapper: Vec<String>,
    pub extra_jvm_args: Vec<String>,
    pub extra_game_args: Vec<String>,
    /// 传给游戏进程的环境变量（`KEY=VALUE`）。
    pub env: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
    pub game_dir: PathBuf,
}

impl Resolved {
    /// 宽高都 > 0 才当作有效分辨率，否则交给游戏默认值。
    pub fn resolution(&self) -> Option<(u32, u32)> {
        (self.width > 0 && self.height > 0).then_some((self.width, self.height))
    }
}

/// 实例目录：`<data>/instances/<名字>`。
pub fn instance_dir(paths: &Paths, name: &str) -> PathBuf {
    paths.instances_dir().join(name)
}

/// 校验实例名。允许中文、空格，不允许路径分隔符和 Windows 保留名。
pub fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("instance name must not be empty");
    }
    if name.trim() != name {
        bail!("instance name must not have leading or trailing whitespace");
    }
    if name.chars().count() > MAX_NAME_LEN {
        bail!("instance name is too long (at most {MAX_NAME_LEN} characters)");
    }
    if name == "." || name == ".." {
        bail!("instance name must not be `.` or `..`");
    }
    if name.starts_with('.') {
        bail!("instance name must not start with `.`");
    }
    if name.chars().any(char::is_control) {
        bail!("instance name must not contain control characters");
    }
    if name
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        bail!(
            "instance name must not contain path separators or Windows-reserved characters (/ \\ : * ? \" < > |)"
        );
    }

    // Windows 保留设备名，与扩展名无关，大小写不敏感。
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        bail!("`{name}` is a Windows reserved name; choose another name");
    }
    if stem.len() == 4 && matches!(&stem[..3], "COM" | "LPT") && stem.as_bytes()[3].is_ascii_digit()
    {
        bail!("`{name}` is a Windows reserved name; choose another name");
    }
    Ok(())
}

/// 读实例目录里的元数据。目录里没有 `mc_launcher.toml` 返回 `None`（老式裸版本目录）；
/// 文件解析失败只警告并返回 `None`，不让一个坏文件拖垮整个列表。
pub fn load_dir(dir: &Path) -> Result<Option<Instance>> {
    let file = dir.join(INSTANCE_FILE);
    if !file.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("failed to read instance config: {}", file.display()))?;
    match toml::from_str::<Instance>(&text) {
        Ok(mut instance) => {
            if instance.instance_version > INSTANCE_VERSION {
                warn!(
                    path = %file.display(),
                    file_version = instance.instance_version,
                    supported = INSTANCE_VERSION,
                    "instance config version is newer than supported; reading in compatibility mode"
                );
            }
            if instance.name.is_empty()
                && let Some(name) = dir.file_name()
            {
                instance.name = name.to_string_lossy().into_owned();
            }
            Ok(Some(instance))
        }
        Err(err) => {
            warn!(path = %file.display(), error = %err, "failed to parse instance config; ignoring");
            Ok(None)
        }
    }
}

/// `instance list` 的一行：带元数据的实例，或者还没登记的老式目录。
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub dir: PathBuf,
    pub instance: Option<Instance>,
}

impl Entry {
    pub fn is_legacy(&self) -> bool {
        self.instance.is_none()
    }

    pub fn version(&self) -> &str {
        match &self.instance {
            Some(instance) => &instance.version,
            None => &self.name,
        }
    }
}

/// 列出所有子目录；没有元数据的标记成 legacy。
pub fn list(paths: &Paths) -> Result<Vec<Entry>> {
    let root = paths.instances_dir();
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&root)
        .with_context(|| format!("failed to read directory: {}", root.display()))?
    {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        entries.push(Entry {
            instance: load_dir(&dir)?,
            name: entry.file_name().to_string_lossy().into_owned(),
            dir,
        });
    }
    // 玩过的在前（最近玩的更前），没玩过的按创建时间倒序排后面，同时间再按名字。
    entries.sort_by(|a, b| {
        let recency = |entry: &Entry| match entry.instance.as_ref() {
            Some(instance) => (
                instance.last_played.is_some(),
                instance.last_played.unwrap_or(instance.created),
            ),
            None => (false, 0),
        };
        recency(b)
            .cmp(&recency(a))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// 这个名字是否已经被占用（大小写不敏感）。
pub fn name_taken(paths: &Paths, name: &str) -> Result<bool> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(false);
    }
    Ok(find_case_insensitive(paths, name)?.is_some())
}

/// 判断是否已经有同名目录（大小写不敏感，防 Linux 上 `Test` / `test` 拷到 Windows 撞车）。
fn find_case_insensitive(paths: &Paths, name: &str) -> Result<Option<PathBuf>> {
    let root = paths.instances_dir();
    if !root.is_dir() {
        return Ok(None);
    }
    let wanted = name.to_lowercase();
    for entry in std::fs::read_dir(&root)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().to_lowercase() == wanted {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `instance create` 的可选项，没给就用全局默认（不写进 toml）。
#[derive(Debug, Clone, Default)]
pub struct CreateOptions {
    pub memory_mb: Option<u32>,
    pub java_path: Option<PathBuf>,
    pub java_major: Option<u32>,
    pub loader: LoaderKind,
    pub loader_version: Option<String>,
}

impl Instance {
    /// 把实例配置和全局配置合并。
    pub fn resolve(&self, config: &Config, dir: &Path) -> Resolved {
        let mut extra_jvm_args = config.extra_jvm_args.clone();
        if let Some(extra) = &self.extra_jvm_args {
            extra_jvm_args.extend(extra.iter().cloned());
        }
        let mut extra_game_args = config.extra_game_args.clone();
        if let Some(extra) = &self.extra_game_args {
            extra_game_args.extend(extra.iter().cloned());
        }
        let demand = if self.loader.is_none() {
            crate::core::config::MemoryDemand::Vanilla
        } else {
            crate::core::config::MemoryDemand::Modded
        };
        Resolved {
            version: self.version.clone(),
            loader: self.loader,
            loader_version: self.loader_version.clone(),
            // 空路径是「实例显式选了自动选择」的哨兵：效果同不指定，要走自动挑选。
            java_path: self
                .java_path
                .clone()
                .filter(|path| !path.as_os_str().is_empty())
                .or_else(|| config.java_path.clone()),
            java_major: self.java_major.or(config.java_major),
            // 0 是"不指定分配"的哨兵：不传 -Xmx，交给 JVM 默认。
            // 实例没显式设内存时，走全局的内存模式（自动策略会看有没有加载器）。
            // 实例显式选了「自动分配」：按本实例的需求现算，不受全局具体数值影响。
            memory_mb: if self.memory_auto == Some(true) {
                config.memory_max_for(demand)
            } else {
                match self.memory_mb {
                    Some(0) => None,
                    Some(max) => Some(max),
                    None => config.memory_max_for(demand),
                }
            },
            memory_min_mb: if self.memory_auto == Some(true) {
                config.memory_min_for(demand)
            } else {
                match self.memory_mb {
                    // 实例显式关了内存限制，也就没有最小堆。
                    Some(0) => None,
                    Some(_) => self.memory_min_mb,
                    None => config.memory_min_for(demand),
                }
            },
            wrapper: self
                .wrapper
                .clone()
                .unwrap_or_else(|| config.wrapper.clone()),
            extra_jvm_args,
            extra_game_args,
            env: self.env.clone().unwrap_or_else(|| config.env.clone()),
            width: self.width.unwrap_or(config.width),
            height: self.height.unwrap_or(config.height),
            fullscreen: self.fullscreen.unwrap_or(config.fullscreen),
            game_dir: self.game_dir.clone().unwrap_or_else(|| dir.to_path_buf()),
        }
    }

    /// 写到 `dir/mc_launcher.toml`（原子写）。
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create instance directory: {}", dir.display()))?;
        let text = toml::to_string_pretty(self)?;
        atomic_write(&dir.join(INSTANCE_FILE), text.as_bytes()).with_context(|| {
            format!(
                "failed to write instance config: {}",
                dir.join(INSTANCE_FILE).display()
            )
        })?;
        Ok(())
    }

    pub fn dir(&self, paths: &Paths) -> PathBuf {
        instance_dir(paths, &self.name)
    }
}

/// 建一个新实例目录。名字重复（含大小写变体）会报错。
pub fn create(
    paths: &Paths,
    name: &str,
    version: &str,
    options: CreateOptions,
) -> Result<Instance> {
    validate_name(name)?;
    if version.trim().is_empty() {
        bail!("instance {name} version must not be empty");
    }
    if let Some(existing) = find_case_insensitive(paths, name)? {
        bail!(
            "a directory with the same name already exists: {}; choose another name",
            existing.to_string_lossy()
        );
    }

    let instance = Instance {
        instance_version: INSTANCE_VERSION,
        name: name.to_owned(),
        version: version.trim().to_owned(),
        loader: options.loader,
        loader_version: options.loader_version,
        java_path: options.java_path,
        java_major: options.java_major,
        memory_auto: None,
        env: None,
        memory_mb: options.memory_mb,
        memory_min_mb: None,
        wrapper: None,
        extra_jvm_args: None,
        extra_game_args: None,
        width: None,
        height: None,
        fullscreen: None,
        game_dir: None,
        created: now_secs(),
        last_played: None,
        playtime_secs: 0,
    };
    instance.save(&instance_dir(paths, name))?;
    info!(
        instance = name,
        version = instance.version,
        "instance created"
    );
    Ok(instance)
}

/// 按名字找实例；没登记的老式目录会被明确提示去 adopt。
pub fn find(paths: &Paths, name: &str) -> Result<Instance> {
    validate_name(name)?;
    let dir = instance_dir(paths, name);
    if !dir.is_dir() {
        bail!("instance does not exist: {name}");
    }
    match load_dir(&dir)? {
        Some(instance) => Ok(instance),
        None => bail!(
            "directory {} has no {INSTANCE_FILE} yet; run `mc_launcher instance adopt {name} --version <version id>`",
            dir.display()
        ),
    }
}

/// 把已有的裸版本目录原地登记成实例：不搬数据，只补一份 toml。
pub fn adopt(paths: &Paths, name: &str, version: Option<&str>) -> Result<Instance> {
    validate_name(name)?;
    let dir = instance_dir(paths, name);
    if !dir.is_dir() {
        bail!("directory does not exist: {}", dir.display());
    }
    if load_dir(&dir)?.is_some() {
        bail!("instance {name} already has {INSTANCE_FILE}; no need to adopt it again");
    }
    let version = version
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(name)
        .to_owned();
    let instance = Instance {
        instance_version: INSTANCE_VERSION,
        name: name.to_owned(),
        version,
        loader: LoaderKind::None,
        loader_version: None,
        java_path: None,
        java_major: None,
        memory_auto: None,
        memory_mb: None,
        memory_min_mb: None,
        env: None,
        wrapper: None,
        extra_jvm_args: None,
        extra_game_args: None,
        width: None,
        height: None,
        fullscreen: None,
        game_dir: None,
        created: now_secs(),
        last_played: None,
        playtime_secs: 0,
    };
    instance.save(&dir)?;
    info!(
        instance = name,
        version = instance.version,
        "legacy directory adopted as instance"
    );
    Ok(instance)
}

/// 删除实例目录（整个 gameDir，含存档）。调用方要自己先确认。
pub fn remove(paths: &Paths, name: &str) -> Result<()> {
    validate_name(name)?;
    let dir = instance_dir(paths, name);
    if !dir.is_dir() {
        bail!("instance does not exist: {name}");
    }
    // 再保险一次：删除目标必须正好在 instances 下面。
    let root = paths.instances_dir().canonicalize().with_context(|| {
        format!(
            "instances root directory does not exist: {}",
            paths.instances_dir().display()
        )
    })?;
    let target = dir
        .canonicalize()
        .with_context(|| format!("cannot resolve instance directory: {}", dir.display()))?;
    if target.parent() != Some(root.as_path()) {
        bail!(
            "refusing to delete: {} is not under the instances root",
            target.display()
        );
    }
    std::fs::remove_dir_all(&target)
        .with_context(|| format!("failed to delete instance directory: {}", target.display()))?;
    info!(instance = name, "instance deleted");
    Ok(())
}

/// 复制目录：`link_mods` 为真时 `mods/` 下的文件用硬链接（省空间），其余照常复制。
fn copy_dir(src: &Path, dst: &Path, link_mods: bool, in_mods: bool) -> Result<()> {
    std::fs::create_dir_all(dst)
        .with_context(|| format!("failed to create directory: {}", dst.display()))?;
    for entry in std::fs::read_dir(src)
        .with_context(|| format!("failed to read directory: {}", src.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let child_in_mods = in_mods || entry.file_name() == std::ffi::OsStr::new("mods");

        if file_type.is_symlink() {
            warn!(path = %from.display(), "skipping symlink (not followed, to avoid pulling in files from outside the directory)");
            continue;
        }
        if file_type.is_dir() {
            copy_dir(&from, &to, link_mods, child_in_mods)?;
        } else if link_mods && child_in_mods {
            if std::fs::hard_link(&from, &to).is_err() {
                std::fs::copy(&from, &to)
                    .with_context(|| format!("failed to copy file: {}", from.display()))?;
            }
        } else {
            std::fs::copy(&from, &to)
                .with_context(|| format!("failed to copy file: {}", from.display()))?;
        }
    }
    Ok(())
}

/// 克隆实例：默认 `mods/` 硬链接、其余复制（存档等可变文件绝不硬链）。
pub fn clone(paths: &Paths, source: &str, target: &str, link_mods: bool) -> Result<Instance> {
    let source_instance = find(paths, source)?;
    validate_name(target)?;
    if find_case_insensitive(paths, target)?.is_some() {
        bail!("a directory with the same name already exists: {target}; choose another name");
    }
    let from = instance_dir(paths, source);
    let to = instance_dir(paths, target);
    copy_dir(&from, &to, link_mods, false)?;

    let mut instance = source_instance;
    instance.name = target.to_owned();
    instance.created = now_secs();
    instance.last_played = None;
    instance.playtime_secs = 0;
    instance.save(&to)?;
    info!(from = source, to = target, link_mods, "instance cloned");
    Ok(instance)
}

/// `instance set` 的字段修改。外层 `Option` 表示「这次改没改这个字段」，
/// 内层 `Option` 表示「改成具体值」还是「清掉覆盖、回到继承」。
#[derive(Debug, Clone, Default)]
pub struct Edits {
    pub version: Option<String>,
    pub loader: Option<LoaderKind>,
    pub loader_version: Option<Option<String>>,
    pub java_path: Option<Option<PathBuf>>,
    pub java_major: Option<Option<u32>>,
    pub memory_auto: Option<Option<bool>>,
    pub memory_mb: Option<Option<u32>>,
    pub memory_min_mb: Option<Option<u32>>,
    pub wrapper: Option<Option<Vec<String>>>,
    pub extra_jvm_args: Option<Option<Vec<String>>>,
    pub extra_game_args: Option<Option<Vec<String>>>,
    pub env: Option<Option<Vec<String>>>,
    pub width: Option<Option<u32>>,
    pub height: Option<Option<u32>>,
    pub fullscreen: Option<Option<bool>>,
}

impl Edits {
    fn is_empty(&self) -> bool {
        self.version.is_none()
            && self.loader.is_none()
            && self.loader_version.is_none()
            && self.java_path.is_none()
            && self.java_major.is_none()
            && self.memory_auto.is_none()
            && self.memory_mb.is_none()
            && self.memory_min_mb.is_none()
            && self.wrapper.is_none()
            && self.extra_jvm_args.is_none()
            && self.extra_game_args.is_none()
            && self.env.is_none()
            && self.width.is_none()
            && self.height.is_none()
            && self.fullscreen.is_none()
    }
}

/// 把 `key=value` 列表解析成 [`Edits`]，值写 `clear`（或留空）表示清掉覆盖。
pub fn parse_edits(pairs: &[String]) -> Result<Edits> {
    let mut edits = Edits::default();
    for pair in pairs {
        let Some((key, value)) = pair.split_once('=') else {
            bail!("expected key=value, e.g. memory=8192; got `{pair}`");
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        let clear = value.is_empty() || value.eq_ignore_ascii_case("clear");
        match key.as_str() {
            "version" => {
                if clear {
                    bail!("version cannot be cleared");
                }
                edits.version = Some(value.to_owned());
            }
            "loader" => {
                if clear {
                    edits.loader = Some(LoaderKind::None);
                } else {
                    edits.loader = Some(
                        LoaderKind::parse(value)
                            .with_context(|| format!("unknown loader: {value}"))?,
                    );
                }
            }
            "loader-version" | "loader_version" => {
                edits.loader_version = Some((!clear).then(|| value.to_owned()));
            }
            "java" => {
                if clear {
                    edits.java_path = Some(None);
                    edits.java_major = Some(None);
                } else if let Ok(major) = value.parse::<u32>() {
                    edits.java_path = Some(None);
                    edits.java_major = Some(Some(major));
                } else {
                    edits.java_major = Some(None);
                    edits.java_path = Some(Some(PathBuf::from(value)));
                }
            }
            "memory" | "memory_mb" => {
                edits.memory_mb = Some(if clear {
                    None
                } else {
                    Some(parse_u32("memory", value)?)
                });
            }
            "jvm-args" | "jvm_args" => {
                edits.extra_jvm_args = Some(if clear { None } else { Some(split_args(value)) });
            }
            "game-args" | "game_args" => {
                edits.extra_game_args = Some(if clear { None } else { Some(split_args(value)) });
            }
            "env" => {
                edits.env = Some(if clear { None } else { Some(split_args(value)) });
            }
            "width" => {
                edits.width = Some(if clear {
                    None
                } else {
                    Some(parse_u32("width", value)?)
                });
            }
            "height" => {
                edits.height = Some(if clear {
                    None
                } else {
                    Some(parse_u32("height", value)?)
                });
            }
            "fullscreen" => {
                edits.fullscreen = Some(if clear {
                    None
                } else {
                    Some(match value.to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" | "on" => true,
                        "false" | "0" | "no" | "off" => false,
                        _ => bail!("fullscreen must be true/false; got `{value}`"),
                    })
                });
            }
            other => bail!(
                "unknown field: {other} (available: version loader loader-version java memory jvm-args game-args env width height fullscreen)"
            ),
        }
    }
    if edits.is_empty() {
        bail!("no fields to change; expected key=value, e.g. `memory=8192`");
    }
    Ok(edits)
}

fn parse_u32(field: &str, value: &str) -> Result<u32> {
    value
        .parse::<u32>()
        .with_context(|| format!("{field} must be an integer; got `{value}`"))
}

/// 参数列表用分号分隔，避免和参数内部的空格打架。
fn split_args(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 应用修改并落盘。
pub fn edit(paths: &Paths, name: &str, edits: &Edits) -> Result<Instance> {
    let dir = instance_dir(paths, name);
    let mut instance = find(paths, name)?;
    if let Some(version) = &edits.version {
        if version.trim().is_empty() {
            bail!("version must not be empty");
        }
        instance.version = version.trim().to_owned();
    }
    if let Some(loader) = edits.loader {
        instance.loader = loader;
    }
    if let Some(value) = &edits.loader_version {
        instance.loader_version = value.clone();
    }
    if let Some(value) = &edits.java_path {
        instance.java_path = value.clone();
    }
    if let Some(value) = edits.java_major {
        instance.java_major = value;
    }
    if let Some(value) = edits.memory_auto {
        instance.memory_auto = value;
    }
    if let Some(value) = edits.memory_mb {
        instance.memory_mb = value;
    }
    if let Some(value) = edits.memory_min_mb {
        instance.memory_min_mb = value;
    }
    if let Some(value) = edits.wrapper.clone() {
        instance.wrapper = value;
    }
    if let Some(value) = &edits.extra_jvm_args {
        instance.extra_jvm_args = value.clone();
    }
    if let Some(value) = &edits.extra_game_args {
        instance.extra_game_args = value.clone();
    }
    if let Some(value) = &edits.env {
        instance.env = value.clone();
    }
    if let Some(value) = edits.width {
        instance.width = value;
    }
    if let Some(value) = edits.height {
        instance.height = value;
    }
    if let Some(value) = edits.fullscreen {
        instance.fullscreen = value;
    }
    instance.save(&dir)?;
    info!(instance = name, "instance config updated");
    Ok(instance)
}

/// 启动成功后记一笔：更新时间戳、累计时长。
/// 游戏刚起来时就记一笔「最近游玩」，不用等退出。
pub fn mark_started(paths: &Paths, name: &str) -> Result<()> {
    let dir = instance_dir(paths, name);
    let mut instance = find(paths, name)?;
    instance.last_played = Some(now_secs());
    instance.save(&dir)?;
    Ok(())
}

pub fn record_launch(paths: &Paths, name: &str, started: u64) -> Result<()> {
    let dir = instance_dir(paths, name);
    let mut instance = find(paths, name)?;
    let now = now_secs();
    instance.last_played = Some(now);
    instance.playtime_secs = instance
        .playtime_secs
        .saturating_add(now.saturating_sub(started));
    instance.save(&dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_home(tag: &str) -> Paths {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "mc_launcher_instance_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Paths::resolve_with(Some(&root)).unwrap()
    }

    fn config_with(memory_mb: u32, jvm: &[&str]) -> Config {
        Config {
            memory_mb,
            // 这里的测试都在验「显式给的值」，所以固定成手动模式。
            memory_mode: Some(crate::core::config::MemoryMode::Manual),
            extra_jvm_args: jvm.iter().map(|s| (*s).to_owned()).collect(),
            ..Config::default()
        }
    }

    #[test]
    fn mark_started_records_the_time_right_away() {
        let paths = temp_home("started");
        create(&paths, "alpha", "26.3", CreateOptions::default()).unwrap();
        assert!(find(&paths, "alpha").unwrap().last_played.is_none());

        mark_started(&paths, "alpha").unwrap();
        let instance = find(&paths, "alpha").unwrap();
        assert!(instance.last_played.is_some());
    }

    #[test]
    fn list_puts_the_most_recently_played_first() {
        let paths = temp_home("order");
        let options = CreateOptions::default();
        create(&paths, "alpha", "26.3", options.clone()).unwrap();
        create(&paths, "bravo", "26.3", options.clone()).unwrap();
        create(&paths, "charlie", "26.3", options).unwrap();

        // 把三个实例的 created 显式设成同一个值，避免依赖真实时钟「碰巧同秒」：
        // 秒级时间戳下连续创建很可能跨秒，那样排序会按 created 倒序而不是名字兜底。
        for name in ["alpha", "bravo", "charlie"] {
            let mut instance = find(&paths, name).unwrap();
            instance.created = 1000;
            instance.save(&instance_dir(&paths, name)).unwrap();
        }
        // created 全相同、都未玩过 → 按名字兜底。
        let names: Vec<_> = list(&paths)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, ["alpha", "bravo", "charlie"]);

        // 让 bravo 变成"最近玩过"，它应该排到最前面。
        let mut bravo = find(&paths, "bravo").unwrap();
        bravo.last_played = Some(now_secs() + 60);
        bravo.save(&instance_dir(&paths, "bravo")).unwrap();

        let names: Vec<_> = list(&paths)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names[0], "bravo", "list was: {names:?}");
    }

    #[test]
    fn accepts_common_names_and_rejects_dangerous_ones() {
        for name in ["26.3 NeoForge", "NeoForge-Client", "My World", "a_b-c"] {
            validate_name(name)
                .unwrap_or_else(|err| panic!("{name} should be a valid name: {err}"));
        }
        for bad in [
            "",
            " ",
            " leading",
            "trailing ",
            "..",
            ".",
            ".hidden",
            "a/b",
            "a\\b",
            "CON",
            "nul",
            "COM1",
            "LPT9",
            "time:line",
            "a\u{1}b",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} should be rejected");
        }
        let long = "x".repeat(MAX_NAME_LEN + 1);
        assert!(validate_name(&long).is_err());
    }

    #[test]
    fn create_list_and_load_roundtrip() {
        let paths = temp_home("roundtrip");
        let created = create(
            &paths,
            "26.3 NeoForge",
            "26.3",
            CreateOptions {
                memory_mb: Some(6144),
                ..CreateOptions::default()
            },
        )
        .unwrap();
        assert_eq!(created.name, "26.3 NeoForge");
        assert_eq!(created.version, "26.3");

        let entries = list(&paths).unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert!(!entry.is_legacy());
        assert_eq!(entry.version(), "26.3");
        assert_eq!(entry.instance.as_ref().unwrap().memory_mb, Some(6144));

        // 再建同名（大小写变体）应失败。
        assert!(create(&paths, "26.3 neoforge", "26.3", CreateOptions::default()).is_err());
        assert!(create(&paths, "another", "26.3", CreateOptions::default()).is_ok());
    }

    #[test]
    fn clearing_memory_override_restores_inheritance() {
        let paths = temp_home("clearmem");
        let mut instance = create(&paths, "clearmem", "1.12.2", CreateOptions::default()).unwrap();
        instance.memory_mb = Some(9900);
        instance.memory_min_mb = Some(4950);
        instance.save(&instance_dir(&paths, "clearmem")).unwrap();

        edit(
            &paths,
            "clearmem",
            &Edits {
                memory_mb: Some(None),
                memory_min_mb: Some(None),
                ..Edits::default()
            },
        )
        .unwrap();

        let reloaded = find(&paths, "clearmem").unwrap();
        assert_eq!(reloaded.memory_mb, None);
        assert_eq!(reloaded.memory_min_mb, None);
        let raw =
            std::fs::read_to_string(instance_dir(&paths, "clearmem").join(INSTANCE_FILE)).unwrap();
        assert!(!raw.contains("memory_mb"));
        assert!(!raw.contains("memory_min_mb"));
    }

    #[test]
    fn zero_memory_means_no_heap_flags() {
        let paths = temp_home("nomem");
        let config = config_with(4096, &[]);
        let mut instance = create(&paths, "nomem", "1.12.2", CreateOptions::default()).unwrap();
        instance.memory_mb = Some(0);
        let resolved = instance.resolve(&config, &instance_dir(&paths, "nomem"));
        assert_eq!(resolved.memory_mb, None);
        assert_eq!(resolved.memory_min_mb, None);
    }

    #[test]
    fn unset_fields_inherit_global_config() {
        let paths = temp_home("inherit");
        let config = config_with(4096, &["-XX:+UseG1GC"]);
        let mut instance = create(&paths, "inherit", "1.12.2", CreateOptions::default()).unwrap();

        let resolved = instance.resolve(&config, &instance_dir(&paths, "inherit"));
        assert_eq!(resolved.memory_mb, Some(4096));
        assert_eq!(resolved.extra_jvm_args, vec!["-XX:+UseG1GC"]);
        assert_eq!(resolved.resolution(), None);
        assert_eq!(resolved.game_dir, instance_dir(&paths, "inherit"));

        instance.memory_mb = Some(8192);
        instance.extra_jvm_args = Some(vec!["-XX:+UseZGC".to_owned()]);
        instance.width = Some(1280);
        instance.height = Some(720);
        instance.save(&instance_dir(&paths, "inherit")).unwrap();
        let reloaded = find(&paths, "inherit").unwrap();
        let resolved = reloaded.resolve(&config, &instance_dir(&paths, "inherit"));
        assert_eq!(resolved.memory_mb, Some(8192));
        assert_eq!(resolved.extra_jvm_args, vec!["-XX:+UseG1GC", "-XX:+UseZGC"]);
        assert_eq!(resolved.resolution(), Some((1280, 720)));
    }

    #[test]
    fn legacy_directory_can_be_adopted_in_place() {
        let paths = temp_home("adopt");
        let dir = instance_dir(&paths, "1.12.2");
        std::fs::create_dir_all(dir.join("saves")).unwrap();
        std::fs::write(dir.join("saves").join("world.dat"), b"data").unwrap();

        assert!(list(&paths).unwrap()[0].is_legacy());
        let instance = adopt(&paths, "1.12.2", Some("1.12.2")).unwrap();
        assert_eq!(instance.version, "1.12.2");
        assert!(!list(&paths).unwrap()[0].is_legacy());
        // 数据没动。
        assert!(dir.join("saves").join("world.dat").is_file());
        // 重复登记要报错。
        assert!(adopt(&paths, "1.12.2", None).is_err());
    }

    #[test]
    fn edits_parse_and_apply() {
        let paths = temp_home("edits");
        create(&paths, "config", "26.3", CreateOptions::default()).unwrap();

        let edits = parse_edits(&[
            "memory=8192".to_owned(),
            "java=8".to_owned(),
            "jvm-args=-XX:+UseG1GC;-XX:+ParallelRefProcEnabled".to_owned(),
            "width=1920".to_owned(),
            "fullscreen=true".to_owned(),
            "loader=neoforge".to_owned(),
        ])
        .unwrap();
        let instance = edit(&paths, "config", &edits).unwrap();
        assert_eq!(instance.memory_mb, Some(8192));
        assert_eq!(instance.java_major, Some(8));
        assert_eq!(instance.java_path, None);
        assert_eq!(instance.loader, LoaderKind::NeoForge);
        assert_eq!(
            instance.extra_jvm_args.as_deref().unwrap(),
            ["-XX:+UseG1GC", "-XX:+ParallelRefProcEnabled"]
        );

        let edits = parse_edits(&["memory=clear".to_owned(), "loader=vanilla".to_owned()]).unwrap();
        let instance = edit(&paths, "config", &edits).unwrap();
        assert_eq!(instance.memory_mb, None);
        assert_eq!(instance.loader, LoaderKind::None);

        assert!(parse_edits(&["memory".to_owned()]).is_err());
        assert!(parse_edits(&["unknown=1".to_owned()]).is_err());
        assert!(parse_edits(&[]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn clone_hardlinks_mods_but_copies_saves() {
        use std::os::unix::fs::MetadataExt;

        let paths = temp_home("clone");
        create(&paths, "source", "26.3", CreateOptions::default()).unwrap();
        let src = instance_dir(&paths, "source");
        std::fs::create_dir_all(src.join("mods")).unwrap();
        std::fs::create_dir_all(src.join("saves")).unwrap();
        std::fs::write(src.join("mods").join("a.jar"), b"jar").unwrap();
        std::fs::write(src.join("saves").join("world.dat"), b"world").unwrap();

        clone(&paths, "source", "copy", true).unwrap();
        let dst = instance_dir(&paths, "copy");
        let src_mod = std::fs::metadata(src.join("mods").join("a.jar")).unwrap();
        let dst_mod = std::fs::metadata(dst.join("mods").join("a.jar")).unwrap();
        assert_eq!(src_mod.ino(), dst_mod.ino(), "mods should be hard links");
        let src_save = std::fs::metadata(src.join("saves").join("world.dat")).unwrap();
        let dst_save = std::fs::metadata(dst.join("saves").join("world.dat")).unwrap();
        assert_ne!(
            src_save.ino(),
            dst_save.ino(),
            "saves must be copied, not share an inode"
        );

        let copy = find(&paths, "copy").unwrap();
        assert_eq!(copy.version, "26.3");
    }

    #[test]
    fn remove_deletes_only_instance_directories() {
        let paths = temp_home("remove");
        create(&paths, "to-delete", "26.3", CreateOptions::default()).unwrap();
        assert!(instance_dir(&paths, "to-delete").is_dir());
        remove(&paths, "to-delete").unwrap();
        assert!(!instance_dir(&paths, "to-delete").exists());
        // 不存在/非法名字都报错。
        assert!(remove(&paths, "to-delete").is_err());
        assert!(remove(&paths, "../..").is_err());
    }

    #[test]
    fn record_launch_accumulates_playtime() {
        let paths = temp_home("playtime");
        create(&paths, "playtime", "26.3", CreateOptions::default()).unwrap();
        let instance = find(&paths, "playtime").unwrap();
        let started = instance.created;
        record_launch(&paths, "playtime", started).unwrap();
        let reloaded = find(&paths, "playtime").unwrap();
        assert!(reloaded.last_played.is_some());
        assert!(reloaded.playtime_secs > 0 || started == now_secs());
    }

    #[test]
    fn broken_toml_is_ignored_with_a_warning() {
        let paths = temp_home("broken");
        let dir = instance_dir(&paths, "broken");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(INSTANCE_FILE), "version = ").unwrap();
        assert!(load_dir(&dir).unwrap().is_none());
        assert!(list(&paths).unwrap()[0].is_legacy());
    }
}
