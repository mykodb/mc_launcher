//! 主窗口：左侧栏 + 内容区 + 任务抽屉 + 日志抽屉 + 状态条。
//!
//! 所有绘制都从这里串起来；页面在 [`super::pages`]，只吃 `&mut GuiApp`。

mod dialogs;
mod events;
mod market;
mod mods;
mod shell;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Stroke, ViewportCommand};
use eframe::glow;

use crate::core::instance::LoaderKind;
use crate::core::market::{
    MarketCategory, MarketItem, MarketPlatform, MarketQuery, MarketSort, PAGE_SIZE,
};
use crate::{Config, Paths};

use super::bridge::{self, Bridge};
use super::events::{
    AccountRow, Command, Event, InstanceRow, LoaderVersionRow, ModpackPreview, TaskId, TaskKind,
    TaskState, VersionRow,
};
use super::pages;
use super::pages::instance::{ContentKind, DetailEdit, DetailTab, ModsFilter, ModsPaint, ModsTab};
use super::single_instance::GuiLock;
use super::tasks::{Task, format_duration};
use super::theme::{self, Palette, ThemePreference};
use super::tray::{Tray, TraySignal};

/// 「检查更新」的最小间隔：这段时间内再点「更新」直接复用上次结果，不联网。
pub const MOD_UPDATE_MIN_GAP: Duration = Duration::from_secs(300);

/// 版本清单的筛选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VersionFilter {
    #[default]
    All,
    Release,
    Snapshot,
    Old,
}

impl VersionFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Release => "正式版",
            Self::Snapshot => "快照",
            Self::Old => "远古",
        }
    }

    pub const ALL: [VersionFilter; 4] = [Self::All, Self::Release, Self::Snapshot, Self::Old];

    pub fn accepts(self, row: &VersionRow) -> bool {
        match self {
            Self::All => true,
            Self::Release => row.release,
            Self::Snapshot => row.snapshot,
            Self::Old => !row.release && !row.snapshot,
        }
    }
}

/// 内容区窄到这个宽度以下，侧栏收成图标条。
const COMPACT_RAIL_WIDTH: f32 = 1000.0;

/// 设置写盘防抖：停手超过这么久才真的落盘。
///
/// egui 是即时模式，拖一次 `DragValue`/改一个字符都会「变」，每帧写盘会让
/// 设置页在拖拽时一直抖动（还要跟后台写锁抢）。
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Home,
    /// 侧栏第一项，但打开启动器时停在「实例」。
    Accounts,
    Settings,
}

impl Page {
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "实例",
            Self::Accounts => "用户中心",
            Self::Settings => "设置",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Home => "▦",
            Self::Accounts => "◎",
            Self::Settings => "▤",
        }
    }

    pub const ALL: [Self; 3] = [Self::Accounts, Self::Home, Self::Settings];
}

/// 「添加账号」弹窗的状态机：等设备码 → 等用户 → 成功/失败。
#[derive(Debug, Clone)]
pub struct LoginState {
    /// 界面发的请求号；后台回包对不上就丢掉。
    pub request: u64,
    /// 微软给的输入码和验证地址（拿到之前是 `None`）。
    pub user_code: Option<String>,
    pub verification_uri: String,
    pub expires_in: u64,
    pub started: Instant,
    pub error: Option<String>,
}

impl Default for LoginState {
    fn default() -> Self {
        Self {
            request: 0,
            user_code: None,
            verification_uri: String::new(),
            expires_in: 0,
            started: Instant::now(),
            error: None,
        }
    }
}

impl LoginState {
    #[allow(unused_mut)]
    pub fn new(request: u64) -> Self {
        Self {
            request,
            started: Instant::now(),
            ..Self::default()
        }
    }

    /// 倒计时还剩多少秒（0 表示已经过期）。
    pub fn remaining(&self) -> u64 {
        self.expires_in
            .saturating_sub(self.started.elapsed().as_secs())
    }

    pub fn waiting(&self) -> bool {
        self.user_code.is_some() && self.error.is_none()
    }
}

/// 市场页的界面状态：查询条件、当前结果和缓存。
#[derive(Debug)]
pub struct MarketState {
    pub platform: MarketPlatform,
    pub search: String,
    /// 选中的分类：Modrinth 是 slug，CurseForge 只用第一个（单选）。
    pub categories: Vec<String>,
    pub sort: MarketSort,
    pub items: Vec<MarketItem>,
    pub total: Option<u64>,
    pub has_more: bool,
    pub loading: bool,
    pub error: Option<String>,
    /// 当前搜索请求编号，回来对不上就丢掉。
    pub request: u64,
    /// 输入框改动后的防抖时刻。
    pub dirty_since: Option<Instant>,
    pub categories_request: u64,
    pub filter_open: bool,
    /// 只显示这个加载器的模组；`None` 表示不限加载器（会列出别的加载器的结果）。
    pub loader: Option<LoaderKind>,
    /// 运行时环境筛选：只有单选一侧时才生效，两个都不选 / 都选 = 不限制。
    pub client_side: bool,
    pub server_side: bool,
    /// 已经拉到的分类（按平台存一份，换平台才重拉）。
    pub categories_ready: Option<(MarketPlatform, Vec<MarketCategory>)>,
    /// 版本筛选：`None` 表示跟随实例。
    pub game_version: Option<String>,
    /// 可选版本列表（Modrinth 的正式版）。
    pub versions_ready: Option<Vec<String>>,
    /// 版本输入框里正在敲的文字，用来筛选候选版本。
    pub version_search: String,
    pub versions_request: u64,
    /// 版本列表请求是否在飞。
    pub versions_loading: bool,
}

impl Default for MarketState {
    fn default() -> Self {
        Self {
            platform: MarketPlatform::Modrinth,
            search: String::new(),
            categories: Vec::new(),
            sort: MarketSort::Relevance,
            items: Vec::new(),
            total: None,
            has_more: false,
            loading: false,
            error: None,
            request: 0,
            dirty_since: None,
            categories_request: 0,
            filter_open: false,
            loader: None,
            client_side: false,
            server_side: false,
            categories_ready: None,
            game_version: None,
            versions_ready: None,
            version_search: String::new(),
            versions_request: 0,
            versions_loading: false,
        }
    }
}

/// 市场「安装」弹层里，主版本带出来的一条待选依赖项目。
#[derive(Debug, Clone)]
pub struct DepChoice {
    pub project_id: String,
    /// 本依赖版本列表的请求号；晚到/错批的结果用它对上。
    pub request: u64,
    /// 展示名。市场版本接口里没有项目名，名字要另查：查到前先显示
    /// 「依赖 #项目的短 id」，`MarketDepIdentity` 到了再换成真正的标题。
    pub title: String,
    /// 项目名是否已经拿到（否则卡片上标一个「查询中」的小字）。
    pub titled: bool,
    /// 图标地址：`MarketDepIdentity` 带来后走市场图标缓存加载。
    pub icon_url: Option<String>,
    /// 身份查询的请求号（与版本列表的 `request` 分开，两者并行且互不覆盖）。
    pub title_request: Option<u64>,
    /// 这个项目在另一个平台上的对应项目（查到了才能标「两个平台都能装」）。
    pub cross: Option<crate::core::market::CrossLink>,
    /// 同一模组已经以**另一个平台**的身份装在实例里了：游戏眼里是同一个 mod，
    /// 这里直接当成「已安装」，不再给安装/选版本的机会。
    pub cross_installed: Option<crate::core::relations::RelationEntry>,
    /// mods/ 里已经有同名 jar：多半是失败后重试、或手动放进去的。
    ///
    /// 关系缓存里没记这一条时「已安装」判不出来，但也不能再装——
    /// `install_version` 会以「已存在同名文件」失败。所以按文件名再兜一层。
    pub file_present: bool,
    pub kind: crate::core::market::DependencyKind,
    /// 是否纳入本次安装（required 恒真、禁改；optional 默认不选、可勾）。
    pub including: bool,
    /// 实例里已经有这个项目了，不必再装（界面上标灰提示）。
    pub installed: bool,
    pub versions: Vec<crate::core::market::MarketVersion>,
    /// 用户选中的版本下标；默认取排第一的（最新），下拉里可改。
    pub selected: Option<usize>,
    pub loading: bool,
    pub error: Option<String>,
    /// 上一次摊平时的「期望勾选」，用来在父级取消/恢复时回尽量保持用户自己的选择。
    pub previous_want: bool,
    /// 缩进层级：0 是主版本的直接依赖，1 是依赖的依赖……
    pub depth: u8,
    /// 这次选中版本自身声明、但弹层里还没有卡片的子依赖：摊平下一层时再展开。
    pub pending_children: Vec<crate::core::market::DepSpec>,
    /// 玩家手动改过的勾选（`None` = 按默认），写回树上用。
    pub forced_wanted: Option<bool>,
    /// 上级没勾，所以这张卡被动变成「不安装」（界面据此提示原因）。
    pub disabled_by_parent: bool,
}

