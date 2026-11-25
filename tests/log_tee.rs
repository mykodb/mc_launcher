//! 日志 tee 的集成测试：拿 `/bin/sh` 冒充 java，验证进程输出同时进日志文件和进度回调。
//!
//! 覆盖 CLI 走的 `run`（静默）和 GUI 走的 `spawn_with`（管道 + 逐行 tee）两条路径。

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::TempDir;
use mc_launcher::core::launch::{LaunchPlan, log_file, run, spawn_with};
use mc_launcher::core::progress::{GameStream, Progress, Reporter};
use mc_launcher::{Paths, Platform};

fn linux() -> Platform {
    Platform::detect("linux", "x86_64").expect("linux platform")
}

fn script_plan(paths: &Paths, dir: &Path) -> LaunchPlan {
    LaunchPlan {
        java: PathBuf::from("/bin/sh"),
        wrapper: Vec::new(),
        args: vec![
            "-c".to_owned(),
            "echo hello-stdout; echo hello-stderr >&2; exit 3".to_owned(),
        ],
        working_dir: dir.to_path_buf(),
        log_file: log_file(paths, "26.3"),
        env: Vec::new(),
        platform: linux(),
    }
}

#[test]
fn log_file_names_include_version_and_stay_under_logs_dir() {
    let temp = TempDir::new("tee-name");
    let paths = temp.paths();
    let log = log_file(&paths, "1.12.2");

    assert_eq!(log, paths.logs_dir().join("instances").join("1.12.2.log"));
    assert!(
        log.starts_with(paths.logs_dir()),
        "log should live in logs/: {}",
        log.display()
    );
}

#[tokio::test]
async fn env_entries_reach_the_game_process() {
    let temp = TempDir::new("tee-env");
    let paths = temp.paths();
    let mut plan = script_plan(&paths, temp.path());
    plan.args = vec!["-c".to_owned(), "echo env=$MC_LAUNCHER_TEST_ENV".to_owned()];
    plan.env = vec!["MC_LAUNCHER_TEST_ENV=hello-env".to_owned()];

    run(&plan).await.expect("run fake java");
    let text = std::fs::read_to_string(&plan.log_file).expect("log file written");
    assert!(
        text.contains("env=hello-env"),
        "env did not reach the process: {text}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn run_writes_both_streams_to_the_log_file() {
    let temp = TempDir::new("tee-run");
    let paths = temp.paths();
    let plan = script_plan(&paths, temp.path());

    let status = run(&plan).await.expect("run fake java");
    assert_eq!(status.code(), Some(3), "exit code should be passed through");

    let text = std::fs::read_to_string(&plan.log_file).expect("log file written");
    assert!(text.contains("hello-stdout"), "log was: {text}");
    assert!(text.contains("hello-stderr"), "log was: {text}");
}

#[cfg(unix)]
#[tokio::test]
async fn spawn_with_tees_lines_and_still_writes_the_file() {
    let temp = TempDir::new("tee-spawn");
    let paths = temp.paths();
    let plan = script_plan(&paths, temp.path());

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let reporter = Reporter::new(move |progress| {
        if let Progress::GameLine { stream, line } = progress {
            sink.lock().unwrap().push((stream, line));
        }
    });

    let process = spawn_with(&plan, &reporter).await.expect("spawn");
    assert!(process.pid > 0, "pid should be known while running");
    assert_eq!(process.log, plan.log_file);
    let status = process.wait().await.expect("wait");
    assert_eq!(status.code(), Some(3));

    // 文件里两行都在。
    let text = std::fs::read_to_string(&plan.log_file).expect("log file written");
    assert!(text.contains("hello-stdout"), "log was: {text}");
    assert!(text.contains("hello-stderr"), "log was: {text}");

    // 回调收到两行，并且 stdout / stderr 分得开。
    let lines = seen.lock().unwrap().clone();
    assert_eq!(lines.len(), 2, "expected two lines, got {lines:?}");
    assert!(
        lines
            .iter()
            .any(|(stream, line)| *stream == GameStream::Stdout && line.contains("hello-stdout"))
    );
    assert!(
        lines
            .iter()
            .any(|(stream, line)| *stream == GameStream::Stderr && line.contains("hello-stderr"))
    );
}
