# mc_launcher 规划（完全体）

> 这是 2025-11 初的早期设计稿，用于记录目标、技术选型与已知坑；**当前实现状态与逐文件清单以 `docs/项目地图.md` 为准**（文档里「crates/ 三目录」等架构描述已与现在的单 crate + `src/core`、`src/gui`、`src/cli` 不一致）。保留本文是因为「为什么这样选」「网络与镜像实测」「已知坑」三节仍有参考价值。

自用的 Minecraft 启动器（Rust）。**目标：功能闭环的完全体**——第三方启动器（PCL2 / HMCL）能干的事基本都能干，
而不是「能启动原版就行」。区别只在于取舍哪些外部依赖需要自己的 key / 账号。

## 一、功能矩阵

| #  | 模块     | 范围                                                                                                                 | 外部依赖                                              | 备注                                    |
|----|----------|----------------------------------------------------------------------------------------------------------------------|-------------------------------------------------------|-----------------------------------------|
| 1  | 版本管理 | 原版全部 921 个版本（103 release / 757 snapshot / 35 old_alpha / 26 old_beta），自动缓存清单                         | piston-meta                                           | 老版本走 legacy 启动路径                |
| 2  | 实例系统 | 多实例、独立 gameDir、版本/加载器/Java/内存/参数独立配置、复制、删除、导入导出 .zip                                  | 无                                                    | 实例目录即存档隔离                      |
| 3  | 加载器   | Fabric、Quilt、NeoForge、Forge（含 legacy 1.6-1.12）、OptiFine（外部 jar 注入）                                      | fabric/quilt meta、neoforge/forge maven、optifine.net | NeoForge maven 被 DNS 污染，需镜像      |
| 4  | 整合包   | CurseForge .zip、Modrinth .mrpack 导入；解析 manifest，批量下载模组/资源，处理 overrides                             | CF 需 API key、Modrinth 公开                          | mrpack 是 zip+json，标准格式            |
| 5  | 模组管理 | 搜索、安装、更新、依赖解析、启用/禁用、删除；Modrinth 优先，CurseForge 需 key                                        | Modrinth / CF API                                     | 版本匹配按 game_version + loader        |
| 6  | 账号     | 微软正版（device code + PKCE，XBL→XSTS→MC services）、离线账号、多账号、token 刷新、头像                             | 需 Azure 应用 client_id                               | 自用可注册一个免费 Azure app            |
| 7  | 下载     | 并发 8、sha1/size 校验、断点续传、失败重试、多源（官方 / BMCLAPI / 自定义）、速度与剩余时间                          | BMCLAPI 镜像                                          | 485MB 资源必须能显示进度                |
| 8  | Java     | 探测系统 JDK、自动下载 Mojang runtime（java-runtime-alpha/beta/gamma/delta/epsilon）、按 majorVersion 匹配、手动指定 | Mojang runtime manifest                               | 26.x 要 Java 25，legacy 要 8            |
| 9  | 启动     | JVM/游戏参数、内存、分辨率、全屏、直连服务器、进程监控、退出码、崩溃日志高亮                                         | 无                                                    | 核心逻辑必须先跑通                      |
| 10 | 服务器   | 服务器列表、ping 状态（SLP 协议）、一键启动加入                                                                      | 无                                                    | SLP 协议简单，可借 `rust/mc` 的协议思路 |
| 11 | 界面     | 主页（实例卡片）/ 版本下载 / 实例设置 / 模组 / 账号 / 设置 / 日志 六个页面                                           | egui                                                  | 中文界面                                |
| 12 | 维护     | 启动器自更新（可选）、日志归档、配置迁移                                                                             | GitHub Releases                                       | 最后做                                  |

明确不做：皮肤站/披风上传、内置基岩版、联机大厅、直播/录像。

## 二、技术选型

| 事项     | 选择                                                     | 理由                            |
|----------|----------------------------------------------------------|---------------------------------|
| 语言     | Rust 2024（rustc 1.98.1）                                | 本机已装                        |
| 异步     | tokio（多线程 runtime）                                  | 并发下载/登录/进程 IO           |
| HTTP     | reqwest + rustls，带连接池与重试中间件（自写小封装）     | 免 OpenSSL；可注入镜像 base url |
| JSON     | serde / serde_json                                       | 清单全是嵌套结构                |
| 压缩     | zip（整合包、runtime）、flate2（部分资源）               | mrpack/zip 标准                 |
| 校验     | sha1、sha2、md5（离线 UUID）                             | Mojang 资源全给 sha1            |
| GUI      | eframe/egui + egui_extras                                | 即时模式，无 web 胶水           |
| 日志     | tracing + tracing-subscriber（滚动文件 + 内存缓冲给 UI） | 启动与下载问题要能回溯          |
| 存储     | toml（配置）+ 纯文件（实例/账号，0600 权限）             | 不上数据库，自用够              |
| 并发控制 | tokio Semaphore + 简单任务表                             | 进度聚合到 UI                   |

存储布局（下表以 Linux 为例，三平台差异见「三、跨平台约定」）：