impl DepChoice {
    /// 这条依赖默认勾不勾：必须依赖默认勾，可选默认不勾。
    pub fn kind_wanted_by_default(&self) -> bool {
        self.kind == crate::core::market::DependencyKind::Required
    }

    /// 还没生成过卡片的依赖先放一张占位（名字用短 id，后面身份查询再补）。
    pub fn placeholder(spec: &crate::core::market::DepSpec) -> Self {
        Self {
            project_id: spec.project_id.clone(),
            request: 0,
            title: format!(
                "依赖 #{}",
                crate::gui::app::market::short_project_id(&spec.project_id)
            ),
            titled: false,
            icon_url: None,
            title_request: None,
            cross: None,
            cross_installed: None,
            file_present: false,
            kind: spec.kind,
            including: false,
            installed: false,
            versions: Vec::new(),
            selected: None,
            loading: false,
            error: None,
            previous_want: false,
            depth: 0,
            pending_children: Vec::new(),
            forced_wanted: None,
            disabled_by_parent: false,
        }
    }
}

/// 依赖树上的一个节点：一条依赖声明。
///
/// 展开后的子依赖放在 [`DepSpec::children`] 里，不另存一份——原先这里还有个
/// `members` 字段装子节点，但摊平（`flatten_dep_node`）只读 `spec.children`，
/// 于是写 `members` 的那条路径永远是空操作，必选依赖因此展不开。
#[derive(Debug, Clone)]
pub struct DepNode {
    pub spec: crate::core::market::DepSpec,
}

/// 上一次市场安装的上下文：失败后从任务面板点「重试」时，重新打开发安装弹层，
/// 并把用户上次选的版本、依赖勾选复原（不必再翻一遍版本列表）。
#[derive(Debug, Clone)]
pub struct InstallRetry {
    /// 发起这次安装的任务。
    pub task: TaskId,
    pub title: String,
    /// 带图标选择用的市场条目快照（重新开弹层要它）。
    pub item: crate::core::market::MarketItem,
    /// 弹层所在实例的目录；切了实例就不该再重试到这个实例上。
    pub instance_dir: std::path::PathBuf,
    pub attempt: InstallAttempt,
}

/// 市场「安装」弹层：先拉版本列表，再挑一个下载。
#[derive(Debug, Clone, Default)]
pub struct InstallState {
    pub title: String,
    pub platform: crate::core::market::MarketPlatform,
    pub project_id: String,
    pub request: u64,
    pub versions: Vec<crate::core::market::MarketVersion>,
    pub selected: Option<usize>,
    pub loading: bool,
    pub installing: bool,
    /// 这次安装对应的任务 id：弹层按它显示实时进度（速度/剩余），而不是干等一句话。
    pub task: Option<TaskId>,
    pub error: Option<String>,
    /// 选中主版本后从版本声明里带出的待选依赖（摊平后的卡片列表，含子依赖）。
    pub deps: Vec<DepChoice>,
    /// 依赖树：只在「勾选展开」时按需长出子层，`sync_deps` 再摊平成 `deps`。
    pub deps_tree: Vec<DepNode>,
    /// 依赖版本的拉取批次号；对应每个 `DepChoice.request`。
    pub deps_request: u64,
    /// 上次点「安装」时的版本下标 / 依赖勾选，失败后「重试」用它把选项复原。
    pub last_attempt: Option<InstallAttempt>,
    /// 主版本选择面板是否展开（和「安装原版」那套折叠面板同款）。
    pub picker_open: bool,
    /// 面板里的搜索词。
    pub picker_search: String,
    /// 面板里的类型筛选。
    pub picker_filter: MarketVersionFilter,
}

/// 主版本面板的类型筛选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarketVersionFilter {
    #[default]
    All,
    Release,
    Beta,
    Alpha,
}

impl MarketVersionFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Release, Self::Beta, Self::Alpha];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Release => "正式版",
            Self::Beta => "测试版",
            Self::Alpha => "内测版",
        }
    }

    /// 这一版能不能通过筛选。
    pub fn accepts(self, version: &crate::core::market::MarketVersion) -> bool {
        match self {
            Self::All => true,
            Self::Release => version.is_release(),
            Self::Beta => version.kind == "beta",
            Self::Alpha => !version.is_release() && version.kind != "beta",
        }
    }
}

/// 一次点「安装」时用户在弹层里做的选择（失败重试时原样恢复）。
#[derive(Debug, Clone, Default)]
pub struct InstallAttempt {
    pub selected: Option<usize>,
    /// 依赖 project_id → 选中的版本 id（`None` = 自动挑正式版）。
    pub chosen: Vec<(String, Option<String>)>,
}

