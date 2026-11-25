//! 图形界面：桌面端的主窗口、托盘、单实例、任务与页面。
//!
//! 这一层只做「看得见的东西」：所有真正的活（下载、启动、读实例）都通过
//! `core::progress::Reporter` 和 `bridge.rs` 里的后台线程完成。
//! 界面不直接碰网络，也不直接跑子进程。

pub mod app;
pub mod bridge;
pub mod components;
pub mod events;
pub mod logfmt;
pub mod modscan;
pub mod pages;
pub mod single_instance;
pub mod tasks;
pub mod theme;
pub mod tray;

pub use app::{GuiApp, Page};

use anyhow::Result;
use eframe::egui;

use crate::core::logging;
use crate::{Config, Paths};
use single_instance::Start;
use theme::ThemePreference;

/// 界面线程的 `egui::Context`，给托盘线程、单实例监听线程用。
///
/// 这两个线程都在 `eframe` 起来之前创建，只能先存一个全局引用；
/// 拿到窗口之后由 `set_gui_context` 填上。它们发完信号必须立刻
/// `request_repaint()`，否则界面空闲时没有任何帧会去 `try_recv`，
/// 收进托盘后就叫不出来。
static GUI_CONTEXT: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

/// 记录界面上下文（窗口创建后调用一次）。
pub fn set_gui_context(ctx: &egui::Context) {
    let _ = GUI_CONTEXT.set(ctx.clone());
}

/// 后台线程唤醒界面重绘；界面还没起来时什么也不做。
pub fn request_repaint() {
    if let Some(ctx) = GUI_CONTEXT.get() {
        ctx.request_repaint();
    }
}

/// 拉起界面。返回时窗口已关闭。
pub fn run(paths: Paths) -> Result<()> {
    let _log = logging::init(0, Some(&paths))?;
    let config = Config::load(&paths.config_file());
    let preference = ThemePreference::parse(&config.theme);

    let (lock, socket, wake_rx) = match single_instance::claim(&paths)? {
        Start::Woke => return Ok(()),
        Start::Primary {
            _lock,
            listener,
            socket,
        } => {
            let (wake_tx, wake_rx) = std::sync::mpsc::channel();
            single_instance::serve(listener, wake_tx);
            (_lock, socket, wake_rx)
        }
    };

    let viewport = egui::ViewportBuilder::default()
        .with_title("MC 启动器")
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([960.0, 620.0]);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "mc-launcher-gui",
        options,
        Box::new(move |cc| {
            set_gui_context(&cc.egui_ctx);
            let mut app = GuiApp::new(cc, paths, config, preference, socket, lock, wake_rx);
            // 开发时用：直接打开某个实例的详情（`MC_GUI_OPEN_INSTANCE=1.12.2`，可加 `@settings` 落到设置页）。
            match std::env::var("MC_GUI_OPEN_PAGE").as_deref() {
                Ok("accounts") => app.page = crate::gui::app::Page::Accounts,
                Ok("settings") => app.page = crate::gui::app::Page::Settings,
                _ => {}
            }
            if let Ok(target) = std::env::var("MC_GUI_OPEN_INSTANCE") {
                let (name, tab) = match target.split_once('@') {
                    Some((name, "settings")) => (name.to_owned(), 1u8),
                    Some((name, _)) => (name.to_owned(), 0u8),
                    None => (target, 0u8),
                };
                app.open_instance(&name);
                if tab == 1 {
                    app.detail_tab = crate::gui::pages::instance::DetailTab::Settings;
                }
            }
            // 开发时用：直接落到某个内容分类的二级页（`MC_GUI_OPEN_SECTION=mods`）。
            if let Ok(section) = std::env::var("MC_GUI_OPEN_SECTION") {
                use crate::gui::pages::instance::ContentKind;
                let kind = match section.as_str() {
                    "mods" => Some(ContentKind::Mods),
                    "saves" => Some(ContentKind::Saves),
                    "shaderpacks" => Some(ContentKind::Shaderpacks),
                    "resourcepacks" => Some(ContentKind::Resourcepacks),
                    "schematics" => Some(ContentKind::Schematics),
                    _ => None,
                };
                if let Some(kind) = kind {
                    app.open_content(kind);
                }
            }
            // 开发时用：直接摆出「新建实例」弹窗（`MC_GUI_OPEN_NEW=1`）。
            if std::env::var("MC_GUI_OPEN_NEW").is_ok() {
                app.open_new_instance();
            }
            // 开发时用：直接预览一个整合包（`MC_GUI_OPEN_MODPACK=/path/to/pack.mrpack`）。
            if let Ok(path) = std::env::var("MC_GUI_OPEN_MODPACK") {
                app.request_modpack(std::path::PathBuf::from(path));
            }
            // 开发时用：直接把 Java 版本下拉打开（`MC_GUI_OPEN_JAVA=1`）。
            if std::env::var("MC_GUI_OPEN_JAVA").is_ok() {
                app.java_open = true;
            }
            // 开发时用：直接摆出「添加 Java 路径」弹窗（`MC_GUI_OPEN_JAVA_ADD=1`）。
            if std::env::var("MC_GUI_OPEN_JAVA_ADD").is_ok() {
                app.open_java_add();
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| anyhow::anyhow!("failed to open the window: {err}"))
}
