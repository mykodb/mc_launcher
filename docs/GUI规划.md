# mc_launcher GUI 规划（M3）

> 目标：给 core 套一层 egui 界面，做到「双击实例就能玩」，而不是把 CLI 翻译成按钮。
>
> 一句话结论：**GUI 的难点不在画界面，而在 core 现在不会「说话」**——下载没有进度事件、
> 启动没有进程句柄、阻塞扫描不能取消。先补这三件事（G0），界面才是顺的。
>
> 参照：[项目地图](项目地图.md)、[PLAN.md](PLAN.md) 的 M3。

---

## 一、目标与非目标

**要做的**

- **实例为主**：主界面就是实例列表，**所有启动都走实例**；版本只在「新建实例」时选一次，没有独立的版本库页。日志做成全局抽屉。
- 下载/启动/登录全程可见进度，可取消，UI 不卡。
- 中文界面，复用现有 `i18n` 与 `locales/*.json`。
- **浅色 + 深色两套主题**，都算第一版必须交付的内容，可在设置页切换（默认跟随系统）。
- **单窗口 + 系统托盘**：关闭窗口只隐藏到托盘，托盘菜单负责显示与退出（见 3.2、3.3）。
- **进程锁**：GUI 单实例——**再次启动 GUI 不报错，而是唤醒已在运行的窗口**后自己退出；数据写操作在 core 层加锁，**GUI 与 CLI 可同时开着**，写操作排队互斥（见 3.1、3.4）。
- 与 CLI 共用同一套 core，业务逻辑一行都不复制。

**不做的**

- 不做换肤/主题市场/自定义配色（只有内置的浅色、深色两套）；但主题结构要可扩展，将来加主题不用改页面（见 7.5）。
- 不做多窗口（永远一个窗口，弹窗都是窗口内 modal，见 3.3）。
- 托盘只做 Linux（ksni），Windows/macOS 以后再补。
- 第一版不做文件选择器（避免引入 GTK/portal 依赖）：用拖拽 + 手输路径。
- 不做内置浏览器（正版登录用系统浏览器 + 设备码）。

---

## 二、技术选型

| 事项 | 选择 | 理由 |
|---|---|---|
| 框架 | eframe / egui（即时模式） | PLAN 已定；无 web 胶水，`update()` 里直接画 |
| 渲染后端 | 先 `glow`（OpenGL） | 兼容面广、构建快；niri + NVIDIA 下若出现撕裂/掉帧再切 `wgpu`（只是 feature 开关） |
| 表格/图片 | `egui_extras`（image 特性） | 版本页 921 行必须虚拟化滚动 |
| 图片解码 | `image`（只开 png） | 实例图标、账号头像 |
| 取消 | **core 的 `progress::Cancel`**（`Arc<AtomicBool>`） | G0 已实现，零新增依赖；不引 `tokio-util` |
| 打开外部 | `opener` | 打开实例目录、浏览器登录页；三平台各一条命令 |
| 文件选择 | 暂不引入 `rfd` | 它在 Linux 要 GTK3 或 xdg-portal，niri 上还得多装东西 |
| 系统托盘 | `ksni`（Linux，DBus StatusNotifierItem） | 纯 Rust、直接说 DBus，**不拉 GTK/appindicator 的 C 库**；waybar 等支持 SNI 的 bar 直接可见 |
| 进程/文件锁 | `fs4`（`flock` / `LockFileEx`） | 跨平台、进程崩溃自动释放（不产生 stale lock）；`std` 没有文件锁，无法零依赖实现 |
| 多窗口 | **不做**，永远单窗口 | 关窗即隐藏到托盘；所有「弹窗」都是窗口内的 modal 层，不创建第二个 OS 窗口 |

依赖清单（`Cargo.toml`，全部 optional，挂在 `gui` feature 下）：

```toml
[features]
default = []
gui = ["dep:eframe", "dep:egui_extras", "dep:image", "dep:opener", "dep:ksni"]

[[bin]]
name = "mc-launcher-gui"
path = "src/bin/mc-launcher-gui.rs"
required-features = ["gui"]

[dependencies]
# core 侧（CLI 也用，不进 gui feature）
fs4 = { version = "0.13", features = ["sync"] }

# gui 侧
eframe = { version = "0.3x", optional = true, default-features = false,
           features = ["glow", "default_fonts", "x11", "wayland"] }
egui_extras = { version = "0.3x", optional = true, features = ["image"] }
image = { version = "0.25", optional = true, default-features = false, features = ["png"] }
opener = { version = "0.8", optional = true }
ksni = { version = "0.2", optional = true, default-features = false }   # 仅 Linux 编译
```

`cargo build` 不带 `--features gui` 时 CLI 产物与现在完全一样，不背 egui 的体积。

**唯一进 core 的新依赖是 `fs4`**（文件锁）——锁是 core 的职责，CLI 与 GUI 都必须走同一把锁，所以它不能挂在 `gui` feature 下。reqwest 保持现状：G0 用 `Response::chunk()` 做流式，不需要 `stream` feature。

---

## 三、进程与线程模型

```
主线程（eframe）
  └─ update()：drain 事件通道 → 改 AppState → 画一帧
                         ▲
                         │ Event（mpsc）
                         │
后台常驻线程：tokio Runtime（多线程）
  ├─ 下载任务（Downloader + Reporter）
  ├─ 启动任务（spawn + wait + 日志 tee）
  ├─ 登录任务（设备码轮询）
  └─ spawn_blocking：mods 扫描、java 探测、实例文件操作
```

要点：

- **tokio runtime 不进主线程**：eframe 占着主线程跑事件循环，runtime 起在 `std::thread::spawn` 里，`block_on` 一个常驻的 `command_rx.recv()` 循环。
- **命令下行**用 `mpsc::UnboundedSender<Command>`，**事件上行**用 `mpsc::UnboundedSender<Event>`；UI 侧持有 `Event` 的接收端，每帧 `try_recv` 排空。
- **重绘**：每收到事件调一次 `ctx.request_repaint()`。egui 会把同一帧内的多次请求合并，下载时不会刷爆。
- **取消**：每个用户发起的任务分配 `TaskId`，取消句柄用 core 的 `progress::Cancel`（`Arc<AtomicBool>`，不引 tokio-util）；取消按钮只置位，任务自己收尾。
- **任务队列**：后台不是「来一条开一条」，而是由 `tasks.rs` 的串行调度器管理——下载类任务排队逐个执行（见 6.2），`ScanMods` / `Run` 走独立通道可并行；队列状态经 `Event::TaskState` 回推给界面。

### 3.1 单实例与进程锁

**两把锁，职责不同，别混：**

| 锁 | 文件 | 谁持有 | 生命周期 | 作用 |
|---|---|---|---|---|
| GUI 单实例锁 | `data/.gui.lock` | GUI | 整个 GUI 进程 | 第二个 GUI **不报错**：连上已有进程让它显示窗口（见 3.4），然后自己退出 |
| 数据写锁 | `data/.lock` | core | 单个写操作 | 下载/安装/解压/写配置等写操作互斥，**GUI 与 CLI 共用** |

数据锁在 **`src/core/lock.rs`**（新增，钳在 core 里，CLI 也走它）：

```rust
pub struct DataLock;                 // 进程内 Mutex + 文件锁
impl DataLock {
    pub fn acquire(paths: &Paths, purpose: &str) -> Result<LockGuard>;
    pub fn try_acquire(paths: &Paths, purpose: &str) -> Result<Option<LockGuard>>;
}
```

- **锁文件存在 ≠ 被持有**：`flock` 是内核对象，进程崩溃/被杀时内核自动释放，文件会留在原地但没人持有。所以"有没有人在写"永远以 **`try_lock_exclusive` 的返回值**为准，不看文件是否存在。
- 先拿进程内 `Mutex`（同一进程只有一个写操作在跑），再 `fs4::try_lock_exclusive` 拿文件锁。
- 拿不到文件锁 → 每 2 秒重试，**最多等 120 秒**。等待期间读锁文件里的 `pid / purpose / since` 生成提示："另一个进程（pid 1234，正在下载 26.3 资源）正在写入数据目录"。GUI 里这条就是任务行的 `Queued` 文案。
- 超时 → `bail!("等待另一个进程释放数据目录超时")`。
- `LockGuard` Drop 自动解锁；**进程崩溃时 OS 自动释放 `flock`**，所以不需要 PID 存活检测、也不会有 stale 锁文件。
- 获取点：CLI 每个写命令入口拿一次；GUI 每个下载类任务拿一次（任务在 `Queued` 时就是在等这把锁）。读操作（列实例、读版本清单、扫描模组）不拿锁。