pub struct GuiApp {
    pub paths: Paths,
    pub bridge: Bridge,
    pub palette: &'static Palette,
    pub theme: ThemePreference,
    pub page: Page,
    pub instances: Vec<InstanceRow>,
    pub selected: Option<String>,
    /// 正在看的实例详情（`Some` 时内容区显示详情页而不是卡片网格）。
    pub detail: Option<crate::core::instance::Instance>,
    pub detail_tab: DetailTab,
    pub detail_content: Option<ContentKind>,
    /// 实例首页五个内容入口的条目数，缓存起来避免每帧 read_dir；1 秒失效。
    pub detail_counts: Vec<(ContentKind, usize)>,
    pub detail_counts_at: Option<std::time::Instant>,
    /// 模组页当前停在哪个页签；每次从实例首页进来都回到「已安装」。
    pub mods_tab: ModsTab,
    /// mod 文件 → （显示名, 版本），异步逐个补全；缺失时列表显示文件名。
    /// 模组目录的后台扫描结果（列表、元数据、上游识别、图标）。
    pub scan: Option<crate::gui::modscan::Scan>,
    /// 内容列表的搜索框内容（切页时清空）。
    pub content_filter: String,
    /// 已安装模组页的状态筛选。
    pub mods_filter: ModsFilter,
    /// 选中的模组：完整文件名（含 `.disabled`），启停改名后同一文件仍是不同条目。
    pub mods_selected: HashSet<String>,
    /// Shift 圈选的锚点：在可见列表里的下标。
    pub mods_anchor: Option<usize>,
    /// 按住 Shift 拖拽时的范围选择：起点位置、模式（选中/取消）以及按下前的选择快照。
    pub mods_paint: Option<ModsPaint>,
    /// 「删除模组」确认弹窗开着没有。
    pub confirm_mods_delete: bool,
    /// 已安装模组的重复组（同一 mod id 多份文件），打开重复检查弹窗时用。
    pub mods_duplicates: Vec<super::pages::instance::DuplicateGroup>,
    /// 「重复检查」弹窗开着没有。
    pub mods_duplicates_open: bool,
    /// 重复组里每组选择保留的文件名（键是 mod id），其余会被禁用或删除。
    pub mods_duplicates_keep: std::collections::HashMap<String, String>,
    /// 「检查更新」的结果：文件名（含 `.disabled`）→ 可更新信息。只放待更新项，
    /// 已是最新/已更新完的条目从这里消失。
    pub mods_updates: std::collections::HashMap<String, crate::core::market::ModUpdate>,
    /// 「检查更新」是否在跑（同一时刻只允许一个检查）。
    pub mods_updates_loading: bool,
    /// 「检查更新」的请求编号，晚到的结果对不上就丢掉。
    pub mods_updates_request: u64,
    /// 检查更新在任务抽屉里的任务号（`None` 表示这次检查没起任务行，比如界面上没有任务行）。
    pub mods_updates_task: Option<TaskId>,
    /// 上一次检查结束的时间与本次检查了多少条（弹窗里显示「上次检查」）。
    pub mods_updates_checked_at: Option<(Instant, usize)>,
    /// 上一次检查的结果来自缓存：那一次没有真的联网，弹窗里要说明。
    pub mods_updates_cached: bool,
    /// 检查进度：已经回包的条数 / 当前还在查的那一条。
    pub mods_updates_done: usize,
    pub mods_updates_total: usize,
    pub mods_updates_current: Option<String>,
    /// 结果属于哪个实例（实例名 + 加载器 + 游戏版本）：切了实例的旧结果要丢掉。
    pub mods_updates_scope: Option<String>,
    /// 「可更新的模组」弹窗开着没有。
    pub mods_updates_open: bool,
    /// 弹窗里勾选要更新的模组（键是文件名）。
    pub mods_updates_checked: HashSet<String>,
    /// 每条更新的进度/结果文案。
    pub mods_updates_status: std::collections::HashMap<String, String>,
    /// 更新任务在跑。
    pub mods_updates_running: bool,
    /// 更新任务的请求编号。
    pub mods_update_request: u64,
    /// 下载页（市场）的查询与结果。
    pub market: MarketState,
    /// 市场卡片图标：缓存键 → 纹理。
    pub market_icons: std::collections::HashMap<String, egui::TextureHandle>,
    /// 正在下载的市场图标键。
    pub market_icons_pending: HashSet<String>,
    /// 正在安装的市场项目（弹层）。
    pub market_install: Option<InstallState>,
    /// `platform:project_id → 已安装关系`，市场卡片用它判断「已安装」。
    /// 上次把扫描身份写进关系缓存时的数量，用来判断要不要补写。
    pub scan_identity_count: usize,
    /// 跨平台对应关系请求的自增 id。
    pub market_cross_request: u64,
    /// 正在查询跨平台对应关系的项目键，避免重复发请求。
    pub market_cross_pending: std::collections::HashSet<String>,
    /// 正在查详情页地址的项目键。
    pub market_url_pending: std::collections::HashSet<String>,
    pub market_url_request: u64,
    pub market_installed: std::collections::BTreeMap<String, crate::core::relations::RelationEntry>,
    /// 跨平台对应「查过但没对上」的项目：可能是旧规则（只比首位作者）漏判，
    /// 打开模组页时每个项目重查一次，用 `platform:project_id` 记着别再重复发。
    pub cross_recheck_sent: std::collections::HashMap<String, bool>,
    /// 本次会话刚装上、但关系缓存还没来得及补全的项目（`platform:project_id`）。
    ///
    /// 安装完成 → 后台关系补写之间有个窗口，市场卡片和依赖列表会误判「没装」；
    /// 这里先记下，`reload_relations` 时并进 `market_installed`。
    pub market_just_installed:
        std::collections::BTreeMap<String, crate::core::relations::RelationEntry>,
    /// 正在安装的项目（`platform:project_id`），含这次一起装的依赖。
    ///
    /// 发命令时就把整份清单（主件 + 勾选的依赖）记进来，市场卡片和依赖行据此显示
    /// 「正在安装」；安装结束（成功 / 失败 / 取消）时按同一份清单清掉。
    pub market_installing: std::collections::BTreeSet<String>,
    /// 安装弹层的请求编号。
    pub market_install_request: u64,
    /// 安装弹层里给「已选依赖」拉版本列表的请求编号（每条依赖各占一号）。
    pub dep_versions_request: u64,
    /// 最近一次健康检查的结果（缺依赖 / 重复 id / 冲突），行内和横幅用。

    /// 文件名 → 上游项目（Modrinth / CurseForge），异步补全。

    /// 已经解码好的模组图标（按文件名索引）。
    pub detail_error: Option<String>,
    pub detail_edit: DetailEdit,
    /// 本机检测到的 Java（设置页的 Java 选择器用）。
    pub java_installs: Vec<crate::core::java::JavaInstall>,
    /// 全局设置页的 Java 列表是否展开（纯界面状态）。
    pub java_open: bool,
    /// 「添加 Java 路径」弹窗是否打开。
    pub java_add_open: bool,
    /// 弹窗里的路径输入。
    pub java_add_path: String,
    /// 路径检查结果：Ok 是查到的安装，Err 是不能用的原因。
    pub java_add_check: Option<Result<crate::core::java::JavaInstall, String>>,
    /// 正在等系统的目录选择框返回（后台线程收结果用）。
    pub java_pick: Option<std::sync::mpsc::Receiver<Option<String>>>,
    /// 正在等整合包文件选择框返回。
    modpack_pick: Option<std::sync::mpsc::Receiver<Option<String>>>,
    pub tasks: Vec<Task>,
    pub next_task: TaskId,
    /// 任务抽屉开着没有。
    pub tasks_open: bool,
    /// 日志抽屉开着没有。
    pub logs_open: bool,
    pub log_task: Option<TaskId>,
    pub log_lines: Vec<String>,
    pub log_entries: Vec<crate::gui::logfmt::Entry>,
    pub log_refreshed: Instant,
    /// 日志抽屉是否贴着底部滚。
    pub log_follow: bool,
    /// 状态条上的一句话 + 说的时间。
    pub notice: Option<(String, Instant)>,
    pub wake_rx: Receiver<()>,
    pub tray_rx: Option<Receiver<TraySignal>>,
    pub tray: Option<ksni::Handle<Tray>>,
    pub quit: bool,
    pub hidden: bool,
    pub memory_mb: u32,
    /// 已保存的账号（`accounts.toml` 的界面副本）。
    pub accounts: Vec<AccountRow>,
    /// 「添加账号」弹窗；`Some` 时显示。
    pub login: Option<LoginState>,
    /// 登录请求号，界面自己发号。
    login_request: u64,
    /// 等确认删除的账号 uuid。
    pub confirm_remove: Option<String>,
    /// 等确认删除的实例名。
    pub confirm_delete: Option<String>,
    /// 全局设置里几个「一行文字」的值（和 `config` 同步）。
    pub global_wrapper: String,
    pub global_jvm: String,
    pub global_game: String,
    pub global_env: String,
    pub settings_jump: Option<usize>,
    /// 实例设置里两张卡的展开状态（运行环境 / Minecraft 选项）。
    pub instance_open: [bool; 2],
    pub instance_jump: Option<usize>,
    pub settings_open: [bool; 4],
    /// 待确认的整合包预览；`Some` 时显示导入弹窗。
    pub modpack: Option<ModpackPreview>,
    /// 整合包请求号（回来对不上就丢）。
    modpack_request: u64,
    /// 弹窗里可编辑的实例名。
    pub modpack_name: String,
    /// 新建实例弹窗。
    pub show_new: bool,
    pub new_name: String,
    pub new_name_edited: bool,
    /// 上次检查过的名字 + 结果（失焦/提交时才更新，不每帧扫盘）。
    pub new_name_taken: bool,
    pub new_name_checked: String,
    pub new_version: Option<String>,
    pub new_loader: LoaderKind,
    pub new_loader_version: Option<String>,
    pub new_versions: Vec<VersionRow>,
    pub new_versions_loading: bool,
    pub new_versions_error: Option<String>,
    pub new_filter: VersionFilter,
    pub new_search: String,
    /// MC 版本选择器展开着没有。
    pub new_version_open: bool,
    /// 加载器版本选择器展开着没有。
    pub new_loader_open: bool,
    pub new_loader_versions: Vec<LoaderVersionRow>,
    pub new_loader_versions_loading: bool,
    pub new_loader_error: Option<String>,
    /// 这份加载器版本列表有多旧（来自磁盘缓存时）。
    pub new_loader_cache_age: Option<u64>,
    /// 下一次请求要不要跳过缓存（"重新查询"用）。
    new_loader_force: bool,
    /// (key, 取到的时间, 列表)：跨弹窗保留 10 分钟。
    pub new_loader_cache: Vec<(String, Instant, Vec<LoaderVersionRow>)>,
    pub new_request: u64,
    pub new_error: Option<String>,
    pub config: Config,
    /// 全局配置改了、还没落盘（防抖，见 [`Self::mark_config_dirty`]）。
    config_dirty: Option<Instant>,
    /// 实例设置改了、还没落盘（防抖，见 [`Self::mark_detail_dirty`]）。
    detail_dirty: Option<Instant>,
    /// 已经发给后台补写关系的文件名，避免同一批反复发。
    relations_backfill_sent: HashSet<String>,
    /// 「跨平台记录没存 slug」的修复是否已经发过，避免反复触发。
    relations_cross_sent: bool,
    /// 「陈旧关系记录」的清理是否已经发过，避免同一实例反复发请求。
    relations_stale_sent: bool,
    /// 任务抽屉里正在展开「详情」的那个失败任务（一次只展开一个）。
    pub task_error_expanded: Option<TaskId>,
    /// 上一次市场安装的上下文：失败后任务面板「重试」按钮据此重开弹层。
    pub last_install: Option<InstallRetry>,
    /// 市场图标下载失败的键：同一会话不再重试，免得一直卡在「加载中」。
    market_icon_failed: HashSet<String>,
    socket: PathBuf,
    /// 后台线程用它唤醒重绘（元数据/图标流式到达时不再靠定时轮询）。
    ctx: egui::Context,
    /// 单实例锁：无窗口测试没有，`None`。
    _lock: Option<GuiLock>,
}

