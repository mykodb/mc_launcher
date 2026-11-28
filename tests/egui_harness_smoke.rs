//! egui 界面能不能自动测——用官方 `egui_kittest` 做的可行性验证。
//!
//! 只验证三件事：无窗口渲染、按辅助功能语义找控件、把点击真的送进去并
//! 观察状态变化。不涉及 `GuiApp`（它要 `eframe::CreationContext`，
//! 见 `docs/代码质量审计-2026-11-29.md` 里关于可测性的说明）。

use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;
use egui_kittest::kittest::Queryable;
use mc_launcher::gui::theme;

/// 无窗口渲染一帧，并按标签把控件找出来。
///
/// 找的是 egui 自己报给 AccessKit 的语义标签，不是靠坐标猜位置——
/// 所以按钮换了位置、换了布局，这个断言依然成立。
#[test]
fn can_render_headless_and_find_a_button() {
    let mut harness = Harness::new_ui(|ui| {
        // 界面里的中文靠应用自带的子集字体；harness 的默认字体没有 CJK，
        // 不装这一步会 panic「No glyph for 安」。
        theme::install_fonts(ui.ctx());
        let palette = theme::LIGHT;
        theme::secondary_button(ui, &palette, "安装").on_hover_text("点这个装模组");
    });
    harness.run();

    let node = harness.get_by_label("安装");
    assert_eq!(node.accesskit_node().label().as_deref(), Some("安装"));
}

/// 把「点击」送进去，看界面状态随之改变。
///
/// 这条是拆渲染函数时最需要的：改完之后「点了有没有反应」可以直接断言，
/// 不用靠人在窗口里手点。
#[test]
fn clicking_updates_state() {
    let mut clicks = 0usize;
    {
        let mut harness = Harness::new_ui(|ui| {
            theme::install_fonts(ui.ctx());
            let palette = theme::LIGHT;
            if theme::secondary_button(ui, &palette, "安装").clicked() {
                clicks += 1;
            }
        });
        harness.run();
        harness.get_by_label("安装").click();
        harness.run();
    }
    assert_eq!(clicks, 1, "点一次应该只触发一次");
}
