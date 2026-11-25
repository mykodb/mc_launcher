//! 用户中心：已保存的账号卡片 + 设备码登录弹窗。

use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

use super::super::GuiApp;
use super::super::theme;
use crate::gui::events::AccountRow;

const CARD_MIN_WIDTH: f32 = 300.0;
const CARD_HEIGHT: f32 = 172.0;
const GRID_GAP: f32 = 16.0;
const AVATAR: f32 = 44.0;

pub fn show(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("用户中心")
                .size(theme::FONT_HEADING)
                .strong()
                .color(palette.text),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::primary_button(ui, palette, "添加账号").clicked() {
                app.open_login();
            }
            ui.add_space(theme::SPACE_2);
            if theme::secondary_button(ui, palette, "刷新").clicked() {
                app.reload_accounts();
            }
        });
    });
    ui.add_space(theme::SPACE_5);

    // 卡片里要调 `&mut app`，先把行数据抄一份，免得同时借用。
    let rows = app.accounts.clone();
    if rows.is_empty() {
        empty_state(app, ui);
    } else {
        let columns = column_count(ui.available_width());
        let card_width = ((ui.available_width() - GRID_GAP * (columns - 1) as f32)
            / columns as f32)
            .max(CARD_MIN_WIDTH);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut row = 0usize;
                while row * columns < rows.len() {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GRID_GAP;
                        for column in 0..columns {
                            let index = row * columns + column;
                            if index >= rows.len() {
                                break;
                            }
                            card(app, ui, &rows[index], card_width);
                        }
                    });
                    ui.add_space(GRID_GAP);
                    row += 1;
                }
            });
    }

    login_modal(app, ui.ctx());
    confirm_remove_modal(app, ui.ctx());
}

fn column_count(width: f32) -> usize {
    if width < 660.0 {
        1
    } else if width < 1000.0 {
        2
    } else {
        3
    }
}

fn empty_state(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    ui.vertical_centered(|ui| {
        ui.add_space(theme::SPACE_5 * 3.0);
        ui.label(
            egui::RichText::new("还没有账号")
                .size(theme::FONT_TITLE)
                .color(palette.text),
        );
        ui.add_space(theme::SPACE_2);
        ui.label(
            egui::RichText::new("添加一个微软账号，启动器会自动带上正版登录；")
                .size(theme::FONT_BODY)
                .color(palette.text_dim),
        );
        ui.label(
            egui::RichText::new("不加也能玩，只是走离线模式。")
                .size(theme::FONT_BODY)
                .color(palette.text_dim),
        );
        ui.add_space(theme::SPACE_4);
        if theme::primary_button(ui, palette, "添加账号").clicked() {
            app.open_login();
        }
    });
}

