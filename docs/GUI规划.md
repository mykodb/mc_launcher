# mc_launcher GUI 规划（M3）

> 目标：给 core 套一层 egui 界面，做到「双击实例就能玩」，而不是把 CLI 翻译成按钮。
>
> 现状（2026-11-25）：**G0–G3 已完成并实机跑过**，G4 只剩「下载源/并发设置、窗口记忆、i18n、打包冒烟」。
> 本文保留原设计稿的章节结构，每节标清「已实现 / 规划」；已删掉代码里不存在的类型与文件。
> 参照：[项目地图](项目地图.md)、[PLAN.md](PLAN.md) 的 M3。

---

## 一、目标与非目标

**要做的（✅ = 已实现）**

- ✅ **实例为主**：主界面就是实例列表，**所有启动都走实例**；版本只在「新建实例」时选一次，没有独立的版本库页。日志做成全局抽屉。
- ✅ 下载/启动/登录全程可见进度，可取消，UI 不卡。
- ✅ **浅色 + 深色两套主题**，设置页可切换（默认跟随系统）。
- ✅ **单窗口 + 系统托盘**：关闭窗口只隐藏到托盘，托盘菜单负责显示与退出（见 3.2）。
- ✅ **进程锁**：GUI 单实例——再次启动 GUI 不报错，而是唤醒已在运行的窗口后自己退出；数据写操作在 core 层加锁，GUI 与 CLI 可同时开着（见 3.1、3.4）。
- ✅ 与 CLI 共用同一套 core，业务逻辑一行都不复制。
- ⬜ 中文界面走 `i18n`：**当前是硬编码中文**，`locales/*.json` 只有 CLI 在用（见十三）。

**不做的**

- 不做换肤/主题市场/自定义配色（只有内置浅色、深色两套）；主题结构可扩展，将来加主题不用改页面（见 7.5）。
- 不做多窗口（永远一个窗口，弹窗都是窗口内 modal，见 3.3）。
- 托盘只做 Linux（ksni），Windows/macOS 以后再补。
- 不引入 `rfd`/GTK：文件选择只用系统 `zenity` 命令行（整合包导入），打不开就拖拽/手输路径。
- 不做内置浏览器（正版登录用系统浏览器 + 设备码）。

---

## 二、技术选型

| 事项 | 选择 | 说明 |
|---|---|---|
| 框架 | eframe / egui 0.37（即时模式，`glow` 后端） | `update()` 语义在 0.37 改成 `App::ui`，与 0.3x 示例不兼容 |
| 图片解码 | `image`（png / webp / jpeg） | 实例图标、模组图标；**当前非 optional、也不是 gui feature 的成员**（审计遗留项，CLI 构建会白编） |
| 取消 | core 的 `progress::Cancel`（`Arc<AtomicBool>`） | 零新增依赖；不引 `tokio-util` |
| 打开外部 | `opener` | 打开实例目录、浏览器登录页 |
| 文件选择 | `zenity` 命令行 | 只在整合包导入用；失败提示拖入 |
| 系统托盘 | `ksni`（Linux，DBus StatusNotifierItem） | 纯 Rust，不拉 GTK/appindicator |
| 进程/文件锁 | `fs4`（`flock` / `LockFileEx`） | 跨平台，进程崩溃自动释放 |
| 表格/图片辅助 | `egui_extras` | **已声明但全仓未使用**，可删（审计已记录） |

依赖现状（`Cargo.toml`）：

```toml
[features]
default = []
gui = ["dep:eframe", "dep:egui_extras", "dep:opener", "dep:ksni"]

[[bin]]
name = "mc-launcher-gui"
path = "src/bin/mc-launcher-gui.rs"
required-features = ["gui"]
```

`cargo build` 不带 `--features gui` 时不编 GUI 依赖树（`image` 例外，见上）。

---

## 三、进程与线程模型

```
主线程（eframe 事件循环）
  └─ 每帧：drain 事件通道 → 改 GuiApp → 画一帧
                         ▲
                         │ Event（mpsc）
                         │
后台常驻线程：tokio Runtime（多线程，跑在 std::thread 里）
  ├─ 下载 / 安装 / 导入（Downloader + Reporter）
  ├─ 启动任务（spawn + wait + 日志 tee）
  ├─ 登录任务（设备码轮询）
  └─ 关系补写、图标/元数据拉取等旁路任务
```

要点：

- **tokio runtime 不进主线程**：eframe 占着主线程跑事件循环，runtime 起在 `std::thread::spawn` 里，`block_on` 一个常驻的 command 循环。
- **命令下行** `Command`、**事件上行** `Event`，都是 `mpsc`；UI 每帧 `try_recv` 排空（`bridge.rs`）。
- **重绘**：托盘与单实例线程不持有窗口上下文，统一走 `gui::mod.rs` 的全局 `GUI_CONTEXT` + `request_repaint()`；有任务时 250ms 固定重绘；设置保存防抖用 `request_repaint_after(SAVE_DEBOUNCE)`。
- **取消**：每个用户发起的任务分配 `TaskId`，取消句柄用 `progress::Cancel`；取消按钮只置位，任务自己收尾。
- **任务队列**：下载类任务全局串行（`TaskKind::is_download()`，含 `ImportModpack`），`ScanMods` / `Run` 走独立通道可并行；队列状态经事件回推给界面。

### 3.1 单实例与进程锁

**两把锁，职责不同，别混：**