```
~/.config/mc_launcher/
├─ config.toml          # 全局：镜像源、并发、默认 Java、主题
└─ accounts.toml        # 账号与 token（0600）
~/.local/share/mc_launcher/
├─ meta/                # version_manifest_v2 缓存
├─ versions/<id>/       # version json + client.jar + <id>.json(加载器 profile)
├─ libraries/           # maven 目录结构
├─ assets/{indexes,objects}
├─ runtimes/<component>/<arch>/
├─ instances/<name>/    # gameDir：mods/ saves/ config/ options.txt mc_launcher.toml
└─ logs/
```

## 三、跨平台约定（Linux / Windows / macOS）

目标：同一份代码三平台各自出包，本机（Arch + niri）做 Linux 验收，Windows/macOS 靠交叉 check 或 CI 出包。

- **目录**（用 `directories` crate 的 ProjectDirs，不手写路径）：
  - Linux: `~/.config/mc_launcher` + `~/.local/share/mc_launcher`
  - Windows: `%APPDATA%\mc_launcher` + `%LOCALAPPDATA%\mc_launcher`
  - macOS: `~/Library/Application Support/mc_launcher`
- **路径**：统一 `PathBuf`，禁止字符串拼接；classpath 分隔符 `:` / `;` 由平台决定；Windows 260 字符限制 → 实例名限制长度、资源目录用短哈希分片。
- **进程**：可执行名 `java` / `java.exe`；Windows 下 spawn 加 `CREATE_NO_WINDOW`（`std::os::windows::process::CommandExt`）避免弹黑框，并设置 `JAVA_TOOL_OPTIONS` 剥离避免污染；退出/杀进程用 `Child::kill` 统一语义。
- **rules 求值**：os 名固定 `windows` / `osx` / `linux`（macOS 就是 `osx`），arch `x86` / `x86_64` / `arm64`（`aarch64`）。
- **natives**：共用 `${natives_directory}/java` 等子目录，按 OS 决定解压/选用 `.dll` / `.dylib` / `.so`。
- **Java 探测**：`JAVA_HOME` → `PATH` → 平台常见目录（Linux `/usr/lib/jvm/*`、Windows `C:\Program Files\Java\*`、macOS `/Library/Java/JavaVirtualMachines/*/Contents/Home`），每个候选跑一次 `-XshowSettings:properties -version` 确认 majorVersion + 架构。
- **打包**：Linux 裸二进制/AppImage、Windows zip（后续 MSI）、macOS .app；图标与版本资源走 `build.rs`。
- **构建矩阵**：本机缺 mingw-w64 与 windows target（`rustup target list` 只有 linux-gnu），需要时
  `pacman -S mingw-w64-gcc && rustup target add x86_64-pc-windows-gnu` 做 `cargo check --target`；
  真正出 Windows/macOS 包建议走 GitHub Actions（windows-latest / macos-latest）。
- **验收**：M1 起每阶段 `cargo check --target` 三平台编译通过；功能只在 Linux + Windows 实机各跑一次。

## 四、架构（cargo workspace）

```
crates/
├─ core/              # 无 UI 依赖，可单测
│  ├─ meta/           # version_manifest、version json 模型、rules 求值
│  ├─ download/       # 任务表、并发、校验、重试、进度事件、镜像源抽象
│  ├─ assets/         # asset index → objects
│  ├─ java/           # 系统 JDK 探测、runtime 组件下载、majorVersion 匹配
│  ├─ launch/         # 参数拼装、变量替换、spawn、日志流、崩溃分析
│  ├─ instance/       # 实例 CRUD、导入导出、gameDir 初始化
│  ├─ loader/         # fabric / quilt / neoforge / forge / optifine
│  ├─ modpack/        # mrpack / curseforge zip 导入
│  ├─ mods/           # 模组元数据、启用禁用、Modrinth/CF 客户端
│  ├─ auth/           # offline / microsoft
│  └─ server/         # SLP ping、服务器列表
├─ cli/               # 命令式入口（先于 GUI 验证核心）
└─ gui/               # eframe 六个页面
```

## 五、里程碑（每个阶段结束都能跑）

- **M0 骨架**：workspace、配置读写（按平台目录）、OS/arch 抽象层、版本清单拉取与缓存、镜像源开关、日志基建。
- **M1 原版启动**：version json 解析 → 依赖/资源下载（并发+校验）→ 参数拼装 → spawn；`cli launch` 进主菜单。**这是地基，必须先过。**
- **M2 实例 + Java**：实例 CRUD、Java 自动匹配与 runtime 下载、内存/参数/分辨率配置。
- **M3 GUI 外壳**：egui 主页/版本/设置/日志页，接 M1/M2 的能力，双击实例启动。
- **M4 加载器**：Fabric/Quilt 的 meta profile 叠加；NeoForge/Forge 安装器（优先复用官方 installer 的 `--installClient`，再考虑自实现 processors）；OptiFine jar 注入。
- **M5 正版登录**：Azure 应用注册 → device code → XBL/XSTS → MC services；多账号、token 刷新、头像。
- **M6 模组与整合包**：Modrinth 客户端、mrpack/CF zip 导入、模组启用禁用、依赖安装。
- **M7 服务器页 + 收尾**：SLP ping、一键加入、自更新、日志归档；三平台打包（Linux 二进制 / Windows zip / macOS .app）。

