# mc_launcher 规划

自用的 Minecraft 启动器（Rust）。目标不是复刻 PCL/HMCL 的规模，而是：
**一条命令/一次点击把我自己的实例（含 NeoForge 模组）可靠地拉起来，且我能看懂它的每一行逻辑。**

## 目标与非目标

目标（按优先级）：
1. 能启动原版（现代格式版本，动态拉取版本清单，不硬编码版本号）
2. 实例管理：一个实例 = 一个游戏目录 + 一份配置（版本、加载器、Java、内存、额外 JVM/游戏参数）
3. 加载器：NeoForge 优先（本机模组工程 graft / JDTE 都是 NeoForge 26.1.2），其次 Fabric
4. 账号：离线账号先跑通；正版（微软 OAuth）后置
5. GUI 外壳（egui）：版本列表 / 实例列表 / 启动按钮 / 实时日志

非目标（明确不做，避免摊子铺大）：
- Forge 老版本、1.12.2 及更早的 legacy 版本（格式完全不同，需要 natives 解压 + `minecraftArguments` 字符串解析）
- 模组搜索/自动更新、整合包导入（后续可加）
- 皮肤、多人服务器列表、内置服务器（`~/Projects/rust/mc` 那套是服务端协议库，暂时用不上）

## 技术选型

| 事项 | 选择 | 理由 |
| --- | --- | --- |
| 语言 | Rust 2024, rustc 1.98 | 本机已装 |
| 异步 | tokio | 并发下载、登录流程 |
| HTTP | reqwest（rustls） | 免系统 OpenSSL 依赖 |
| JSON | serde / serde_json | version json 全是嵌套结构 |
| 错误 | anyhow（边界）+ thiserror（库内） | 自用项目不必过度设计 |
| 校验 | sha1 + hex | Mojang 全部资源给 sha1 与 size |
| GUI | eframe/egui | 即时模式，单进程无 web 胶水；备选 iced / Slint |
| 日志 | tracing + tracing-subscriber | 启动参数、下载、进程输出都要可回溯 |
| 锁文件 | fs2（或 tempfile+rename 原子写） | 防重复启动时写坏 instances 配置 |

存储布局（XDG）：

```
~/.config/mc_launcher/config.toml        # 全局配置：默认实例、Java 候选路径、并发数
~/.local/share/mc_launcher/
├─ meta/                                # version_manifest_v2.json 缓存（TTL 1h）
├─ versions/<id>/                       # 版本 json + client.jar
├─ libraries/                           # 依赖库（按 maven 路径），下载后写 .sha1 标记
├─ assets/indexes/<id>.json             # 资源索引
├─ assets/objects/xx/<hash>             # 资源对象
├─ runtimes/<component>/                # Mojang JBR 运行时（java-runtime-epsilon 等）
└─ instances/<name>/                    # 游戏目录（= gameDir），mods/ 在这里
```

## 架构

cargo workspace，core 与前端分离，方便 CLI 先跑通再套 GUI：

```
crates/
├─ core/        # 无 UI 依赖，全部可单测
│  ├─ meta      # 版本清单、version json 模型（rules/arguments/downloads/logging/javaVersion）
│  ├─ download  # 并发下载 + sha1/size 校验 + 重试 + 进度回调
│  ├─ assets     # asset index → objects
│  ├─ java       # 系统 JDK 探测、majorVersion 匹配、Mojang runtime 下载(zip + 权限)
│  ├─ launch     # rules 求值、${} 变量替换、参数拼装、spawn + 日志流
│  ├─ instance    # 实例 CRUD、gameDir 布局
│  ├─ auth       # offline(uuid v3) / microsoft(device code + PKCE + XboxLive/XSTS)
│  └─ loader     # fabric(meta API) / neoforge(官方 installer)
├─ cli/         # `mc_launcher <install|list|launch|login>`，M1 的验收界面
└─ gui/         # eframe 外壳，M2 之后
```

## 里程碑与验收

**M0 骨架（半天）**
- workspace 拆分、config 读写、`mc_launcher list` 拉取并缓存 version_manifest_v2、打印可用版本
- 验收：`mc_launcher list --type release | head` 出最近 5 个 release；断网时读缓存

**M1 原版可启动（核心，最有价值）**
- 解析 version json（`arguments.jvm/game` + rules + features）、拼 classpath、变量替换
- 下载 client.jar + libraries + assets（并发 8、sha1 校验、已存在跳过、失败重试 3 次）
- 提交 `-Djava.library.path`/`-Djna.tmpdir` 等 natives 临时目录（现代版本不再需要解压 natives，但目录要建）
- spawn java，stdout/stderr 转发，进程退出码回传；日志落 `~/.local/share/mc_launcher/logs/<instance>.log`
- 验收：`mc_launcher launch --version 26.3 --offline --name Steve` 进入主菜单并能开单人世界