| 锁 | 文件 | 类型 | 谁持有 | 作用 |
|---|---|---|---|---|
| GUI 单实例锁 | `data/.gui.lock` | `gui::single_instance::GuiLock` | 整个 GUI 进程 | 第二个 GUI 不报错：连上已有进程让它显示窗口（见 3.4），自己退出 |
| 数据写锁 | `data/.lock` | `core::lock::LockGuard` | 单个写操作 | 下载/安装/解压/写配置等写操作互斥，**GUI 与 CLI 共用** |

数据锁在 `src/core/lock.rs`，对外只有三个入口：

```rust
pub struct LockGuard;                                   // Drop 自动解锁
pub fn acquire(paths: &Paths, purpose: &str) -> Result<LockGuard>;
pub fn try_acquire(paths: &Paths, purpose: &str) -> Result<Option<LockGuard>>;
pub fn holder(paths: &Paths) -> Option<String>;         // 读锁文件里的 pid/purpose/since
```

- **锁文件存在 ≠ 被持有**：`flock` 是内核对象，进程崩溃/被杀时内核自动释放，文件会留下但没人持有；以 `try_lock_exclusive` 的返回值为准。
- 先拿进程内 `Mutex`（同一进程只有一个写操作在跑），再 `fs4::try_lock_exclusive` 拿文件锁；拿不到每 2 秒重试，最多等 120 秒，等待期间读锁文件生成提示（另一个进程 pid/正在做什么）。
- 获取点：CLI 每个写命令入口拿一次；GUI 的下载/安装/导入/保存任务各拿一次。读操作（列实例、读版本清单、扫描模组）不拿锁。
- **游戏进程（`Run`）不持数据锁**——它不是写操作。

### 3.2 系统托盘

```
Linux：ksni（DBus StatusNotifierItem）
  ├─ 左键：切换窗口显示 / 隐藏
  └─ 菜单：显示窗口 / 分隔 / 退出
```

- **关窗 = 隐藏到托盘**，不退出；托盘菜单「退出」才是真退出（`TraySignal::{Show, Quit}`）。
- 有 `Run` 任务时隐藏窗口即可，游戏继续跑。
- **托盘不可用时降级**：`tray::spawn` 在拿不到 `DBUS_SESSION_BUS_ADDRESS` 时返回 `None`，叉号恢复成直接退出。
- 托盘跑在自己的线程（ksni 的 DBus 循环），发信号后调 `request_repaint()`，不碰 UI 线程。

### 3.3 单窗口约束

- 只用 eframe 的主 viewport；**禁止** `ViewportBuilder` 子窗口、禁止第二个 GUI 进程（由 3.1 的 GUI 单实例锁保证）。
- 所有「弹窗」都是窗口内的 modal 层（`egui::Modal` 或 `Area` + 遮罩），不是独立 OS 窗口。

### 3.4 唤醒已有进程（单实例 + IPC）

第二次启动 GUI 时把已有窗口叫到前面。实现集中在 `gui/single_instance.rs`：

```
启动流程
  1. 拿 data/.gui.lock（fs4 独占）
     ├─ 拿到了：全新启动 → unlink 残留 gui.sock → bind 新 socket → 跑界面
     └─ 拿不到：说明已有进程
  2. 连 data/gui.sock，发一行 JSON {"cmd":"show"}，等应答，最多 1 秒
  3. 成功 → 退出码 0
  4. 失败（socket 连不上 / 超时）→ 若锁文件内容为空/不可读按异常处理；
     否则打印"已有实例正在启动，请稍候"→ 退出码 1（不杀别人的进程）
```

| 锁 | socket | 判定 | 动作 |
|---|---|---|---|
| 拿到 | 可能有残留文件 | 没有进程在跑 | 先 `unlink` 残留 socket，再 `bind`，正常启动 |
| 拿不到 | 连得上、能应答 | 已有进程在跑 | 发 `show` → 退出码 0 |
| 拿不到 | 连不上 | 已有进程在跑但界面还没起来 | 提示"已有实例正在启动"→ 退出码 1 |
| 拿不到 | 连不上且锁文件空/不可读 | 异常 | 打印锁文件路径 + 排查提示 → 退出码 1 |

- socket 只用标准库（`std::os::unix::net`），协议只有一个命令 `{"cmd":"show"}`。
- 进程崩溃后什么都不用手动清理：下次 `try_lock` 能拿到，然后清 socket 重建。
- **焦点提升**：`ViewportCommand::Visible(true)` + `Focus`；失败不重试。
- Windows/macOS 走同类机制（命名管道等），代码集中在 `single_instance.rs` 用 `cfg` 分派。
- 托盘「显示窗口」走同一个 `show_window()`，与第二次启动行为一致。

---

## 四、代码结构（现状）

```
src/gui/
├─ mod.rs          (136)   run()：logging/config/主题/单实例判定 → eframe；GUI_CONTEXT + request_repaint()
├─ app.rs        (3,076)   GuiApp：页面、实例/详情/模组/市场/整合包/账号/任务/日志/设置状态与事件处理
├─ events.rs       (430)   TaskId / TaskKind / TaskState / Command / Event / 行类型
├─ bridge.rs     (1,528)   后台 tokio runtime、命令分发、写操作持锁、日志 tail、关系补写
├─ tasks.rs        (332)   Task 表：阶段、3 秒窗测速、剩余时间、自动清理
├─ logfmt.rs       (270)   log4j XML → 「级别 + 线程 + 消息」
├─ modscan.rs      (738)   mods/ 扫描（可分批）、jar 图标与元数据、身份缓存
├─ components.rs   (260)   页面共用积木（卡片、标签、气泡、胶囊、下拉条目）
├─ theme.rs        (513)   内嵌中文字体、Palette（浅/深）、间距/圆角/字号、控件包装
├─ tray.rs         (110)   ksni 托盘（无 DBus 时降级为 None）
├─ single_instance.rs (196) gui.lock + gui.sock，二次启动唤醒
└─ pages/
   ├─ mod.rs        (64)   页面注册与格式化小工具
   ├─ home.rs      (768)   实例网格 + 新建实例 modal + 整合包导入入口
   ├─ instance.rs(2,575)   实例详情（概览入口/设置/模组页 + 市场下载）
   ├─ accounts.rs  (470)   用户中心：账号卡片 + 设备码登录
   ├─ settings.rs  (523)   全局设置：外观 / 运行环境 / Minecraft 选项 / 数据
   ├─ tasks.rs     (218)   任务抽屉
   └─ logs.rs      (209)   游戏日志抽屉
src/bin/mc-launcher-gui.rs  (6) 入口薄壳：调 mc_launcher::gui::run()
```

