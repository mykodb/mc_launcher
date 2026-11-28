//! 任务表：把后台的进度事件收成一行行能看的东西。
//!
//! 任务只是 `core::progress::Reporter` 的界面包装——core 不知道"任务"是什么，
//! 它只会发 `Progress`；这里负责计数、算速度、记时间。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::core::progress::{Progress, Stage};

use super::events::{TaskId, TaskKind, TaskState};

/// 下载断流时的总尝试次数（和 `core::market::DOWNLOAD_ATTEMPTS` 对齐），只用于显示「重试 2/3」。
const RETRY_ATTEMPTS_SHOWN: u32 = 3;
/// 速度窗口：只统计最近 3 秒。
const SPEED_WINDOW: Duration = Duration::from_secs(3);
/// 成功/失败的点亮多久（之后从抽屉里自动消失）。
pub const LINGER: Duration = Duration::from_secs(8);

/// 一条任务。
#[derive(Debug)]
pub struct Task {
    pub id: TaskId,
    pub kind: TaskKind,
    pub title: String,
    pub detail: String,
    pub state: TaskState,
    pub stage: Option<Stage>,
    pub done: usize,
    pub total: usize,
    pub current_file: Option<String>,
    /// 整批已经收到的字节数（跨文件累加）。
    pub bytes: u64,
    /// 当前这个文件已经下载的字节数；`FileStart` 时清零。
    pub file_done: u64,
    /// 当前这个文件的总字节数（Content-Length）；拿不到就是 `None`。
    pub file_total: Option<u64>,
    /// 当前文件正在第几次尝试（从 1 开始，重连后递增）；用来在副标题里提示重试。
    pub attempt: u32,
    pub started: Instant,
    pub ended: Option<Instant>,
    pub pid: Option<u32>,
    pub log_file: Option<PathBuf>,
    pub error: Option<String>,
    samples: VecDeque<(Instant, u64)>,
}