## 六、网络与镜像（本机实测，重要）

| 端点                                    | 实测                                                                              | 结论                         |
|-----------------------------------------|-----------------------------------------------------------------------------------|------------------------------|
| piston-meta.mojang.com                  | 200                                                                               | 可用，主源                   |
| launchermeta.mojang.com（runtime 清单） | 200                                                                               | 可用                         |
| libraries.minecraft.net / resources     | 200                                                                               | 可用                         |
| meta.fabricmc.net / meta.quiltmc.org    | 200                                                                               | 可用                         |
| maven.neoforged.net                     | **000（DNS 被污染，解析到 31.13.95.38；无 IPv6 路由）**                           | **必须走镜像**               |
| files.minecraftforge.net                | 200                                                                               | 可用                         |
| bmclapi2.bangbang93.com                 | 200（manifest 278KB、maven 镜像、fabric-meta、optifine 列表、version json 均 OK） | 镜像源主力                   |
| api.modrinth.com                        | 200                                                                               | 可用（限速约 300 req/min）   |
| api.curseforge.com                      | 403                                                                               | 需要 API key                 |
| meta.liteloader.com                     | 000（项目已死）                                                                   | 不做 LiteLoader              |
| optifine.net/adloadx                    | 200                                                                               | 无 API，需按下载页参数取 jar |

**镜像层设计**：`download::Source` trait，实现 `Official` / `Bmclapi` / `Custom{base}` 三种；URL 映射表集中在一处
（version/asset/library/runtime/fabric-meta/neoforge-maven）。默认策略：可用性探测后自动选，失败自动切备用源。
注意 BMCLAPI 的 manifest 是 302 跳转，需跟随后取，且 maven 路径与官方一一对应（已验证 `libraries/...`、`maven/net/neoforged/...`）。

## 七、已知坑（按优先级）

1. **rules 求值**：`os.name/arch/version` + `features`（is_demo_user、has_custom_resolution、quickPlay*）；无 `rules` = allow，有则按顺序 allow/disallow 覆盖。
2. **参数 token 化**：`-cp` 与 `${classpath}` 是两个 token；classpath 分隔符 Linux `:` / Windows `;`；老版本 ClassPath 里 native 也要拼。
3. **legacy 与现代表述不同**：≤1.12.2 用 `minecraftArguments` 字符串 + `natives` classifiers（要解压 so/dll，排除 META-INF）；1.13+ 用 `arguments`。两套路径都要实现。
4. **Java 版本错配**：26.3 → Java 25；1.20.5–1.21.x → 21；1.17–1.20.4 → 17；1.16 及更老 → 8。系统里只有 21/25，老版本必须能自动下 runtime。
5. **现代版本无 natives classifiers**（26.3 为 0 个），LWJGL 走 jar 内提取；但 `-Djava.library.path=${natives_directory}/java`、`-Djna.tmpdir`、`-Dorg.lwjgl.system.SharedLibraryExtractPath`、`-Dio.netty.native.workdir` 的目录必须预先建好。
6. **资产体积**：26.3 索引 597KB / 全量 ~485MB，数千小文件；必须并发 + 校验 + 进度，否则首启体验极差。
7. **无 IPv6、DNS 污染环境**：NeoForge/部分 maven 必须镜像；下载器要能按 URL 前缀重写而不是全局代理。
8. **Forge/NeoForge installer**：含 processors（重映射、打补丁），输出藏在 installer 日志里；失败要原样回显用户。
9. **正版 token**：约 24h 有效期，必须 refresh；缺 xuid 会被部分服务器拒绝；device code 流程不能依赖内嵌浏览器。
10. **整合包覆盖文件**：overrides/ 目录要按整合包类型区分（mrpack `overrides/`，CF 为 zip 内顶层 `mods/`、`config/`），且不能覆盖用户存档。
11. **构建环境**：`~/.cargo` 在 workspace-write 下只读（os error 30），拉依赖需 danger-full-access 或先全权限 fetch；`target/` 项目内可写。
12. **Wayland/NVIDIA**：egui 走 wgpu(Vulkan) 需驱动正常；沙箱内无 GPU 设备节点，GUI 冒烟测试需要全权限。

## 八、按默认方案锁定的取舍

1. GUI 用 egui；先 CLI 验证核心逻辑，再套界面（不牺牲功能，只调整顺序）。
2. 加载器顺序按你自己的使用习惯：NeoForge → Fabric → Forge → Quilt → OptiFine。
3. CurseForge 需要 API key：先做 Modrinth 全链路，CF 导入（读 zip 不需要 key）先支持，CF 搜索后置。
4. 正版登录放 M5，需要你去 Azure 注册应用拿 client_id；离线账号从一开始就可用。
5. 下载默认走「自动探测 + 失败回退镜像」，可在设置里手动锁源。