要点：**没有 `pages/versions.rs`**（新建实例是 `home.rs` 里的单屏 modal）；**实例详情是单文件 `pages/instance.rs`**，不是 `pages/instance/{mod,overview,mods,settings}.rs` 目录；模组扫描/图标在 `gui/modscan.rs`，不在页面里。

---

## 五、G0：先让 core 会说话（已完成，2026-11-19）

改造前的现状（下表问题已全部解决）：下载没有字节级进度、`download_all` 没有回调、`run` 直接 `wait()` 拿不到 pid/实时日志、`scan_with` 同步读 zip 卡 UI、缺 Java 直接 `bail!`。

**G0-1 流式下载 + 进度**

```rust
pub enum Progress {
    StageStart { stage: Stage, total: usize },
    FileStart { path: String, total_bytes: Option<u64> },
    Bytes { delta: u64 },                 // 速度/剩余时间交给 UI 算
    FileDone { path: String, ok: bool, skipped: bool },
    GameLine { stream: GameStream, line: String },
}

#[derive(Clone, Default)]
pub struct Reporter(Option<Arc<dyn Fn(Progress) + Send + Sync>>);
impl Reporter {
    pub fn silent() -> Self;
    pub fn new(f: impl Fn(Progress) + Send + Sync + 'static) -> Self;
    pub fn is_active(&self) -> bool;
    pub fn send(&self, p: Progress);
}
```

- `Downloader` 有 `reporter` / `cancel` / `stage` 三个字段，默认 silent，CLI 行为不变。
- `download_file` 用 `Response::chunk()` 循环 + 写 `.part`，每 chunk 报 `Bytes`；sha1 边读边算（第 1 批又改成校验也分块）。
- **差异**：用 `chunk()` 而不是 `bytes_stream()`，不受 reqwest `stream` feature 门控（后来因为市场安装的流式写盘还是开了 `stream`/`futures-util`）。
- `download_all` 开头报 `StageStart`，每个文件结束报 `FileDone`；界面靠 `FileDone` 计数、`Bytes` 累加，不重复。

**G0-2 取消**

- `Cancel` 是 `Arc<AtomicBool>`；取消后 `download_all` 停止派发并 `bail!("download cancelled")`，已下载文件保留（下次 sha1 命中跳过）。

**G0-3 进程句柄 + 实时日志**

```rust
pub struct GameProcess { pub pid: u32, pub log: PathBuf /* + child、日志任务 */ }
pub async fn spawn_with(plan: &LaunchPlan, reporter: &Reporter) -> Result<GameProcess>
impl GameProcess {
    pub async fn wait(self) -> Result<ExitStatus>;
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>>;
    pub async fn kill(&mut self) -> Result<()>;
}
pub async fn run(plan: &LaunchPlan) -> Result<ExitStatus>  // = spawn_with(silent) + wait
```

- reporter 静默（CLI）沿用老行为：stdout/stderr 直接写日志文件。
- 装了 reporter（GUI）才 `piped()` + 逐行 tee：两个读任务 + 一个写者任务，既写文件也发 `GameLine`；`wait` 等最后几行写完再返回。

**G0-4 阻塞操作下线程（部分完成，收口留给第 4 批）**

- GUI 侧已把模组扫描、清单拉取、日志 tail 放到 bridge 后台线程/独立任务；但 `async` 里直接跑同步 `read`/`write` 的地方仍在（审计：全仓 `spawn_blocking` 用量为 0），属第 4 批技术债。

**G0-5 缺 Java 自动补**

- 没做成公开的 `launch::ensure_java`，而是 `prepare_with` 内部调私有 `resolve_java`：实例指定路径 > 实例锁定主版本 > `java::pick`；缺就下载 Mojang 运行时再挑一次，仍缺才报错。
- `major → component` 映射在 `runtime::component_for_major`（8/16/17/21/25），实际优先用版本 json 的 `javaVersion.component` 权威值。

**G0 验收**：当时 `cargo test` 98 项全绿；CLI `launch --dry-run` 输出与改造前一致；`spawn_with` 的 tee 用 `/bin/sh` 冒充 java 做了自动化验证。

---

## 六、事件与任务

双向协议在 `gui/events.rs`，按用途分四组（不是旧稿里的单个枚举草图）：

