//! 界面 <-> 后台线程之间传的话。
//!
//! 后台只认这几个枚举，界面也只从 [`Event`] 里更新状态——中间没有共享的可变状态。

use std::path::PathBuf;

use crate::core::instance::LoaderKind;
use crate::core::progress::Progress;

/// 任务编号，界面自己发号。
pub type TaskId = u64;

/// 任务种类。决定图标、能不能取消、要不要串行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    InstallVersion,
    InstallLoader,
    DownloadAssets,
    DownloadRuntime,
    ScanMods,
    /// 从市场下载并安装模组（含依赖）。
    InstallMods,
    ImportModpack,
    Run,
    Login,
    /// 批量检查已安装模组有没有新版本（「更新」按钮 / 弹窗里的「刷新」）。
    CheckModUpdates,
    /// 执行已检查到的更新：逐个下载新版本、备份旧文件。
    UpdateMods,
    Other,
}

impl TaskKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::InstallVersion => "安装版本",
            Self::InstallLoader => "安装加载器",
            Self::DownloadAssets => "下载资源",
            Self::DownloadRuntime => "下载 Java",
            Self::ScanMods => "扫描模组",
            Self::InstallMods => "安装模组",
            Self::ImportModpack => "导入整合包",
            Self::Run => "启动游戏",
            Self::Login => "登录",
            Self::CheckModUpdates => "检查更新",
            Self::UpdateMods => "更新模组",
            Self::Other => "任务",
        }
    }

    /// 下载类任务抢同一份带宽和同一个数据目录，全局串行。
    pub fn is_download(self) -> bool {
        matches!(
            self,
            Self::InstallVersion
                | Self::InstallLoader
                | Self::DownloadAssets
                | Self::DownloadRuntime
                | Self::InstallMods
                | Self::UpdateMods
                | Self::ImportModpack
        )
    }
}

