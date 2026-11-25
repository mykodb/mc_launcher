//! 系统托盘（StatusNotifierItem）。
//!
//! 用 `ksni` 走 DBus，不拉 GTK；没有 SNI host 的环境（或者根本没有
//! `DBUS_SESSION_BUS_ADDRESS`）就直接返回 `None`，界面降级成"点叉直接退出"。

use std::sync::mpsc::Sender;

use ksni::menu::{MenuItem, StandardItem};

/// 托盘菜单发出来的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraySignal {
    Show,
    Quit,
}

pub struct Tray {
    signals: Sender<TraySignal>,
}

impl Tray {
    fn fire(&self, signal: TraySignal) {
        let _ = self.signals.send(signal);
        // 空闲时界面不会自己出帧，必须踢一下才会去读信号。
        crate::gui::request_repaint();
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "mc_launcher".to_owned()
    }

    fn title(&self) -> String {
        "MC 启动器".to_owned()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![icon()]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.fire(TraySignal::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "显示窗口".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.fire(TraySignal::Show)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "退出".to_owned(),
                icon_name: "application-exit".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.fire(TraySignal::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// 16x16 的方块图标（accent 绿），免得依赖图标主题。
fn icon() -> ksni::Icon {
    const SIZE: i32 = 16;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let border = x < 1 || y < 1 || x >= SIZE - 1 || y >= SIZE - 1;
            let (a, r, g, b) = if border {
                (0u8, 0u8, 0u8, 0u8)
            } else {
                (255, 0x3f, 0xb9, 0x50)
            };
            data.extend_from_slice(&[a, r, g, b]);
        }
    }
    ksni::Icon {
        width: SIZE,
        height: SIZE,
        data,
    }
}

/// 起托盘。没条件就返回 `None`。
pub fn spawn(signals: Sender<TraySignal>) -> Option<ksni::Handle<Tray>> {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        tracing::info!("no DBUS session bus, tray icon disabled");
        return None;
    }
    let service = ksni::TrayService::new(Tray { signals });
    let handle = service.handle();
    service.spawn();
    Some(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_argb_four_bytes_per_pixel() {
        let icon = icon();
        assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
        assert_eq!((icon.width, icon.height), (16, 16));
    }
}