```rust
enum Command {
    // 实例与启动
    Launch { task, instance }, Cancel { task }, SaveInstance { name, edits },
    DeleteInstance { name }, RefreshInstances, CreateInstance { .. },
    // 模组与关系
    SetModsEnabled { .. }, DeleteMods { .. }, InstallMods { .. },
    RelationsBackfill { instance_dir, files },   // 关系缓存补写，后台
    // 市场
    MarketSearch { .. }, MarketCategories { .. }, MarketVersions { .. }, MarketIcon { .. },
    MarketProjectVersions { .. }, MarketCrossLink { .. }, MarketProjectUrl { .. }, MarketInstall { .. },
    // 账号、清单、整合包
    LoadAccounts, Login { request }, CancelLogin { request }, SetDefaultAccount { .. },
    RefreshAccount { .. }, RemoveAccount { .. }, LoadManifest, LoaderVersions { .. },
    LoadModpack { request, path }, ImportModpack { task, request, path, name },
}

enum Event {
    Manifest, LoaderVersions, Instances, InstanceSaved, InstanceCreated,
    Progress { task, progress }, TaskState { task, state }, GameStarted, GameExited,
    ModsChanged, ModsScanned, RelationsBackfilled { added },
    MarketResults, MarketFailed, MarketCategories, MarketVersions,
    MarketVersionsFailed, MarketProjectVersions, MarketIcon { key, ok },
    MarketInstallDone { request, file_name }, MarketInstallFailed { request, message },
    MarketCrossLink, MarketProjectUrl,
    ModpackPreview, ModpackPreviewFailed { request, message }, ModpackImportFailed { .. },
    LoginCode, LoggedIn { request, account }, LoginFailed, AccountsUpdated,
    Failed { task, message }, Finished { task }, Log { .. },
}
```

### 6.1 任务模型

```rust
type TaskId = u64;                    // 会话内自增，不持久化

enum TaskKind {
    InstallVersion, InstallLoader, DownloadAssets, DownloadRuntime,
    ScanMods, ImportModpack, Run, Login, Other,
}

enum TaskState { Queued, Running, Succeeded, Failed, Cancelled }

struct Task {
    id: TaskId,
    kind: TaskKind,
    title: String,                    // "启动 26.3-fabric-0.20.1"
    detail: Option<String>,           // 当前文件 / 当前阶段说明
    state: TaskState,
    stage: Option<Stage>,
    done: u64, total: Option<u64>,
    started: std::time::Instant,
    cancel: core::progress::Cancel,
    error: Option<String>,
}
```

任务就是 `Reporter` 的一层界面包装：3 秒滑动窗口算速度，剩余时间 `(total-done)/speed`，完成/失败行停留后自动消失。

### 6.2 并发规则

- **下载类任务全局串行**（`is_download()`：装版本、装加载器、下资源、下运行时、导入整合包）：写同一批目录、抢同一条带宽，并行只会互相拖慢。
- `ScanMods`、`Run` 可并行；`Login` 独立（自己的弹窗），不进任务管理器。
- 取消一律走 `Task.cancel.cancel()`，在下一个 chunk / 文件 / 阶段边界生效。

---

## 七、视觉风格：统一、颜色克制

两条硬要求：**统一**（同一类控件在哪都长一样）和**颜色克制**（一套中性色、一个强调色）。落地手段是把风格收进 `theme.rs` 一处，页面里不允许自由发挥。

### 7.0 要达到的效果

| 效果 | 含义 | 靠什么保证 |
|---|---|---|
| **观感舒适** | 不刺眼、不拥挤、长时间盯着不累 | 设计过的暗色、对比度 4.5:1 上下、留白充足、字号行高固定 |
| **目标明确** | 打开就知道该点哪 | 一屏只有一个主操作（`accent` 只出现在主按钮/选中项/进度条/链接）；主界面就是实例列表 |
| **信息简单明确** | 一屏只留必要信息，层级一眼看清 | 卡片只放少数字段、详情分 tab、空状态给一个动作 |

### 7.1 一条规则管住「统一」

- 颜色、字号、圆角、间距、控件高度只在 `theme.rs` 定义成 token，页面只准引用。
- 禁止页面里写 `Color32::from_rgb(...)` / 魔法间距。验收命令：`grep -rn "from_rgb\|from_rgba" src/gui/` **只允许命中 `theme.rs`**。
- 控件统一走 `theme.rs` 的包装函数（`primary_button` / `text_button` / `card` / `setting_row`），不直接拼 `egui::Button::new`。

### 7.2 颜色克制：一套中性色 + 一个强调色 + 三个语义色

浅色、深色两套都交付，token 名字完全相同，只换值；布局、间距、层级共用，切换主题不允许元素挪位。默认跟随系统，设置页可强制。

| token | 深色 | 浅色 | 用途 |
|---|---|---|---|
| `bg` | `#141518` | `#f6f7f9` | 窗口底色 |
| `panel` | `#1b1d21` | `#ffffff` | 卡片、侧栏 |
| `elevated` | `#23262b` | `#ffffff` + border | 弹层、抽屉 |
| `border` | `#2e3238` | `#e2e5ea` | 1px 分隔线；用线分层，不用阴影 |
| `text` / `text_dim` / `text_disabled` | `#e8eaed` / `#9aa0a6` / `#5f6368` | `#1f2329` / `#6b7280` / `#a8aeb6` | 主文字 / 辅助 / 禁用 |
| `accent` | `#3fb950` | `#1f883d` | 全应用只有一个：主按钮、选中项、进度条、链接 |
| `ok` / `warn` / `danger` | `#3fb950` / `#d29922` / `#f85149` | `#1f883d` / `#b76100` / `#cf222e` | 状态点、错误行、危险按钮 |

- 深色靠 `bg → panel → elevated` 三档底色分层；浅色靠白卡片浮在灰底上 + `border` 勾边。
- 强调色一屏面积不超过 10%；列表选中的口径是浅 accent 底 + 左侧 2px 竖条，不整行铺高饱和色。
- 状态用「小圆点 + 文字」，不用彩色整块背景。

### 7.3 尺度统一

