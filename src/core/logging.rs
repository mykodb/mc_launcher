//! 日志基建。
//!
//! 两个输出目标同时生效：
//!
//! - 终端（stderr）：给人看的实时输出，带本地时间；
//! - 文件：`<data>/logs/launcher.log.<日期>`，按天滚动，只留 7 天。
//!
//! 级别由两处决定，环境变量优先：
//!
//! 1. `MC_LAUNCHER_LOG`（EnvFilter 语法，例如 `MC_LAUNCHER_LOG=debug`、
//!    `MC_LAUNCHER_LOG=mc_launcher::meta=trace,info`）；
//! 2. 命令行 `-v` / `-vv`：0 是 info，1 是 debug，2 及以上是 trace。
//!
//! 文件写入走 `tracing_appender::non_blocking`，必须把返回的 [`LogGuard`] 活到
//! main 结束（`let _log = logging::init(..)?;`），否则进程退出时最后几行可能丢。

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::core::config::Paths;

/// 日志文件前缀，实际文件名是 `launcher.log.<YYYY-MM-DD>`。
pub const LOG_PREFIX: &str = "launcher.log";
/// 日志文件保留天数。
pub const LOG_RETENTION: usize = 7;

/// 日志系统的守卫：进程退出前 drop 它，保证文件缓冲刷盘。
#[derive(Debug)]
pub struct LogGuard {
    _file: Option<WorkerGuard>,
}

/// 按 `verbose` 与 `MC_LAUNCHER_LOG` 选择过滤规则。
fn filter(verbose: u8) -> EnvFilter {
    // 环境变量能被解析就用它；写错语法则退回按 -v 计算。
    EnvFilter::try_from_env("MC_LAUNCHER_LOG").unwrap_or_else(|_| {
        let level = match verbose {
            0 => "info",
            1 => "debug",
            _ => "trace",
        };
        EnvFilter::new(level)
    })
}

/// 初始化日志。`paths` 为 `None` 时只有终端输出（目录还没解析出来时的降级路径）。
///
/// 全局 subscriber 只能装一次，重复调用返回错误。
pub fn init(verbose: u8, paths: Option<&Paths>) -> Result<LogGuard> {
    let console = fmt::layer()
        .with_target(false)
        .with_timer(fmt::time::LocalTime::rfc_3339());

    let (file_layer, guard) = match paths {
        Some(paths) => {
            let dir = paths.logs_dir();
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("failed to create log directory: {}", dir.display()))?;

            let appender = RollingFileAppender::builder()
                .rotation(Rotation::DAILY)
                .filename_prefix(LOG_PREFIX)
                .max_log_files(LOG_RETENTION)
                .build(&dir)
                .with_context(|| format!("failed to open log file: {}", dir.display()))?;

            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .with_target(false)
                .with_timer(fmt::time::LocalTime::rfc_3339());

            (Some(layer), Some(guard))
        }
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(filter(verbose))
        .with(console)
        .with(file_layer)
        .try_init()
        .map_err(|err| anyhow::anyhow!("logging system already initialized: {err}"))?;

    install_panic_hook();

    Ok(LogGuard { _file: guard })
}

/// panic 时把信息写进日志文件（终端仍由默认 hook 打印，保留 backtrace）。
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic>");
        let location = info
            .location()
            .map(|location| location.to_string())
            .unwrap_or_else(|| "<unknown location>".to_string());

        tracing::error!(
            target: "panic",
            location = %location,
            "thread {:?} panicked: {message}",
            std::thread::current().name(),
        );

        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("mc_launcher_logging_{tag}_{}", std::process::id()))
    }

    /// 日志是进程级全局状态，只能在一个测试里做两件事：
    /// 初始化能写文件、重复初始化会被拒绝。
    #[test]
    fn init_writes_file_and_rejects_second_init() {
        let home = temp_home("init");
        let _ = std::fs::remove_dir_all(&home);
        let paths = Paths::resolve_with(Some(&home)).unwrap();

        let guard = init(0, Some(&paths)).expect("first init should succeed");
        tracing::info!("logging test message: written to file");
        drop(guard);

        let logs_dir = paths.logs_dir();
        let entry = std::fs::read_dir(&logs_dir)
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with(LOG_PREFIX))
            .expect("log file should have been created");

        let content = std::fs::read_to_string(entry.path()).unwrap();
        assert!(
            content.contains("logging test message: written to file"),
            "log content:\n{content}"
        );

        // 全局 subscriber 只能装一次。
        assert!(init(0, Some(&paths)).is_err());

        std::fs::remove_dir_all(&home).unwrap();
    }
}