**M2 实例 + 图形界面**
- 实例配置（版本、Java、内存上下限、分辨率、额外 JVM/游戏参数）、实例隔离的游戏目录
- `mods/` 目录管理（复制/启用禁用 mods.txt 之类先不做，只暴露路径）
- egui：版本列表 + 实例列表 + 设置 + 启动 + 日志面板
- 验收：GUI 里双击实例起来；改内存上限后 `-Xmx` 生效

**M3 加载器**
- Fabric：`meta.fabricmc.net/v2/versions/loader/<game>/<loader>/profile/json` 直接拿 profile 叠加
- NeoForge：下载官方 installer jar，`java -jar installer.jar --installClient <gameDir>` 在实例目录里生成 version profile，再按普通版本启动（省下自实现 processors；后续若嫌重再换自实现）
- 验收：GUI 里新建 NeoForge 26.1.2 实例，装一次 graft 的 jar 能进游戏

**M4 正版登录**
- 设备码流（`https://login.microsoftonline.com/consumer/oauth2/v2.0/devicecode`）→ 轮询 token →
  XBL(`user.auth.xboxlive.com`) → XSTS(`xsts.auth.xboxlive.com`) → `api.minecraftservices.com/authentication/login_with_xbox`
  → `/minecraft/profile`
- 需要自己在 Azure 注册一个应用拿 client_id（免费，个人用途可行）；token 与 refresh_token 存
  `~/.config/mc_launcher/accounts.toml`（0600）
- 验收：正版账号启动后能进正版验证服务器；token 过期自动 refresh

## 已知坑（写在这里省得以后重踩）

1. **rules 求值**：`os.name`/`os.arch`/`os.version` 与 `features`（is_demo_user、has_custom_resolution、quickPlay*）都要判；无 `rules` 视为允许，有 rules 则按 `action: allow/disallow` 顺序覆盖。
2. **参数拼接**：`"${classpath}"` 与 `-cp` 是两个独立 token；classpath 分隔符 Linux `:`、Windows `;`。
3. **变量表**：至少 auth_player_name / version_name / game_directory / assets_root / assets_index_name / auth_uuid / auth_access_token / clientid / auth_xuid / version_type / natives_directory / launcher_name / launcher_version / classpath。
4. **版本格式差异**：1.13+ 用 `arguments`；≤1.12.2 用 `minecraftArguments` 字符串 + `natives` classifiers（需要解压 so/dll）。M1 只支持前者，遇到旧版本明确报错而不是崩。
5. **Java 版本**：`javaVersion.majorVersion` 决定 JDK（26.3 需要 **25**；本机有 java-21 与 java-25）。Mojang 的 runtime 清单
   `launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json` 可查 `java-runtime-epsilon`，下载后要 `chmod +x` 二进制。
6. **资产体积**：26.3 的 asset index 全量约 **485MB**（597KB 索引 / 数千对象）。必须并发 + 断点续传 + 显示进度；首次下载慢是正常现象。
7. **24.x/26.x 已无 natives classifiers**（26.3 里 0 个），LWJGL 原生库走 jar 内提取；`-Djava.library.path=${natives_directory}/java`、`-Djna.tmpdir`、`-Dorg.lwjgl.system.SharedLibraryExtractPath`、`-Dio.netty.native.workdir` 仍由 jvm args 指定，目录需预先创建。
8. **NeoForge installer** 会跑 processors（重映射/打补丁），耗时且依赖网络；失败信息藏在它的输出里，必须把 installer 的 stdout 原样回显。
9. **正版 token**：有效期约 24h，必须实现 refresh；缺 xuid 会导致部分服务器踢人。
10. **构建环境**：workspace-write 沙箱下 `cargo fetch/build` 因 `~/.cargo` 只读会失败（os error 30），需要 danger-full-access 或先全权限 fetch 一次；`target/` 在项目内可正常写。

## 待拍板

| # | 决策 | 建议默认 |
| --- | --- | --- |
| 1 | GUI 框架 | egui（最快，无 web 栈） |
| 2 | 先 CLI 后 GUI？ | 是，M1 用 CLI 验收启动逻辑 |
| 3 | 账号优先级 | 离线先行，正版登录放 M4 |
| 4 | 加载器顺序 | NeoForge > Fabric > Forge（Forge 不做） |
| 5 | 支持版本范围 | 仅现代格式（1.13+，含 26.x），legacy 报错 |
| 6 | Java 来源 | 优先系统 JDK 匹配 majorVersion，缺了再下 Mojang runtime |