- 间距 4 的倍数：4 / 8 / 12 / 16 / 24；页面外边距 16，卡片内边距 12。
- 圆角：卡片 8、按钮与输入框 6、药丸标签 999。
- 控件高度：紧凑 28、常规 32。
- 字号阶梯（`theme.rs` 常量）：`FONT_SMALL=12`、`FONT_BODY=14`、`FONT_TITLE=16`、`FONT_HEADING=20`、`FONT_DISPLAY=28`、`FONT_MONO=13`。

### 7.4 层级靠留白和底色，不靠特效

- 左侧 200px 导航 + 右侧内容区；列表两侧留 16px，不做满宽贴边。
- hover 只叠加一层 6% 文字色透明底，不位移、不缩放；列表禁斑马纹。
- 动效只有进度条插值、抽屉淡入；其余瞬时。

### 7.5 可扩展：主题只换色，布局不动

```rust
pub struct Palette { pub bg, panel, elevated, border, text, text_dim,
                     text_disabled, accent, ok, warn, danger: Color32 }
pub const LIGHT: Palette = /* ... */;
pub const DARK:  Palette = /* ... */;
pub enum ThemePreference { System, Light, Dark }
pub fn palette(ctx: &egui::Context) -> &'static Palette;
```

- 页面只调 `theme::palette()` 取当前色板，不缓存 `Palette` 值；主题切换只改 `theme.rs` 一处，`Config.theme` 落盘。
- `Palette` 加字段会让两套常量编译失败直到补齐，不会出现「某套主题少个颜色」。
- 尺寸不进主题，从类型上保证「换色不换布局」。

### 7.6 验收清单（每个页面都要过）

1. `grep -rn "from_rgb\|from_rgba" src/gui/` 只命中 `theme.rs`。
2. 同一页面不超过三种字号。
3. 一屏截图里除 `accent` 外没有高饱和色块。
4. 键盘能走完主流程：Tab 顺序合理、Enter 确认、Esc 关弹层/抽屉。
5. 浅色/深色各截一屏，逐条过 1–4，两套主题下没有因换肤而错位/丢层的元素。

---

## 八、页面设计

### 8.0 窗口骨架

**尺寸**：默认 **1180 × 760**，最小 **960 × 620**（`gui/mod.rs:68-71`）。窗口大小与位置**还没记忆**：`ui.toml` 路径留好了但没有读写方（见十）。

```
┌────────┬──────────────────────────────────────────────────────────┐
│ 实例   │  实例                                     [ 新建实例 ] [ 刷新 ] │
│ 用户中心│  7 个实例 · 最近游玩 New challenge                        │
│ 设置   │                                                          │
│        │  ┌───────────────┐ ┌───────────────┐ ┌───────────────┐   │
│ 200px  │  └───────────────┘ └───────────────┘ └───────────────┘   │
│ 侧栏   │                                                          │
└────────┴───────────────────────────────────────── ● 暂无任务 ──────┘
                                                   ▲ 任务抽屉从右侧滑出 380px
   ▲ 日志抽屉从底部滑出 320px
```

**三条骨架规则：**

1. **左侧导航一列，200px，三个入口**（实例 / 用户中心 / 设置），选中项 accent 浅底 + 左侧 2px 竖条；任务指示在底部状态栏右侧。
2. **内容区固定单列，左对齐**；首页是唯一的网格页，其它页面是「标题 + 列表/表单」。
3. **抽屉压在内容上，不推挤布局**：任务 380px 从右、日志 320px 从下，`Esc` 关。

**响应**：窗口 < 1000px 时侧栏收成 64px 图标条；< 820px 时实例卡片单列、抽屉整宽覆盖。

**键盘**：`Ctrl+1/2/3` 切换实例/用户中心/设置，`Ctrl+R` 刷新当前页，`Esc` 关抽屉与弹层（详见 `app.rs::handle_keys`）。

**组织原则：实例为主。** 没有「版本库」页，版本只在「新建实例」时选一次；点开实例进入「实例首页」（五个内容入口）/「设置」，模组是内容入口之一。

### 实例列表 `pages/home.rs`（已实现）

- 卡片：名字、`版本 · 加载器`、运行中标记、playtime、最后游玩；选中时卡片描边用 accent。
- 底部：`启动`（主按钮）+ `删除`；名字**单击进详情、双击启动**。
- legacy/broken 实例给提示：「版本文件缺失，启动时会重新下载」/「旧目录，首次启动会自动接管」。
- 顶部：`新建实例`、`刷新`。
- 空状态：「还没有实例…」+「也可以把 `.mrpack` / `.zip` 整合包直接拖进窗口，或在「新建实例」里从整合包导入」。

### 新建实例 · 单屏 modal（`pages/home.rs`）

```
新建实例                                  ×
──────────────────────────────────────────
名字       [例如 Survival                 ]
MC 版本    [ 26.3                      ▾ ]
加载器     [原版] [Fabric] [NeoForge] [Forge] [Quilt]
加载器版本 [ 1.16.5-36.0.0             ▾ ]   ← 选「原版」时整行不出现
──────────────────────────────────────────
                      [从整合包导入…] [取消] [创建]
```