/// 构造界面时需要从「外部世界」拿到的东西。
///
/// 拆出来是为了让 [`GuiApp::with_context`] 不依赖 eframe、也不自己起线程：
/// 正式入口在这里塞真实的后台线程与托盘，测试塞桩（只留通道、不起线程）。
pub struct RuntimeDeps {
    /// 后台命令/事件通道。
    pub bridge: super::bridge::Bridge,
    /// 托盘图标句柄；没有 DBus 时是 `None`。
    pub tray: Option<ksni::Handle<super::tray::Tray>>,
    /// 托盘菜单发回来的信号。
    pub tray_rx: Option<Receiver<super::tray::TraySignal>>,
    /// 第二个实例把本实例唤醒的信号。
    pub wake_rx: Receiver<()>,
    /// 单实例锁；无窗口测试传 `None`。
    pub lock: Option<GuiLock>,
    /// 单实例 socket 路径（退出时通知用）。
    pub socket: PathBuf,
}

#[cfg(debug_assertions)]
impl RuntimeDeps {
    /// 无窗口测试用：不连托盘、不拿单实例锁、不起后台线程。
    ///
    /// 返回的命令接收端可以直接断言「界面点了什么就发了什么」。
    pub fn headless() -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<crate::gui::events::Command>,
        std::sync::mpsc::Sender<crate::gui::events::Event>,
    ) {
        let (bridge, commands, events) = super::bridge::Bridge::headless();
        let (_wake_tx, wake_rx) = std::sync::mpsc::channel();
        let deps = Self {
            bridge,
            tray: None,
            tray_rx: None,
            wake_rx,
            lock: None,
            socket: PathBuf::new(),
        };
        (deps, commands, events)
    }
}

