//! 日志抽屉。

use eframe::egui;

use super::super::logfmt::Level;
use super::super::{GuiApp, theme};

pub fn show(app: &mut GuiApp, ui: &mut egui::Ui) {
    let palette = app.palette;
    ui.horizontal(|ui| {
        let title = match app.log_task {
            Some(id) => app
                .task(id)
                .map(|task| format!("{} · {}", task.kind.label(), task.title))
                .unwrap_or_else(|| "日志".to_owned()),
            None => "日志".to_owned(),
        };
        ui.label(
            egui::RichText::new(title)
                .size(theme::FONT_TITLE)
                .strong()
                .color(palette.text),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::text_button(ui, palette, "收起").clicked() {
                app.logs_open = false;
            }
            if theme::text_button(ui, palette, "刷新").clicked() {
                app.log_refreshed = std::time::Instant::now() - std::time::Duration::from_secs(10);
            }
            ui.label(
                egui::RichText::new(format!("{} 条", app.log_entries.len()))
                    .size(theme::FONT_SMALL)
                    .color(palette.text_disabled),
            );
        });
    });
    ui.add_space(theme::SPACE_2);

    if app.log_entries.is_empty() {
        theme::hint(
            ui,
            palette,
            "还没有日志。游戏启动后，标准输出和错误都会出现在这里。",
        );
        return;
    }

    // 本地时区一帧查一次，别每条日志都做一次系统调用。
    let offset = local_offset();
    // 抽屉窄的时候先牺牲线程列，再牺牲来源列，把宽度让给消息。
    let width = ui.available_width();
    let show_thread = width >= 560.0;
    let show_logger = width >= 460.0;

    let mut scroll = egui::ScrollArea::both().auto_shrink([false, false]);
    if app.log_follow {
        scroll = scroll.stick_to_bottom(true);
    }
    scroll.show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        // 日志是拿来复制的：允许选中。
        ui.style_mut().interaction.selectable_labels = true;

        for entry in &app.log_entries {
            let message_color = match entry.level {
                Level::Error => palette.danger,
                Level::Warn => palette.text,
                Level::Info | Level::Debug | Level::Other => palette.text_dim,
            };
            let badge_color = match entry.level {
                Level::Error => palette.danger,
                Level::Warn => palette.warn,
                Level::Debug => palette.text_disabled,
                Level::Info | Level::Other => palette.text_dim,
            };
            let thread = shorten(&entry.thread, 13);
            let logger = shorten(&short_logger(&entry.logger), 20);

            ui.horizontal(|ui| {
                cell(
                    ui,
                    58.0,
                    egui::RichText::new(clock(entry.timestamp, offset))
                        .monospace()
                        .size(theme::FONT_SMALL)
                        .color(palette.text_disabled),
                );
                cell(
                    ui,
                    44.0,
                    egui::RichText::new(format!("{:<5}", entry.level.label()))
                        .monospace()
                        .size(theme::FONT_SMALL)
                        .color(badge_color),
                );
                // 固定列都占位：没有元信息的裸行也要停在消息列上，不能往左跑。
                if show_thread {
                    cell(
                        ui,
                        96.0,
                        egui::RichText::new(thread)
                            .monospace()
                            .size(theme::FONT_SMALL)
                            .color(palette.text_disabled),
                    );
                }
                if show_logger {
                    ui.scope(|ui| {
                        ui.set_min_width(152.0);
                        let response = ui.label(
                            egui::RichText::new(logger)
                                .monospace()
                                .size(theme::FONT_SMALL)
                                .color(palette.text_disabled),
                        );
                        if !entry.logger.is_empty() {
                            response.on_hover_text(&entry.logger);
                        }
                    });
                }
                // 一条事件一行，长了横向滚，不折行。
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&entry.message)
                            .monospace()
                            .size(theme::FONT_MONO)
                            .color(message_color),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            });
        }
    });
}

/// MC 的日志时间戳是 epoch 毫秒，换成本地 `HH:MM:SS`。
fn clock(timestamp: Option<i64>, offset: time::UtcOffset) -> String {
    let Some(ms) = timestamp else {
        return String::new();
    };
    match time::OffsetDateTime::from_unix_timestamp(ms / 1000) {
        Ok(at) => {
            let at = at.to_offset(offset);
            format!("{:02}:{:02}:{:02}", at.hour(), at.minute(), at.second())
        }
        Err(_) => String::new(),
    }
}

fn local_offset() -> time::UtcOffset {
    time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC)
}

/// 类名只留最后两段：`net.minecraft.client.Minecraft` → `client.Minecraft`。
/// 全名在悬停里。
fn short_logger(logger: &str) -> String {
    let mut parts: Vec<&str> = logger.split('.').filter(|part| !part.is_empty()).collect();
    if parts.len() <= 2 {
        return logger.to_owned();
    }
    let tail = parts.split_off(parts.len() - 2);
    tail.join(".")
}

/// 固定宽度的列，内容左对齐——不这么写 `add_sized` 会把它居中。
fn cell(ui: &mut egui::Ui, width: f32, text: egui::RichText) {
    ui.scope(|ui| {
        ui.set_min_width(width);
        ui.label(text);
    });
}

/// 线程名太长就截断，省得把消息推到右边看不见。
fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formats_in_the_given_offset() {
        let utc = time::UtcOffset::UTC;
        assert_eq!(clock(Some(0), utc), "00:00:00");
        assert_eq!(clock(Some(3_600_000), utc), "01:00:00");
        assert_eq!(clock(None, utc), "");
    }

    #[test]
    fn logger_keeps_the_two_trailing_segments() {
        assert_eq!(
            short_logger("net.minecraft.client.renderer.texture.TextureAtlas"),
            "texture.TextureAtlas"
        );
        assert_eq!(
            short_logger("net.minecraft.client.Minecraft"),
            "client.Minecraft"
        );
        assert_eq!(short_logger("bib"), "bib");
        assert_eq!(short_logger(""), "");
    }
}