- **一个界面、从上到下四行**：名字 → MC 版本 → 加载器 → 加载器版本；不做分步向导。
- 版本选择器是就地展开的面板（不用 `ComboBox`），带搜索 + `全部 / 正式版 / 快照 / 远古`（默认正式版），三栏固定：版本号 + 类型胶囊 + 已安装；面板限高、行高 28。
- 加载器版本用同一套三栏行：版本号 + `稳定版` 标签（只有混有不稳定版本时才显示）+ 已安装；默认最新稳定版。
- 名字默认 `derived_name()`（`26.3` 或 `26.3-neoforge`），一旦手改就不再自动跟随；撞名实时提示且 `创建` 置灰，提交再查一次。
- 名字规则以 `instance::validate_name` 为准（≤64 字符、不能 `.` 开头、不能含 `/ \ : * ? " < > |`、不能是 Windows 保留名等）。
- 加载器版本走磁盘缓存 `meta/loader-versions/<loader>-<mc>.json`：24h 内直接读盘，过期联网，失败回退旧缓存；内存里也缓存 24h；「重试/重新查询」带 `force`。
- **没有构建**（如快照没有 NeoForge）与**真的取不到**（网络/HTTP 失败）文案分开，前者给建议，后者给红字 + 重试。
- `创建` → `Command::CreateInstance` → `instance::create`（只写 `mc_launcher.toml`，**不下载**，第一次启动才补文件）→ 关闭 modal、刷新并选中新实例。
- `从整合包导入…` → `zenity` 选 `.zip/.mrpack`（失败提示拖入）→ 预览弹窗 → `Command::ImportModpack`（见 [整合包规划](整合包规划.md)）。

### 实例详情（`pages/instance.rs`，已实现）

```
← 实例   New challenge                     [目录] [启动] [设置]
         26.1.2 · NeoForge 26.1.2.125
──────────────────────────────────────────────
  模组   123 项  ▸
  地图   0 项    ▸
  光影   0 项    ▸
  资源包 0 项    ▸
  投影   0 项    ▸
```

- 详情首页**只做五个内容入口**（模组 / 地图 / 光影 / 资源包 / 投影，显示计数，点进去是该目录的列表）；原先的 Java/内存/分辨率摘要按用户要求去掉了，都进「设置」。
- 顶部按钮：`启动`、`目录`、`设置`（设置在详情首页才出现）；面包屑回实例列表。
- **设置 tab**：`Java` 与 `Minecraft 选项` 两张卡；每行「开关 → 标签 → 控件」——关 = 继承全局、不显示额外文字，开 = 本实例自定义。
  - 内存开关打开后是「不指定分配 / 自动 / 手动」三选一；`不指定` 用 `memory_mb = Some(0)` 哨兵，不传 `-Xmx`；`自动` 按物理内存推荐（本机 31 GB → 15872 MB）。
  - Java 版本选择器列出 `java::detect_all` 结果，「自动选择」= 继承全局；点哪行存哪行，`java_path` 与 `java_major` 一起写。
  - 显示是一行：`[开关] 显示 [窗口|全屏] [宽 × 高]`；选全屏时宽高置灰。
  - 前置命令、JVM 启动选项、游戏参数（多行）在一张卡里。
  - 修改**不会每帧写盘**：`mark_detail_dirty` 后按 500ms 防抖提交 `Command::SaveInstance`（第 2 批已修），成功在状态栏提示。
- **模组页**（`detail_content = Mods`）：两个页签 `已安装 / 下载`。已安装页支持搜索、全部/启用/禁用筛选、启用/禁用、删除、拖入安装、多选与 Shift 拖选；「下载」页就是市场（见下）。

### 市场（模组页 `下载` 页签，已实现）

- 平台：Modrinth / CurseForge 切换；顶部显示总数、刷新。
- 搜索框（Enter / 防抖）+ 排序 + 筛选面板：版本（默认取实例版本）、加载器（默认取实例加载器）、类别（多选）、运行环境（客户端/服务端）。
- 生效筛选以 chips 展示，可单点 × 清除；版本/加载器与实例不一致时标 warning。
- 版本选择弹层：列出 `project_versions`，选版本后流式下载到 `<instance>/.mc_launcher/tmp`，sha1 校验通过再移入 `mods/`，全程持 mods 写锁（第 2 批已修），结果事件与弹层解耦。
- **关系缓存**（`core/relations.rs`）：`<instance>/.mc_launcher/cache/relations.json`，记 sha1 → 平台/项目/版本/依赖/跨平台链接；已安装标记、平台名可点击打开详情页；sha1 的计算与补写移到了后台（`Command::RelationsBackfill`）。
- 市场图标：共享一个 reqwest client，失败记入 `market_icon_failed`，不无限重试。

### 账号 `pages/accounts.rs`（用户中心，已实现）

- 卡片：首字母圆底头像、名字、uuid 前 8 位、正版/MSA 标记、当前账号标记、token 剩余、刷新/移除。
- 添加账号：设备码弹窗（大字号代码 + 复制 + 打开浏览器 + 倒计时）；登录回包带 request 号防串台。
- 移除账号二次确认。
- **头像暂不做网络图**：先画底 + 首字母，crafatar 缓存是规划项。

### 设置 `pages/settings.rs`（已实现）

```
设置
外观
  主题        [ 跟随系统 | 浅色 | 深色 ]
运行环境
  分配内存 / Java 版本 / Java 路径 / 前置命令 / JVM 启动选项
Minecraft 选项
  游戏参数 / 显示（窗口/全屏、宽高）
数据
  数据目录 + 打开
```

- 分组间距 24、组内行高 40、标签左对齐固定宽、控件右对齐。
- 改动走 `mark_config_dirty`，500ms 防抖写 `config.toml`，失败在字段下方红字。
- **未做**：下载源（Auto/Official/Bmclapi/Custom）与并发数、语言切换——`Config` 里有字段，GUI 还没暴露。

### 日志 `pages/logs.rs`（全局抽屉，已实现）