impl GuiApp {
    /// 正式入口：从 eframe 拿到 egui context，起真实依赖，再交给 [`Self::with_context`]。
    ///
    /// 所有与「窗口系统」相关的东西都留在这里，构造本身不认 eframe——
    /// 否则测试就没法构造整份界面状态（`eframe::CreationContext` 外部无法构造：
    /// `IntegrationInfo` 没有 `Default`，`mock()` 是私有的）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: Paths,
        config: Config,
        theme_preference: ThemePreference,
        socket: PathBuf,
        lock: GuiLock,
        wake_rx: Receiver<()>,
    ) -> Self {
        let (tray_tx, tray_rx) = std::sync::mpsc::channel();
        let tray = super::tray::spawn(tray_tx);
        let tray_rx = tray.as_ref().map(|_| tray_rx);

        let bridge = super::bridge::spawn(cc.egui_ctx.clone(), paths.clone());
        let deps = RuntimeDeps {
            bridge,
            tray,
            tray_rx,
            wake_rx,
            lock: Some(lock),
            socket,
        };
        Self::with_context(cc.egui_ctx.clone(), paths, config, theme_preference, deps)
    }

    /// 纯状态构造：只依赖一个 egui context，不起线程、不碰窗口系统。
    ///
    /// 字体与主题在这里安装，所以无窗口测试造出来的界面和真实界面外观一致。
    #[allow(unused_mut)]
    pub fn with_context(
        egui_ctx: egui::Context,
        paths: Paths,
        config: Config,
        theme_preference: ThemePreference,
        deps: RuntimeDeps,
    ) -> Self {
        let RuntimeDeps {
            bridge,
            tray,
            tray_rx,
            wake_rx,
            lock,
            socket,
        } = deps;

        theme::install_fonts(&egui_ctx);
        theme::apply(&egui_ctx, theme_preference.palette());
        // 默认 Shift+滚轮会被 egui 当成横向滚动；模组列表只有竖向，而 Shift 又要用来拖选，
        // 于是拖选时滚轮会「失灵」。这里取消 Shift 的横滚含义，让它照常竖着滚。
        egui_ctx.options_mut(|options| {
            options.input_options.horizontal_scroll_modifier = egui::Modifiers::NONE;
        });

        let mut app = Self {
            palette: theme_preference.palette(),
            theme: theme_preference,
            page: Page::Home,
            instances: Vec::new(),
            selected: None,
            detail: None,
            detail_tab: DetailTab::List,
            detail_content: None,
            detail_counts: Vec::new(),
            detail_counts_at: None,
            mods_tab: ModsTab::Installed,
            scan: None,
            content_filter: String::new(),
            mods_filter: ModsFilter::All,
            mods_selected: HashSet::new(),
            mods_anchor: None,
            mods_paint: None,
            confirm_mods_delete: false,
            mods_duplicates: Vec::new(),
            mods_duplicates_open: false,
            mods_duplicates_keep: std::collections::HashMap::new(),
            mods_updates: std::collections::HashMap::new(),
            mods_updates_loading: false,
            mods_updates_request: 0,
            mods_updates_task: None,
            mods_updates_checked_at: None,
            mods_updates_cached: false,
            mods_updates_done: 0,
            mods_updates_total: 0,
            mods_updates_current: None,
            mods_updates_scope: None,
            mods_updates_open: false,
            mods_updates_checked: HashSet::new(),
            mods_updates_status: std::collections::HashMap::new(),
            mods_updates_running: false,
            mods_update_request: 0,
            market: MarketState::default(),
            market_icons: std::collections::HashMap::new(),
            market_icons_pending: HashSet::new(),
            market_install: None,
            task_error_expanded: None,
            last_install: None,
            market_installed: std::collections::BTreeMap::new(),
            market_just_installed: std::collections::BTreeMap::new(),
            market_installing: std::collections::BTreeSet::new(),
            cross_recheck_sent: std::collections::HashMap::new(),
            scan_identity_count: 0,
            market_cross_pending: std::collections::HashSet::new(),
            market_url_pending: std::collections::HashSet::new(),
            market_url_request: 0,
            market_cross_request: 0,
            market_install_request: 0,
            dep_versions_request: 0,

            detail_error: None,
            detail_edit: DetailEdit::default(),
            java_installs: Vec::new(),
            java_open: false,
            java_add_open: false,
            java_add_path: String::new(),
            java_add_check: None,
            java_pick: None,
            modpack_pick: None,
            accounts: Vec::new(),
            login: None,
            login_request: 0,
            confirm_remove: None,
            confirm_delete: None,
            tasks: Vec::new(),
            next_task: 1,
            tasks_open: false,
            logs_open: false,
            log_task: None,
            log_lines: Vec::new(),
            log_entries: Vec::new(),
            log_refreshed: Instant::now() - Duration::from_secs(10),
            log_follow: true,
            notice: None,
            wake_rx,
            tray_rx,
            tray,
            quit: false,
            hidden: false,
            memory_mb: config.memory_mb,
            global_wrapper: config.wrapper.join(" "),
            global_jvm: config.extra_jvm_args.join(" "),
            global_env: config.env.join(" "),
            settings_jump: None,
            instance_open: [true, true],
            instance_jump: None,
            settings_open: [false; 4],
            global_game: config.extra_game_args.join(" "),
            modpack: None,
            modpack_request: 0,
            modpack_name: String::new(),
            show_new: false,
            new_name: String::new(),
            new_name_edited: false,
            new_name_taken: false,
            new_name_checked: String::new(),
            new_version: None,
            new_loader: LoaderKind::None,
            new_loader_version: None,
            new_versions: Vec::new(),
            new_versions_loading: false,
            new_versions_error: None,
            new_filter: VersionFilter::Release,
            new_search: String::new(),
            new_version_open: false,
            new_loader_open: false,
            new_loader_versions: Vec::new(),
            new_loader_versions_loading: false,
            new_loader_error: None,
            new_loader_cache_age: None,
            new_loader_force: false,
            new_loader_cache: Vec::new(),
            new_request: 0,
            new_error: None,
            config,
            config_dirty: None,
            detail_dirty: None,
            relations_backfill_sent: HashSet::new(),
            relations_cross_sent: false,
            relations_stale_sent: false,
            market_icon_failed: HashSet::new(),
            socket,
            ctx: egui_ctx,
            bridge,
            paths,
            _lock: lock,
        };
        // 账号表在后台线程里读，界面先空着（读的是 0600 的小文件，一次就回来）。
        app.bridge.send(Command::LoadAccounts);
        #[cfg(debug_assertions)]
        app.preview_login();
        app
    }

    /// 起一个任务（先显示"排队中"，后台真正跑起来再更新）。
    pub fn new_task(&mut self, kind: TaskKind, title: impl Into<String>) -> TaskId {
        let id = self.next_task;
        self.next_task += 1;
        self.tasks.push(Task::new(id, kind, title));
        self.tasks_open = true;
        id
    }

    /// 打开实例详情（读 `mc_launcher.toml`；小文件，同步读没问题）。
    pub fn open_instance(&mut self, name: &str) {
        // 切实例前把上一个实例没落盘的设置先发出去，别把改动带到新实例上。
        self.flush_detail();
        let dir = crate::core::instance::instance_dir(&self.paths, name);
        match crate::core::instance::load_dir(&dir) {
            Ok(Some(instance)) => {
                self.detail_edit = DetailEdit::from_instance(&instance, &self.config);
                self.refresh_java_installs(false);
                self.detail = Some(instance);
                self.detail_tab = DetailTab::List;
                self.detail_content = None;
                self.detail_error = None;
                self.page = Page::Home;
            }
            Ok(None) => self.notify(format!("{name} 还没有 mc_launcher.toml，没有可改的设置")),
            Err(err) => self.notify(err.to_string()),
        }
    }

    pub fn close_detail(&mut self) {
        // 关掉详情前把实例设置的改动落盘。
        self.flush_detail();
        self.detail = None;
        self.detail_content = None;
        self.detail_error = None;
    }

    /// 重新统计实例首页各内容入口的条目数（一次 read_dir×5）。
    pub fn refresh_detail_counts(&mut self) {
        let Some(instance) = &self.detail else {
            self.detail_counts.clear();
            self.detail_counts_at = None;
            return;
        };
        let dir = instance.dir(&self.paths);
        self.detail_counts = ContentKind::ALL
            .iter()
            .map(|kind| {
                (
                    *kind,
                    super::pages::instance::count_entries(&dir.join(kind.dir()), *kind),
                )
            })
            .collect();
        self.detail_counts_at = Some(std::time::Instant::now());
    }

    /// 每帧调用：实例首页的条目数 1 秒最多重算一次，别的页面清空。
    pub fn tick_detail_counts(&mut self) {
        if self.detail.is_none() {
            if !self.detail_counts.is_empty() {
                self.detail_counts.clear();
                self.detail_counts_at = None;
            }
            return;
        }
        let stale = self
            .detail_counts_at
            .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(1));
        if stale {
            self.refresh_detail_counts();
        }
    }

    /// 打开概览里的内容入口，读一下目录。
    pub fn open_content(&mut self, kind: ContentKind) {
        let Some(instance) = &self.detail else {
            return;
        };
        let dir = instance.dir(&self.paths).join(kind.dir());
        self.content_filter.clear();
        // 每次进模组页都先落在「已安装」，市场是主动切过去看的。
        if kind == ContentKind::Mods {
            self.mods_tab = ModsTab::Installed;
            self.mods_filter = ModsFilter::All;
            self.mods_selected.clear();
            self.mods_anchor = None;
            self.mods_paint = None;
            self.confirm_mods_delete = false;
            // 检查结果按实例缓存：切到别的实例就丢掉，回到同一实例还留着（带检查时间，
            // 几分钟内再点「更新」直接复用，不重复联网）。正在跑的检查不受影响。
            if !self.mods_updates_running
                && self.mods_updates_scope.as_deref() != Some(&self.instance_scope_key())
            {
                self.mods_updates.clear();
                self.mods_updates_loading = false;
                self.mods_updates_open = false;
                self.mods_updates_checked.clear();
                self.mods_updates_status.clear();
                self.mods_updates_checked_at = None;
                self.mods_updates_done = 0;
                self.mods_updates_total = 0;
                self.mods_updates_current = None;
            }
            self.market = MarketState::default();
            self.relations_backfill_sent.clear();
            self.relations_cross_sent = false;
            self.relations_stale_sent = false;
            self.market_install = None;
        }
        let instance_loader = instance.loader;
        // 目录条目先在界面线程读出来（很便宜），模组再起后台扫描补元数据/项目/图标。
        let entries = crate::gui::modscan::read_entries(&dir, kind);
        let scan = if kind == ContentKind::Mods {
            Some(crate::gui::modscan::start(
                self.ctx.clone(),
                self.paths.cache_dir(),
                dir.clone(),
                entries.clone(),
            ))
        } else {
            Some(crate::gui::modscan::Scan::empty(entries.clone()))
        };
        // 先换扫描、再按新扫描补关系：反过来的话，刚打开实例的那一次会用上一个
        // 实例的扫描结果去写当前实例的关系缓存（条目全对不上或干脆漏掉）。
        self.scan = scan;
        self.detail_content = Some(kind);
        if kind == ContentKind::Mods {
            self.market.loader = (!instance_loader.is_none()).then_some(instance_loader);
            self.reload_relations();
        }
    }

    /// 把设置表单发出去（bridge 里拿写锁 + `instance::edit`）。
    pub fn save_detail(&mut self) {
        let Some(instance) = &self.detail else {
            return;
        };
        let name = instance.name.clone();
        let edits = self.detail_edit.to_edits();
        self.bridge.send(Command::SaveInstance {
            name,
            edits: Box::new(edits),
        });
    }

    /// 全局配置改了：先记下来，停手 [`SAVE_DEBOUNCE`] 之后才真的写盘。
    pub fn mark_config_dirty(&mut self) {
        self.config_dirty = Some(Instant::now());
        // 停手之后界面可能不再有帧，得自己约一帧回来落盘。
        self.ctx.request_repaint_after(SAVE_DEBOUNCE);
    }

    /// 实例设置改了：同样防抖，真正写盘仍交给 bridge。
    pub fn mark_detail_dirty(&mut self) {
        self.detail_dirty = Some(Instant::now());
        self.ctx.request_repaint_after(SAVE_DEBOUNCE);
    }

    /// 到点没再改动就落盘；每帧开头调一次。
    fn tick_dirty(&mut self) {
        if self
            .config_dirty
            .is_some_and(|since| since.elapsed() >= SAVE_DEBOUNCE)
        {
            self.flush_config();
        }
        if self
            .detail_dirty
            .is_some_and(|since| since.elapsed() >= SAVE_DEBOUNCE)
        {
            self.flush_detail();
        }
    }

    /// 立刻写全局配置（离开设置页、退出前用）。失败只提示，不打断界面。
    pub fn flush_config(&mut self) {
        if self.config_dirty.take().is_none() {
            return;
        }
        if let Err(err) = self.config.save(&self.paths.config_file()) {
            self.notify(format!("保存设置失败：{err}"));
        }
    }

    /// 立刻把实例设置的改动发给 bridge（离开实例设置页、切实例、退出前用）。
    pub fn flush_detail(&mut self) {
        if self.detail_dirty.take().is_none() {
            return;
        }
        self.save_detail();
    }

    /// 退出 / 收进托盘前把没写的改动都落盘。
    fn flush_dirty(&mut self) {
        self.flush_config();
        self.flush_detail();
    }

    /// 现在正停在实例设置表单上（这时改的东西才属于 `detail_edit`）。
    fn editing_detail_settings(&self) -> bool {
        self.detail.is_some()
            && self.detail_content.is_none()
            && self.detail_tab == DetailTab::Settings
    }

    /// 扫描本机 Java：`force` 为假时用磁盘缓存（逐条校验路径还在，10 分钟过期）。
    pub fn refresh_java_installs(&mut self, force: bool) {
        self.java_installs = crate::core::java::scan_cached(
            crate::Platform::current(),
            &self.paths,
            &self.config,
            force,
        );
    }

    /// 重新扫描本机 Java（设置页的「扫描」）。
    pub fn scan_java(&mut self) {
        self.refresh_java_installs(true);
        let count = self.java_installs.len();
        self.notify(format!("找到 {count} 个 Java"));
    }

    /// 弹系统目录选择框；没有 zenity 就退回手填路径的弹窗。
    pub fn pick_java_dir(&mut self) {
        if self.java_pick.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("java-dir-picker".to_owned())
            .spawn(move || {
                let picked = std::process::Command::new("zenity")
                    .args(["--file-selection", "--directory", "--title=选择 Java 目录"])
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                    .filter(|path| !path.is_empty());
                let _ = tx.send(picked);
            });
        match spawned {
            Ok(_) => self.java_pick = Some(rx),
            Err(_) => self.open_java_add(),
        }
    }

    /// 用系统文件选择框挑一个整合包。
    pub fn pick_modpack_file(&mut self) {
        if self.modpack_pick.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("modpack-picker".to_owned())
            .spawn(move || {
                let picked = std::process::Command::new("zenity")
                    .args([
                        "--file-selection",
                        "--title=选择整合包",
                        "--file-filter=整合包 (*.zip *.mrpack) | *.zip *.mrpack",
                        "--file-filter=所有文件 | *",
                    ])
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                    .filter(|path| !path.is_empty());
                let _ = tx.send(picked);
            });
        match spawned {
            Ok(_) => self.modpack_pick = Some(rx),
            Err(_) => self.notify("打不开文件选择框，把整合包直接拖进窗口就行"),
        }
    }

    /// 每帧收一下整合包选择框的结果。
    pub fn poll_modpack_pick(&mut self) {
        let Some(rx) = &self.modpack_pick else {
            return;
        };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.modpack_pick = None;
                self.request_modpack(std::path::PathBuf::from(path));
            }
            Ok(None) => self.modpack_pick = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.modpack_pick = None,
        }
    }

    /// 每帧收一下目录选择框的结果。
    pub fn poll_java_pick(&mut self) {
        let Some(rx) = &self.java_pick else {
            return;
        };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.java_pick = None;
                self.java_add_path = path;
                self.check_java_add();
                match self.java_add_check.clone() {
                    Some(Ok(_)) => self.add_java(),
                    Some(Err(reason)) => self.notify(reason),
                    None => {}
                }
            }
            Ok(None) => {
                self.java_pick = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.java_pick = None;
            }
        }
    }

    pub fn open_java_add(&mut self) {
        self.java_add_open = true;
        self.java_add_path.clear();
        self.java_add_check = None;
    }

    pub fn close_java_add(&mut self) {
        self.java_add_open = false;
        self.java_add_check = None;
    }

    /// 检查手填的目录能不能当 Java 用（有 `bin/java` 和 `release` 才算数）。
    pub fn check_java_add(&mut self) {
        let platform = crate::Platform::current();
        let raw = self.java_add_path.trim().to_owned();
        if raw.is_empty() {
            self.java_add_check = Some(Err("先填一个 JRE/JDK 目录".to_owned()));
            return;
        }
        let home = crate::core::java::normalize_home(std::path::Path::new(&raw), platform);
        self.java_add_check = Some(match crate::core::java::from_home(&home, platform) {
            Some(install) => Ok(install),
            None => Err(format!("{} 里没找到 bin/java", home.display())),
        });
    }

    /// 把检查通过的那个目录记进配置，并选为全局 Java。
    pub fn add_java(&mut self) {
        let Some(Ok(install)) = self.java_add_check.clone() else {
            return;
        };
        let home = install.home.clone();
        if !self.config.java_homes.iter().any(|known| known == &home) {
            self.config.java_homes.push(home.clone());
        }
        if !self.java_installs.iter().any(|known| known.home == home) {
            self.java_installs.push(install.clone());
            self.java_installs
                .sort_by_key(|install| std::cmp::Reverse(install.major));
        }
        // 只登记目录，不钉版本：全局永远是「自动选择」。
        match self.config.save(&self.paths.config_file()) {
            Ok(()) => self.notify(format!(
                "已加入扫描列表：Java {} · {}",
                install.major, install.version
            )),
            Err(err) => self.notify(format!("保存失败：{err}")),
        }
        self.java_add_open = false;
        self.java_add_check = None;
    }

    pub fn launch(&mut self, instance: &str) {
        let already_running = self
            .tasks
            .iter()
            .any(|task| task.kind == TaskKind::Run && task.title == instance && task.is_active());
        if already_running {
            self.notify(format!("{instance} 已经在运行了"));
            return;
        }
        let task = self.new_task(TaskKind::Run, instance.to_owned());
        self.bridge.send(Command::Launch {
            task,
            instance: instance.to_owned(),
        });
    }

    pub fn cancel(&mut self, id: TaskId) {
        self.bridge.send(Command::Cancel { task: id });
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
            // 立刻反馈，后台确认后再改。
            task.detail = "正在取消…".to_owned();
        }
    }

    /// 让后台重新读一遍实例列表。
    pub fn refresh(&mut self) {
        self.bridge.send(Command::RefreshInstances);
    }

    /// 打开新建实例弹窗（清单没拉过就先拉一次）。
    pub fn open_new_instance(&mut self) {
        self.show_new = true;
        self.new_error = None;
        self.new_name.clear();
        self.new_name_edited = false;
        self.new_name_taken = false;
        self.new_name_checked.clear();
        self.new_version = None;
        self.new_filter = VersionFilter::Release;
        self.new_loader = LoaderKind::None;
        self.new_loader_version = None;
        self.new_loader_versions.clear();
        self.new_loader_error = None;
        self.new_loader_cache_age = None;
        self.new_loader_versions_loading = false;
        self.new_request += 1;
        if self.new_versions.is_empty() && !self.new_versions_loading {
            self.new_versions_loading = true;
            self.bridge.send(Command::LoadManifest);
        }
    }

    pub fn loader_cache_key(&self, kind: LoaderKind, minecraft: &str) -> String {
        format!("{}|{minecraft}", kind.label())
    }

    /// 选原版版本：换名字默认值，并按新版本重查加载器版本。
    pub fn select_new_version(&mut self, id: String) {
        self.new_version_open = false;
        self.new_version = Some(id);
        if !self.new_name_edited {
            self.new_name = self.derived_name();
            self.check_new_name();
        }
        self.request_loader_versions();
    }

    pub fn set_new_loader(&mut self, kind: LoaderKind) {
        if self.new_loader == kind {
            return;
        }
        self.new_loader_open = false;
        self.new_loader = kind;
        self.new_loader_version = None;
        self.new_loader_versions.clear();
        self.new_loader_error = None;
        if !self.new_name_edited {
            self.new_name = self.derived_name();
            self.check_new_name();
        }
        self.request_loader_versions();
    }

    /// 查（或从缓存取）当前「加载器 + 原版版本」可用的加载器版本。
    /// 加载器版本列表缓存多久（同一版本反复打开向导不必重新联网）。
    const LOADER_CACHE_TTL: Duration = Duration::from_secs(24 * 3600);

    /// 丢掉缓存重新查一次。
    pub fn refresh_loader_versions(&mut self) {
        if let Some(minecraft) = self.new_version.clone() {
            let key = self.loader_cache_key(self.new_loader, &minecraft);
            self.new_loader_cache.retain(|(k, _, _)| k != &key);
        }
        self.new_loader_force = true;
        self.request_loader_versions();
        self.new_loader_force = false;
    }

    pub fn request_loader_versions(&mut self) {
        let Some(minecraft) = self.new_version.clone() else {
            return;
        };
        if self.new_loader == LoaderKind::None {
            self.new_loader_versions.clear();
            self.new_loader_versions_loading = false;
            self.new_loader_error = None;
            return;
        }
        let key = self.loader_cache_key(self.new_loader, &minecraft);
        if let Some((_, _, cached)) = self
            .new_loader_cache
            .iter()
            .find(|(k, at, _)| k == &key && at.elapsed() < Self::LOADER_CACHE_TTL)
        {
            self.new_loader_versions = cached.clone();
            self.new_loader_versions_loading = false;
            self.new_loader_error = None;
            if self.new_loader_version.is_none() {
                self.new_loader_version = cached
                    .iter()
                    .find(|row| row.stable)
                    .or_else(|| cached.first())
                    .map(|row| row.version.clone());
            }
            return;
        }
        self.new_request += 1;
        self.new_loader_versions_loading = true;
        self.new_loader_versions.clear();
        self.new_loader_version = None;
        self.new_loader_error = None;
        self.bridge.send(Command::LoaderVersions {
            kind: self.new_loader,
            minecraft,
            request: self.new_request,
            force: self.new_loader_force,
        });
    }

    /// 名字默认值：`26.3` / `26.3-neoforge`。
    pub fn derived_name(&self) -> String {
        let Some(minecraft) = &self.new_version else {
            return String::new();
        };
        let base = match self.new_loader {
            LoaderKind::None => minecraft.clone(),
            kind => format!("{minecraft}-{}", kind.label().to_lowercase()),
        };
        // 撞名就自动让开：26.3 -> 26.3-1 -> 26.3-2……
        if !self.name_taken(&base) {
            return base;
        }
        (1..999)
            .map(|n| format!("{base}-{n}"))
            .find(|candidate| !self.name_taken(candidate))
            .unwrap_or(base)
    }

    /// 这个名字是不是已经被现有实例占了（大小写不敏感，和 core 一致）。
    pub fn name_taken(&self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        if self
            .instances
            .iter()
            .any(|row| row.name.eq_ignore_ascii_case(name))
        {
            return true;
        }
        crate::core::instance::name_taken(&self.paths, name).unwrap_or(false)
    }

    /// 名字输入框失焦（或提交前）调一次。
    pub fn check_new_name(&mut self) {
        let name = self.new_name.trim().to_owned();
        self.new_name_taken = self.name_taken(&name);
        self.new_name_checked = name;
    }

    /// 当前输入的名字撞了没有（只认上次检查过的那次结果）。
    pub fn new_name_collides(&self) -> bool {
        self.new_name_taken && self.new_name_checked == self.new_name.trim()
    }

    /// 能不能点「创建」。
    pub fn can_create_instance(&self) -> bool {
        !self.new_name.trim().is_empty()
            && !self.new_name_collides()
            && self.new_version.is_some()
            && (self.new_loader == LoaderKind::None || self.new_loader_version.is_some())
    }

    pub fn submit_new_instance(&mut self) {
        let Some(minecraft) = self.new_version.clone() else {
            return;
        };
        // 提交前再确认一次，别让"打开弹窗后别人建了同名目录"漏过去。
        self.check_new_name();
        if self.new_name_collides() {
            self.new_error = Some("已存在同名实例，换个名字".to_owned());
            return;
        }
        let name = self.new_name.trim().to_owned();
        let loader_version = match self.new_loader {
            LoaderKind::None => None,
            _ => self.new_loader_version.clone(),
        };
        self.new_error = None;
        // 标题只放实例名，前面已经有「安装版本」这个分类了，别重复。
        let task = self.new_task(TaskKind::InstallVersion, name.clone());
        self.bridge.send(Command::CreateInstance {
            task,
            name,
            version: minecraft,
            loader: self.new_loader,
            loader_version,
        });
    }

    /// 选中一个 zip/整合包文件：先让后台识别，成功才弹预览。
    pub fn request_modpack(&mut self, path: std::path::PathBuf) {
        self.modpack_request += 1;
        self.bridge.send(Command::LoadModpack {
            request: self.modpack_request,
            path,
        });
        self.notify("正在读取整合包…");
    }

    /// 预览弹窗里点「开始导入」。
    pub fn start_modpack_import(&mut self) {
        let Some(preview) = self.modpack.clone() else {
            return;
        };
        let name = self.modpack_name.trim().to_owned();
        if name.is_empty() {
            self.notify("实例名不能为空");
            return;
        }
        let task = self.new_task(TaskKind::ImportModpack, name.clone());
        self.bridge.send(Command::ImportModpack {
            task,
            request: self.modpack_request,
            path: preview.path,
            name,
        });
        self.modpack = None;
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    // ---- 用户中心 ----

    /// 打开「添加账号」弹窗，同时让后台去要设备码。
    pub fn open_login(&mut self) {
        self.login_request += 1;
        self.login = Some(LoginState::new(self.login_request));
        self.bridge.send(Command::Login {
            request: self.login_request,
        });
    }

    /// 关掉弹窗；还在等用户输码的话，通知后台停止轮询。
    pub fn close_login(&mut self) {
        if let Some(login) = self.login.take() {
            self.bridge.send(Command::CancelLogin {
                request: login.request,
            });
        }
    }

    pub fn set_default_account(&mut self, uuid: &str) {
        self.bridge.send(Command::SetDefaultAccount {
            uuid: uuid.to_owned(),
        });
    }

    pub fn refresh_account(&mut self, uuid: &str) {
        self.notify("正在刷新登录…");
        self.bridge.send(Command::RefreshAccount {
            uuid: uuid.to_owned(),
        });
    }

    /// 删账号要二次确认。
    pub fn remove_account(&mut self, uuid: &str) {
        self.confirm_remove = Some(uuid.to_owned());
    }

    /// 开发用的假弹窗：`MC_GUI_FAKE_LOGIN=1` 时直接摆出「已拿到设备码」的样子，
    /// 不联网，方便调排版。
    #[cfg(debug_assertions)]
    fn preview_login(&mut self) {
        if std::env::var_os("MC_GUI_FAKE_LOGIN").is_none() {
            return;
        }
        self.login_request += 1;
        let mut login = LoginState::new(self.login_request);
        login.user_code = Some("QK7H-D3XM".to_owned());
        login.verification_uri = "https://www.microsoft.com/link".to_owned();
        login.expires_in = 900;
        self.login = Some(login);
    }

    pub fn reload_accounts(&mut self) {
        self.bridge.send(Command::LoadAccounts);
    }

    /// 确认框里点了「移除」：让后台删，删成功后 `Event::Accounts` 会把框收掉。
    pub fn confirm_remove_account(&mut self) {
        if let Some(uuid) = self.confirm_remove.take() {
            self.bridge.send(Command::RemoveAccount { uuid });
        }
    }

    /// 卡片上点了「删除」：先弹确认框，不动磁盘。
    pub fn ask_delete(&mut self, name: &str) {
        self.confirm_delete = Some(name.to_owned());
    }

    /// 确认框里点了「删除」：交给后台删，结果回来再收框。
    pub fn confirm_delete_instance(&mut self) {
        if let Some(name) = self.confirm_delete.take() {
            self.bridge.send(Command::DeleteInstance { name });
        }
    }

    pub fn account(&self, uuid: &str) -> Option<&AccountRow> {
        self.accounts.iter().find(|account| account.uuid == uuid)
    }

    pub fn task(&self, id: TaskId) -> Option<&Task> {
        self.tasks.iter().find(|task| task.id == id)
    }

    pub fn running_tasks(&self) -> usize {
        self.tasks.iter().filter(|task| task.is_active()).count()
    }

    pub fn set_theme(&mut self, ctx: &egui::Context, theme: ThemePreference) {
        self.theme = theme;
        self.palette = theme.palette();
        theme::apply(ctx, self.palette);
        self.config.theme = theme.key().to_owned();
        // 主题切换很轻，但同样走防抖：连点几个主题时只在最后写一次。
        self.mark_config_dirty();
    }

    fn handle_window_signals(&mut self, ctx: &egui::Context) {
        // 第二个进程隔着 socket 叫我们出来。
        let mut wake = false;
        while self.wake_rx.try_recv().is_ok() {
            wake = true;
        }
        let mut tray_signals = Vec::new();
        if let Some(rx) = &self.tray_rx {
            while let Ok(signal) = rx.try_recv() {
                tray_signals.push(signal);
            }
        }
        for signal in tray_signals {
            match signal {
                TraySignal::Show => wake = true,
                TraySignal::Quit => self.quit = true,
            }
        }
        if wake {
            self.show_window(ctx);
        }

        if ctx.input(|input| input.viewport().close_requested()) && self.tray.is_some() {
            // 有托盘就收起来；真退出走托盘菜单。
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
            // 收进托盘之后就没帧了，没落盘的设置现在必须写掉。
            self.flush_dirty();
        }
    }

    pub fn show_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.hidden = false;
    }
}

