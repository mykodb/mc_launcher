//! `GuiApp` 的 shell 方法（从 app.rs 拆出）。
use super::*;

impl GuiApp {
    pub(super) fn refresh_logs(&mut self) {
        if !self.logs_open || self.log_refreshed.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.log_refreshed = Instant::now();
        let path = match self.log_task {
            Some(id) => self
                .task(id)
                .and_then(|task| task.log_file.clone())
                .or_else(|| {
                    self.task(id)
                        .map(|task| bridge::log_file_of(&self.paths, &task.title))
                }),
            None => None,
        };
        if let Some(path) = path {
            self.log_lines = bridge::tail_lines(&path, 300);
            self.log_entries = crate::gui::logfmt::parse(&self.log_lines);
        }
    }

    pub(super) fn draw_rail(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        let compact = ui.ctx().content_rect().width() < COMPACT_RAIL_WIDTH;
        egui::Panel::left("rail")
            .exact_size(if compact { 64.0 } else { 200.0 })
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border)),
            )
            .show(ui, |ui| {
                ui.add_space(theme::SPACE_5);
                if !compact {
                    ui.horizontal(|ui| {
                        ui.add_space(theme::SPACE_4);
                        ui.label(
                            egui::RichText::new("MC 启动器")
                                .size(theme::FONT_TITLE)
                                .strong()
                                .color(palette.text),
                        );
                    });
                    ui.add_space(theme::SPACE_5);
                }
                for page in Page::ALL {
                    self.rail_button(ui, page, compact);
                }
            });
    }

    pub(super) fn rail_button(&mut self, ui: &mut egui::Ui, page: Page, compact: bool) {
        let palette = self.palette;
        let selected = self.page == page;
        let width = ui.available_width();
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
        if selected {
            ui.painter()
                .rect_filled(rect, 0.0, theme::selection_bg(palette));
            let bar = egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height()));
            ui.painter().rect_filled(bar, 0.0, palette.accent);
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, 0.0, theme::hover_bg(palette, palette.panel));
        }
        let color = if selected {
            palette.text
        } else {
            palette.text_dim
        };
        let (offset, text) = if compact {
            (egui::vec2(rect.width() / 2.0, 9.0), page.icon().to_owned())
        } else {
            (
                egui::vec2(theme::SPACE_4, 9.0),
                format!("{}   {}", page.icon(), page.label()),
            )
        };
        let align = if compact {
            egui::Align2::CENTER_TOP
        } else {
            egui::Align2::LEFT_TOP
        };
        ui.painter().text(
            rect.min + offset,
            align,
            text,
            egui::FontId::proportional(theme::FONT_BODY),
            color,
        );
        if response.clicked() {
            // 已经在这一页时再点一次 = 从详情退回到列表（详情页没有单独的返回按钮）。
            if self.page == page && page == Page::Home && self.detail.is_some() {
                self.close_detail();
            }
            self.page = page;
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    /// 状态栏右侧的任务指示：常驻（空着也留圆点 + "任务"，让人知道这块能点）。
    pub(super) fn task_chip(&mut self, ui: &mut egui::Ui, palette: theme::Palette) {
        let active = self.running_tasks();
        let failed = self
            .tasks
            .iter()
            .filter(|task| task.state == TaskState::Failed)
            .count();
        let (kind, text) = crate::gui::tasks::chip_label(active, failed);
        let dot = match kind {
            crate::gui::tasks::ChipKind::Idle => palette.text_disabled,
            crate::gui::tasks::ChipKind::Accent => palette.accent,
            crate::gui::tasks::ChipKind::Danger => palette.danger,
        };
        let pad = theme::SPACE_2;
        let font = egui::FontId::proportional(theme::FONT_SMALL);
        let galley = ui
            .painter()
            .layout_no_wrap(text.clone(), font.clone(), palette.text_dim);
        let width = pad * 2.0 + 8.0 + theme::SPACE_1 + galley.size().x;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::click());
        let hovered = response.hovered();
        if hovered {
            ui.painter().rect_filled(
                rect,
                theme::RADIUS_BUTTON,
                theme::hover_bg(&palette, palette.bg),
            );
        }
        ui.painter().circle_filled(
            egui::pos2(rect.left() + pad + 4.0, rect.center().y),
            3.5,
            dot,
        );
        let color = if hovered {
            palette.text
        } else {
            palette.text_dim
        };
        let galley = ui.painter().layout_no_wrap(text, font, color);
        ui.painter().galley(
            egui::pos2(
                rect.left() + pad + 8.0 + theme::SPACE_1,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            color,
        );
        if response.clicked() {
            self.tasks_open = !self.tasks_open;
        }
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    /// 已安装模组页在底部状态栏显示的数量统计（项目 / 启用 / 禁用）。
    fn mods_counts(&self) -> Option<String> {
        if self.detail_content != Some(pages::instance::ContentKind::Mods)
            || self.mods_tab != pages::instance::ModsTab::Installed
        {
            return None;
        }
        self.scan.as_ref().map(|scan| {
            let total = scan.entries.iter().filter(|entry| !entry.is_dir).count();
            let enabled = scan
                .entries
                .iter()
                .filter(|entry| !entry.is_dir && entry.enabled)
                .count();
            format!("{total} 项 · 启用 {enabled} · 禁用 {}", total - enabled)
        })
    }

    pub(super) fn draw_status_bar(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        egui::Panel::bottom("status")
            .exact_size(28.0)
            .frame(
                egui::Frame::new()
                    .fill(palette.bg)
                    .inner_margin(egui::Margin::symmetric(theme::SPACE_4 as i8, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let fresh = self
                        .notice
                        .as_ref()
                        .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(6));
                    if fresh {
                        let text = self.notice.as_ref().map(|(text, _)| text.clone());
                        if let Some(text) = text {
                            ui.label(
                                egui::RichText::new(text)
                                    .size(theme::FONT_SMALL)
                                    .color(palette.text_dim),
                            );
                        }
                    } else {
                        self.notice = None;
                        ui.label(
                            egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                .size(theme::FONT_SMALL)
                                .color(palette.text_disabled),
                        );
                    }
                    if let Some(counts) = self.mods_counts() {
                        ui.add_space(theme::SPACE_2);
                        ui.label(
                            egui::RichText::new("·")
                                .size(theme::FONT_SMALL)
                                .color(palette.text_disabled),
                        );
                        ui.add_space(theme::SPACE_2);
                        ui.label(
                            egui::RichText::new(counts)
                                .size(theme::FONT_SMALL)
                                .color(palette.text_dim),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.task_chip(ui, *palette);
                    });
                });
            });
    }

    pub(super) fn draw_tasks_drawer(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        egui::Panel::right("tasks")
            .exact_size(380.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .inner_margin(egui::Margin::same(theme::SPACE_4 as i8)),
            )
            .show(ui, |ui| pages::tasks::show(self, ui));
    }

    pub(super) fn draw_logs_drawer(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        egui::Panel::bottom("logs")
            .exact_size(320.0)
            .resizable(true)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .inner_margin(egui::Margin::same(theme::SPACE_3 as i8)),
            )
            .show(ui, |ui| pages::logs::show(self, ui));
    }

    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        let mut refresh = false;
        let mut close = false;
        let mut home = false;
        let mut accounts = false;
        let mut settings = false;
        ctx.input_mut(|input| {
            home = input.consume_key(egui::Modifiers::CTRL, egui::Key::Num1);
            accounts = input.consume_key(egui::Modifiers::CTRL, egui::Key::Num2);
            settings = input.consume_key(egui::Modifiers::CTRL, egui::Key::Num3);
            refresh = input.consume_key(egui::Modifiers::CTRL, egui::Key::R);
            close = input.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        });
        if home {
            self.page = Page::Home;
        }
        if accounts {
            self.page = Page::Accounts;
        }
        if settings {
            self.page = Page::Settings;
        }
        if refresh {
            self.bridge.send(Command::RefreshInstances);
            self.notify("正在刷新实例列表");
        }
        if close {
            // Esc 先关弹窗，再关抽屉。
            if self.login.is_some() {
                self.close_login();
            } else if self.modpack.is_some() {
                self.modpack = None;
            } else if self.mods_duplicates_open {
                self.mods_duplicates_open = false;
            } else if self.confirm_mods_delete {
                self.confirm_mods_delete = false;
            } else if !self.mods_selected.is_empty() {
                self.mods_selected.clear();
                self.mods_anchor = None;
                self.mods_paint = None;
            } else if self.confirm_delete.is_some() {
                self.confirm_delete = None;
            } else if self.confirm_remove.is_some() {
                self.confirm_remove = None;
            } else if self.show_new {
                self.show_new = false;
                self.new_error = None;
            } else if self.detail_content.is_some() {
                self.detail_content = None;
            } else if self.detail_tab != DetailTab::List {
                self.detail_tab = DetailTab::List;
            } else if self.detail.is_some() {
                self.close_detail();
            } else {
                self.tasks_open = false;
                self.logs_open = false;
            }
        }
    }
}

impl GuiApp {}