- 显示当前选中任务的游戏日志（`logs/instances/<实例>.log`），取尾部 300 行，500ms 刷新，默认贴底。
- 渲染前用 `logfmt.rs` 把 log4j XML 拍平成「级别 + 线程 + 消息」；ERROR 红、WARN 琥珀、INFO 一律 `text_dim`。
- 五列：时间 / 级别 / 线程 / 来源 / 消息；窄屏先收线程、再收来源；长消息不折行，横向滚。
- **未做**：启动器自身日志（`logs/launcher.log.<日期>`）的 tab、复制全部、异常退出自动弹出。

### 任务管理器 `pages/tasks.rs`（全局抽屉 + 常驻状态条，已实现）

- 入口：底部状态栏右侧常驻药丸（`暂无任务` / `N 个任务进行中` / `M 个任务失败`），点开右侧抽屉。
- 每行：状态点 + 标题；第二行阶段/进度 + 运行时间 + 取消/日志；进度条未知总量时画不确定态。
- `Run` 任务显示已运行时长，按钮是 `停止`（二次确认）；完成后任务行自动消失。
- 抽屉顶部 `进行中 / 已完成` 筛选，底部 `全部清除` 只清已结束记录。
- 任务表不持久化；关窗口时若有运行中任务，弹一次确认。

---

## 九、中文与字体（已实现）

egui 自带字体不含 CJK，当前方案：

1. **编译期嵌入** `assets/fonts/NotoSansSC-Regular-subset.otf`（3.0 MB，GB2312 + ASCII 子集，`theme.rs::install_fonts` 用 `include_bytes!` 装到 `Proportional` 与 `Monospace` 首位）。
2. **回退**：读不到嵌入字体时按平台加载系统字体（Linux `Noto Sans CJK`、Windows `msyh.ttc`、macOS `PingFang.ttc`）。
3. **字形核实（2026-11-25）**：用 fontTools 对比 `/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc` 的 face 0（JP）与 face 2（SC），骨/直/具/强/次/海/角/门/学/写/画等字形与 SC **全部一致、与 JP 不一致**——文件确实是 SC 子集。审计报告里「实际是 JP 变体」是误判，已在报告更正；**不需要再换字体**，补 OFL 许可这一动作正确（`assets/fonts/OFL.txt` 已在）。
4. 字体族要在第一次 draw 之前装好，否则首帧中文变方块。
5. 子集外符号（如 `⚙`）不要用，会渲染成方块；`▾` 这类三角形用 `painter` 画。

---

## 十、状态持久化

- **实例 / 配置**：完全走 `instance.rs` + `config.rs`，GUI 不另存一份。
- **界面自身**（窗口大小、最后页面、实例排序）：设计是 `<config_dir>/ui.toml`、退出时写一次，**尚未实现**；`Paths::ui_file` 已留好，但全仓没有读写方。不要用 eframe 自带 persistence（会和 `MC_LAUNCHER_HOME` 便携模式冲突）。
- **锁文件**：`<data_dir>/.gui.lock`（GUI 单实例）与 `<data_dir>/.lock`（数据写锁），内容一行 `pid purpose since`，仅供提示文案读取；真锁由 `flock` 持有。
- **托盘状态**：不持久化，进程起即建。

---

## 十一、里程碑与验收

| 阶段 | 内容 | 状态 |
|---|---|---|
| **G0** | core 事件化：流式下载 + Reporter + 取消 + `GameProcess` + 自动补 Java | ✅ 2026-11-19 |
| **G1** | eframe 骨架 + 后台 runtime + `core::lock` 数据锁 + GUI 单实例锁 + 托盘 + 主题（浅/深 + 字体）+ 实例列表 + 任务管理器 + 启动闭环 | ✅ 2026-11-19 |
| **G2** | 新建实例（版本/加载器选择）+ 实例设置页 + 实例详情 | ✅ 2026-11-25 复核 |
| **G3** | 模组页（启用/禁用/删除/拖入/多选）+ 账号页（用户中心）+ 市场下载 | ✅ 2026-11-25 复核 |
| **G4** | 设置页（含主题）+ 日志抽屉 + 打包冒烟 | 🟡 部分：主题切换、日志抽屉、设置主体已完成；**下载源/并发、窗口记忆、i18n、打包未做** |

当前门禁（2026-11-25）：`cargo fmt --all -- --check` 通过；`cargo clippy --all-targets --features gui -- -D warnings` 0 warning；`cargo test --features gui` **219 项全绿**（lib 197 + 集成 22）。

**G1 落地时和原计划不一样的地方**（都是实测倒逼的，后续改代码以这里为准）：

1. **eframe/egui 0.37 是一次大改版**：`App` 没有 `update`，改成 `fn ui(&mut self, ui, frame)`；`SidePanel`/`TopBottomPanel` 统一成 `egui::Panel::{left,right,bottom}`；`ctx.style_mut` → `ctx.all_styles_mut`。
2. **窄屏侧栏**：内容宽度 < 1000 时侧栏从 200 收到 64；底部状态栏跨满整行。
3. **取消要区分"取消"和"失败"**：下载取消文本是 `download cancelled`，游戏取消是 `GameProcess::kill`；两处都靠同一个 `Cancel` 判定为 `Cancelled`。
4. **任务完成要刷新列表**：`wait_for_exit` 记完 playtime 直接 `refresh_instances`。
5. **运行中的任务也显示「日志」**：游戏起来后进度条没意义，副标题改"运行中"，行内提供日志入口。
6. **托盘在无 SNI host 时静默降级**：`tray::spawn` 返回 `None`，叉号恢复成直接退出。
7. **字体**：GB2312 6763 字 + ASCII 的子集（`.otf`，3.0 MB），比"常用 3500 字"覆盖更全。
8. **托盘/唤醒会丢帧**（审计 G-P0-1）：托盘与单实例线程产生信号后必须 `request_repaint()`，已在 `gui/mod.rs` 加全局 `GUI_CONTEXT` 修掉；有任务/隐藏时 250ms 固定重绘。