/// 任务状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl TaskState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// 界面发给后台的动作。
#[derive(Debug)]
pub enum Command {
    /// 保存实例设置。
    SaveInstance {
        name: String,
        edits: Box<crate::core::instance::Edits>,
    },
    /// 把扫描认出的项目身份补写进实例关系缓存。
    ///
    /// sha1 要在后台算（整份 jar 读一遍很慢），界面线程只负责挑出
    /// 「已经认出平台项目、但关系缓存里还没有」的文件名和绝对路径。
    RelationsBackfill {
        /// 实例根目录，关系缓存写在 `<instance>/.mc_launcher/cache/relations.json`。
        instance_dir: PathBuf,
        /// `(文件名, 绝对路径)`。
        files: Vec<(String, PathBuf)>,
        /// 已经不在 `mods/` 里的文件名：顺手从缓存里摘掉，让陈旧记录自愈。
        stale: Vec<String>,
    },
    /// 启动一个实例（缺什么补什么）。
    Launch { task: TaskId, instance: String },
    /// 请求取消（下载中立刻停，游戏里等于 kill）。
    Cancel { task: TaskId },
    /// 删除实例（连同目录里的存档、模组）。
    DeleteInstance { name: String },
    /// 重新读实例列表。
    RefreshInstances,
    /// 配置变了，重新读。
    ReloadConfig,
    /// 拉原版版本清单（本地缓存优先）。
    LoadManifest,
    /// 查某个原版版本能装哪些加载器版本。
    LoaderVersions {
        kind: LoaderKind,
        minecraft: String,
        /// 界面发的请求号，回来时对不上就丢掉。
        request: u64,
        /// 跳过缓存，真的联网重取。
        force: bool,
    },
    /// 新建实例（只写 `mc_launcher.toml`，第一次启动才下载）。
    CreateInstance {
        task: TaskId,
        name: String,
        version: String,
        loader: LoaderKind,
        loader_version: Option<String>,
    },
    /// 读一个整合包，只做识别，不落盘（预览弹窗用）。
    LoadModpack { request: u64, path: PathBuf },
    /// 真的开始导入：建实例 + 装加载器 + 下文件。
    ImportModpack {
        task: TaskId,
        request: u64,
        path: PathBuf,
        name: String,
    },
    /// 重新读 `accounts.toml`。
    LoadAccounts,
    /// 设备码登录。`request` 是界面发的编号，用来丢弃过期的回包。
    Login { request: u64 },
    /// 放弃正在等的设备码登录。
    CancelLogin { request: u64 },
    /// 把某个账号设成默认。
    SetDefaultAccount { uuid: String },
    /// 删掉某个账号。
    RemoveAccount { uuid: String },
    /// 用 refresh token 给某个账号换一张新票。
    RefreshAccount { uuid: String },
    /// 批量启用/禁用已安装的模组（按稳定键，去掉 `.disabled` 的文件名）。
    SetModsEnabled {
        instance: String,
        dir: PathBuf,
        keys: Vec<String>,
        enabled: bool,
    },
    /// 批量删除已安装的模组。
    DeleteMods {
        instance: String,
        dir: PathBuf,
        /// 实例根目录，删成功后顺带摘掉关系缓存里对应的记录。
        instance_dir: PathBuf,
        keys: Vec<String>,
    },
    /// 把拖进来的 jar / zip 复制进实例的 `mods/`（重名自动加序号）。
    InstallMods {
        instance: String,
        dir: PathBuf,
        files: Vec<PathBuf>,
    },
    /// 在 Modrinth / CurseForge 上搜一页模组。
    MarketSearch {
        request: u64,
        query: Box<crate::core::market::MarketQuery>,
    },
    /// 拉某个平台的可选分类。
    MarketCategories {
        request: u64,
        platform: crate::core::market::MarketPlatform,
        game_version: String,
        loader: Option<LoaderKind>,
    },
    /// 拉市场可选的游戏版本列表。
    MarketVersions { request: u64 },
    /// 下载一张市场图标进缓存。
    MarketIcon { key: String, url: String },
    /// 拉某个项目在实例版本/加载器下可安装的版本列表。
    MarketProjectVersions {
        request: u64,
        platform: crate::core::market::MarketPlatform,
        project_id: String,
        game_version: String,
        loader: Option<LoaderKind>,
    },
    /// 拉「主版本的某个依赖项目」的可安装版本列表（安装弹层里的一条待选依赖）。
    MarketDepVersions {
        request: u64,
        /// 弹层里当前选中的主版本（用它在对话框里给每条依赖做版本下拉）。
        dep_request: u64,
        project_id: String,
        platform: crate::core::market::MarketPlatform,
        game_version: String,
        loader: Option<LoaderKind>,
    },
    /// 拉某条依赖项目的名称和图标（和是否勾选无关，卡片上总要显示是什么项目）。
    MarketDepIdentity {
        request: u64,
        /// 弹层当前批次号；对不上就丢弃晚到的结果。
        dep_request: u64,
        project_id: String,
        platform: crate::core::market::MarketPlatform,
    },
    /// 下载并安装一个具体版本到实例的 `mods/`。
    MarketCrossLink {
        request: u64,
        key: String,
        platform: crate::core::market::MarketPlatform,
        project_id: String,
        title: String,
    },
    MarketInstall {
        /// 进度/成败都挂在这个任务上，和安装版本、导入整合包走同一条任务路径。
        task: TaskId,
        request: u64,
        version: Box<crate::core::market::MarketVersion>,
        /// 用户在弹层里勾选的依赖版本：`(project_id, 版本)`。
        ///
        /// **勾选决定装什么**：这份清单就是这次全部要下载的东西（连同主件），
        /// 后台不会再自己补装别的依赖——包括「必须」依赖，跳过的就是不装。
        chosen: Vec<(String, Box<crate::core::market::MarketVersion>)>,
        /// 弹层里被玩家明确**跳过**的依赖 project id（含必须依赖）。
        ///
        /// 与 `chosen` 互补，后台用它再兜一次「绝不下载」。
        skipped: Vec<String>,
        dir: PathBuf,
        /// 实例根目录，关系缓存写在 `<instance>/.mc_launcher/cache/relations.json`。
        instance_dir: PathBuf,
        platform: crate::core::market::MarketPlatform,
        project_id: String,
        title: String,
    },
    /// 执行一批更新：逐条备份旧文件、下载新版本、更新关系记录。
    ModUpdate {
        /// 这次更新在任务抽屉里的任务号。
        task: TaskId,
        request: u64,
        instance_dir: PathBuf,
        mods_dir: PathBuf,
        tmp_dir: PathBuf,
        items: Vec<crate::core::market::UpdateJob>,
    },
    /// 批量检查已安装模组的更新（只查 relations.json 里有来源记录的）。
    CheckModUpdates {
        /// 这次检查在任务抽屉里的任务号。
        task: TaskId,
        request: u64,
        items: Vec<crate::core::market::UpdateItem>,
        game_version: String,
        loader: Option<LoaderKind>,
    },
    /// 查一个已安装项目的详情页地址（CurseForge 需要先把数字 id 换成 slug）。
    MarketProjectUrl {
        request: u64,
        key: String,
        platform: String,
        project_id: String,
    },
}