impl Task {
    pub fn new(id: TaskId, kind: TaskKind, title: impl Into<String>) -> Self {
        Self {
            id,
            kind,
            title: title.into(),
            detail: kind.label().to_owned(),
            state: TaskState::Queued,
            stage: None,
            done: 0,
            total: 0,
            current_file: None,
            bytes: 0,
            file_done: 0,
            file_total: None,
            attempt: 1,
            started: Instant::now(),
            ended: None,
            pid: None,
            log_file: None,
            error: None,
            samples: VecDeque::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// 收一条进度。
    pub fn apply(&mut self, progress: &Progress) {
        match progress {
            Progress::StageStart { stage, total } => {
                self.stage = Some(*stage);
                self.total = *total;
                self.done = 0;
                self.bytes = 0;
                self.current_file = None;
                self.file_done = 0;
                self.file_total = None;
                self.detail = stage.label().to_owned();
            }
            Progress::FileStart { path, total_bytes } => {
                // 同一个文件重试（换源）会再发一次 FileStart：这一文件的字节数重算，
                // 整批的 `bytes` 保留（开头会按新的一次重新累加）。
                self.current_file = Some(path.clone());
                self.file_done = 0;
                self.file_total = *total_bytes;
                self.attempt = 1;
            }
            Progress::Retrying { attempt } => {
                self.attempt = *attempt;
                self.file_done = 0;
            }
            Progress::Bytes { delta } => {
                self.bytes += delta;
                self.file_done += delta;
                let now = Instant::now();
                self.samples.push_back((now, self.bytes));
                while let Some((at, _)) = self.samples.front() {
                    if now.duration_since(*at) > SPEED_WINDOW {
                        self.samples.pop_front();
                    } else {
                        break;
                    }
                }
            }
            Progress::FileDone { .. } => {
                // 没真的下载（本地已有 / 失败）的文件也要把分母消化掉。
                self.done = (self.done + 1).min(self.total.max(self.done + 1));
                self.current_file = None;
                self.file_done = 0;
                self.file_total = None;
                self.attempt = 1;
            }
            Progress::GameLine { .. } => {}
        }
    }

    /// 起一个计数任务（检查更新这类没有字节数的批量活）：先摆好总数，抽屉里立刻有进度条。
    ///
    /// 和 [`Self::apply`] 的 `StageStart` 语义一致（清空已完成的计数），
    /// 但不动 `stage`——检查更新不属于任何下载阶段，别把副标题写成「资源文件」。
    pub fn start_counting(&mut self, total: usize) {
        self.total = total;
        self.done = 0;
        self.bytes = 0;
        self.samples.clear();
    }

    /// 只记「正在处理哪一项」，不改变总量。
    pub fn set_current(&mut self, label: impl Into<String>) {
        self.current_file = Some(label.into());
    }

    /// 完成一项（封顶到 `total`，避免事件重复计数时进度条越过 100%）。
    pub fn advance(&mut self) {
        self.done = if self.total == 0 {
            self.done + 1
        } else {
            (self.done + 1).min(self.total)
        };
        self.current_file = None;
    }

    /// 把已经摆好的「当前项 / 已完成数」一次性对齐（检查更新逐条回包时用）。
    pub fn sync_counting(&mut self, done: usize, current: Option<String>) {
        self.total = self.total.max(done);
        self.done = done.min(self.total);
        self.current_file = current;
    }

    /// 最近 3 秒的平均速度（字节/秒）。
    pub fn speed(&self) -> f64 {
        let Some((first_at, first_bytes)) = self.samples.front() else {
            return 0.0;
        };
        let Some((_, last_bytes)) = self.samples.back() else {
            return 0.0;
        };
        let elapsed = first_at.elapsed().as_secs_f64();
        if elapsed < 0.2 || last_bytes <= first_bytes {
            return 0.0;
        }
        (*last_bytes - *first_bytes) as f64 / elapsed
    }

    /// 剩余时间（只在有总量、有速度时给）。
    pub fn remaining(&self) -> Option<Duration> {
        if self.total == 0 || self.done >= self.total || self.speed() <= 0.0 {
            return None;
        }
        // 文件数不准（每个文件大小差很多），按「已完成的整文件比例」折算总时长；
        // 正在下的那个文件只算半格，让估算在下载过程中也能给出一个数
        // （否则第一个文件下完之前永远显示不出剩余时间）。
        let progressed = self.done as f64 + self.file_fraction().unwrap_or(0.0) as f64 * 0.5;
        let fraction_done = (progressed / self.total as f64).min(1.0);
        let elapsed = self.started.elapsed().as_secs_f64();
        if fraction_done <= 0.0 || elapsed <= 0.0 {
            return None;
        }
        let total_secs = elapsed / fraction_done;
        let left = (total_secs - elapsed).max(0.0);
        Some(Duration::from_secs_f64(left))
    }

    /// 当前这个文件的下载比例 0..=1。总量未知时返回 `None`。
    pub fn file_fraction(&self) -> Option<f32> {
        let total = self.file_total.filter(|total| *total > 0)?;
        Some((self.file_done as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// 整批的进度比例 0..=1。
    ///
    /// 分母是文件数：已完成的文件算整份，正在下的文件按它自己的字节比例折进去。
    /// 这样一边下大 jar 一边推进度条，不会等文件下完才跳一格；分母为 0
    /// （元数据阶段这类没有文件数的阶段）时按「不知道」返回 0。
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        let current = self.file_fraction().unwrap_or(0.0);
        let units = self.done.min(self.total) as f32 + current;
        (units / self.total as f32).clamp(0.0, 1.0)
    }

    /// 已经结束足够久，可以从抽屉里去掉。
    pub fn should_auto_remove(&self, now: Instant) -> bool {
        match self.state {
            TaskState::Succeeded | TaskState::Cancelled => self
                .ended
                .map(|at| now.duration_since(at) > LINGER)
                .unwrap_or(false),
            // 失败的任务留着，等人点重试或者关掉。
            _ => false,
        }
    }

    /// 一行副标题：`阶段 · 3/12 · 1.2 MB/s · 剩 12 秒`。
    pub fn subtitle(&self) -> String {
        if self.pid.is_some() {
            // 游戏在跑，进度已经没意义了。
            return "运行中".to_owned();
        }
        if !self.state.is_active() {
            // 结束了就别再显示下载阶段的数字了。
            return self.detail.clone();
        }
        let mut parts: Vec<String> = Vec::new();
        if let Some(stage) = self.stage {
            parts.push(stage.label().to_owned());
        }
        if self.total > 0 {
            parts.push(format!("{}/{}", self.done.min(self.total), self.total));
        }
        if self.bytes > 0 {
            parts.push(format_size(self.bytes as f64));
        }
        if let Some(file_total) = self.file_total.filter(|total| *total > 0) {
            // 正在下的文件：`12.3 / 45.6 MB`，比整批累计更直观。
            parts.push(format!(
                "{} / {}",
                format_size(self.file_done as f64),
                format_size(file_total as f64)
            ));
        }
        let speed = self.speed();
        if speed > 0.0 {
            parts.push(format!("{}/s", format_size(speed)));
        }
        if let Some(left) = self.remaining_files() {
            let left_after = self.total - self.done;
            parts.push(format!(
                "剩 {}（{left_after} 个文件）",
                format_duration(left)
            ));
        } else if let Some(left) = self.remaining_file_bytes().filter(|_| self.speed() > 0.0) {
            // 只有一个文件时按这个文件自己的剩余字节算，比按文件数估算准。
            let secs = (left as f64 / self.speed()).round() as u64;
            parts.push(format!("剩 {}", format_duration(Duration::from_secs(secs))));
        }
        if self.attempt > 1 {
            parts.push(format!("重试 {}/{}", self.attempt, RETRY_ATTEMPTS_SHOWN));
        }
        if let Some(file) = &self.current_file {
            parts.push(short_name(file));
        }
        parts.join(" · ")
    }

    /// 按文件数估算的剩余时间；只有一个文件在批里时没有意义（返回 `None`）。
    fn remaining_files(&self) -> Option<Duration> {
        if self.total <= 1 || self.done >= self.total {
            return None;
        }
        self.remaining()
    }

    /// 当前文件离下完还差多少字节。
    fn remaining_file_bytes(&self) -> Option<u64> {
        let total = self.file_total?;
        Some(total.saturating_sub(self.file_done))
    }

    /// 运行中显示已运行时长。
    pub fn runtime(&self) -> Duration {
        self.started.elapsed()
    }
}

/// 人读的字节数。
/// 状态栏任务指示要显示什么（纯逻辑，方便测试）。
pub fn chip_label(active: usize, failed: usize) -> (ChipKind, String) {
    // 优先级：失败 > 进行中 > 空闲。失败和进行中同时存在时两个数都写出来，
    // 免得"有东西在跑"这条信息被失败盖掉。完成不给提示：任务行自己会消失。
    match (failed, active) {
        (failed, active) if failed > 0 && active > 0 => (
            ChipKind::Danger,
            format!("{active} 个进行中 · {failed} 个失败"),
        ),
        (failed, _) if failed > 0 => (ChipKind::Danger, format!("{failed} 个任务失败")),
        (_, active) if active > 0 => (ChipKind::Accent, format!("{active} 个任务进行中")),
        _ => (ChipKind::Idle, "暂无任务".to_owned()),
    }
}

/// 任务指示的色调，颜色映射留给界面层。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChipKind {
    Idle,
    Accent,
    Danger,
}

pub fn format_size(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// 人读的时长：`12 秒` / `3 分 20 秒` / `1 小时 2 分`。
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分 {} 秒", secs / 60, secs % 60)
    } else {
        format!("{} 小时 {} 分", secs / 3600, (secs % 3600) / 60)
    }
}

/// 「多久之前」：`刚刚` / `3 分钟前` / `2 小时前`。
pub fn format_duration_ago(age: Duration) -> String {
    let secs = age.as_secs();
    if secs < 30 {
        "刚刚".to_owned()
    } else if secs < 3600 {
        format!("{} 分钟前", (secs / 60).max(1))
    } else if secs < 86_400 {
        format!("{} 小时前", secs / 3600)
    } else {
        format!("{} 天前", secs / 86_400)
    }
}

/// 路径只留最后两段，免得一行写不下。
pub fn short_name(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit('/').take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// 只留活动任务 + 最近完成的，抽屉不会越积越长。
pub fn prune(tasks: &mut Vec<Task>, now: Instant) {
    tasks.retain(|task| !task.should_auto_remove(now));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_counted_once_per_file() {
        let mut task = Task::new(1, TaskKind::DownloadAssets, "26.3");
        task.apply(&Progress::StageStart {
            stage: Stage::Assets,
            total: 3,
        });
        task.apply(&Progress::FileStart {
            path: "a/b.jar".into(),
            total_bytes: Some(10),
        });
        task.apply(&Progress::Bytes { delta: 10 });
        task.apply(&Progress::FileDone {
            path: "a/b.jar".into(),
            ok: true,
            skipped: false,
        });
        assert_eq!(task.done, 1);
        assert_eq!(task.total, 3);
        assert_eq!(task.bytes, 10);
        assert!((task.fraction() - 1.0 / 3.0).abs() < 1e-6);
    }

    /// 一个文件下到一半：整批进度条要按这个文件的字节比例推进，而不是等它下完才跳。
    #[test]
    fn fraction_advances_within_the_current_file() {
        let mut task = Task::new(1, TaskKind::InstallMods, "x");
        task.apply(&Progress::StageStart {
            stage: Stage::Files,
            total: 2,
        });
        task.apply(&Progress::FileStart {
            path: "a.jar".into(),
            total_bytes: Some(100),
        });
        task.apply(&Progress::Bytes { delta: 50 });
        assert_eq!(task.file_done, 50);
        assert_eq!(task.file_total, Some(100));
        assert_eq!(task.file_fraction(), Some(0.5));
        // 2 个文件，第一个下了一半 → 0.5 / 2。
        assert!((task.fraction() - 0.25).abs() < 1e-6);
        task.apply(&Progress::FileDone {
            path: "a.jar".into(),
            ok: true,
            skipped: false,
        });
        assert_eq!(task.file_done, 0);
        assert_eq!(task.file_total, None);
        assert_eq!(task.file_fraction(), None);
        assert!((task.fraction() - 0.5).abs() < 1e-6);
    }

    /// 同一个文件换源重试：这一文件的字节数从 0 重算，整批累计保留。
    #[test]
    fn retry_resets_only_the_current_file() {
        let mut task = Task::new(1, TaskKind::DownloadAssets, "x");
        task.apply(&Progress::StageStart {
            stage: Stage::Assets,
            total: 2,
        });
        task.apply(&Progress::FileStart {
            path: "a".into(),
            total_bytes: Some(100),
        });
        task.apply(&Progress::Bytes { delta: 40 });
        task.apply(&Progress::FileStart {
            path: "a".into(),
            total_bytes: Some(120),
        });
        assert_eq!(task.file_done, 0);
        assert_eq!(task.file_total, Some(120));
        assert_eq!(task.bytes, 40);
    }

    /// 没有 Content-Length（总量未知）时不能把进度条写成满格，也不能崩。
    #[test]
    fn unknown_file_size_keeps_fraction_at_file_level_zero() {
        let mut task = Task::new(1, TaskKind::InstallMods, "x");
        task.apply(&Progress::StageStart {
            stage: Stage::Files,
            total: 1,
        });
        task.apply(&Progress::FileStart {
            path: "a.jar".into(),
            total_bytes: None,
        });
        task.apply(&Progress::Bytes { delta: 10 });
        assert_eq!(task.file_fraction(), None);
        assert_eq!(task.fraction(), 0.0);
        // 元数据阶段没有文件数：进度条比例保持 0，但副标题要有阶段名。
        task.apply(&Progress::StageStart {
            stage: Stage::Meta,
            total: 0,
        });
        assert_eq!(task.fraction(), 0.0);
        assert!(task.subtitle().starts_with(Stage::Meta.label()));
    }

    /// 副标题在下载中要写出当前文件和「已下 / 总量」，用户在弹层里就看得到字节进度。
    #[test]
    fn subtitle_shows_current_file_bytes() {
        let mut task = Task::new(1, TaskKind::InstallMods, "x");
        task.apply(&Progress::StageStart {
            stage: Stage::Files,
            total: 1,
        });
        task.apply(&Progress::FileStart {
            path: "mods/foo.jar".into(),
            total_bytes: Some(2 * 1024 * 1024),
        });
        task.apply(&Progress::Bytes { delta: 1024 * 1024 });
        let subtitle = task.subtitle();
        assert!(subtitle.contains("1.0 MB / 2.0 MB"), "{subtitle}");
        assert!(subtitle.contains("foo.jar"), "{subtitle}");
    }

    /// 断流重连：副标题要写出「重试 2/3」，重试清掉的只是当前文件的字节。
    #[test]
    fn retry_is_visible_and_resets_current_file() {
        let mut task = Task::new(1, TaskKind::InstallMods, "x");
        task.apply(&Progress::StageStart {
            stage: Stage::Files,
            total: 2,
        });
        task.apply(&Progress::FileStart {
            path: "Iris Shaders.jar".into(),
            total_bytes: Some(1024),
        });
        task.apply(&Progress::Bytes { delta: 640 });
        assert_eq!(task.attempt, 1);
        task.apply(&Progress::Retrying { attempt: 2 });
        assert_eq!(task.attempt, 2);
        assert_eq!(task.file_done, 0);
        assert_eq!(task.file_total, Some(1024));
        assert!(task.subtitle().contains("重试 2/3"), "{}", task.subtitle());
        // 换源后重新下完，attempt 回到 1，副标题不再提示重试。
        task.apply(&Progress::FileStart {
            path: "Iris Shaders.jar".into(),
            total_bytes: Some(1024),
        });
        task.apply(&Progress::FileDone {
            path: "Iris Shaders.jar".into(),
            ok: true,
            skipped: false,
        });
        assert_eq!(task.attempt, 1);
        assert!(!task.subtitle().contains("重试"));
    }

    #[test]
    fn sizes_and_durations_are_human_readable() {
        assert_eq!(format_size(512.0), "512 B");
        assert_eq!(format_size(1536.0), "1.5 KB");
        assert_eq!(format_duration(Duration::from_secs(12)), "12 秒");
        assert_eq!(format_duration(Duration::from_secs(200)), "3 分 20 秒");
        assert_eq!(format_duration(Duration::from_secs(3720)), "1 小时 2 分");
    }

    #[test]
    fn counting_tasks_track_progress_and_current_item() {
        let mut task = Task::new(1, TaskKind::CheckModUpdates, "demo");
        task.start_counting(3);
        assert_eq!(task.total, 3);
        assert!((task.fraction() - 0.0).abs() < 1e-6);
        task.set_current("sodium.jar");
        assert_eq!(task.current_file.as_deref(), Some("sodium.jar"));
        task.advance();
        task.advance();
        assert_eq!(task.done, 2);
        // 重复计数也不能越过总量。
        task.advance();
        task.advance();
        assert_eq!(task.done, 3);
        assert!((task.fraction() - 1.0).abs() < 1e-6);
        assert_eq!(format_duration_ago(Duration::from_secs(5)), "刚刚");
        assert_eq!(format_duration_ago(Duration::from_secs(180)), "3 分钟前");
    }

    #[test]
    fn short_name_keeps_two_segments() {
        assert_eq!(short_name("libraries/a/b/c.jar"), "b/c.jar");
        assert_eq!(short_name("c.jar"), "c.jar");
    }

    #[test]
    fn finished_tasks_auto_remove_after_linger() {
        let mut task = Task::new(1, TaskKind::Run, "x");
        task.state = TaskState::Succeeded;
        task.ended = Some(Instant::now() - LINGER - Duration::from_secs(1));
        assert!(task.should_auto_remove(Instant::now()));
        let mut failed = Task::new(2, TaskKind::Run, "y");
        failed.state = TaskState::Failed;
        assert!(!failed.should_auto_remove(Instant::now()));
    }

    #[test]
    fn chip_priority_failure_beats_running_but_keeps_both() {
        assert_eq!(
            chip_label(2, 1),
            (ChipKind::Danger, "2 个进行中 · 1 个失败".to_owned())
        );
        assert_eq!(
            chip_label(0, 1),
            (ChipKind::Danger, "1 个任务失败".to_owned())
        );
    }

    #[test]
    fn chip_shows_running_count() {
        assert_eq!(
            chip_label(3, 0),
            (ChipKind::Accent, "3 个任务进行中".to_owned())
        );
    }

    #[test]
    fn chip_idle_when_nothing() {
        assert_eq!(chip_label(0, 0), (ChipKind::Idle, "暂无任务".to_owned()));
    }
}
