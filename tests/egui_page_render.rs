//! 无窗口渲染真实页面：验证界面能在没有窗口、没有后台线程的情况下构造并画一帧。
//!
//! 这是拆分渲染函数的前提——只有能这样造出 `GuiApp`，「点一下按钮发了什么命令」
//! 才能变成断言，而不是靠人眼在窗口里点。
//!
//! 两个要点：
//!
//! - `Harness::new_ui_state` 的 state 就是 `GuiApp`，每帧由 kittest 传回来、跨帧存续。
//!   `GuiApp` 里有 `std::sync::mpsc::Receiver`（不是 `Sync`），不能塞进 egui 的 id map。
//! - `GuiApp` 必须用 **harness 自己的** `egui::Context` 构造，否则 `with_context` 装的
//!   中文字体会落在另一个 context 上，渲染中文直接 panic。

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use mc_launcher::gui::app::{GuiApp, RuntimeDeps};
use mc_launcher::gui::theme::ThemePreference;
use mc_launcher::gui::{self, pages};
use mc_launcher::{Config, Paths};

/// 一个干净的临时数据目录；每个用例各一份，互不干扰。
fn temp_paths(tag: &str) -> Paths {
    let root =
        std::env::temp_dir().join(format!("mc-launcher-uitest-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
    }
}

/// 造一个 harness，state 里装一份用 harness context 构造好的界面。
fn harness_with_app<F>(tag: &str, mut draw: F) -> Harness<'static, Option<GuiApp>>
where
    F: FnMut(&mut GuiApp, &mut eframe::egui::Ui) + 'static,
{
    let mut harness = Harness::new_ui_state(
        move |ui, app: &mut Option<GuiApp>| {
            // 第一帧之前 app 一定已装好；真没装上也别 panic，画个占位。
            let Some(app) = app.as_mut() else { return };
            draw(app, ui);
        },
        None,
    );
    // 用 harness 真正在用的 context 构造界面：字体、主题都落在同一个 context 上。
    let ctx = harness.ctx.clone();
    let (deps, _commands, _events) = RuntimeDeps::headless();
    // `_commands` 随手丢掉：没有 worker 读它，`bridge.send` 静默失败，
    // 正好模拟「后台不存在」——本文件只验渲染，不验命令。
    let app = GuiApp::with_context(
        ctx,
        temp_paths(tag),
        Config::default(),
        ThemePreference::Dark,
        deps,
    );
    *harness.state_mut() = Some(app);
    harness
}

/// 能构造出整份界面状态，并在无窗口环境里画一帧不崩。
#[test]
fn builds_and_renders_one_frame() {
    let mut harness = harness_with_app("frame", |app, ui| {
        gui::theme::secondary_button(ui, app.palette, "已构造");
    });
    harness.run();
    assert!(harness.query_by_label("已构造").is_some());
}

/// 首页能在无窗口环境里画出来（没有实例时不崩、并且画出了带语义标签的控件）。
#[test]
fn home_page_renders() {
    let mut harness = harness_with_app("home", |app, ui| {
        pages::home::show(app, ui);
    });
    harness.run();

    let labels: Vec<String> = harness
        .root()
        .children_recursive()
        .filter_map(|n| n.accesskit_node().label())
        .collect();
    assert!(!labels.is_empty(), "首页应当画出至少一个带语义标签的控件");
}

/// 跨帧存续：第二帧仍用同一份状态（模拟真实运行时的 App::update 循环）。
#[test]
fn state_survives_frames() {
    let mut harness = harness_with_app("frames", |app, ui| {
        let title = format!("帧 {}", app.next_task);
        app.next_task += 1;
        ui.label(title);
    });
    harness.run();
    assert!(harness.query_by_label("帧 1").is_some());
    harness.run();
    assert!(
        harness.query_by_label("帧 2").is_some(),
        "状态应当跨帧保留（next_task 递增）"
    );
}