/// 后台发生的事。
#[derive(Debug)]
pub enum Event {
    /// 实例列表（每次刷新整份替换）。
    Instances(Vec<InstanceRow>),
    /// 任务状态变化。
    State(TaskId, TaskState),
    /// 下载/准备进度。
    Progress(TaskId, Progress),
    /// 游戏进程起来了，带 pid 和日志文件。
    GameStarted(TaskId, u32, PathBuf),
    /// 任务成功结束。
    Succeeded(TaskId),
    /// 任务失败。
    Failed(TaskId, String),
    /// 任务被用户取消（不是失败：任务面板按「已取消」收尾，不弹错误提示）。
    Cancelled(TaskId),
    /// 游戏退出了（带退出状态说明）。
    GameExited(TaskId, String),
    /// 状态栏一句话。
    Notice(String),
    /// 版本清单（失败时给 error，界面显示重试）。
    Manifest {
        versions: Vec<VersionRow>,
        error: Option<String>,
    },
    /// 加载器版本列表（按 request 对号入座）。
    LoaderVersions {
        request: u64,
        minecraft: String,
        /// 来自磁盘缓存时，缓存有多旧（秒）；联网现取的是 `None`。
        cached_secs: Option<u64>,
        versions: Vec<LoaderVersionRow>,
        error: Option<String>,
    },
    /// 实例删掉了。
    InstanceDeleted(String),
    /// 删除失败。
    InstanceDeleteFailed { name: String, message: String },
    /// 实例建好了。
    InstanceCreated(String),
    /// 建实例失败：重名、名字不合法、写盘失败……文案直接给用户看。
    InstanceCreateFailed(String),
    /// 实例设置改好了（返回改完之后的实例）。
    InstanceSaved(Box<crate::core::instance::Instance>),
    /// 实例设置保存失败。
    InstanceSaveFailed(String),
    /// 扫描身份补写关系缓存完成，`added` 是这次新补的条数。
    RelationsBackfilled { added: usize },
    /// 整合包识别结果（预览弹窗）。
    ModpackPreview {
        request: u64,
        preview: ModpackPreview,
    },
    /// 识别失败：不是 zip、格式不认识、缺 manifest……
    ModpackPreviewFailed { request: u64, message: String },
    /// 导入完成（`report` 里是统计）。
    ModpackImported(Box<ModpackReport>),
    /// 账号表（每次变化整份替换）。
    Accounts(Vec<AccountRow>),
    /// 设备码拿到了，界面把它显示出来。
    LoginCode {
        request: u64,
        user_code: String,
        verification_uri: String,
        expires_in: u64,
    },
    /// 登录成功，账号已经写进 `accounts.toml`。
    LoggedIn { request: u64, account: AccountRow },
    /// 登录失败/取消：文案直接给用户看。
    LoginFailed { request: u64, message: String },
    /// 市场搜索结果（`request` 对不上就丢掉）。
    MarketResults {
        request: u64,
        page: Box<crate::core::market::MarketPage>,
    },
    /// 市场搜索失败。
    MarketFailed { request: u64, message: String },
    /// 分类列表回来了（`request` 对不上就丢掉）。
    MarketCategories {
        request: u64,
        categories: Vec<crate::core::market::MarketCategory>,
    },
    /// 一张市场图标处理完了；`ok` 为假表示下载/解码失败（界面别再卡在 pending 里）。
    MarketIcon { key: String, ok: bool },
    /// 可选的游戏版本列表。
    MarketVersions { request: u64, versions: Vec<String> },
    /// 某个项目的可安装版本列表。
    MarketProjectVersions {
        request: u64,
        versions: Vec<crate::core::market::MarketVersion>,
    },
    /// 主版本某条依赖项目的可安装版本列表拉到了（弹层里做版本下拉）。
    MarketDepVersions {
        request: u64,
        /// 弹层当前批次号；对不上就丢弃晚到的结果。
        dep_request: u64,
        project_id: String,
        versions: Vec<crate::core::market::MarketVersion>,
    },
    /// 某条依赖项目的标题和图标先到了：卡片从 project_id 占位换成真正的名字。
    ///
    /// 市场版本接口里没有项目名，名字只能另查；它比版本列表轻，常常先回来。
    MarketDepIdentity {
        request: u64,
        dep_request: u64,
        project_id: String,
        title: String,
        icon_url: Option<String>,
    },
    /// 拉某个项目的版本列表失败（弹层不能一直卡在「加载中」）。
    MarketVersionsFailed { request: u64, message: String },
    /// 安装完成，带回落地的文件名（主件 + 依赖可能多个）。
    MarketInstallDone {
        request: u64,
        file_names: Vec<String>,
        /// 这次实际装上的 `(平台, project_id)`：写进弹层的「本次已装」，
        /// 再补查一次跨平台对应，关系缓存里没有的记录也能立刻认出「已安装」。
        installed_projects: Vec<(crate::core::market::MarketPlatform, String)>,
        /// 这次尝试装的全部项目（主件 + 依赖）：用来把界面的「正在安装」清干净，
        /// 包括最后一步失败、没进 `installed_projects` 的那些。
        attempted_projects: Vec<(crate::core::market::MarketPlatform, String)>,
    },
    /// 安装失败。
    MarketInstallFailed {
        request: u64,
        message: String,
        /// 这次尝试装的项目：成功落盘的那些可能已经装上了，失败的没装上，
        /// 但两者都要从界面的「正在安装」里摘掉——这条任务已经结束了。
        attempted_projects: Vec<(crate::core::market::MarketPlatform, String)>,
    },
    /// 跨平台对应关系查完了（`link` 为 None 表示两边对不上）。
    MarketCrossLink {
        request: u64,
        /// `platform:project_id`（来源侧）。
        key: String,
        link: Option<crate::core::market::CrossLink>,
    },
    /// 已安装项目的详情页地址查到了（None 表示拿不到）。
    MarketProjectUrl {
        request: u64,
        key: String,
        url: Option<String>,
    },
    /// 一条更新任务的结果；`ok` 为假时 `message` 是失败原因。
    ModUpdateItem {
        request: u64,
        key: String,
        ok: bool,
        message: String,
    },
    /// 一批更新跑完了（逐条继续，不中途整体失败）。
    ModUpdatesFinished {
        request: u64,
        done: usize,
        failed: usize,
    },
    /// 「检查更新」查到一个可更新的模组（边查边发）。
    ModUpdateFound {
        request: u64,
        update: crate::core::market::ModUpdate,
    },
    /// 某个模组检查更新失败（不影响其它）。
    ModCheckFailed {
        request: u64,
        key: String,
        message: String,
    },
    /// 「检查更新」跑完了。
    ModCheckFinished { request: u64, failed: usize },
    /// 模组文件操作做完了；界面收到后重扫 `mods/`。
    ModsChanged {
        /// 「启用」/「禁用」/「删除」/「安装」。
        verb: &'static str,
        done: usize,
        /// 这次请求涉及的文件名（启用/禁用是改名前，安装是落地后的新文件名）。
        keys: Vec<String>,
        /// 每项是「文件名：原因」，失败项不中断其他项。
        failed: Vec<String>,
    },
}