fn card(app: &mut GuiApp, ui: &mut egui::Ui, row: &AccountRow, width: f32) {
    let palette = app.palette;
    let frame = theme::card(palette);
    let inner_width = width - theme::SPACE_4 * 2.0;
    let mut action: Option<Action> = None;

    let response = frame.show(ui, |ui| {
        ui.set_width(inner_width);
        ui.allocate_ui_with_layout(
            egui::vec2(inner_width, CARD_HEIGHT),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_min_height(CARD_HEIGHT);
                ui.horizontal(|ui| {
                    avatar(ui, palette, row);
                    ui.add_space(theme::SPACE_3);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(&row.name)
                                    .size(theme::FONT_TITLE)
                                    .strong()
                                    .color(palette.text),
                            );
                            if row.default {
                                ui.label(
                                    egui::RichText::new("● 当前")
                                        .size(theme::FONT_SMALL)
                                        .color(palette.accent),
                                );
                            }
                        });
                        ui.label(
                            egui::RichText::new(format!(
                                "{} · {}",
                                row.short_uuid(),
                                row.type_label()
                            ))
                            .size(theme::FONT_SMALL)
                            .color(palette.text_dim),
                        );
                    });
                });
                ui.add_space(theme::SPACE_3);
                token_line(ui, palette, row);
                ui.add_space(theme::SPACE_3);
                ui.horizontal(|ui| {
                    if !row.default && theme::text_button(ui, palette, "设为当前").clicked() {
                        action = Some(Action::SetDefault);
                    }
                    if row.has_refresh_token
                        && theme::text_button(ui, palette, "刷新登录").clicked()
                    {
                        action = Some(Action::Refresh);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::text_button(ui, palette, "移除").clicked() {
                            action = Some(Action::Remove);
                        }
                    });
                });
            },
        );
    });

    // 当前账号：卡片左缘一道 2px 竖条。
    if row.default {
        let rect = response.response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.left(), rect.top() + theme::RADIUS_CARD as f32),
                egui::vec2(
                    2.0,
                    (rect.height() - 2.0 * theme::RADIUS_CARD as f32).max(0.0),
                ),
            ),
            0.0,
            palette.accent,
        );
    }

    match action {
        Some(Action::SetDefault) => app.set_default_account(&row.uuid),
        Some(Action::Refresh) => app.refresh_account(&row.uuid),
        Some(Action::Remove) => app.remove_account(&row.uuid),
        None => {}
    }
}

enum Action {
    SetDefault,
    Refresh,
    Remove,
}

fn avatar(ui: &mut egui::Ui, palette: &theme::Palette, row: &AccountRow) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(AVATAR, AVATAR), egui::Sense::hover());
    // 还没有图片依赖，先画底 + 首字母；以后 crafatar 头像缓存好了换图。
    ui.painter().circle_filled(
        rect.center(),
        AVATAR / 2.0,
        theme::blend(palette.panel, palette.accent, 0.18),
    );
    let initial = row
        .name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_owned());
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        egui::FontId::proportional(theme::FONT_TITLE),
        palette.accent,
    );
}

fn token_line(ui: &mut egui::Ui, palette: &theme::Palette, row: &AccountRow) {
    let (text, color) = if row.valid {
        let remaining = row.expires_at.saturating_sub(now_secs());
        (
            format!("登录有效 · 剩 {}", human_remaining(remaining)),
            palette.ok,
        )
    } else if row.has_refresh_token {
        ("登录已过期，点「刷新登录」续上".to_owned(), palette.warn)
    } else {
        (
            "没有可用的登录凭据，重新添加一次".to_owned(),
            palette.danger,
        )
    };
    ui.label(
        egui::RichText::new(text)
            .size(theme::FONT_SMALL)
            .color(color),
    );
}

fn human_remaining(seconds: u64) -> String {
    let minutes = seconds / 60;
    let hours = minutes / 60;
    if hours >= 48 {
        format!("{} 天", hours / 24)
    } else if hours >= 1 {
        format!("{hours} 小时")
    } else if minutes >= 1 {
        format!("{minutes} 分钟")
    } else {
        "不到 1 分钟".to_owned()
    }
}

