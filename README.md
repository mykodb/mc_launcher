# mc_launcher

Minecraft 启动器，Rust 实现，两套入口：

- `mc-launcher`：命令行（安装/启动/模组检查等）
- `mc-launcher-gui`：egui 图形界面（实例、模组、市场、整合包导入、设置、账号、日志）

## 构建与运行

```bash
cargo build --release --features gui --bin mc-launcher-gui
./target/release/mc-launcher-gui

# 命令行
cargo run --release --bin mc-launcher -- --help
```

只能同时开一个 GUI 实例：再启动一个会把已有窗口叫到前台（`<data>/gui.sock`）。开发时用 `MC_LAUNCHER_HOME` 指到临时目录可避免污染真实配置，`MC_GUI_OPEN_INSTANCE=<实例名>` / `MC_GUI_OPEN_SECTION=mods` 可直接落到某个页面。

## 数据目录

- 配置：`~/.config/mc_launcher/`（`config.toml`、`accounts.toml`）
- 数据：`~/.local/share/mc_launcher/`（实例、版本、库、缓存、日志）
- 实例内的关系缓存：`<instance>/.mc_launcher/`（`cache/relations.json`、`tmp/`）

具体目录、进程与打包约定见 `docs/项目地图.md`；界面规划与整合包流程见 `docs/GUI规划.md`、`docs/整合包规划.md`；本轮审计清单见 `docs/审计报告-2026-11-25.md`。

## 测试

```bash
cargo test --features gui
cargo clippy --all-targets --features gui -- -D warnings
cargo fmt --all -- --check
```

## 许可

MIT，见 `LICENSE`。内嵌的 Noto CJK 字体子集按其 OFL 许可分发，见 `assets/fonts/OFL.txt`。