/// 整合包预览弹窗要显示的内容。
#[derive(Debug, Clone)]
pub struct ModpackPreview {
    pub path: PathBuf,
    /// `modrinth` / `curseforge` / `plain` / `multimc`，界面显示中文。
    pub kind: String,
    pub name: String,
    pub summary: Option<String>,
    pub version: Option<String>,
    pub game_version: String,
    pub loader: Option<String>,
    pub files: usize,
    pub overrides: usize,
    pub size: Option<u64>,
    /// 预填的实例名（重名时已经加了后缀）。
    pub instance_name: String,
    /// 按顶层目录归类，界面显示「mods 86 · config 12」。
    pub summary_dirs: Vec<(String, usize)>,
}

/// 导入完成后回给界面的统计。
#[derive(Debug, Clone)]
pub struct ModpackReport {
    pub instance: String,
    pub version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    pub files: usize,
    pub retried: usize,
    pub kept: usize,
    pub overrides: usize,
    pub skipped: usize,
}

/// 版本清单里的一行。
#[derive(Debug, Clone)]
pub struct VersionRow {
    pub id: String,
    pub kind: &'static str,
    pub release: bool,
    pub snapshot: bool,
    pub release_time: String,
    /// 本机 `versions/<id>.json` 已经在。
    pub installed: bool,
}

/// 加载器版本一行。
#[derive(Debug, Clone)]
pub struct LoaderVersionRow {
    pub version: String,
    pub stable: bool,
    /// 本机 `versions/<id>/<id>.json` 已经在。
    pub installed: bool,
}

/// 账号列表里的一行（`auth::Account` 是 core 的类型，界面只留需要的字段）。
#[derive(Debug, Clone)]
pub struct AccountRow {
    pub name: String,
    /// 带连字符的 uuid。
    pub uuid: String,
    /// `msa` 或 `legacy`。
    pub user_type: String,
    /// Minecraft token 的过期时间（unix 秒）。
    pub expires_at: u64,
    pub has_refresh_token: bool,
    /// 是不是启动时用的那个账号。
    pub default: bool,
    /// 缓存的 token 现在还能用吗。
    pub valid: bool,
}

impl AccountRow {
    /// uuid 前 8 位，卡片上够区分了。
    pub fn short_uuid(&self) -> &str {
        self.uuid.split('-').next().unwrap_or(&self.uuid)
    }

    pub fn type_label(&self) -> &'static str {
        match self.user_type.as_str() {
            "legacy" => "离线账号",
            _ => "微软账号",
        }
    }
}

/// 实例列表里的一行（`instance::Entry` 是 core 的类型，界面只留需要的字段）。
#[derive(Debug, Clone)]
pub struct InstanceRow {
    pub name: String,
    pub version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    pub playtime_secs: u64,
    pub last_played: Option<u64>,
    /// 还在用旧目录、没有 `instance.toml` 的实例。
    pub legacy: bool,
    pub broken: bool,
}