fn login_modal(app: &mut GuiApp, ctx: &egui::Context) {
    let Some(login) = app.login.as_ref().cloned() else {
        return;
    };
    let palette = app.palette;
    let mut close = false;
    let mut retry = false;
    let mut copied = false;
    egui::Modal::new(egui::Id::unique("login_dialog"))
        .frame(
            egui::Frame::new()
                .fill(palette.elevated)
                .stroke(egui::Stroke::new(1.0, palette.border))
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                .inner_margin(theme::SPACE_5 as i8),
        )
        .show(ctx, |ui| {
            ui.set_width(420.0);
            let mut close_clicked = false;
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("添加账号")
                        .size(theme::FONT_TITLE)
                        .strong()
                        .color(palette.text),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::text_button(ui, palette, "×").clicked() {
                        close_clicked = true;
                    }
                });
            });
            ui.add_space(theme::SPACE_2);
            theme::hint(
                ui,
                palette,
                "用浏览器打开下面的网址，输入代码并确认；成功后这里会自动关掉。",
            );
            ui.add_space(theme::SPACE_4);

            if let Some(error) = &login.error {
                ui.label(
                    egui::RichText::new(error)
                        .size(theme::FONT_BODY)
                        .color(palette.danger),
                );
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::primary_button(ui, palette, "重试").clicked() {
                            retry = true;
                        }
                        if theme::secondary_button(ui, palette, "关闭").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            } else if let Some(code) = &login.user_code {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(code)
                            .size(theme::FONT_DISPLAY)
                            .strong()
                            .monospace()
                            .color(palette.text),
                    );
                    ui.add_space(theme::SPACE_3);
                    if theme::secondary_button(ui, palette, "复制").clicked() {
                        ui.ctx().copy_text(code.clone());
                        copied = true;
                    }
                });
                ui.add_space(theme::SPACE_3);
                ui.label(
                    egui::RichText::new(&login.verification_uri)
                        .size(theme::FONT_BODY)
                        .color(palette.accent),
                );
                ui.add_space(theme::SPACE_3);
                let remaining = login.remaining();
                if remaining == 0 {
                    ui.label(
                        egui::RichText::new("代码已经过期，重新获取一个")
                            .size(theme::FONT_SMALL)
                            .color(palette.warn),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(format!(
                            "等待确认中… 还剩 {}:{:02}",
                            remaining / 60,
                            remaining % 60
                        ))
                        .size(theme::FONT_SMALL)
                        .color(palette.text_dim),
                    );
                }
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if remaining == 0 {
                            if theme::primary_button(ui, palette, "重新获取").clicked() {
                                retry = true;
                            }
                        } else if theme::primary_button(ui, palette, "打开浏览器").clicked()
                            && let Err(err) = opener::open(&login.verification_uri)
                        {
                            app.notify(format!("打不开浏览器：{err}"));
                        }
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close_clicked = true;
                        }
                    });
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs(1));
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        egui::RichText::new("正在向微软申请设备码…")
                            .size(theme::FONT_BODY)
                            .color(palette.text_dim),
                    );
                });
                ui.add_space(theme::SPACE_4);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::secondary_button(ui, palette, "取消").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            }

            if close_clicked {
                close = true;
            }
        });

    if copied {
        app.notify("设备码已复制");
    }
    if close {
        app.close_login();
    }
    if retry {
        app.open_login();
    }
}

fn confirm_remove_modal(app: &mut GuiApp, ctx: &egui::Context) {
    let Some(uuid) = app.confirm_remove.clone() else {
        return;
    };
    let palette = app.palette;
    let name = app
        .account(&uuid)
        .map(|row| row.name.clone())
        .unwrap_or_else(|| "这个账号".to_owned());
    let mut close = false;
    let mut confirmed = false;
    egui::Modal::new(egui::Id::unique("remove_account_dialog"))
        .frame(
            egui::Frame::new()
                .fill(palette.elevated)
                .stroke(egui::Stroke::new(1.0, palette.border))
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                .inner_margin(theme::SPACE_5 as i8),
        )
        .show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(
                egui::RichText::new(format!("移除 {name}？"))
                    .size(theme::FONT_TITLE)
                    .strong()
                    .color(palette.text),
            );
            ui.add_space(theme::SPACE_2);
            theme::hint(
                ui,
                palette,
                "只删本地保存的登录凭据，不会影响你的微软账号。",
            );
            ui.add_space(theme::SPACE_4);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::primary_button(ui, palette, "移除").clicked() {
                        confirmed = true;
                    }
                    if theme::secondary_button(ui, palette, "取消").clicked() {
                        close = true;
                    }
                });
            });
        });
    if confirmed {
        app.confirm_remove_account();
    } else if close {
        app.confirm_remove = None;
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