**所以 GUI 与 CLI 可以同时使用**：GUI 空闲时 CLI 随便写；两边同时发起写操作时排队等待，而不是互相踩坏文件。

**游戏进程（`Run`）不持数据锁**——它不是写操作；否则 GUI 一开游戏，CLI 就全废了。

### 3.2 系统托盘

```
Linux：ksni（DBus StatusNotifierItem，纯 Rust）
  ├─ 左键：切换窗口显示 / 隐藏
  └─ 菜单：显示主界面 / 正在运行 (N) / 最近实例 → 启动 / 退出
```

- **关窗 = 隐藏到托盘**，不退出；托盘菜单「退出」才是真退出。
- 有 `Run` 任务时隐藏窗口即可，游戏继续跑（托盘菜单能"显示主界面"再回来）。
- **托盘不可用时降级**：启动时如果拿不到 SNI host（纯 niri 不挂 bar 的情况），叉号改为直接退出，并在有任务时问一次确认。
- 托盘跑在自己的线程（ksni 自带 DBus 事件循环），菜单动作经 `mpsc` 发 `Command` 给后台，不碰 UI 线程。
- Windows / macOS 暂不实现，代码用 `#[cfg(target_os = "linux")]` 圈住；将来接 `tray-icon` 时只改 `tray.rs`。

### 3.3 单窗口约束

- 只用 eframe 的主 viewport；**禁止** `ViewportBuilder` 子窗口、禁止 `ViewportCommand` 多开、禁止第二个 GUI 进程（由 3.1 的 GUI 单实例锁保证）。
- 所有「弹窗」（登录、删除确认、建实例）都是窗口内的 modal 层（`egui::Modal` 或 `Area` + 遮罩），不是独立 OS 窗口。这样窗口管理器里永远只有一个窗口，托盘切换也只有一个目标。

### 3.4 唤醒已有进程（单实例 + IPC）

第二次启动 GUI 时**不应该是一条"已在运行"的错误**，而应该把已有窗口叫到前面。做法是 Unix socket + 单实例锁：

```
启动流程
  1. 拿 data/.gui.lock（fs4 独占）
     ├─ 拿到了：全新启动 → 绑定 data/gui.sock → 跑界面
     └─ 拿不到：说明已有进程
  2. 连 data/gui.sock，发一行 JSON {"cmd":"show"}，等 {"ok":true}，最多 2 秒
  3. 成功 → 退出码 0（终端里什么都不用说，或一行 "已在运行的窗口已唤起"）
  4. 失败（socket 连不上 / 超时）→ 认为上一个进程已死但锁文件还在：
     删掉 gui.sock、重试拿锁，拿到就按全新启动处理
```

**启动判定表（覆盖"没有锁、没有进程持有"的各种落点）**

| 锁 | socket | 判定 | 动作 |
|---|---|---|---|
| **拿到** | 可能有残留文件 | 没有进程在跑（文件残留不代表被持有） | **先 `unlink` 残留 socket**，再 `bind` 新 socket，正常启动。不需要清理任何东西 |
| 拿不到 | 连得上、能应答 | 已有进程在跑 | 发 `show` → 退出码 0 |
| 拿不到 | 连不上（1 秒内重试 5 次） | 已有进程在跑但界面还没起来 | 打印"已有实例正在启动，请稍候"→ 退出码 1，**不杀别人的进程** |
| 拿不到 | 连不上且锁文件内容为空/不可读 | 异常：锁被其他程序持有，或文件系统不支持 `flock` | 打印锁文件路径 + 排查提示（必要时 `kill <pid>`）→ 退出码 1 |

关键点：**进程崩溃后什么都不用手动清理**。下次启动第一次 `try_lock` 就能拿到（内核已释放），然后 `unlink` 掉旧 socket 重新 `bind`——三步都在启动流程里，用户感知不到。

- **socket 只用标准库**：`std::os::unix::net::{UnixListener, UnixStream}`，一行 JSON 手拼即可（只有一个字段），**零新增依赖**。
- **协议只有一个命令**（先做最小）：`{"cmd":"show"}` → 对方 `ViewportCommand::Visible(true)` + `ViewportCommand::Focus`，并把窗口从托盘藏起的状态恢复。将来可以扩 `{"cmd":"launch","instance":"..."}`（CLI 唤起 GUI 直接开某个实例），但第一版不做。
- **命令行参数**：只有一种行为——**有实例就唤醒，没有就启动**。不提供 `--new` 之类的绕过开关：单实例是硬约束，想重开就点托盘里的「退出」再开，或直接杀掉进程（下次启动会自动清理残留 socket 与锁）。
- **焦点提升在部分 WM 下会被拒**（niri 默认允许，某些 GNOME 配置不允许）：`Focus` 失败就退化成 `RequestUserAttention`（任务栏/托盘图标闪一下），不要死循环重试。
- Windows/macOS 走同名机制的不同实现（命名管道 / `NSDistributedNotification`），代码集中在 `single_instance.rs`，用 `cfg` 分派。
- **和托盘的关系**：托盘左键点击"显示主界面"内部走同一条代码路径（`show_window()`），所以"第二次启动"和"点托盘"行为完全一致。

---

## 四、代码结构

```
src/gui/
├─ mod.rs          # run()：建 runtime、建窗口、启动 eframe
├─ app.rs          # AppState：页面枚举、选中实例、任务表、Toast/对话框
├─ events.rs       # Event / Command 定义
├─ bridge.rs       # 后台 runtime、通道连接、request_repaint
├─ tasks.rs        # TaskId / Task 表 / 串行队列 / 取消 / 速度与剩余时间
├─ tray.rs         # 托盘（ksni）：菜单、显示/隐藏窗口、退出（Linux；其他平台空实现）
├─ single_instance.rs # 单实例：gui.lock + gui.sock，二次启动唤醒已有窗口
├─ theme.rs        # 中文字体、Palette（浅/深两套）、间距/圆角/尺寸常量、控件包装
└─ pages/
   ├─ home.rs      # 实例列表（主界面）
   ├─ versions.rs  # 新建实例流程：清单 + 筛选 + 起名字（二级页）
   ├─ instance/    # 实例详情（页内 tab：概览 / 模组 / 设置）
   │  ├─ mod.rs    # tab 容器 + 当前实例上下文
   │  ├─ overview.rs
   │  ├─ mods.rs   # 模组表格 + 启停 + 拖入
   │  └─ settings.rs
   ├─ accounts.rs  # 账号卡片 + 设备码登录
   ├─ settings.rs  # 全局配置
   └─ logs.rs      # 启动器日志 / 游戏日志
src/bin/mc-launcher-gui.rs   # 入口薄壳：调 mc_launcher::gui::run()
src/core/lock.rs             # 新增到 core：DataLock（进程内 Mutex + fs4 文件锁），CLI 与 GUI 共用
```

`lib.rs` 加 `#[cfg(feature = "gui")] pub mod gui;`。将来拆 workspace 时整目录搬去 `crates/gui`。

---

## 五、G0：先让 core 会说话（真正的成本在这里）

改造前的现状（全部已核对；下表的问题在 2026-11-19 已全部解决）：

