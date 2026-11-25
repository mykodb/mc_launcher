//! 主窗口：左侧栏 + 内容区 + 任务抽屉 + 日志抽屉 + 状态条。
//!
//! 所有绘制都从这里串起来；页面在 [`super::pages`]，只吃 `&mut GuiApp`。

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
    pub error: Option<String>,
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
    /// 安装弹层的请求编号。
    pub market_install_request: u64,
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
    /// 市场图标下载失败的键：同一会话不再重试，免得一直卡在「加载中」。
    market_icon_failed: HashSet<String>,
    socket: PathBuf,
    /// 后台线程用它唤醒重绘（元数据/图标流式到达时不再靠定时轮询）。
    ctx: egui::Context,
    _lock: GuiLock,
}

impl GuiApp {
    #[allow(clippy::too_many_arguments)]
    #[allow(unused_mut)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: Paths,
        config: Config,
        theme_preference: ThemePreference,
        socket: PathBuf,
        lock: GuiLock,
        wake_rx: Receiver<()>,
    ) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, theme_preference.palette());
        // 默认 Shift+滚轮会被 egui 当成横向滚动；模组列表只有竖向，而 Shift 又要用来拖选，
        // 于是拖选时滚轮会「失灵」。这里取消 Shift 的横滚含义，让它照常竖着滚。
        cc.egui_ctx.options_mut(|options| {
            options.input_options.horizontal_scroll_modifier = egui::Modifiers::NONE;
        });

        let (tray_tx, tray_rx) = std::sync::mpsc::channel();
        let tray = super::tray::spawn(tray_tx);
        let tray_rx = tray.as_ref().map(|_| tray_rx);

        let bridge = super::bridge::spawn(cc.egui_ctx.clone(), paths.clone());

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
            market: MarketState::default(),
            market_icons: std::collections::HashMap::new(),
            market_icons_pending: HashSet::new(),
            market_install: None,
            market_installed: std::collections::BTreeMap::new(),
            scan_identity_count: 0,
            market_cross_pending: std::collections::HashSet::new(),
            market_url_pending: std::collections::HashSet::new(),
            market_url_request: 0,
            market_cross_request: 0,
            market_install_request: 0,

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
            market_icon_failed: HashSet::new(),
            socket,
            ctx: cc.egui_ctx.clone(),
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
            self.market = MarketState::default();
            self.relations_backfill_sent.clear();
            self.relations_cross_sent = false;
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

    /// 当前详情实例的 `mods/` 目录。
    pub fn mods_dir(&self) -> Option<PathBuf> {
        let instance = self.detail.as_ref()?;
        Some(instance.dir(&self.paths).join(ContentKind::Mods.dir()))
    }

    /// 重读 `mods/`：只把变了的东西应用上去，不整体重建扫描。外加固态改名（.disabled）
    /// 会认成同一份文件的改名，元数据/图标跟着迁过去，列表不会闪。
    pub fn rescan_mods(&mut self) {
        let Some(dir) = self.mods_dir() else {
            return;
        };
        let entries = crate::gui::modscan::read_entries(&dir, ContentKind::Mods);
        let Some(scan) = self.scan.as_ref() else {
            self.restart_mods_scan(dir, entries);
            return;
        };

        let new_names: HashSet<String> = entries.iter().map(|entry| entry.name.clone()).collect();
        let mut added = Vec::new();
        let mut content_changed = false;
        for entry in &entries {
            match scan.entries.iter().find(|old| old.name == entry.name) {
                Some(old) => content_changed |= old.size != entry.size,
                None => added.push(entry.clone()),
            }
        }
        let mut removed: Vec<(String, u64)> = scan
            .entries
            .iter()
            .filter(|old| !new_names.contains(&old.name))
            .map(|old| (old.name.clone(), old.size))
            .collect();

        if content_changed {
            // 同名文件内容被换了（外部替换/更新），元数据得重扫。
            self.restart_mods_scan(dir, entries);
            return;
        }
        if added.is_empty() && removed.is_empty() {
            return;
        }

        let normalized = |name: &str| -> String {
            name.strip_suffix(crate::core::mods::DISABLED_SUFFIX)
                .unwrap_or(name)
                .to_owned()
        };
        let mut renames: Vec<(String, String, bool)> = Vec::new();
        let mut remainder = Vec::new();
        for entry in added {
            let pos = removed.iter().position(|(name, size)| {
                *size == entry.size && normalized(name) == normalized(&entry.name)
            });
            match pos {
                Some(pos) => {
                    let (old_name, _) = removed.remove(pos);
                    renames.push((old_name, entry.name, entry.enabled));
                }
                None => remainder.push(entry),
            }
        }
        let ctx = self.ctx.clone();
        let cache_dir = self.paths.cache_dir();
        if let Some(scan) = self.scan.as_mut() {
            for (old_name, new_name, enabled) in &renames {
                scan.rename_entry(old_name, new_name, *enabled);
            }
            for (name, _) in &removed {
                scan.remove_entry(name);
            }
            // 真有新文件（拖进来/手动放进来）才补扫——只扫这几个，已有条目不动。
            if !remainder.is_empty() {
                scan.scan_more(ctx, cache_dir, dir.clone(), remainder);
            }
        }
        for (old_name, new_name, _) in &renames {
            if self.mods_selected.remove(old_name) {
                self.mods_selected.insert(new_name.clone());
            }
        }
        for (name, _) in &removed {
            self.mods_selected.remove(name);
        }
        if let Some(scan) = self.scan.as_ref() {
            let names: HashSet<&str> = scan
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect();
            self.mods_selected
                .retain(|key| names.contains(key.as_str()));
        }
        self.mods_anchor = None;
        self.mods_paint = None;
    }

    /// 目录变化大到需要重建：重新起一次扫描。
    fn restart_mods_scan(&mut self, dir: PathBuf, entries: Vec<crate::gui::modscan::Entry>) {
        let keys: HashSet<&str> = entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| entry.key.as_str())
            .collect();
        self.mods_selected.retain(|key| keys.contains(key.as_str()));
        self.mods_anchor = None;
        self.mods_paint = None;
        self.scan = Some(crate::gui::modscan::start(
            self.ctx.clone(),
            self.paths.cache_dir(),
            dir,
            entries,
        ));
    }

    /// 批量启用/禁用选中的模组。
    pub fn set_mods_enabled(&mut self, keys: &[String], enabled: bool) {
        if keys.is_empty() {
            return;
        }
        let (Some(instance), Some(dir)) = (self.detail.as_ref(), self.mods_dir()) else {
            return;
        };
        self.bridge.send(Command::SetModsEnabled {
            instance: instance.name.clone(),
            dir,
            keys: keys.to_vec(),
            enabled,
        });
    }

    /// 弹「删除模组」确认。
    pub fn request_mods_delete(&mut self) {
        if !self.mods_selected.is_empty() {
            self.confirm_mods_delete = true;
        }
    }

    /// 文件操作完成：就地改扫描结果，不重建整个列表——选中保留、图片和元数据不闪。
    fn apply_mods_changed(&mut self, verb: &str, keys: &[String], failed: &[String]) {
        let failed_names: std::collections::HashSet<&str> = failed
            .iter()
            .filter_map(|message| message.split_once('：').map(|(name, _)| name))
            .collect();
        match verb {
            "启用" | "禁用" => {
                let enabled = verb == "启用";
                if let Some(scan) = self.scan.as_mut() {
                    for key in keys {
                        if failed_names.contains(key.as_str()) {
                            continue;
                        }
                        // 已经是目标状态的条目本来就不会改名（批量禁用里混着已禁用的项很常见），
                        // 这里再拼一次后缀会把名字弄成 `foo.jar.disabled.disabled`。
                        // 目标状态和现状一致就不改名：`E == ！enabled` 表示已经在目标状态。
                        let disabled_name = key.ends_with(crate::core::mods::DISABLED_SUFFIX);
                        if disabled_name != enabled {
                            continue;
                        }
                        let new_name = if enabled {
                            key.strip_suffix(crate::core::mods::DISABLED_SUFFIX)
                                .map(str::to_owned)
                                .unwrap_or_else(|| key.clone())
                        } else {
                            format!("{key}{}", crate::core::mods::DISABLED_SUFFIX)
                        };
                        scan.rename_entry(key, &new_name, enabled);
                        if self.mods_selected.remove(key) {
                            self.mods_selected.insert(new_name);
                        }
                    }
                }
            }
            "删除" => {
                if let Some(scan) = self.scan.as_mut() {
                    for key in keys {
                        if failed_names.contains(key.as_str()) {
                            continue;
                        }
                        scan.remove_entry(key);
                        self.mods_selected.remove(key);
                    }
                }
            }
            _ => {
                // 安装落地的是新文件，直接整目录重扫一次即可。
                self.rescan_mods();
                return;
            }
        }
        self.mods_anchor = None;
        self.mods_paint = None;
        // 选中集合里被顶掉/删掉的旧名字清掉。
        if let Some(scan) = self.scan.as_ref() {
            let names: std::collections::HashSet<&str> = scan
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect();
            self.mods_selected
                .retain(|key| names.contains(key.as_str()));
        }
    }

    /// 确认后真的删：后台逐个删，回 `ModsChanged`。
    pub fn delete_selected_mods(&mut self) {
        if self.mods_selected.is_empty() {
            return;
        }
        let keys: Vec<String> = self.mods_selected.iter().cloned().collect();
        let (Some(instance), Some(dir)) = (self.detail.as_ref(), self.mods_dir()) else {
            return;
        };
        self.bridge.send(Command::DeleteMods {
            instance: instance.name.clone(),
            dir,
            keys,
        });
    }

    /// 把拖进来的 jar / zip 复制进当前实例的 `mods/`。
    pub fn install_mods(&mut self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let (Some(instance), Some(dir)) = (self.detail.as_ref(), self.mods_dir()) else {
            return;
        };
        self.bridge.send(Command::InstallMods {
            instance: instance.name.clone(),
            dir,
            files,
        });
    }

    /// 进「下载」页时把第一次搜索发出去。
    pub fn open_market(&mut self) {
        let market = &self.market;
        if market.items.is_empty()
            && !market.loading
            && market.error.is_none()
            && market.dirty_since.is_none()
        {
            self.request_market_search(0);
        }
    }

    /// 输入框改了，等停止输入 400ms 再搜。
    pub fn mark_market_dirty(&mut self) {
        self.market.dirty_since = Some(Instant::now());
    }

    /// 每帧调一下：防抖到点就真的发请求。
    pub fn tick_market(&mut self) {
        let due = self
            .market
            .dirty_since
            .is_some_and(|since| since.elapsed() >= Duration::from_millis(400));
        if due {
            self.market.dirty_since = None;
            self.request_market_search(0);
        }
    }

    /// 换平台 / 换筛选后立刻重搜第一页。
    pub fn set_market_platform(&mut self, platform: MarketPlatform) {
        if self.market.platform == platform && !self.market.items.is_empty() {
            return;
        }
        if self.market.platform != platform {
            self.market.platform = platform;
            self.market.categories.clear();
            self.market.categories_ready = None;
        }
        self.request_market_search(0);
    }

    pub fn reload_market(&mut self) {
        self.request_market_search(0);
    }

    pub fn load_more_market(&mut self) {
        if self.market.loading || !self.market.has_more {
            return;
        }
        self.request_market_search(self.market.items.len());
    }

    /// 点市场卡片「安装」：先拉这个项目的版本列表。
    pub fn open_market_install(&mut self, item: &crate::core::market::MarketItem) {
        let Some(instance) = self.detail.as_ref() else {
            return;
        };
        let game_version = self
            .market
            .game_version
            .clone()
            .unwrap_or_else(|| instance.version.clone());
        let loader = self.market.loader;
        self.market_install_request += 1;
        let request = self.market_install_request;
        self.market_install = Some(InstallState {
            title: item.title.clone(),
            platform: item.platform,
            project_id: item.project_id.clone(),
            request,
            loading: true,
            ..Default::default()
        });
        self.bridge.send(Command::MarketProjectVersions {
            request,
            platform: item.platform,
            project_id: item.project_id.clone(),
            game_version,
            loader,
        });
    }

    /// 给已识别但还没查过跨平台对应的项目排队发请求（一次最多 3 个）。
    pub fn request_cross_links(&mut self) {
        if self.detail_content != Some(ContentKind::Mods) {
            return;
        }
        let queued: Vec<(String, String, String, crate::core::market::MarketPlatform)> = self
            .market_installed
            .iter()
            .filter(|(key, entry)| {
                !entry.cross_checked && !self.market_cross_pending.contains(*key)
            })
            .take(3)
            .map(|(key, entry)| {
                let platform = if entry.platform == "modrinth" {
                    crate::core::market::MarketPlatform::Modrinth
                } else {
                    crate::core::market::MarketPlatform::CurseForge
                };
                (
                    key.clone(),
                    entry.project_id.clone(),
                    entry.title.clone(),
                    platform,
                )
            })
            .collect();
        for (key, project_id, title, platform) in queued {
            self.market_cross_pending.insert(key.clone());
            self.market_cross_request = self.market_cross_request.wrapping_add(1);
            self.bridge.send(Command::MarketCrossLink {
                request: self.market_cross_request,
                key,
                platform,
                project_id,
                title,
            });
        }
    }

    /// 补齐已安装项目的详情页地址：CurseForge 的数字 id 不能直接当链接，得查一次 slug。
    pub fn request_project_urls(&mut self) {
        let queued: Vec<(String, String, String)> = self
            .market_installed
            .iter()
            .filter(|(key, entry)| {
                entry.platform == "curseforge"
                    && entry.url.is_none()
                    && !self.market_url_pending.contains(*key)
            })
            .take(3)
            .map(|(key, entry)| {
                (
                    key.clone(),
                    entry.platform.clone(),
                    entry.project_id.clone(),
                )
            })
            .collect();
        for (key, platform, project_id) in queued {
            self.market_url_pending.insert(key.clone());
            self.market_url_request = self.market_url_request.wrapping_add(1);
            self.bridge.send(Command::MarketProjectUrl {
                request: self.market_url_request,
                key,
                platform,
                project_id,
            });
        }
    }

    /// 重新读实例内的关系缓存，市场卡片靠它显示「已安装」。
    ///
    /// 顺便把「扫描认出的项目」补进缓存：早期装的 jar 没有安装记录，
    /// 但扫描已经知道它属于哪个平台项目，补一条就能标「已安装」。
    ///
    /// 这里**不读文件、不算 sha1**：整份 jar 读一遍放在界面线程会把 UI 卡住，
    /// 候选文件名交给后台线程算完再发事件回来重读。
    pub fn reload_relations(&mut self) {
        let Some(mods_dir) = self.mods_dir() else {
            self.market_installed.clear();
            return;
        };
        let Some(instance) = &self.detail else {
            self.market_installed.clear();
            return;
        };
        let instance_dir = instance.dir(&self.paths);
        let relations = crate::core::relations::Relations::load(&instance_dir);

        let mut candidates: Vec<String> = Vec::new();
        if let Some(scan) = &self.scan {
            let known: HashSet<String> = relations
                .files
                .values()
                .map(|entry| entry.file_name.clone())
                .collect();
            for entry in &scan.entries {
                if known.contains(entry.name.as_str()) {
                    continue;
                }
                // 只有「扫描已经认出平台项目」的才值得补，否则白算一次 sha1。
                if !scan.source.contains_key(&entry.name) {
                    continue;
                }
                candidates.push(entry.name.clone());
            }
        }

        let mut files: Vec<(String, PathBuf)> = Vec::new();
        for name in candidates {
            if !self.relations_backfill_sent.insert(name.clone()) {
                continue;
            }
            files.push((name.clone(), mods_dir.join(&name)));
        }

        // 早期版本的跨平台记录没有存 CurseForge slug，补不到 slug 就拼不出可点的
        // 详情页链接；让后台把这类记录标成「没查过」再重新匹配一次。UI 不再自己写盘，
        // 免得和后台的保存互相覆盖。
        let cross_outdated = relations.files.values().any(|entry| {
            entry.cross_checked
                && entry
                    .cross
                    .as_ref()
                    .is_some_and(|cross| cross.platform == "curseforge" && cross.slug.is_none())
        });
        let fix_cross = cross_outdated && !self.relations_cross_sent;
        if !files.is_empty() || fix_cross {
            if fix_cross {
                self.relations_cross_sent = true;
            }
            self.bridge.send(Command::RelationsBackfill {
                instance_dir: instance_dir.clone(),
                files,
            });
        }

        self.market_installed = relations
            .by_project()
            .into_iter()
            .map(|(key, entry)| (key, entry.clone()))
            .collect();
    }

    pub fn close_market_install(&mut self) {
        self.market_install = None;
    }

    /// 弹层里点了「安装」：下载选中的版本。
    pub fn confirm_market_install(&mut self) {
        let Some(dir) = self.mods_dir() else {
            return;
        };
        let Some(install) = &mut self.market_install else {
            return;
        };
        if install.installing {
            return;
        }
        let Some(version) = install
            .selected
            .and_then(|index| install.versions.get(index))
            .cloned()
        else {
            return;
        };
        install.installing = true;
        install.error = None;
        let request = install.request;
        let platform = install.platform;
        let project_id = install.project_id.clone();
        let title = install.title.clone();
        let instance_dir = self
            .detail
            .as_ref()
            .map(|instance| instance.dir(&self.paths))
            .unwrap_or_default();
        self.bridge.send(Command::MarketInstall {
            request,
            version: Box::new(version),
            dir,
            instance_dir,
            platform,
            project_id,
            title,
        });
    }

    /// 发一次搜索；`offset == 0` 等于重新开始。
    pub fn request_market_search(&mut self, offset: usize) {
        let Some(instance) = self.detail.as_ref() else {
            return;
        };
        let platform = self.market.platform;
        let query = MarketQuery {
            platform,
            search: self.market.search.trim().to_owned(),
            categories: self.market.categories.clone(),
            game_version: self
                .market
                .game_version
                .clone()
                .unwrap_or_else(|| instance.version.clone()),
            loader: self.market.loader,
            sort: self.market.sort,
            client_side: self.market.client_side,
            server_side: self.market.server_side,
            offset,
            limit: PAGE_SIZE,
        };
        self.market.request += 1;
        let request = self.market.request;
        self.market.loading = true;
        self.market.error = None;
        if offset == 0 {
            self.market.items.clear();
            self.market.total = None;
            self.market.has_more = false;
        }
        self.bridge.send(Command::MarketSearch {
            request,
            query: Box::new(query),
        });
    }

    /// 分类列表按需拉一次（换平台会重拉）。
    pub fn ensure_market_categories(&mut self) {
        let platform = self.market.platform;
        if self
            .market
            .categories_ready
            .as_ref()
            .is_some_and(|(ready, _)| *ready == platform)
        {
            return;
        }
        let Some(instance) = self.detail.as_ref() else {
            return;
        };
        self.market.categories_request += 1;
        let request = self.market.categories_request;
        self.bridge.send(Command::MarketCategories {
            request,
            platform,
            game_version: instance.version.clone(),
            loader: (!instance.loader.is_none()).then_some(instance.loader),
        });
    }

    /// 有缓存就读成纹理，没有就让后台去下一张。
    pub fn ensure_market_versions(&mut self) {
        if self.market.versions_ready.is_some() || self.market.versions_loading {
            return;
        }
        self.market.versions_loading = true;
        self.market.versions_request += 1;
        let request = self.market.versions_request;
        self.bridge.send(Command::MarketVersions { request });
    }

    pub fn ensure_market_icon(&mut self, key: &str, url: Option<&str>) {
        if self.market_icons.contains_key(key) {
            return;
        }
        // 这个会话里已经失败过：别再重排队，否一张坏图标会一直转圈。
        if self.market_icon_failed.contains(key) {
            return;
        }
        if !self.market_icons_pending.insert(key.to_owned()) {
            return;
        }
        let dir = self.paths.cache_dir();
        if let Some(icon) = crate::core::identify::load_icon(&dir, key) {
            let color =
                egui::ColorImage::from_rgba_unmultiplied([icon.width, icon.height], &icon.rgba);
            let texture = self.ctx.load_texture(
                format!("market-icon-{key}"),
                color,
                egui::TextureOptions::LINEAR,
            );
            self.market_icons.insert(key.to_owned(), texture);
            self.market_icons_pending.remove(key);
            return;
        }
        let Some(url) = url else {
            self.market_icons_pending.remove(key);
            return;
        };
        self.bridge.send(Command::MarketIcon {
            key: key.to_owned(),
            url: url.to_owned(),
        });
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

    fn handle_events(&mut self) {
        for event in self.bridge.drain() {
            match event {
                Event::Instances(rows) => {
                    let selected_still_there = self
                        .selected
                        .as_ref()
                        .is_some_and(|name| rows.iter().any(|row| &row.name == name));
                    if !selected_still_there {
                        self.selected = rows.first().map(|row| row.name.clone());
                    }
                    self.instances = rows;
                }
                Event::State(id, state) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = state;
                        if !state.is_active() && task.ended.is_none() {
                            task.ended = Some(Instant::now());
                        }
                    }
                }
                Event::Progress(id, progress) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.apply(&progress);
                    }
                }
                Event::GameStarted(id, pid, log) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.pid = Some(pid);
                        task.log_file = Some(log);
                        task.state = TaskState::Running;
                        task.detail = "运行中".to_owned();
                    }
                }
                Event::Succeeded(id) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = TaskState::Succeeded;
                        task.ended = Some(Instant::now());
                    }
                }
                Event::Failed(id, message) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.state = TaskState::Failed;
                        task.error = Some(message.clone());
                        task.ended = Some(Instant::now());
                        task.detail = "失败".to_owned();
                    }
                    self.notify(message);
                }
                Event::GameExited(id, status) => {
                    if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                        task.detail = format!("已退出（{status}）");
                        task.pid = None;
                    }
                }
                Event::Notice(text) => self.notify(text),
                Event::ModsChanged {
                    verb,
                    done,
                    failed,
                    keys,
                } => {
                    if failed.is_empty() {
                        if done > 0 {
                            self.notify(format!("已{verb} {done} 个模组"));
                        }
                    } else {
                        let first: Vec<&str> = failed.iter().take(2).map(String::as_str).collect();
                        let mut text = format!(
                            "{verb} {done} 个，{} 个失败：{}",
                            failed.len(),
                            first.join("；")
                        );
                        if failed.len() > first.len() {
                            text.push_str(" …");
                        }
                        self.notify(text);
                    }
                    self.confirm_mods_delete = false;
                    self.apply_mods_changed(verb, &keys, &failed);
                }
                Event::MarketResults { request, page } => {
                    if request != self.market.request {
                        continue;
                    }
                    self.market.loading = false;
                    self.market.total = page.total;
                    self.market.has_more = page.has_more;
                    self.market.items.extend(page.items);
                }
                Event::MarketFailed { request, message } => {
                    if request != self.market.request {
                        continue;
                    }
                    self.market.loading = false;
                    self.market.error = Some(message);
                }
                Event::MarketCategories {
                    request,
                    categories,
                } => {
                    if request != self.market.categories_request {
                        continue;
                    }
                    self.market.categories_ready = Some((self.market.platform, categories));
                }
                Event::MarketVersions { request, versions } => {
                    self.market.versions_loading = false;
                    if request == self.market.versions_request {
                        self.market.versions_ready = Some(versions);
                    }
                }
                Event::MarketProjectVersions { request, versions } => {
                    let Some(install) = &mut self.market_install else {
                        continue;
                    };
                    if install.request != request {
                        continue;
                    }
                    install.loading = false;
                    install.selected = versions
                        .iter()
                        .position(|version| version.kind == "release")
                        .or(if versions.is_empty() { None } else { Some(0) });
                    install.versions = versions;
                }
                Event::MarketCrossLink { request, key, link } => {
                    if request == 0 {
                        continue;
                    }
                    self.market_cross_pending.remove(&key);
                    let Some(instance) = &self.detail else {
                        continue;
                    };
                    let instance_dir = instance.dir(&self.paths);
                    let mut relations = crate::core::relations::Relations::load(&instance_dir);
                    if let Some(entry) = relations
                        .files
                        .values_mut()
                        .find(|entry| format!("{}:{}", entry.platform, entry.project_id) == key)
                    {
                        entry.cross = link.clone();
                        entry.cross_checked = true;
                    }
                    let _ = relations.save(&instance_dir);
                    if let Some(entry) = self.market_installed.get_mut(&key) {
                        entry.cross = link;
                        entry.cross_checked = true;
                    }
                }
                Event::MarketProjectUrl { request, key, url } => {
                    if request == 0 {
                        continue;
                    }
                    self.market_url_pending.remove(&key);
                    let Some(instance) = &self.detail else {
                        continue;
                    };
                    let instance_dir = instance.dir(&self.paths);
                    let mut relations = crate::core::relations::Relations::load(&instance_dir);
                    if let Some(entry) = relations
                        .files
                        .values_mut()
                        .find(|entry| format!("{}:{}", entry.platform, entry.project_id) == key)
                    {
                        entry.url = url.clone();
                    }
                    let _ = relations.save(&instance_dir);
                    if let Some(entry) = self.market_installed.get_mut(&key) {
                        entry.url = url;
                    }
                }
                Event::MarketInstallDone { request, file_name } => {
                    // 下载在后台进行，弹层可以被提前关掉；结果仍要落地提示和刷新。
                    if self.market_install.as_ref().map(|install| install.request) == Some(request)
                    {
                        self.market_install = None;
                    }
                    self.reload_relations();
                    self.notify(format!("已安装 {file_name}"));
                    self.rescan_mods();
                }
                Event::MarketInstallFailed { request, message } => {
                    if let Some(install) = &mut self.market_install
                        && install.request == request
                    {
                        install.loading = false;
                        install.installing = false;
                        install.error = Some(message);
                    } else {
                        self.notify(format!("安装失败：{message}"));
                    }
                }
                Event::MarketVersionsFailed { request, message } => {
                    if let Some(install) = &mut self.market_install
                        && install.request == request
                    {
                        install.loading = false;
                        install.error = Some(message);
                    }
                }
                Event::MarketIcon { key, ok } => {
                    self.market_icons_pending.remove(&key);
                    if !ok {
                        // 失败也要清 pending，并记住别再为重试；图标位显示占位即可。
                        self.market_icon_failed.insert(key);
                        continue;
                    }
                    self.market_icon_failed.remove(&key);
                    if self.market_icons.contains_key(&key) {
                        continue;
                    }
                    let dir = self.paths.cache_dir();
                    if let Some(icon) = crate::core::identify::load_icon(&dir, &key) {
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [icon.width, icon.height],
                            &icon.rgba,
                        );
                        let texture = self.ctx.load_texture(
                            format!("market-icon-{key}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        );
                        self.market_icons.insert(key, texture);
                    }
                }
                Event::RelationsBackfilled { .. } => {
                    // 后台已经把认出的身份补进关系缓存（sha1 是它算的），
                    // 这里只从磁盘重读一次，很快，界面不再自己读 jar。
                    if self.detail.is_some() && self.detail_content == Some(ContentKind::Mods) {
                        self.reload_relations();
                    }
                }
                Event::Manifest { versions, error } => {
                    self.new_versions_loading = false;
                    self.new_versions = versions;
                    self.new_versions_error = error;
                }
                Event::LoaderVersions {
                    request,
                    minecraft,
                    versions,
                    error,
                    cached_secs,
                } => {
                    if request != self.new_request {
                        continue;
                    }
                    self.new_loader_versions_loading = false;
                    self.new_loader_error = error;
                    self.new_loader_versions = versions;
                    self.new_loader_cache_age = cached_secs;
                    // 第一次拿到列表就默认选最新的稳定版。
                    if self.new_loader_version.is_none() {
                        self.new_loader_version = self
                            .new_loader_versions
                            .iter()
                            .find(|row| row.stable)
                            .or_else(|| self.new_loader_versions.first())
                            .map(|row| row.version.clone());
                    }
                    let key = self.loader_cache_key(self.new_loader, &minecraft);
                    self.new_loader_cache
                        .retain(|(existing, _, _)| existing != &key);
                    if self.new_loader_error.is_none() {
                        // 空列表也缓存：这个版本就是没有构建，别反复去问。
                        self.new_loader_cache.push((
                            key,
                            Instant::now(),
                            self.new_loader_versions.clone(),
                        ));
                    }
                }
                Event::InstanceSaved(instance) => {
                    // 注意：**不要**用保存回来的实例重建 `detail_edit`。
                    // 每次保存都会回一个事件，重建会把用户刚改、还没保存的那几项覆盖掉，
                    // 表现就是"开关点了没反应"（点了→保存→回包把状态弹回去）。
                    self.detail_error = None;
                    self.detail = Some(*instance);
                    self.notify("设置已保存".to_owned());
                }
                Event::InstanceSaveFailed(text) => {
                    // 详情页里显示在表单下方；离开页面后也要在状态条上留一句，
                    // 不然防抖落盘失败会完全看不见。
                    self.notify(format!("保存设置失败：{text}"));
                    self.detail_error = Some(text);
                }
                Event::InstanceCreateFailed(text) => {
                    self.new_error = Some(text);
                }
                Event::InstanceDeleted(name) => {
                    if self.selected.as_deref() == Some(name.as_str()) {
                        self.selected = None;
                    }
                    self.notify(format!("已删除实例 {name}"));
                }
                Event::InstanceDeleteFailed { name, message } => {
                    self.notify(format!("删除 {name} 失败：{message}"));
                }
                Event::InstanceCreated(name) => {
                    self.show_new = false;
                    self.selected = Some(name.clone());
                    self.notify(format!("已创建实例 {name}"));
                }
                Event::ModpackPreview { request, preview } => {
                    if request == self.modpack_request {
                        self.modpack_name = preview.instance_name.clone();
                        self.modpack = Some(preview);
                    }
                }
                Event::ModpackPreviewFailed { request, message } => {
                    if request == self.modpack_request {
                        self.notify(format!("读不了这个整合包：{message}"));
                    }
                }
                Event::ModpackImported(report) => {
                    self.notify(format!(
                        "已导入 {}：{} 个文件，{} 个配置",
                        report.instance, report.files, report.overrides
                    ));
                    self.page = Page::Home;
                    self.selected = Some(report.instance.clone());
                }
                Event::ModpackImportFailed { name, message } => {
                    self.notify(format!("导入 {name} 失败：{message}"));
                }
                Event::Accounts(rows) => {
                    self.accounts = rows;
                    // 正在等确认删除的账号被别人删了，就把确认框收掉。
                    if let Some(uuid) = self.confirm_remove.clone()
                        && self.account(&uuid).is_none()
                    {
                        self.confirm_remove = None;
                    }
                }
                Event::LoginCode {
                    request,
                    user_code,
                    verification_uri,
                    expires_in,
                } => {
                    let Some(login) = self.login.as_mut() else {
                        continue;
                    };
                    if login.request != request {
                        continue;
                    }
                    login.user_code = Some(user_code);
                    login.verification_uri = verification_uri;
                    login.expires_in = expires_in;
                    login.started = Instant::now();
                }
                Event::LoggedIn { request, account } => {
                    let current = self
                        .login
                        .as_ref()
                        .is_some_and(|login| login.request == request);
                    if current {
                        self.login = None;
                    }
                    self.notify(format!("已登录 {}", account.name));
                }
                Event::LoginFailed { request, message } => {
                    let Some(login) = self.login.as_mut() else {
                        continue;
                    };
                    if login.request != request {
                        continue;
                    }
                    login.error = Some(message);
                }
            }
        }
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

    fn refresh_logs(&mut self) {
        if !self.logs_open || self.log_refreshed.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.log_refreshed = Instant::now();
        let path = match self.log_task {
            Some(id) => self
                .task(id)
                .and_then(|task| task.log_file.clone())
                .or_else(|| {
                    self.task(id)
                        .map(|task| bridge::log_file_of(&self.paths, &task.title))
                }),
            None => None,
        };
        if let Some(path) = path {
            self.log_lines = bridge::tail_lines(&path, 300);
            self.log_entries = crate::gui::logfmt::parse(&self.log_lines);
        }
    }

    fn draw_rail(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        let compact = ui.ctx().content_rect().width() < COMPACT_RAIL_WIDTH;
        egui::Panel::left("rail")
            .exact_size(if compact { 64.0 } else { 200.0 })
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border)),
            )
            .show(ui, |ui| {
                ui.add_space(theme::SPACE_5);
                if !compact {
                    ui.horizontal(|ui| {
                        ui.add_space(theme::SPACE_4);
                        ui.label(
                            egui::RichText::new("MC 启动器")
                                .size(theme::FONT_TITLE)
                                .strong()
                                .color(palette.text),
                        );
                    });
                    ui.add_space(theme::SPACE_5);
                }
                for page in Page::ALL {
                    self.rail_button(ui, page, compact);
                }
            });
    }

    fn rail_button(&mut self, ui: &mut egui::Ui, page: Page, compact: bool) {
        let palette = self.palette;
        let selected = self.page == page;
        let width = ui.available_width();
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
        if selected {
            ui.painter()
                .rect_filled(rect, 0.0, theme::selection_bg(palette));
            let bar = egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height()));
            ui.painter().rect_filled(bar, 0.0, palette.accent);
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, 0.0, theme::hover_bg(palette, palette.panel));
        }
        let color = if selected {
            palette.text
        } else {
            palette.text_dim
        };
        let (offset, text) = if compact {
            (egui::vec2(rect.width() / 2.0, 9.0), page.icon().to_owned())
        } else {
            (
                egui::vec2(theme::SPACE_4, 9.0),
                format!("{}   {}", page.icon(), page.label()),
            )
        };
        let align = if compact {
            egui::Align2::CENTER_TOP
        } else {
            egui::Align2::LEFT_TOP
        };
        ui.painter().text(
            rect.min + offset,
            align,
            text,
            egui::FontId::proportional(theme::FONT_BODY),
            color,
        );
        if response.clicked() {
            // 已经在这一页时再点一次 = 从详情退回到列表（详情页没有单独的返回按钮）。
            if self.page == page && page == Page::Home && self.detail.is_some() {
                self.close_detail();
            }
            self.page = page;
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    /// 状态栏右侧的任务指示：常驻（空着也留圆点 + "任务"，让人知道这块能点）。
    fn task_chip(&mut self, ui: &mut egui::Ui, palette: theme::Palette) {
        let active = self.running_tasks();
        let failed = self
            .tasks
            .iter()
            .filter(|task| task.state == TaskState::Failed)
            .count();
        let (kind, text) = super::tasks::chip_label(active, failed);
        let dot = match kind {
            super::tasks::ChipKind::Idle => palette.text_disabled,
            super::tasks::ChipKind::Accent => palette.accent,
            super::tasks::ChipKind::Danger => palette.danger,
        };
        let pad = theme::SPACE_2;
        let font = egui::FontId::proportional(theme::FONT_SMALL);
        let galley = ui
            .painter()
            .layout_no_wrap(text.clone(), font.clone(), palette.text_dim);
        let width = pad * 2.0 + 8.0 + theme::SPACE_1 + galley.size().x;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::click());
        let hovered = response.hovered();
        if hovered {
            ui.painter().rect_filled(
                rect,
                theme::RADIUS_BUTTON,
                theme::hover_bg(&palette, palette.bg),
            );
        }
        ui.painter().circle_filled(
            egui::pos2(rect.left() + pad + 4.0, rect.center().y),
            3.5,
            dot,
        );
        let color = if hovered {
            palette.text
        } else {
            palette.text_dim
        };
        let galley = ui.painter().layout_no_wrap(text, font, color);
        ui.painter().galley(
            egui::pos2(
                rect.left() + pad + 8.0 + theme::SPACE_1,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            color,
        );
        if response.clicked() {
            self.tasks_open = !self.tasks_open;
        }
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    fn draw_status_bar(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        egui::Panel::bottom("status")
            .exact_size(28.0)
            .frame(
                egui::Frame::new()
                    .fill(palette.bg)
                    .inner_margin(egui::Margin::symmetric(theme::SPACE_4 as i8, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let fresh = self
                        .notice
                        .as_ref()
                        .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(6));
                    if fresh {
                        let text = self.notice.as_ref().map(|(text, _)| text.clone());
                        if let Some(text) = text {
                            ui.label(
                                egui::RichText::new(text)
                                    .size(theme::FONT_SMALL)
                                    .color(palette.text_dim),
                            );
                        }
                    } else {
                        self.notice = None;
                        ui.label(
                            egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                .size(theme::FONT_SMALL)
                                .color(palette.text_disabled),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.task_chip(ui, *palette);
                    });
                });
            });
    }

    fn draw_tasks_drawer(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        egui::Panel::right("tasks")
            .exact_size(380.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .inner_margin(egui::Margin::same(theme::SPACE_4 as i8)),
            )
            .show(ui, |ui| pages::tasks::show(self, ui));
    }

    fn draw_logs_drawer(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        egui::Panel::bottom("logs")
            .exact_size(320.0)
            .resizable(true)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .inner_margin(egui::Margin::same(theme::SPACE_3 as i8)),
            )
            .show(ui, |ui| pages::logs::show(self, ui));
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let mut refresh = false;
        let mut close = false;
        let mut home = false;
        let mut accounts = false;
        let mut settings = false;
        ctx.input_mut(|input| {
            home = input.consume_key(egui::Modifiers::CTRL, egui::Key::Num1);
            accounts = input.consume_key(egui::Modifiers::CTRL, egui::Key::Num2);
            settings = input.consume_key(egui::Modifiers::CTRL, egui::Key::Num3);
            refresh = input.consume_key(egui::Modifiers::CTRL, egui::Key::R);
            close = input.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        });
        if home {
            self.page = Page::Home;
        }
        if accounts {
            self.page = Page::Accounts;
        }
        if settings {
            self.page = Page::Settings;
        }
        if refresh {
            self.bridge.send(Command::RefreshInstances);
            self.notify("正在刷新实例列表");
        }
        if close {
            // Esc 先关弹窗，再关抽屉。
            if self.login.is_some() {
                self.close_login();
            } else if self.modpack.is_some() {
                self.modpack = None;
            } else if self.confirm_mods_delete {
                self.confirm_mods_delete = false;
            } else if !self.mods_selected.is_empty() {
                self.mods_selected.clear();
                self.mods_anchor = None;
                self.mods_paint = None;
            } else if self.confirm_delete.is_some() {
                self.confirm_delete = None;
            } else if self.confirm_remove.is_some() {
                self.confirm_remove = None;
            } else if self.show_new {
                self.show_new = false;
                self.new_error = None;
            } else if self.detail_content.is_some() {
                self.detail_content = None;
            } else if self.detail_tab != DetailTab::List {
                self.detail_tab = DetailTab::List;
            } else if self.detail.is_some() {
                self.close_detail();
            } else {
                self.tasks_open = false;
                self.logs_open = false;
            }
        }
    }
}

