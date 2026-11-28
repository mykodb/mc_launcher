//! 任务抽屉。

use eframe::egui;

use super::super::GuiApp;
use super::super::app::{progress_color, task_time_text, thin_progress};
use super::super::events::{TaskId, TaskKind, TaskState};
use super::super::tasks::format_size;
use super::super::theme;

pub fn show(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    let full_error_task = app.task_error_expanded;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("任务")
                .size(theme::FONT_TITLE)
                .strong()
                .color(palette.text),
        );
        let active = app.running_tasks();
        if active > 0 {
            ui.label(
                egui::RichText::new(format!("{active} 个进行中"))
                    .size(theme::FONT_SMALL)
                    .color(palette.text_dim),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::text_button(ui, palette, "收起").clicked() {
                app.tasks_open = false;
            }
        });
    });
    ui.add_space(theme::SPACE_3);

    if app.tasks.is_empty() {
        theme::hint(
            ui,
            palette,
            "还没有任务。点实例卡片上的「开始」就会出现在这里。",
        );
        return;
    }

    let mut cancel = None;
    let mut open_log = None;
    // 失败的市场安装可以一键重试（重新打开发安装弹层，记住上次选的版本和依赖）。
    let mut retry_install = None;
    // 正在展开「详情」的任务（一次只展开一个）。
    let mut full_error: Option<TaskId> = full_error_task;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for task in app.tasks.iter().rev() {
                let frame = theme::card(palette).inner_margin(theme::SPACE_3 as i8);
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // 第一行：状态点 + 标题，标题吃满整行（太长了截断，悬停看全名）。
                    ui.horizontal(|ui| {
                        let dot = match task.state {
                            TaskState::Failed => palette.danger,
                            TaskState::Succeeded => palette.ok,
                            TaskState::Cancelled => palette.text_disabled,
                            TaskState::Queued => palette.warn,
                            TaskState::Running => palette.accent,
                        };
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, dot);
                        let full_title = format!("{}  {}", task.kind.label(), task.title);
                        let title_width = ui.available_width();
                        let shown = fit_text(
                            ui,
                            &full_title,
                            egui::FontId::proportional(theme::FONT_BODY),
                            palette.text,
                            title_width,
                        );
                        ui.label(
                            egui::RichText::new(shown)
                                .size(theme::FONT_BODY)
                                .strong()
                                .color(palette.text),
                        )
                        .on_hover_text(full_title);
                    });

                    // 第二行：左边一句状态（运行中 / 阶段/文件数），右边运行时间 + 按钮。
                    let buttons = u8::from(task.is_active()) + u8::from(task.log_file.is_some());
                    let time_text = task_time_text(task);
                    let time_width = ui
                        .painter()
                        .layout_no_wrap(
                            time_text.clone(),
                            egui::FontId::proportional(theme::FONT_SMALL),
                            palette.text_dim,
                        )
                        .size()
                        .x;
                    ui.horizontal(|ui| {
                        let reserved = time_width + 34.0 * f32::from(buttons) + theme::SPACE_2;
                        let subtitle = task.subtitle();
                        let subtitle_width =
                            (ui.available_width() - reserved - theme::SPACE_2).max(48.0);
                        let shown = fit_text(
                            ui,
                            &subtitle,
                            egui::FontId::proportional(theme::FONT_SMALL),
                            palette.text_dim,
                            subtitle_width,
                        );
                        ui.label(
                            egui::RichText::new(shown)
                                .size(theme::FONT_SMALL)
                                .color(palette.text_dim),
                        )
                        .on_hover_text(subtitle);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if task.log_file.is_some()
                                && theme::text_button(ui, palette, "日志").clicked()
                            {
                                open_log = Some(task.id);
                            }
                            if task.is_active() && theme::text_button(ui, palette, "取消").clicked()
                            {
                                cancel = Some(task.id);
                            }
                            ui.label(
                                egui::RichText::new(time_text)
                                    .size(theme::FONT_SMALL)
                                    .color(palette.text_dim),
                            );
                        });
                    });
                    if task.is_active() && task.pid.is_none() && task.total > 0 {
                        ui.add_space(theme::SPACE_1);
                        let width = ui.available_width();
                        thin_progress(
                            ui,
                            palette,
                            task.fraction(),
                            progress_color(palette, task),
                            width,
                        );
                        ui.add_space(theme::SPACE_1);
                        let speed = task.speed();
                        let mut line = format!("{}/{} 项", task.done, task.total);
                        if speed > 1.0 {
                            line.push_str(&format!(" · {}/s", format_size(speed)));
                            if let Some(left) = task.remaining() {
                                line.push_str(&format!(
                                    " · 剩 {}",
                                    super::super::tasks::format_duration(left)
                                ));
                            }
                        }
                        ui.label(
                            egui::RichText::new(line)
                                .size(theme::FONT_SMALL)
                                .color(palette.text_disabled),
                        );
                    }
                    if let Some(error) = &task.error {
                        ui.add_space(theme::SPACE_1);
                        // 原始错误可能是几百字的 reqwest 串（夹着文档链接），
                        // 默认只显示一行，点开看全文，别把任务卡片撑成一面墙。
                        let first_line = error.lines().next().unwrap_or_default();
                        let show_full = full_error.as_ref().is_some_and(|id| *id == task.id);
                        let text = if show_full {
                            error.as_str()
                        } else {
                            first_line
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(text)
                                    .size(theme::FONT_SMALL)
                                    .color(palette.danger),
                            )
                            .truncate(),
                        )
                        .on_hover_text(error);
                        ui.horizontal(|ui| {
                            let label = if show_full { "收起详情" } else { "详情" };
                            if theme::text_button(ui, palette, label).clicked() {
                                full_error = if show_full { None } else { Some(task.id) };
                            }
                            // 市场安装失败可以一键重试（重开弹层并复原上次的版本/依赖）；
                            // 其它任务（启动、导入整合包……）的去处各不相同，不在这里给。
                            let can_retry = task.kind == TaskKind::InstallMods
                                && app
                                    .last_install
                                    .as_ref()
                                    .is_some_and(|retry| retry.task == task.id);
                            if can_retry && theme::text_button(ui, palette, "重试").clicked() {
                                retry_install = Some(task.id);
                            }
                        });
                    }
                });
                ui.add_space(theme::SPACE_2);
            }
        });

    if let Some(id) = cancel {
        app.cancel(id);
    }
    if full_error != full_error_task {
        app.task_error_expanded = full_error;
    }
    if retry_install.is_some() {
        app.retry_market_install();
    }
    if let Some(id) = open_log {
        app.log_task = Some(id);
        app.logs_open = true;
        app.log_lines.clear();
        app.log_entries.clear();
        app.log_refreshed = std::time::Instant::now() - std::time::Duration::from_secs(10);
    }
}

/// 按像素宽度裁字，超长补省略号。egui 的 `TextWrapMode::Truncate` 在
/// 横向布局里不会真的收窄，这里自己量；其它面板（安装弹层的依赖卡片）也复用。
pub fn fit_text(
    ui: &egui::Ui,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    max_width: f32,
) -> String {
    let measure = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_owned(), font.clone(), color)
            .size()
            .x
    };
    if measure(text) <= max_width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let ellipsis = "…";
    let mut low = 0usize;
    let mut high = chars.len();
    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>() + ellipsis;
        if measure(&candidate) <= max_width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut out: String = chars[..low].iter().collect();
    out.push_str(ellipsis);
    out
}