/// 大数字变成 `1.2 GB`。
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.tick_detail_counts();
        let ctx = ui.ctx().clone();
        if self.quit {
            // 退出前把防抖里还压着的设置写掉。
            self.flush_dirty();
            super::single_instance::shutdown(&self.socket);
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        self.handle_window_signals(&ctx);
        self.handle_events();
        // 停手超过防抖窗口就把设置落盘。
        self.tick_dirty();
        self.poll_java_pick();
        self.poll_modpack_pick();
        if let Some(scan) = &mut self.scan {
            scan.poll(&ctx);
        }
        // 扫描陆续认出新项目时，把身份补写进关系缓存（真新装的文件才需要算 sha1）。
        if let Some(scan) = &self.scan {
            let count = scan.source.len();
            if count != self.scan_identity_count {
                self.scan_identity_count = count;
                if self.detail_content == Some(ContentKind::Mods) {
                    self.reload_relations();
                }
            }
        }
        self.request_cross_links();
        self.request_project_urls();
        super::tasks::prune(&mut self.tasks, Instant::now());
        self.refresh_logs();
        // 记下这帧开始时的位置，画完看有没有离开设置页（离开就立刻落盘）。
        let page_before = self.page;
        let editing_detail_before = self.editing_detail_settings();
        self.handle_keys(&ctx);

        self.draw_rail(ui);
        self.draw_status_bar(ui);
        if self.tasks_open {
            self.draw_tasks_drawer(ui);
        }
        if self.logs_open {
            self.draw_logs_drawer(ui);
        }
        self.take_dropped_files(&ctx);
        self.draw_modpack_dialog(&ctx);
        self.draw_delete_dialog(&ctx);
        self.draw_mods_delete_dialog(&ctx);
        self.draw_mods_duplicates_dialog(&ctx);
        self.draw_mods_updates_dialog(&ctx);
        self.draw_market_install_dialog(&ctx);

        let palette = self.palette;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.bg)
                    .inner_margin(egui::Margin::same(theme::SPACE_5 as i8)),
            )
            .show(ui, |ui| {
                if self.page == Page::Home && self.detail.is_some() {
                    pages::instance::show(self, ui);
                } else {
                    match self.page {
                        Page::Home => pages::home::show(self, ui),
                        Page::Accounts => pages::accounts::show(self, ui),
                        Page::Settings => pages::settings::show(self, ui),
                    }
                }
            });

        if self.running_tasks() > 0 {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        // 失败重试重新打开的弹层：版本列表一到就按上次的选择复原（只触发一次）。
        if self.market_install.as_ref().is_some_and(|state| {
            state.last_attempt.is_some() && !state.loading && !state.versions.is_empty()
        }) {
            self.restore_install_attempt();
        }

        // 离开设置页 / 实例设置表单：立刻把防抖里的改动落盘，别留到下次进来。
        if page_before == Page::Settings && self.page != Page::Settings {
            self.flush_config();
        }
        if editing_detail_before && !self.editing_detail_settings() {
            self.flush_detail();
        }
    }

    fn on_exit(&mut self, _gl: Option<&glow::Context>) {
        // 兜底：正常退出路径应该已经 flush 过（实例设置的写盘在后台线程，
        // 这里发出命令后进程可能马上结束，只保证尽力而为）。
        self.flush_dirty();
        super::single_instance::shutdown(&self.socket);
    }
}