impl GuiApp {
    /// 拖进来的文件：模组页里是 jar / zip，其它页面 zip / mrpack 当整合包。
    fn take_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        if self.detail_content == Some(ContentKind::Mods) {
            let mut files = Vec::new();
            let mut skipped = 0;
            for file in dropped {
                let path = file.path().to_path_buf();
                let extension = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if matches!(extension.as_str(), "jar" | "zip") {
                    files.push(path);
                } else {
                    skipped += 1;
                }
            }
            if !files.is_empty() {
                self.install_mods(files);
            }
            if skipped > 0 {
                self.notify(format!("忽略了 {skipped} 个不是 .jar / .zip 的文件"));
            }
            return;
        }
        for file in dropped {
            let path = file.path().to_path_buf();
            let extension = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(extension.as_str(), "zip" | "mrpack") {
                self.request_modpack(path);
            } else {
                self.notify("只支持 .zip / .mrpack 整合包");
            }
        }
    }

    /// 整合包预览弹窗。
    fn draw_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(name) = self.confirm_delete.clone() else {
            return;
        };
        let palette = self.palette;
        let mut close = false;
        let mut confirmed = false;
        egui::Modal::new(egui::Id::unique("delete_instance_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(
                    egui::RichText::new("删除实例")
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(theme::SPACE_3);
                ui.label(
                    egui::RichText::new(&name)
                        .size(theme::FONT_BODY)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("会连同这个实例目录一起删掉：存档、模组、配置都不可恢复。")
                        .size(theme::FONT_SMALL)
                        .color(palette.danger),
                );
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::danger_button(ui, palette, "删除").clicked() {
                            confirmed = true;
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.confirm_delete = None;
        }
        if confirmed {
            self.confirm_delete_instance();
        }
    }

    /// 「删除模组」确认弹窗。
    /// 市场「安装」弹层：选版本 → 下载落盘。
    fn draw_market_install_dialog(&mut self, ctx: &egui::Context) {
        let Some(state) = self.market_install.clone() else {
            return;
        };
        let palette = self.palette;
        let mut close = false;
        let mut confirm = false;
        let mut picked: Option<usize> = None;
        egui::Modal::new(egui::Id::unique("market_install_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.label(
                    egui::RichText::new(format!("安装 {}", state.title))
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.label(
                    egui::RichText::new("选择要安装的版本")
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                ui.add_space(theme::SPACE_3);

                if state.loading {
                    theme::hint(ui, palette, "正在获取可用版本…");
                } else if let Some(error) = &state.error {
                    ui.label(
                        egui::RichText::new(error)
                            .size(theme::FONT_SMALL)
                            .color(palette.danger),
                    );
                } else if state.versions.is_empty() {
                    theme::hint(ui, palette, "这个项目没有适配当前版本和加载器的文件。");
                } else {
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (index, version) in state.versions.iter().enumerate() {
                                let published = version
                                    .published
                                    .as_deref()
                                    .unwrap_or_default()
                                    .get(..10)
                                    .unwrap_or_default();
                                let text = if published.is_empty() {
                                    format!("{}  ·  {}", version.name, version.kind_label())
                                } else {
                                    format!(
                                        "{}  ·  {}  ·  {published}",
                                        version.name,
                                        version.kind_label()
                                    )
                                };
                                if ui
                                    .selectable_label(
                                        state.selected == Some(index),
                                        egui::RichText::new(text).size(theme::FONT_BODY),
                                    )
                                    .clicked()
                                {
                                    picked = Some(index);
                                }
                            }
                        });
                    if let Some(version) =
                        state.selected.and_then(|index| state.versions.get(index))
                    {
                        ui.add_space(theme::SPACE_2);
                        let size = version
                            .file_size
                            .map(crate::gui::pages::format_size)
                            .unwrap_or_default();
                        theme::hint(
                            ui,
                            palette,
                            &format!("将下载：{}  {size}", version.file_name),
                        );
                    }
                    if state.installing {
                        ui.add_space(theme::SPACE_2);
                        theme::hint(ui, palette, "正在下载并安装…");
                    }
                }

                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    let can_confirm = !state.loading
                        && !state.installing
                        && state.selected.is_some()
                        && !state.versions.is_empty();
                    if theme::primary_button(ui, palette, "安装").clicked() && can_confirm {
                        confirm = true;
                    }
                    if theme::secondary_button(ui, palette, "取消").clicked() {
                        close = true;
                    }
                });
            });

        if let (Some(index), Some(state)) = (picked, self.market_install.as_mut()) {
            state.selected = Some(index);
        }
        if confirm {
            self.confirm_market_install();
        }
        if close {
            self.close_market_install();
        }
    }

    fn draw_mods_delete_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_mods_delete {
            return;
        }
        let palette = self.palette;
        let mut names: Vec<String> = self.mods_selected.iter().cloned().collect();
        names.sort();
        let mut close = false;
        let mut confirmed = false;
        egui::Modal::new(egui::Id::unique("mods_delete_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(
                    egui::RichText::new(format!("删除 {} 个模组", names.len()))
                        .size(theme::FONT_HEADING)
                        .strong()
                        .color(palette.text),
                );
                ui.add_space(theme::SPACE_3);
                let shown = names.len().min(8);
                for name in &names[..shown] {
                    ui.label(
                        egui::RichText::new(name)
                            .size(theme::FONT_BODY)
                            .color(palette.text),
                    );
                }
                if names.len() > shown {
                    ui.label(
                        egui::RichText::new(format!("…还有 {} 个", names.len() - shown))
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("这些文件会从 mods/ 里永久删除，不可恢复。")
                        .size(theme::FONT_SMALL)
                        .color(palette.danger),
                );
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::danger_button(ui, palette, "删除").clicked() {
                            confirmed = true;
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.confirm_mods_delete = false;
        }
        if confirmed {
            self.delete_selected_mods();
        }
    }

    fn draw_modpack_dialog(&mut self, ctx: &egui::Context) {
        let Some(preview) = self.modpack.clone() else {
            return;
        };
        let palette = self.palette;
        let mut close = false;
        let mut start = false;
        egui::Modal::new(egui::Id::unique("modpack_dialog"))
            .frame(
                egui::Frame::new()
                    .fill(palette.elevated)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(theme::SPACE_5 as i8),
            )
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("导入整合包")
                            .size(theme::FONT_HEADING)
                            .strong()
                            .color(palette.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::text_button(ui, palette, "×").clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(theme::SPACE_3);
                ui.label(
                    egui::RichText::new(&preview.name)
                        .size(theme::FONT_BODY)
                        .strong()
                        .color(palette.text),
                );
                if let Some(summary) = preview.summary.as_deref().filter(|text| !text.is_empty()) {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(summary)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }
                ui.add_space(theme::SPACE_3);

                let mut facts = vec![
                    format!("游戏版本 {}", preview.game_version),
                    format!("文件 {}", preview.files),
                    format!("格式 {}", preview.kind),
                ];
                if let Some(loader) = preview.loader.as_deref() {
                    facts.insert(1, format!("加载器 {loader}"));
                }
                if let Some(size) = preview.size {
                    facts.push(format!("下载 {}", human_size(size)));
                }
                ui.label(
                    egui::RichText::new(facts.join(" · "))
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                if !preview.summary_dirs.is_empty() {
                    ui.add_space(theme::SPACE_2);
                    let dirs = preview
                        .summary_dirs
                        .iter()
                        .take(5)
                        .map(|(dir, count)| format!("{dir} {count}"))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    ui.label(
                        egui::RichText::new(dirs)
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                    );
                }

                ui.add_space(theme::SPACE_4);
                ui.label(
                    egui::RichText::new("实例名")
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );
                ui.add_sized(
                    [ui.available_width(), theme::CONTROL_HEIGHT],
                    egui::TextEdit::singleline(&mut self.modpack_name),
                );
                ui.add_space(theme::SPACE_2);
                ui.label(
                    egui::RichText::new("导入会先建实例，再装加载器、下文件；中途失败可以重来。")
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                );

                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::primary_button(ui, palette, "开始导入").clicked() {
                            start = true;
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if start {
            self.start_modpack_import();
        } else if close {
            self.modpack = None;
        }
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
    match task.state {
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
