//! 进度上报与取消：core 与界面之间唯一的耦合点。
//!
//! core 不认识界面，只把「发生了什么」通过 [`Reporter`] 交出去；没人装 reporter
//! 时就退化成静默，CLI 的行为和改造前完全一致。GUI 装一个把事件塞进 channel 的
//! reporter，就能画进度条、跟日志、响应取消。
//!
//! 取消用 [`Cancel`]（内部一个 `Arc<AtomicBool>`），不引入 tokio-util：下载循环
//! 每读一个 chunk 检查一次，成本可以忽略。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;

/// 一次启动要经过的下载阶段。CLI 日志和 GUI 进度条共用同一份命名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// 杂项文件（单文件下载，没有更细的分类）。
    #[default]
    Files,
    /// 版本文件：客户端 jar + 库 + natives。
    Version,
    /// 资源文件：asset index 里的散文件。
    Assets,
    /// Mojang Java 运行时。
    Runtime,
    /// 版本清单这类元数据。
    Meta,
}

impl Stage {
    /// 中文短名，给界面显示。
    pub fn label(self) -> &'static str {
        match self {
            Self::Files => "文件",
            Self::Version => "版本文件",
            Self::Assets => "资源文件",
            Self::Runtime => "Java 运行时",
            Self::Meta => "元数据",
        }
    }

    /// 稳定标识（小写、无空格），给 i18n 查表和日志用。
    pub fn key(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Version => "version",
            Self::Assets => "assets",
            Self::Runtime => "runtime",
            Self::Meta => "meta",
        }
    }
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.key())
    }
}

/// 游戏进程的输出流：日志里 stdout / stderr 混在一起，界面想分开显示时用得上。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameStream {
    Stdout,
    Stderr,
}

/// 进度事件。
///
/// 约定：`StageStart` 和 `FileDone` 由「批量下载」统一发；`FileStart` / `Bytes`
/// 由单文件下载发。界面靠 `FileDone` 计数，靠 `Bytes` 累加字节，所以两者不会重复。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// 一批下载开始：这一批一共多少个文件。
    StageStart { stage: Stage, total: usize },
    /// 某个文件开始下载；`total_bytes` 拿不到 Content-Length 时是 `None`。
    FileStart {
        path: String,
        total_bytes: Option<u64>,
    },
    /// 又收到一段响应体。速度、剩余时间由界面自己算（core 不关心时间）。
    Bytes { delta: u64 },
    /// 文件结束。`skipped` = 本地已存在且校验通过，没有真的下载。
    FileDone {
        path: String,
        ok: bool,
        skipped: bool,
    },
    /// 当前文件上一次尝试断了，正在重连重下（`attempt` 是第几次尝试，从 2 开始）。
    ///
    /// 已有字节不丢：界面只是在副标题里标一句「重试 2/3」，别让人以为卡死。
    Retrying { attempt: u32 },
    /// 游戏输出的一行（只有走管道模式才有，见 [`crate::core::launch::spawn_with`]）。
    GameLine { stream: GameStream, line: String },
}

/// 进度接收器。`silent()` 是空实现，`send` 什么也不做。
#[derive(Clone, Default)]
pub struct Reporter {
    sink: Option<Arc<dyn Fn(Progress) + Send + Sync>>,
}

impl std::fmt::Debug for Reporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reporter")
            .field("active", &self.is_active())
            .finish()
    }
}

impl Reporter {
    /// 什么都不报。
    pub fn silent() -> Self {
        Self::default()
    }

    /// 装一个回调。回调必须够快——它跑在下载/读日志的任务里，别在里面做 IO。
    pub fn new(sink: impl Fn(Progress) + Send + Sync + 'static) -> Self {
        Self {
            sink: Some(Arc::new(sink)),
        }
    }

    /// 是否装了回调。启动流程用它决定走管道还是直接写文件。
    pub fn is_active(&self) -> bool {
        self.sink.is_some()
    }

    /// 发一个事件；没装回调就什么也不做。
    pub fn send(&self, progress: Progress) {
        if let Some(sink) = &self.sink {
            sink(progress);
        }
    }
}

/// 取消开关：界面按一下就置位，下载循环在每个 chunk 之间查一次。
#[derive(Clone, Debug, Default)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// 置位。已经取消过再调用无副作用。
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// 已取消就返回 `Err`，方便在 `?` 链里中断。
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            anyhow::bail!("operation cancelled");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn silent_reporter_does_nothing() {
        let reporter = Reporter::silent();
        assert!(!reporter.is_active());
        reporter.send(Progress::Bytes { delta: 1 });
    }

    #[test]
    fn reporter_forwards_events() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let reporter = Reporter::new(move |progress| sink.lock().unwrap().push(progress));
        assert!(reporter.is_active());
        reporter.send(Progress::StageStart {
            stage: Stage::Assets,
            total: 42,
        });
        reporter.send(Progress::FileDone {
            path: "/tmp/a.jar".to_owned(),
            ok: true,
            skipped: false,
        });
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0],
            Progress::StageStart {
                stage: Stage::Assets,
                total: 42
            }
        );
    }

    #[test]
    fn cancel_is_shared_between_clones() {
        let cancel = Cancel::new();
        let clone = cancel.clone();
        assert!(cancel.check().is_ok());
        clone.cancel();
        assert!(cancel.is_cancelled());
        assert!(cancel.check().is_err());
    }

    #[test]
    fn stage_keys_are_stable() {
        assert_eq!(Stage::Version.key(), "version");
        assert_eq!(Stage::Runtime.key(), "runtime");
        assert_eq!(Stage::default(), Stage::Files);
    }
}