---

## 十二、风险与对策

| 风险 | 对策 |
|---|---|
| niri/Wayland + NVIDIA 下 glow 起不来或掉帧 | `glow` / `wgpu` 只差一个 feature，出问题当天能切 |
| 沙箱内无 GPU 设备节点 | GUI 冒烟测试必须用全权限；日常 `cargo check` 不需要 GPU |
| 下载时重绘风暴拖慢 UI | 事件合并；字节事件只累加不逐条入队，UI 每帧取聚合值 |
| 大 mods 目录扫描卡顿 | 扫描在 bridge 后台/分批（`modscan`），不主线程读 zip；渲染线程虚拟化仍待做 |
| 版本列表（921 行）卡顿 | 规划 `show_rows` 固定行高虚拟化；当前是 `ScrollArea` 里直接遍历 |
| 中文字体体积 | 子集化 + 只嵌 Regular，粗体用 egui 组合器模拟 |
| 实例名含中文/空格 | 全程 `PathBuf`；显示用原名，日志里 `display()` |
| 数据目录放 NFS/网络盘，`flock` 不可靠 | 文档写明"数据目录必须是本地文件系统"；锁文件内容为空要告警 |
| 二次启动连不上 socket | 连接失败即视为残留：删 socket、重试拿锁，拿到就全新启动 |
| 托盘不可见（niri 不挂 bar） | 启动探测 DBus，失败则叉号直接退出，不把可用性押在托盘上 |
| CLI 与 GUI 同时写导致损坏 | `core::lock::LockGuard` 兜底：写操作排队（最多 120 秒），等待文案带对方 pid 与用途 |
| 游戏退出后 playtime 没记上 | GUI 在 `GameExited` 里调 `instance::record_launch` |

---

## 十三、i18n（规划，未接）

- **现状**：GUI 文案全是硬编码中文；`locales/*.json` 各 122 键只有 CLI 在用，`grep "tr!\|i18n::" src/gui` 0 命中。
- 规划：GUI 新增约 90–110 个键（页面标题、按钮、字段名、状态、错误提示），`zh-CN` / `en-US` 两份同步加；页面文案单独命名（`gui-home-*`、`gui-mods-*`），避免 CLI 改文案时误伤界面。
- 加载器/侧别/等级这类标签现在在 `cli/render.rs` 与 core 的枚举 `label()` 里，迁移时先去重再给 GUI 用。

---

## 十四、与 CLI 的关系

- GUI 落地后 CLI 保留：调参、脚本、排障都比点界面快。
- 两个入口共享 core；**GUI 里不许写业务逻辑**，凡是「计算/IO/网络」都回 core 加函数。唯一的例外是只读扫描与图标缓存（`gui/modscan.rs` 直接 `read_dir` + 取图），写/下载必须发 `Command`。
- `cli/render.rs` 只服务 CLI，GUI 不引用它。
- **启动路径的唯一性**：CLI 保留 `launch --version <id>` 的裸版本启动；GUI **只提供实例启动**。

---

## 十五、当前实现截图（实机，niri + Wayland + NVIDIA，glow 后端）

`screenshots/` 共 17 张，文档常用这几张：

| 图 | 内容 |
|---|---|
| ![实例主页](screenshots/home.png) | 实例主页：三列卡片，每张卡最多 6 个字段，主操作「启动」是唯一 accent 按钮 |
| ![深色主页](screenshots/home-dark.png) | 同一页面的深色主题：底色三档分层 |
| ![日志抽屉](screenshots/logs.png) | 日志抽屉：log4j XML 拍平成「级别 + 线程 + 消息」，长消息横向滚动 |
| ![新建实例](screenshots/new-instance.png) | 新建实例单屏 modal：名字 → MC 版本 → 加载器 → 加载器版本 |
| ![实例概览](screenshots/instance-overview.png) | 实例详情：五个内容入口 + 计数 |
| ![全局设置](screenshots/global-settings.png) | 设置页：主题三选、运行环境、数据目录 |
| ![整合包导入](screenshots/modpack-import.png) | 整合包预览弹窗 |
| ![任务](screenshots/task-and-logs.png) | 任务抽屉 + 日志抽屉同时打开 |

---

## 十六、继承语义（全局 vs 实例）——定稿

这是本项目最容易反复的一处，写死规则，以后不要再改：

1. **全局设置 = 所有实例的默认值**。在设置页改任何一项，所有「跟随全局」的实例下一次读取时立刻生效。
2. **实例设置每一行最左边是一个气泡**：`跟随全局`（没有实例自己的值，实时读全局）/ `自定义`（用实例自己的值，全局再改也不影响）。气泡右侧灰字显示当前全局值。
3. **「自动」不是「跟随全局」**：`自动` 是分配策略（按物理内存 + 是否有加载器算），可出现在全局行，也可出现在实例自定义里。
4. **持久化对得上语义**：实例字段 `None` = 跟随全局；`memory_auto = Some(true)` = 实例自定义且用自动策略；`memory_mb = Some(0)` = 不指定分配（不传 `-Xms/-Xmx`）；其它值 = 手动指定。
5. **UI 一致性**：所有可继承行都是「气泡 + 固定宽度标签列 + 控件」，气泡固定 76px，切换时右侧控件不会左右跳动。