/// 保存配置；失败时只提示，不打断界面。
pub fn save_config(config: &Config, paths: &Paths, on_error: impl FnOnce(anyhow::Error)) {
    if let Err(err) = config.save(&paths.config_file()) {
        on_error(err);
    }
}

/// 任务的进度条颜色。
pub fn progress_color(palette: &Palette, task: &Task) -> Color32 {
    progress_color_for_state(palette, task.state)
}

/// 按任务状态取进度条颜色（不借任务本体，弹层只拿了一份快照）。
pub fn progress_color_for_state(palette: &Palette, state: TaskState) -> Color32 {
    match state {
        TaskState::Failed => palette.danger,
        TaskState::Cancelled => palette.text_disabled,
        _ => palette.accent,
    }
}

/// 任务右边的状态文字。
pub fn task_time_text(task: &Task) -> String {
    match task.state {
        TaskState::Succeeded => "已完成".to_owned(),
        TaskState::Cancelled => "已取消".to_owned(),
        TaskState::Failed => "失败".to_owned(),
        _ if task.pid.is_some() => format!("已运行 {}", format_duration(task.runtime())),
        _ => "进行中".to_owned(),
    }
}

/// 细进度条（4px，圆角 2）。
pub fn thin_progress(
    ui: &mut egui::Ui,
    palette: &Palette,
    fraction: f32,
    color: Color32,
    width: f32,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 4.0), egui::Sense::hover());
    let radius = CornerRadius::same(2);
    ui.painter().rect_filled(
        rect,
        radius,
        theme::blend(palette.panel, palette.text, 0.10),
    );
    if fraction > 0.0 {
        let filled = egui::Rect::from_min_size(
            rect.min,
            egui::vec2(rect.width() * fraction.clamp(0.0, 1.0), rect.height()),
        );
        ui.painter().rect_filled(filled, radius, color);
    }
}