| 位置 | 问题 |
|---|---|
| [download.rs:278](../src/core/download.rs#L278) `fetch_bytes` | `response.bytes()` 一次性读完 → **拿不到字节级进度**，485MB 资源只能干等 |
| [download.rs:421](../src/core/download.rs#L421) `download_all` | 没有回调参数，进度只写 `info!` |
| [install.rs:176](../src/core/install.rs#L176) `ensure_version_files`、[assets.rs:101](../src/core/assets.rs#L101) `ensure_assets`、[runtime.rs:209](../src/core/runtime.rs#L209) `ensure_runtime` | 都没有进度参数，调用点有 6 处（launch 3、loader 1、cli 2） |
| [launch.rs:621](../src/core/launch.rs#L621) `run` | 直接 `wait()`，只返回 `ExitStatus`；stdout 进文件，GUI 拿不到 pid、拿不到实时日志 |
| [mods.rs:286](../src/core/mods.rs#L286) `scan_with` | 同步读 zip，大 mods 目录要几秒，会卡 UI |
| [launch.rs:804](../src/core/launch.rs#L804) `resolve_java` | 改造前缺 Java 直接 `bail!`，让用户自己去跑 `runtime` 命令；GUI 要能自动补（现已自动下载，见 G0-5） |

改造方案（5 件小事，互不依赖）——**2026-11-19 已完成**，下面是实际落地的接口，与最初草案的差异都标在「差异」里：

**G0-1 流式下载 + 进度**

```rust
pub enum Progress {                 // 新文件 src/core/progress.rs
    StageStart { stage: Stage, total: usize },
    FileStart { path: String, total_bytes: Option<u64> },
    Bytes { delta: u64 },           // 速度/剩余时间交给 UI 算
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

- `Downloader` 加 `reporter` / `cancel` / `stage` 三个字段；`Downloader::new` 默认 silent，所以 6 个调用点一行都不用改，CLI 行为不变。
- `download_file` 改成 `Response::chunk()` 循环 + 手动写 `.part`，每 chunk 报 `Bytes`；sha1 边读边算，省一次全文件读。
- **差异**：用 `chunk()` 而不是 `bytes_stream()`——前者不受 reqwest 的 `stream` feature 门控，连 futures-util 都不用加，整个 G0 **零新增依赖**。
- `download_all` 开头报 `StageStart{stage, total}`（stage 由调用方 `downloader.stage(Stage::Assets)` 打标签），每个文件结束报 `FileDone`。
- 事件约定：`StageStart`/`FileDone` 由批量下载发，`FileStart`/`Bytes` 由单文件下载发；界面靠 `FileDone` 计数、`Bytes` 累加，不会重复。

**G0-2 取消**

- `Cancel` 是 `Arc<AtomicBool>`，**不是** tokio-util 的 `CancellationToken`：少一个依赖，下载循环每个 chunk 查一次就够。
- 取消后 `download_all` 停止派发任务并 `bail!("download cancelled")`；已下载的文件保留（下次 sha1 命中会跳过），不清理。

**G0-3 进程句柄 + 实时日志**

```rust
pub struct GameProcess { pub pid: u32, pub log: PathBuf /* + child、日志任务 */ }
pub async fn spawn_with(plan: &LaunchPlan, reporter: &Reporter) -> Result<GameProcess>
impl GameProcess {
    pub async fn wait(self) -> Result<ExitStatus>;
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>>;
    pub async fn kill(&mut self) -> Result<()>;
}

pub async fn run(plan: &LaunchPlan) -> Result<ExitStatus>  // 签名不变 = spawn_with(silent) + wait
```

- reporter 静默（CLI）就沿用老行为：stdout/stderr 直接写日志文件，不起任务、不经过用户态拷贝。
- 装了 reporter（GUI）才 `piped()` + 逐行 tee：两个读任务 + 一个写者任务（单写者保证行序），既写文件也发 `Progress::GameLine{stream, line}`；`wait` 会等日志任务把最后几行写完再返回。
- **差异**：函数叫 `spawn_with` 而非 `spawn`，`GameProcess` 里多存了日志任务句柄。

**G0-4 阻塞操作下线程**

- 仍是 GUI 侧的事：`mods::scan_with`、`java::detect_all`、`instance::list/clone/remove` 统一 `tokio::task::spawn_blocking`，core 不动。

**G0-5 缺 Java 自动补**

- 没做成公开的 `launch::ensure_java`，而是 `prepare_with` 内部调私有 `resolve_java`：实例指定路径 > 实例锁定主版本 > `java::pick`；缺就下载 Mojang 运行时再挑一次，仍缺才报错。
- **副产品**：CLI 也自动补 Java 了，用户不用再手动跑 `runtime` 命令。
- `major → component` 映射在 `runtime::component_for_major`（8/16/17/21/25）；实际优先用版本 json 的 `javaVersion.component` 权威值，映射表只是兜底。

**G0 验收**：`cargo test` **98 项全绿**（原 90 + 8 项新测试：4 个 progress 单测、流式下载、取消、2 个进程 tee）；CLI `launch --dry-run` 输出与改造前一致；`spawn_with` 的 tee 用 `/bin/sh` 冒充 java 做了自动化验证（stdout/stderr 两行都进日志、退出码 3、reporter 收到两条 `GameLine`）。

---

## 六、事件与任务

```rust
enum Command {
    // 实例为主：所有游戏操作都以实例名开头（没有「裸版本启动」这条命令）
    Launch { instance: String },
    NewInstance { version: String, name: String },   // 选版本 → 建实例 → 回实例列表并选中
    ScanMods { instance: String },
    ToggleMod { instance: String, file: String, enabled: bool },
    RemoveInstance { name: String },
    // 全局
    Login,
    RefreshToken { uuid: String },
    SaveConfig(Config),
    ReloadVersions,
    Cancel { task: TaskId },
}

enum Event {
    Progress { task: TaskId, progress: Progress },
    TaskState { task: TaskId, state: TaskState },   // Queued/Running/Succeeded/Failed/Cancelled
    Log { source: LogSource, line: String },
    ModsScanned { instance: String, report: ModsReport },
    GameStarted { task: TaskId, pid: u32 },
    GameExited { instance: String, code: Option<i32>, playtime: u64 },
    LoggedIn(Account),
    Failed { task: TaskId, context: String, message: String },
    Finished { task: TaskId },
    InstanceCreated { name: String },                 // 建完直接跳回实例列表并选中它
}
```

### 6.1 任务模型

```rust
type TaskId = u64;   // 会话内自增，不持久化（重启清空）

enum TaskKind {
    InstallVersion,   // 装版本：补 libraries + 解压 natives + 校验
    InstallLoader,    // 装加载器：Fabric/Forge/NeoForge/Quilt 的库与 processor
    DownloadAssets,   // 下资源（object 索引 + 文件）
    DownloadRuntime,  // 下 Java 运行时
    ScanMods,         // 扫实例 mods/ 目录（可能卡几十秒）
    Run,              // 游戏进程（可停止）
    Login,            // 设备码登录（轮询中）
}

struct Task {
    id: TaskId,
    kind: TaskKind,
    title: String,              // "启动 26.3-fabric-0.20.1"
    detail: Option<String>,     // 当前文件 / 当前阶段说明
    state: TaskState,           // Queued | Running | Succeeded | Failed | Cancelled
    stage: Option<Stage>,       // core::progress::Stage，用来显示阶段名
    done: u64, total: Option<u64>,
    started: std::time::Instant,
    cancel: core::progress::Cancel,   // 克隆一份交给后台
    error: Option<String>,
}
```

**任务就是 `Reporter` 的一层界面包装**：后台每个耗时动作建一个 `Task`，把 `Progress` 经 `Event::Progress{task, progress}` 送回来，界面据此算速度（3 秒滑动窗口）和剩余时间（`(total-done)/speed`，total 未知时只显示"已下载 X MB"）。

### 6.2 并发规则

- **下载类任务全局串行**（`InstallVersion` / `InstallLoader` / `DownloadAssets` / `DownloadRuntime`）：它们写同一批目录、抢同一条带宽，并行只会互相拖慢并制造 hash 校验冲突。第二个提交时进 `Queued`，界面写"等待前一个下载完成"。
- `ScanMods`、`Run` 可并行，不受下载队列限制。
- `Login` 独立，不进任务管理器（它有自己的弹窗）。
- 取消一律走 `Task.cancel.cancel()`；后台的 `check()` 在下一个 chunk / 下一个文件 / 下一个阶段边界生效，界面最迟 1 秒内看到 `Cancelled`。

---

## 七、视觉风格：统一、颜色克制

两条硬要求：**统一**（同一类控件在哪都长一样）和**颜色克制**（一套中性色、一个强调色）。落地手段是**把风格收进 `theme.rs` 一处**——页面里不允许自由发挥。

### 7.0 要达到的效果

统一和克制是手段，验收时看的是三条感受：

| 效果 | 具体含义 | 靠什么保证 |
|---|---|---|
| **观感舒适** | 不刺眼、不拥挤、长时间盯着不累 | 暗色是设计过的暗色（不是反色）、对比度 4.5:1 上下、留白充足、字号行高固定 |
| **目标明确** | 打开就知道该点哪，不用找 | **一屏只有一个主操作**（`accent` 只出现在主按钮/选中项/进度条/链接）；主界面就是实例列表 |
| **信息简单明确** | 一屏只留必要信息，层级一眼看清，次要信息折叠 | 卡片只放 6 个字段、详情分 tab、长列表虚拟化、空状态给一个动作 |

判断方法：**遮住界面看主操作是否唯
一、眯眼看是否只有一片中性色 + 一个亮点、扫一遍能否在 3 秒内说出"我现在能做什么"。**

### 7.1 一条规则管住「统一」

- 颜色、字号、圆角、间距、控件高度只在 `theme.rs` 定义成 token，页面只准引用。
- 禁止在页面里写 `Color32::from_rgb(...)` / `FontId::new(...)` / 魔法数字间距。验收命令：`grep -rn "from_rgb\|from_rgba" src/gui/` **只允许命中 `theme.rs`**。
- 控件统一走 `theme.rs` 的包装函数（`primary_button` / `danger_button` / `card` / `list_row` / `field`），不直接拼 `egui::Button::new`。
- 同一个交互在哪个页面都长一样：列表行高、按钮顺序（主操作右、取消左）、表单标签在上、错误文案在字段下方。

### 7.2 颜色克制：一套中性色 + 一个强调色 + 三个语义色

**浅色、深色两套都要**（第一版就得交付，不是"以后再说"）：token 名字完全相同，只换值；布局、间距、层级一律共用，**切换主题不允许有任何元素挪位**。默认跟随系统（`ThemePreference::System`），设置页可强制浅色/深色。

token 的用途是固定的，两套主题下的含义一致：

| token | 用途 |
|---|---|
| `bg` | 窗口底色（最底一层） |
| `panel` | 卡片、侧栏 |
| `elevated` | 弹层、抽屉 |
| `border` | 1px 分隔线；**用线分层，不用阴影** |
| `text` / `text_dim` / `text_disabled` | 主文字 / 说明、路径、时间 / 禁用 |
| `accent` | **全应用只有一个**：主按钮、选中项、进度条、可点链接 |
| `ok` / `warn` / `danger` | 只用于状态点、错误行、危险按钮 |

两套的值：

| token | 深色 | 浅色 |
|---|---|---|
| `bg` | `#141518` | `#f6f7f9` |
| `panel` | `#1b1d21` | `#ffffff` |
| `elevated` | `#23262b` | `#ffffff` + `border` |
| `border` | `#2e3238` | `#e2e5ea` |
| `text` | `#e8eaed` | `#1f2329` |
| `text_dim` | `#9aa0a6` | `#6b7280` |
| `text_disabled` | `#5f6368` | `#a8aeb6` |
| `accent` | `#3fb950` | `#1f883d` |
| `ok` / `warn` / `danger` | `#3fb950` / `#d29922` / `#f85149` | `#1f883d` / `#b76100` / `#cf222e` |

浅色不是深色的「反色」，而是同一套设计语言的另一面：

- 深色靠 `bg → panel → elevated` 三档底色分层（越靠上越亮）；
- 浅色靠白卡片浮在灰底上 + `border` 勾边分层（浅色下 `panel` 和 `elevated` 都是白的，层级靠边框和阴影表达）；
- `accent` 两套都只做同一批用途，且与所在底色的对比度 ≥ 4.5:1。

实现约定：

- 主题选择落盘在 `config.toml`（新增 `theme = "system" | "light" | "dark"`，默认 `system`），**不放进 `ui.toml`**——它和 CLI 共用同一份配置，也避免两处状态打架。
- 切换即时生效，不需要重启；换主题只换 token，布局代码一行不变。

三条执行细则：
- **强调色一屏面积不超过 10%**。列表选中 = `accent` 12% 透明底 + 左侧 2px 竖条，不整行铺高饱和色。
- 状态用「小圆点 + 文字」，不用彩色整块背景。
- 装饰性元素不上色：图标默认 `text_dim`，hover 变 `text`；不用渐变做背景。

### 7.3 尺度统一

- 间距 4 的倍数：4 / 8 / 12 / 16 / 24；页面外边距 16，卡片内边距 12。
- 圆角：卡片 8、按钮与输入框 6、药丸标签 999。
- 控件高度：紧凑 28、常规 32；图标 16 / 20 两档。
- 字号阶梯：12（辅助）/ 14（正文）/ 16（小标题）/ 20（页面标题）/ 28（只在主页做大数字）；日志区等宽 13。
- 边框统一 1px `border`；只有浮层允许一层 `blur 8` 的浅阴影，其余靠底色分层。

### 7.4 层级靠留白和底色，不靠特效

- 布局：左侧 200px 导航 + 右侧内容区；列表两侧留 16px 呼吸，不做满宽贴边。
- 卡片/列表行 hover 只叠加一层 6% 的 `text` 透明底（两套主题都可见——浅色下 `panel` 与 `elevated` 同为白，不能靠换底色），不位移、不缩放。
- 动效只有两处：进度条插值、抽屉 120ms 淡入；其余一律瞬时。
- 列表禁斑马纹，用行 hover 高亮 + 悬停才出现的行内操作按钮。
- 空状态必须有：一句说明 + 一个主操作按钮，不放大片空白。

### 7.5 可扩展：主题只换色，布局先不动

用户明确要求：**允许换色，布局先不动，且结构要可扩展**。这条是约束，不是口号。

- **主题 = 一组颜色 token**。间距（4/8/12/16/24）、圆角、控件高（28/32）、字号阶梯这些**不属于主题**，写死在 `theme.rs` 常量里。换主题不能改变任何元素的尺寸或位置。
- 数据结构让扩展成本降到最低：

```rust
pub struct Palette {
    pub bg: Color32, pub panel: Color32, pub elevated: Color32, pub border: Color32,
    pub text: Color32, pub text_dim: Color32, pub text_disabled: Color32,
    pub accent: Color32, pub ok: Color32, pub warn: Color32, pub danger: Color32,
}
pub const LIGHT: Palette = /* ... */;
pub const DARK: Palette = /* ... */;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Theme { Light, Dark }

impl Theme {
    /// 设置页的下拉就是遍历它；加一套主题 = 加一个 variant。
    pub const ALL: &'static [Theme] = &[Theme::Light, Theme::Dark];
    pub fn label(self) -> &'static str { /* tr!("gui-theme-light") ... */ }
    pub fn palette(self) -> &'static Palette;
}

/// 当前色板；"跟随系统"由 egui 的 system theme 解析成 Light/Dark 后再取。
pub fn palette(ctx: &egui::Context) -> &'static Palette;
```

- 页面只调 `theme::palette()` 取当前色板，**不缓存 `Palette` 值**；主题切换、新增主题都是改 `theme.rs` 一处。
- 加新颜色 token 时，`Palette` 加字段，Rust 会让两套常量都编译失败直到补齐——不会出现「某套主题少个颜色」的线上问题。
- 加一套新主题时，`enum Theme` 加一个 variant；所有写全了的 `match` 会立刻编译报错，强制你补齐注册处，不会漏。
- 主题只影响颜色：`Theme` 里**不放任何尺寸字段**，从类型上保证"换色不换布局"。
- 真要上自定义配色（导入 json 配色包），只需再加一个 `Palette::from_json` 构造器，布局层零改动。

### 7.6 验收清单（G1 起每个页面都要过）

1. `grep -rn "from_rgb\|from_rgba" src/gui/` 只命中 `theme.rs`。
2. 同一页面不超过三种字号。
3. 一屏截图里除 `accent` 外没有高饱和色块。
4. 键盘能走完主流程：Tab 顺序合理、Enter 确认、Esc 关抽屉。
5. 浅色/深色各截一屏，逐条过 1–4，且两套主题下看不见任何因为换肤而错位/丢层的元素。
6. 用 7.0 的三条感受过一遍：观感舒适（不刺眼不拥挤）、目标明确（主操作唯一）、信息简单明确（一屏能说清能做什么）。

---

## 八、页面设计

### 8.0 窗口骨架

**尺寸**：默认 **1180 × 760**，最小 **960 × 620**；窗口大小与位置记在 `ui.toml`，重启恢复。不做最大化即全屏的"沉浸"模式，也不做无边框自绘标题栏（Linux 各家 WM 行为差异大，自绘标题栏会丢拖动/贴边）。

```
┌────────┬──────────────────────────────────────────────────────────┐
│ 实例   │  实例                                     [ ＋ 新建实例 ] │  ← 页面标题行 56px
│ 账号   │  7 个实例 · 最近游玩 New challenge                        │  ← 副标题 24px，text_dim
│ 设置   │                                                          │
│        │  ┌───────────────┐ ┌───────────────┐ ┌───────────────┐   │
│        │  │               │ │               │ │               │   │
│ 200px  │  └───────────────┘ └───────────────┘ └───────────────┘   │  ← 卡片网格，间距 16
│ 侧栏   │                                                          │
│        │                                                          │
│        │                                                          │
└────────┴───────────────────────────────────────── ● 1 个任务进行中 ──┘
                                                    ▲ 状态栏右侧，点开任务抽屉
   ▲ 日志抽屉从底部滑出                        ▲ 任务抽屉从右侧滑出 380px
```

**三条骨架规则：**

1. **左侧导航一列，200px，只有三个入口**（底部不再挂东西）。选中项用 accent 12% 底 + 左侧 2px 竖条，不用整行反色——这样一屏只有一个"亮块"。任务指示放在底部状态栏右侧，见 8.1。
2. **内容区固定单列，`padding: 24`，内容左对齐**。首页是唯一的网格页；其它页面全是"标题 + 一个列表/表单"，不做左右分栏导航。
3. **抽屉压在内容上，不推挤布局**：任务从右（380px，只加 1px `border` 左边框，不遮罩，能边看边点），日志从下（默认 320px，可拖拽调高，盖住内容底部），`Esc` 关。

**响应**：窗口 < 1000px 时侧栏收成 64px 图标条（tooltip 显示名称）；< 820px 时实例卡片单列、抽屉改为整宽覆盖（此时功能优先于并排）。

**键盘**：`Ctrl+1/2/3` 切实例/账号/设置，`Esc` 关抽屉，`Ctrl+R` 刷新当前页，`Ctrl+Enter` 启动选中实例（列表获得焦点时），`Alt+Enter` 打开实例详情。



**组织原则：实例为主。** 一切以实例为圆心——实例列表就是主界面，启动、模组、实例配置都挂在某个实例下面；版本仅在「新建实例」时选一次；全局页面只有账号和设置，日志是全局抽屉（不占导航）。

左侧导航只有三项：

```
实例        ← 默认页：实例卡片列表，双击即启动
账号
设置
```

**没有「版本库」页。** 版本只在「新建实例」时选一次：点 `新建实例` 弹出一个 modal，加载器、原版版本、加载器版本、名字全在这一个界面里选完（用户 2026-11-19 定的「在一个界面完成」），点 `创建` 回实例列表并选中新实例，不存在"版本库"这个常驻概念。

点开一个实例进入「实例详情」，页内三个 tab：`概览`（启动按钮、最后游玩、加载器/Java/内存摘要、打开目录）/ `模组` / `设置`。**tab 属于实例内部，不进左侧导航**——否则「实例设置」「模组」会变成两个不知道在看哪个实例的孤立页面。

### 实例列表 `home.rs`

```
实例                                        [ ＋ 新建实例 ]
7 个实例 · 最近游玩 New challenge

┌─────────────────────────────┐  ┌─────────────────────────────┐
│ ┌────┐  New challenge     ● │  │ ┌────┐  26.3-fabric         │
│ │ NC │  26.1.2 · NeoForge    │  │ │ 26 │  26.3 · Fabric 0.20  │
│ └────┘                      │  │ └────┘                      │
│  4096 MB     最后游玩 3 分钟前 │  │  2048 MB     最后游玩 昨天    │
│                     [ ▶ 启动 ]│  │                     [ ▶ 启动 ]│
└─────────────────────────────┘  └─────────────────────────────┘
```

- 卡片最小宽 280、行高约 150、网格间距 16、圆角 8；一屏 3 列（1180 宽时）。
- 卡片内 6 个字段封顶：图标、名字、`版本 · 加载器`、内存、最后游玩、启动按钮。**不显示 mod 数量、不显示 java 路径**——那些进详情。

- 顶部：`新建实例`、`导入`（后续）、`刷新`。
- 卡片网格（自适应列数），每张卡：图标（`instances/<name>/icon.png`，没有就画首字母 + 加载器配色）、名字、`版本 + 加载器` 徽标、内存、最后游玩。
- 卡片右下角按钮状态机：`空闲 → 准备中(阶段+进度) → 运行中(已运行时长) → 已退出(退出码)`。
- 空状态：一句「还没有实例，点「新建实例」选个版本开始」+ 直接进入选版本流程。
- 这是**唯一的主界面**：新建实例成功、删除最后一个实例、切换账号之后，都回到这里。
- 右键菜单：打开目录、编辑、克隆、删除（二次确认）。

### 新建实例 · 单屏 modal（`pages/home.rs::new_instance_window`）

```
新建实例                                  ×
──────────────────────────────────────────
名字       [例如 Survival                 ]
MC 版本    [ 26.3                      ▾ ]
加载器     [原版] [Fabric] [NeoForge] [Forge] [Quilt]
加载器版本 [ 1.16.5-36.0.0             ▾ ]   ← 选「原版」时整行不出现
──────────────────────────────────────────
                              [取消] [创建]
```

- **一个界面、从上到下四行**（用户 2026-11-19 定的顺序）：名字 → MC 版本 → 加载器 → 加载器版本，最后是创建。不做分步向导。
- `MC 版本` 和 `加载器版本` 都是**就地展开的选择器**：整行是一个按钮（当前值 + `▾`），点一下在下面展开面板，再点一下收起。
  - **不用 `ComboBox` 弹层**：弹层和 modal 是两层，点面板里的任何地方都会把弹层关掉（用户实测反馈）。现在面板跟表单在同一层（就是个 `Frame`），点击不会丢。
  - MC 版本面板带搜索框 + `全部 / 正式版 / 快照 / 远古` 筛选（**默认停在「正式版」**）+ 虚拟化列表（921 行，限高 220）。每行固定三栏：版本号 138px（主文字色，够放 `26.4-snapshot-10`）+ 类型 64px（6% 文字色底的浅胶囊，标签统一三个字：`正式版`/`快照版`/`远古α`/`远古β`，胶囊内宽固定 46px 所以四个标签一样大）+ 已安装右对齐到行尾；行高 28，纵向严格对齐；**不再显示日期**（占地方又几乎没人看）；
  - 加载器版本面板用同一套三栏行：版本号 + `稳定版` 标签（**只有当列表里混有不稳定版本时才显示**，否则满屏"稳定"等于噪音）+ 右对齐 `已安装`（按 `versions/<id>/<id>.json` 判断，NeoForge 是 `neoforge-<ver>`、Forge 是 `<mc>-forge-<ver>`、Fabric/Quilt 是 `<loader>-loader-<ver>-<mc>`），默认选最新稳定版；选中后自动收起。
- 选择器右边的小三角是 `painter` 画的（字体子集里没有 `▾`/`▲`，靠字形会变豆腐块）。
- 加载器是五枚胶囊 `原版 / Fabric / NeoForge / Forge / Quilt`；选「原版」时第四行整行不出现。
- 底部按钮那一行要包一层 `ui.horizontal`：直接 `with_layout(right_to_left, Align::Center)` 会把行撑满剩余高度，弹窗就变成一个底部漂着按钮的大白块。
- 名字默认 `derived_name()`（`26.3` 或 `26.3-neoforge`），用户一改就不再自动跟随（`new_name_edited`）。
- **重名**分三层处理，不等提交才报错：
  1. 名字默认值 `derived_name()` 撞名就自动让位：`26.3` → `26.3-1` → `26.3-2`；
  2. 输入时就地判断（大小写不敏感，与 core 的 `find_case_insensitive` 一致），撞名在输入框下提示「已存在同名实例」，`创建` 置灰；
  3. 提交时 core 再查一次（期间可能有人手动建目录），失败文案通过 `Event::InstanceCreateFailed` 显示在弹窗里，不再只丢到全局 notice。
- 名字规则以 core 的 `instance::validate_name` 为准：不能空、首尾不能有空格、≤64 字符、不能以 `.` 开头、不能含 `/ \ : * ? " < > |`、不能是 Windows 保留名（CON/PRN/AUX/NUL/COM1…）。
- **可用版本分析**分三种情况说清楚，不混在一起：
  - **没有构建**（core 的 `... has no build for <mc>`）不是网络错误：bridge 把它翻译成"空列表"，界面显示「NeoForge 没有为 26.4-snapshot-10 发布版本」，如果是快照再加一句「快照几乎没有加载器支持，换一个正式版试试」，下面给 `重新查询`；
  - **真的取不到**（超时、HTTP 失败、下载器初始化失败）才显示红字「查询失败：…」+ `重试`；
  - **查询中**显示「正在查询…」。
- **磁盘缓存（离线可用）**：`meta/loader-versions/<loader>-<mc>.json`，内容 `{"fetched": <unix 秒>, "versions": [{"version","stable"}]}`。**24 小时内直接读盘、不联网**；超过 24 小时照常联网，联网失败就退回旧缓存。列表上方只显示更新时间（「刚刚」/「42 分钟前」），不写"离线缓存"字样。「重新查询 / 重试」会带 `force` 跳过磁盘缓存真的重取。
- **本机已装的原版版本**在列表里打一个灰色「已安装」，不用点进去才知道。
- **内存缓存**：`(加载器, 原版版本) → 版本列表` 在内存里存 24 小时（`LOADER_CACHE_TTL = 86400s`），关掉弹窗再打开也不重新联网；空结果（没有构建）只在内存里记，不落盘——否则一次解析失误会被写进磁盘缓存拖一整天。缓存过期或点 `重新查询/重试` 才真正重取。
- 数据来源：版本清单走 `meta::load_manifest`（本地缓存优先，离线可用）；加载器版本走 `loader::list_versions`（Forge/NeoForge 已在 core 里按 `<mc>-` 前缀过滤）。两者都在 bridge 线程里跑，界面不卡。
- 每次改选版本/加载器都会重新请求，用递增的 `request` 序号丢弃过期响应；同一次打开里的 `(加载器, 版本)` 结果会缓存。
- `创建` → bridge `Command::CreateInstance` → `instance::create`（只写 `mc_launcher.toml`，**不下载任何东西**，第一次启动才补文件）→ `Event::InstanceCreated` 关闭 modal、选中新实例、刷新列表。

### 实例详情（`pages/instance.rs`，已实现第一版）

点卡片上的实例名进详情，`← 实例` 回列表；不占左侧导航。

```
← 实例   New challenge                     [目录] [开始]
         26.1.2 · NeoForge 26.1.2.125
──────────────────────────────────────────────
 概览 │ 设置
──────────────────────────────────────────────
Java        启动时自动挑        自动挑的
内存        9900 MB             继承全局
分辨率      游戏默认            继承全局
游戏目录    ~/.../instances/New challenge   实例目录

内容
[ 模组   123 ]  [ 地图 0 ]  [ 光影 0 ]  [ 资源包 0 ]  [ 投影 0 ]
```

- **概览**：只有五个内容入口（模组 / 地图 / 光影 / 资源包 / 投影），显示条目数，点进去是该目录的列表（名字 + 文件大小 + `打开目录`）。原先那几行"实际生效值"（Java/内存/分辨率/目录）按用户要求去掉了——概览只当入口用。
- 全局设置页同样是卡片：`外观`（主题三选一）/ `启动`（内存、Java 版本、前置命令、JVM 启动选项、游戏参数、显示）/ `数据`（目录 + 打开按钮）。
- **全局 `启动` 里的项就是实例能继承的全部默认值**：`Config` 现在有 `memory_mb / java_path / java_major / wrapper / extra_jvm_args / extra_game_args / width / height / fullscreen`；`Instance::resolve()` 对每一项都是「实例有就用实例的，没有就用全局的」，JVM 参数是「全局 + 实例追加」。
- **实例设置分两张卡片**：`Java`（内存 / Java / 前置命令 / JVM 启动选项）和 `Minecraft 选项`（游戏参数 / 显示）。
- **`Java 版本` 是选择器**：`[自动选择 ▾]` 点开后在下面列出本机检测到的 JRE，第一行「自动选择」= 继承全局，往下是本机检测到的每个 JRE（`java::detect_all`），每行 `✓/空格 + Java 版本号 · 版本串` + 灰色路径；**点哪一行就存哪一行**，同时写 `java_path` 和 `java_major`（两个字段永远一起走）。
  - 之前做成"开关 + 按钮点开"时，点了没反应——现在把选择做成常驻列表，没有"能不能点开"这个问题。
- **`显示` 是一行而不是两行**：`[开关] 显示 [窗口|全屏] [宽 × 高]`。因为全屏会覆盖分辨率，所以选「全屏」时宽高输入框直接置灰——依赖关系画在控件状态里，不写一句说明。打开开关会同时写入 `width/height/fullscreen`，关掉就一起清回继承。
- 每行「滑动开关 → 标签 → 值」——**开关在最前面**，关着就是继承全局、**不显示任何说明文字**，打开才在标签后面出现输入控件；改完立刻经 bridge `Command::SaveInstance` 保存（拿数据写锁 → `instance::edit` → `Event::InstanceSaved`），状态栏提示「设置已保存」。
  - **内存也走同一个开关**：关 = 继承全局（灰字 `15872 MB（全局）`）；开之后是「不设置 / 手动」二选一——`不设置` 不传 `-Xmx`（用 JVM 默认），`手动` 同行给「最小」「最大」两个输入框。core 里用 `memory_mb == Some(0)` 当"不设置"的哨兵，`None` 是继承。
  - **推荐值按本机内存算**：`config::total_memory_mb()` 读 `/proc/meminfo`，`suggested_memory_mb()` = 物理内存的一半、夹在 2–16 GB、向下取 256 的倍数（本机 31 GB → 15872 MB）。`Config::default()` 的 `memory_mb` 就用这个值，全局设置里给「用推荐值」按钮 + "本机物理内存 31 GB，推荐 15872 MB" 说明，实例的 `自动` 后面也会跟一句 `· 推荐 N MB`。
  - 其余开关：Java 路径、Java 主版本、游戏参数、分辨率、全屏。
  - 「高级 Java 选项」组：**前置命令**（`gamemoderun / mangohud`，启动时排在 java 前面，`LaunchPlan.wrapper`）与 **JVM 启动选项**（`-XX:+UseG1GC`）。
  - `game_dir` 还没进 `Edits`，设置里暂时不让改。
- **入口计数**：模组数 `.jar`/`.zip`（含 `.disabled`）、地图数子目录、光影/资源包数 `.zip`/`.jar`、投影数 `.litematic`/`.schematic`/`.nbt`/`.schem`；目录不存在就是 0。
- **下一步**：模组启停（`mods::set_enabled`）、地图/光影/资源包的单独页面、`⋯` 菜单里的重命名/删除（core 还需要 `instance::rename` / `delete`）。`game_dir` 还没进 `Edits`，设置里暂时不让改。

### 实例详情 · 设置 tab `instance.rs`

```
← 实例   New challenge                        [ ▶ 启动 ]  [ ⋯ ]
概览 | 模组 | 设置
─────────────────────────────────────────────────────────────
┌ 运行摘要 ──────────────────┐  ┌ 最近日志 ──────────────────┐
│ 版本     26.1.2            │  │ [12:04:11] Setting user…   │
│ 加载器   NeoForge 26.1.2   │  │ [12:04:12] LWJGL Version…  │
│ Java     21.0.13.1         │  │ [12:04:14] Created display │
│ 内存     4096 MB           │  │ …（最新 5 行，等宽 13px）    │
│ 游玩     2 小时 14 分       │  └────────────────────────────┘
└────────────────────────────┘  [ 打开实例目录 ]  [ 打开日志 ]
```

- tab 选中态是**下划线 + accent 文字**，不是整块底色；三个 tab 在标题下方 40px 处。
- `⋯` 菜单：重命名、克隆、删除（二次确认输入实例名）。

- 表单：内存滑条（512–32768，标出全局默认值）、Java 下拉（`detect_all` 结果 + 「自动」）、分辨率、全屏、额外 JVM/游戏参数（多行）、gameDir（只读 + 打开）。
- 「继承全局」用灰色占位文案表示 `None`，改动才落盘成显式值——和 `Instance` 的 `Option` 语义一一对应。
- 底部危险区：删除实例（输入名字确认）。

### 实例详情 · 模组 tab `mods.rs`

- 只显示**当前实例** `mods/` 目录里的 jar（顶栏写实例名，避免看错对象）。
- 表格：名字 / id / 版本 / 侧别标签 / 状态；`notes` 按 `Level` 上色。
- 行内开关 = `set_enabled`（重命名 `.jar` ↔ `.jar.disabled`）。
- 支持把 jar 拖进窗口直接拷到 `mods/`。
- 顶部：`重新扫描`（后台）+ 计数（启用/禁用/错误）。
- 空态：提示「把 jar 拖进来」。

### 账号 `accounts.rs`

```
账号                                          [ ＋ 添加账号 ]

┌───────────────────────────────┐  ┌───────────────────────────────┐
│ (头) Steve              ● 当前 │  │ (头) Alex                     │
│ 8f3a2c1d · 正版               │  │ 离线 · 上次使用 3 天前         │
└───────────────────────────────┘  └───────────────────────────────┘
```

- 卡片同首页尺寸；当前账号用左侧 2px accent 竖条 + `● 当前`，不加底色。
- 添加账号弹 modal：设备码 + 链接 + "已复制"提示，成功后卡片淡入。

- 卡片：头像、名字、uuid 前 8 位、类型（msa/legacy）、token 剩余时间、默认标记。
- 头像：`https://crafatar.com/avatars/<uuid>?size=64&overlay`，缓存到 `<data>/cache/avatars/<uuid>.png`；失败画首字母。
- `添加账号` → 对话框显示 `user_code`（大字号 + 复制按钮）+ 「打开浏览器」+ 轮询倒计时；成功后自动关闭。
- token 过期时卡片上给「刷新」按钮。

### 设置 `settings.rs`

```
设置

外观
  主题                [ 跟随系统 | 浅色 | 深色 ]     ← 三段式，选中段 accent 底
  语言                [ 简体中文 ▾ ]
启动
  默认内存            [ 4096 ] MB
  Java 路径           [ 自动检测 ▾ ]   [ 重新检测 ]
下载
  下载源              [ 自动 ▾ ]        并发 [ 8 ]
关于
  版本 v0.1.0 · 数据目录 /home/…/.local/share/mc_launcher   [ 打开目录 ]
```

- 分组间距 24、组内行高 40、标签左对齐固定 160px、控件右对齐。
- 字段改动**失焦即存**，失败在字段下方红字；不弹"保存成功"。

- 下载源（Auto / Official / Bmclapi / Custom + 地址输入）、并发数、默认内存、额外 JVM 参数、语言、手动 Java 路径。
- 保存即 `Config::save`（**这是项目里第一个真正写 `config.toml` 的地方**）。
- 底部：数据目录路径 + 「打开」。

### 日志 `logs.rs`（全局抽屉，不占页面）

- 显示当前选中任务的那份游戏日志（`logs/instances/<实例>.log`），取尾部 300 行，每 500ms 刷新一次，默认贴底跟随。
- **渲染前先拍平**：`logfmt.rs` 把 log4j XML 拆成「级别 + 线程 + 消息」一行一条——`<log4j:Event>` 取 `level`/`thread`，`<log4j:Message>` 取 CDATA，`<log4j:Throwable>` 当 ERROR 行；CDATA 跨行、tail 从半个事件开始都能容忍，认不出的行原样保留。
- 版式五列：`时间`(HH:MM:SS，58px) + `级别`(44px) + `线程`(96px，截 13 字) + `来源`(152px) + `消息`；来源只留类名最后两段（`net.minecraft.client.renderer.texture.TextureAtlas` → `texture.TextureAtlas`），悬停看全名。消息等宽、不折行、放不下就横向滚。四列始终占位，没有元信息的裸行也停在消息列上。窄了就按顺序让步：抽屉宽度 < 560px 先收「线程」，< 460px 再收「来源」，宽度全让给消息。
- 时间用 `time` crate 的本地时区（`tracing-subscriber` 的 `local-time` 本来就把它拉进来了，只是显式声明），一帧取一次偏移，不逐条查系统。
- 颜色克制：只有 ERROR 用红、WARN 用琥珀，INFO 一律 `text_dim`，日志区不跟主界面抢注意力。
- 文字可选中复制；标题右侧是条数与「刷新 / 收起」。
- 还没做：启动器自身日志的 tab、复制全部、异常退出自动弹出。

### 任务管理器 `tasks.rs`（全局抽屉 + 常驻状态条）

任何耗时操作（装版本、装加载器、下资源、下运行时、扫模组、跑游戏）都进同一个任务表，用户可以随时看进度、取消、重试。

**入口**：底部状态栏**右侧，常驻**（一条药丸：左右各 8px 内边距、高 22、圆角 6，hover 才出现浅底，点一下开/关右侧抽屉；不加 tooltip，文字已经说完）。常驻是为了让人知道这块能点，不用等有任务才出现。

优先级 **失败 > 进行中 > 空闲**：失败要人处理，排最前；失败与进行中同时存在时把两个数都写出来（`2 个进行中 · 1 个失败`），免得"有东西在跑"这条信息被失败盖掉。完成不给提示——任务行自己会停 8 秒后消失，状态栏不必再闪一下。

| 情况 | 显示 |
|---|---|
| 失败 + 进行中 | 红点 + `2 个进行中 · 1 个失败` |
| 只有失败 | 红点 + `1 个任务失败` |
| 只有进行中 | 绿点 + `2 个任务进行中` |
| 空闲 | 灰点 + `暂无任务` |

放右边的理由：任务抽屉从右边出来，入口贴着它的边最近；而且这是桌面软件放"后台活动"的惯例位置（IDE 状态栏、下载器右下角），比挂在侧栏底部好找。

**每行内容**（两行，靠左的标题 + 靠右的元信息，不嵌套卡片）：

```
● 启动游戏  New challenge
  运行中                        已运行 32 秒   取消   日志
  ▓▓▓▓▓▓▓▓░░░░░░░  1,204/3,891 项 · 12.4 MB/s · 剩 2 分 10 秒
```

第一行只放状态点 + 标题，标题吃满整行宽度；第二行左边是阶段/文件数那句状态，右边右对齐放「运行时间 + 取消/日志」，所以**运行时间和"运行中"在同一行对齐**——原来它们挤在第一行，实例名一长就互相压字。标题或副标题超出可用宽度时按像素截断补 `…`，悬停显示全文（`ui` 自带的 `TextWrapMode::Truncate` 在横向布局里不会真的收窄，得自己量字宽）。

- 类型图标按 `TaskKind`：安装包 / 插件 / 云下载 / 咖啡杯（运行时）/ 文件夹（扫描）/ 播放（运行中）。
- 进度条：总量已知画百分比，未知画不确定态（细条纹缓慢平移），**不用假进度**。
- 状态：`Running` 蓝点、`Queued` 灰字"排队中"、`Succeeded` 绿点（停留 8 秒后自动消失）、`Failed` 红点 + 一行错误 + `重试` 按钮、`Cancelled` 灰字。
- `Run` 任务显示已运行时长，右侧按钮是 `停止`（等于 `kill`，二次确认）。
- 抽屉顶部：`进行中 (N)` / `已完成` 两个筛选；底部 `全部清除` 只清已完成/失败记录，正在跑的不受影响。

**行为约定**：

- 任务表**不持久化**：重启即清空。真正落盘的是任务干出来的结果（版本目录、实例文件），不是任务本身。
- 完成/失败**不弹 toast**：状态条短暂高亮 + 行内状态变化就够，避免通知堆叠打断操作。
- 同一实例重复点启动：若已有该实例的 `Run` 任务在跑，按钮变"运行中"，再点无效（不允许同实例双开）。
- 关窗口时若有 `Running` 任务：弹一次确认"还有 N 个任务在跑，退出会中断它们"，确认后取消所有任务再退出。

---

## 九、中文与字体

egui 自带字体不含 CJK，必须解决：

1. **首选**：编译期嵌入子集化字体 `assets/fonts/NotoSansSC-Regular-subset.ttf`（常用 3500 字 + i18n 用到的字，约 1.5–2MB，OFL 协议，附 LICENSE）。
2. **回退**：启动时找不到嵌入字体就按平台加载系统字体（Linux `Noto Sans CJK`、Windows `msyh.ttc`、macOS `PingFang.ttc`）。
3. `theme.rs` 里把 `Proportional` 和 `Monospace` 都插到字体族首位，否则日志等宽区会缺字。

字号、圆角、间距、色板统一定义在 `theme.rs`，规格见 [七、视觉风格](#七视觉风格统一颜色克制)；这里只强调一条：字体族要在**第一次 draw 之前**装好，否则首帧中文会变成方块。

---

## 十、状态持久化

- **实例/配置**：完全走现有 `instance.rs` + `config.rs`，GUI 不另存一份。
- **界面自身**（窗口大小、最后页面、实例排序）：`<config_dir>/ui.toml`，在退出时写一次。**不要用 eframe 自带的 persistence**——它默认存到 eframe 自己的 data 目录，和 `MC_LAUNCHER_HOME` 便携模式冲突。
- **锁文件**：`<data_dir>/.gui.lock`（GUI 单实例）与 `<data_dir>/.lock`（数据写锁），内容只有一行 `pid purpose since`，仅供提示文案读取；真锁由 `flock` 持有，FILE 为空也不影响正确性。
- **托盘状态**：不持久化，进程起即建。

---

## 十一、里程碑与验收

| 阶段 | 内容 | 验收 |
|---|---|---|
| **G0** ✅ 2026-11-19 | core 事件化：流式下载 + Reporter + 取消 + `GameProcess` + 自动补 Java | 98 项测试全绿；`launch --dry-run` 输出不变；tee 用 `/bin/sh` 冒充 java 自动验证 |
| **G1** ✅ 2026-11-19 | eframe 骨架 + 后台 runtime + **`core::lock` 数据锁 + GUI 单实例锁** + **托盘** + `theme.rs`（浅/深两套色板 + 字体）+ 实例列表（主界面）+ **任务管理器** + 启动闭环 | 双击卡片 → 任务抽屉里看到四阶段进度 → 游戏起来 → 退出码回显、playtime +1；运行中可取消；两套主题都能正常渲染；GUI 开着时 CLI 能写，两边同时写会排队；叉号进托盘、托盘能退出；**再开一次 GUI 会把已有窗口叫到前面而不是报错** |
| **G2** | 版本页 + 实例设置页 | 从 921 个版本里建实例；改内存/Java/分辨率后 `mc_launcher.toml` 正确落盘 |
| **G3** | 模组页（账号页已提前落地为「用户中心」） | 拖入 jar 出现在表里、开关生效；~~设备码登录成功并出现在卡片上~~ ✅ `pages/accounts.rs` |
| **G4** | 设置页（含主题切换）+ 日志抽屉 + 打包冒烟 | 改源/并发生效；日志实时滚动；Release 构建三平台 `cargo check` 通过 |

G0、G1 已完成（2026-11-19）。动 core 的地方只有两处：G0（进度/取消/进程句柄/Java 自动下载）和 G1（新增 `core::lock` 数据锁 + `Config.theme` + `Paths` 的四个新路径）；其余全是新代码（`src/gui/` + `src/bin/mc-launcher-gui.rs`），共 2,866 行。

**G1 落地时和原计划不一样的地方**（都是实测倒逼的，后续改代码以这里为准）：

1. **eframe/egui 0.37 是一次大改版**：`App` 没有 `update`，改成 `fn ui(&mut self, ui, frame)`；`SidePanel`/`TopBottomPanel` 统一成 `egui::Panel::{left,right,bottom}` + `.exact_size()`；`ctx.style_mut` → `ctx.all_styles_mut`、`ctx.screen_rect()` → `ctx.content_rect()`。写 0.33 时代的示例代码会全部编译不过。
2. **窄屏侧栏**：内容宽度 < 1000 时侧栏从 200 收到 64（只剩图标）；底部状态栏跨满整行，任务指示照常显示完整文字。
3. **取消要区分"取消"和"失败"**：下载取消的错误文本是 `download cancelled`，游戏取消是 `GameProcess::kill`；两处都靠同一个 `Cancel` token 判定，任务落 `Cancelled` 而不是 `Failed`。
4. **任务完成要刷新列表**：`wait_for_exit` 记完 playtime 直接 `refresh_instances`，否则卡片要等下一次手动刷新才更新"玩过多久"。
5. **运行中的任务也显示「日志」**：游戏起来后进度条已经没意义，副标题改成"运行中"，行内提供日志入口。
6. **托盘在无 SNI host 时静默降级**：`tray::spawn` 返回 `None`，叉号恢复成直接退出。
7. **字体**：实际用 GB2312 6763 字 + ASCII 的子集（`assets/fonts/NotoSansSC-Regular-subset.otf`，3.0MB），比"常用 3500 字"覆盖更全；`⚙` 这类 GB2312 外符号不要用（渲染成方块），图标一律用 `▦`/`▤` 这种码位。

---

## 十二、风险与对策

| 风险 | 对策 |
|---|---|
| niri/Wayland + NVIDIA 下 glow 起不来或掉帧 | `glow` / `wgpu` 只差一个 feature，出问题当天就能切；先各跑一次 `cargo run` 冒烟 |
| 沙箱内无 GPU 设备节点（PLAN 已知坑 12） | GUI 冒烟测试必须用全权限；日常 `cargo check` 不需要 GPU |
| 下载时重绘风暴拖慢 UI | 事件按 16ms 合并；字节事件只累加不逐条入队，UI 每帧取一次聚合值 |
| 大 mods 目录扫描卡顿 | `spawn_blocking` + 扫描中显示骨架屏；不要在主线程读 zip |
| 921 行版本列表卡顿 | `show_rows` 固定行高虚拟化，绝不 `for` 全部版本 |
| 中文字体体积 | 子集化；只嵌 Regular 一个字重，粗体用 egui 的组合器模拟 |
| 实例名含中文/空格 | 路径全程 `PathBuf`；显示用原名，日志里 `display()` |
| 数据目录放在 NFS/网络盘上，`flock` 不可靠 | 文档里写明"数据目录必须是本地文件系统"；锁内容为空告警见 3.4 判定表最后一行 |
| 二次启动连不上 socket（旧进程崩溃留了 sock） | 连接失败即视为残留：删 socket、重试拿锁，拿到就全新启动，绝不卡在"已在运行" |
| 托盘不可见（niri 不挂 bar） | 启动探测 SNI host，失败则叉号直接退出，并在设置页显示"当前环境无托盘"；不把可用性押在托盘上 |
| CLI 与 GUI 同时写导致损坏 | core 的 `DataLock` 兜底：写操作排队（最多 120 秒），等待文案带对方 pid 与用途 |
| 游戏退出后 playtime 没记上 | GUI 在 `GameExited` 事件里调 `instance::record_launch`（CLI 已有同样逻辑，见 [cli/launch.rs:145](../src/cli/launch.rs#L145)） |

---

## 十三、i18n

- GUI 新增约 90–110 个键（页面标题、按钮、字段名、状态、错误提示），`zh-CN` / `en-US` 两份同步加。
- 现有 122 键里的 `cli-*` 可复用一部分（如 `launch-exited`），但**页面文案单独命名**（`gui-home-*`、`gui-mods-*`），避免 CLI 改文案时误伤界面。
- 加载器/侧别/等级这类标签已经有 `render.rs` 的 `loader_label` / `level_label`，把它们从 `cli` 挪到 `core` 或共用的 `labels` 模块，GUI 直接调用（`render.rs` 只管表格排版）。

---

## 十四、与 CLI 的关系

- GUI 落地后 CLI 保留：调参、脚本、排障都比点界面快。
- 两个入口共享 core；**GUI 里不许写业务逻辑**，凡是「计算/IO/网络」都回 core 加函数。
- `cli/render.rs` 只服务 CLI，GUI 不引用它（只复用标签映射）。
- **启动路径的唯一性是 GUI 侧约束**：CLI 保留 `launch --version <id>` 的裸版本启动（调试、临时试版本都用得上），但 GUI **只提供实例启动**——`Command` 里没有裸版本启动这条命令，界面也不给这个入口。

---

## 十五、当前实现截图（2026-11-19，G1）

| 图 | 内容 |
|---|---|
| ![实例主页](screenshots/home.png) | 实例主页：三列卡片（宽 < 1000 时两列、更窄一列），每张卡最多 6 个字段，主操作「开始」是唯一 accent 按钮 |
| ![日志抽屉](screenshots/logs.png) | 日志抽屉：log4j XML 拍平成「级别 + 线程 + 消息」，ERROR 红、WARN 琥珀，长消息横向滚动不折行 |
| ![新建实例](screenshots/new-instance.png) | 新建实例的单屏 modal：名字 → MC 版本 → 加载器 → 加载器版本，四行一个视图 |
| ![设置](screenshots/settings.png) | 设置页：主题三选（跟随系统/浅色/深色）、全局内存、数据目录 |
| ![深色主页](screenshots/home-dark.png) | 同一页面的深色主题：底色三档分层（bg → panel → elevated），accent 只有一处 |

截图是实机（niri + Wayland + NVIDIA，glow 后端）抓的，字体是内嵌的 GB2312 子集。

---

## 十六、继承语义（全局 vs 实例）——定稿

这是本项目最容易反复的一处，写死规则，以后不要再改：

1. **全局设置 = 所有实例的默认值**。在设置页改任何一项（Java 版本、分配内存、前置命令、JVM 启动选项、游戏参数、显示），所有「跟随全局」的实例下一次读取时立刻生效，不需要重启、不需要逐个实例改。
2. **实例设置每一行最左边是一个气泡**：
   - `跟随全局`：这一行没有任何实例自己的值，实时读全局的当前值——全局改了，这里跟着变。气泡右侧用灰字显示"现在用的全局值是多少"。
   - `自定义`：这一行不再跟随全局，用实例自己的值；之后全局怎么改都不影响它。
3. **「自动」不是「跟随全局」**：`自动` 是一个分配策略（按物理内存 + 是否有加载器现算），可以出现在全局那一行里，也可以出现在实例「自定义」里（此时按这个实例自己的加载器情况算）。两者含义相同、算法相同，区别只是"谁的"。
4. **持久化对得上语义**：实例字段为 `None` = 跟随全局；实例写了值 = 自定义。内存多一个 `memory_auto = true` 表示"实例自定义 + 使用自动策略"；`memory_mb = 0` 仍然表示"不指定分配"。
5. **UI 一致性**：所有可继承行都是「气泡 + 固定宽度的标签列 + 控件」，气泡宽度固定 76px，切换时右侧控件不会左右跳动。
