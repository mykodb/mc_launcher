//! 界面里的四个页面。每个页面只做布局，状态全在 [`super::GuiApp`]。

pub mod accounts;
pub mod home;
pub mod instance;
pub mod logs;
pub mod settings;
pub mod tasks;

use std::time::{SystemTime, UNIX_EPOCH};

/// 文件大小的短写法（列表里用）。
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// 玩了多少小时/分钟。
pub fn playtime_text(secs: u64) -> String {
    if secs == 0 {
        "还没玩过".to_owned()
    } else if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分钟", secs / 60)
    } else {
        let hours = secs / 3600;
        let minutes = (secs % 3600) / 60;
        if minutes == 0 {
            format!("{hours} 小时")
        } else {
            format!("{hours} 小时 {minutes} 分")
        }
    }
}

/// 最后一次玩的时间，说成人话。
pub fn last_played_text(ts: Option<u64>) -> String {
    let Some(ts) = ts else {
        return "还没启动过".to_owned();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ago = now.saturating_sub(ts);
    match ago {
        0..=90 => "刚刚玩过".to_owned(),
        91..=3599 => format!("{} 分钟前", ago / 60),
        3600..=86_399 => format!("{} 小时前", ago / 3600),
        86_400..=2_591_999 => format!("{} 天前", ago / 86_400),
        _ => format!("{} 个月前", ago / 2_592_000),
    }
}
