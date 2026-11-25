//! 数据目录写锁。
//!
//! 同一时间只允许一个写操作碰数据目录（下载、解压、写配置都算）。两个用途：
//!
//! 1. 同一个进程里，多个任务不许同时写（进程内 `tokio::sync::Mutex`）；
//! 2. 不同进程之间也不许（GUI 和 CLI 同时开着的时候），用文件锁（`flock` /
//!    `LockFileEx`）。
//!
//! 锁文件本身是否"存在"没有意义——`flock` 是内核对象，进程崩溃时内核会释放它，
//! 文件会留在原地但没人持有。所以判断"有没有人在写"永远以 [`fs4`] 的
//! `try_lock_exclusive` 返回值为准。
//!
//! 用锁的规矩：**只在顶层入口加锁**（CLI 的写命令、GUI 的写任务），不要在里面
//! 再嵌套调用 `acquire`——进程内锁不可重入。

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use fs4::fs_std::FileExt;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::config::Paths;

/// 等另一个进程释放锁的时间上限。
pub const WAIT_LIMIT: Duration = Duration::from_secs(120);
/// 重试间隔。
const RETRY: Duration = Duration::from_secs(2);

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn process_lock() -> &'static Arc<Mutex<()>> {
    static LOCK: OnceLock<Arc<Mutex<()>>> = OnceLock::new();
    LOCK.get_or_init(|| Arc::new(Mutex::new(())))
}

/// 持有期间锁文件里的内容，供等待方读出来写提示。
fn describe(purpose: &str) -> String {
    format!("{} {} {}\n", std::process::id(), purpose, now_secs())
}

/// 读出锁文件里的 `pid purpose since`（可能为空）。
fn read_holder(file: &mut File) -> Option<(u32, String)> {
    let mut text = String::new();
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_to_string(&mut text).ok()?;
    let mut parts = text.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let purpose = parts.next().unwrap_or("unknown").to_string();
    Some((pid, purpose))
}

/// 写锁的守卫：Drop 时解锁并清空文件内容。
#[derive(Debug)]
pub struct LockGuard {
    file: File,
    /// 进程内排队用的许可，保证同一进程不会有第二个写操作。
    _permit: OwnedMutexGuard<()>,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.flush();
        let _ = FileExt::unlock(&self.file);
    }
}

fn open_lock(path: &PathBuf) -> Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory: {}", parent.display()))?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("failed to open lock file: {}", path.display()))
}

/// 拿数据写锁，拿不到就排队等（最多 [`WAIT_LIMIT`]）。
pub async fn acquire(paths: &Paths, purpose: &str) -> Result<LockGuard> {
    let permit = process_lock().clone().lock_owned().await;
    let path = paths.lock_file();
    let started = Instant::now();
    let mut announced = false;
    loop {
        let mut file = open_lock(&path)?;
        if file.try_lock_exclusive().unwrap_or(false) {
            file.set_len(0).ok();
            file.seek(SeekFrom::Start(0)).ok();
            let _ = file.write_all(describe(purpose).as_bytes());
            let _ = file.flush();
            return Ok(LockGuard {
                file,
                _permit: permit,
            });
        }
        if started.elapsed() > WAIT_LIMIT {
            let holder = read_holder(&mut file)
                .map(|(pid, purpose)| format!("（pid {pid}，{purpose}）"))
                .unwrap_or_default();
            bail!("等待另一个进程释放数据目录超时{holder}");
        }
        if !announced {
            announced = true;
            if let Some((pid, other)) = read_holder(&mut file) {
                tracing::info!(pid, purpose = %other, "data directory is locked by another process, waiting");
            }
        }
        drop(file);
        tokio::time::sleep(RETRY).await;
    }
}

/// 试一下，不排队。拿不到返回 `None`。
pub fn try_acquire(paths: &Paths, purpose: &str) -> Result<Option<LockGuard>> {
    let Ok(permit) = process_lock().clone().try_lock_owned() else {
        return Ok(None);
    };
    let path = paths.lock_file();
    let mut file = open_lock(&path)?;
    if !file.try_lock_exclusive().unwrap_or(false) {
        return Ok(None);
    }
    file.set_len(0).ok();
    file.seek(SeekFrom::Start(0)).ok();
    let _ = file.write_all(describe(purpose).as_bytes());
    let _ = file.flush();
    Ok(Some(LockGuard {
        file,
        _permit: permit,
    }))
}

/// 谁持有写锁（只读，用于界面提示）。
pub fn holder(paths: &Paths) -> Option<(u32, String)> {
    let mut file = open_lock(&paths.lock_file()).ok()?;
    if file.try_lock_exclusive().unwrap_or(true) {
        // 我们拿到了，说明没人持有；立刻放掉。
        let _ = FileExt::unlock(&file);
        return None;
    }
    read_holder(&mut file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 进程内锁是全局的，测试之间必须串行，否则互相抢。
    fn serialize() -> std::sync::MutexGuard<'static, ()> {
        static TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TEST.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_paths(tag: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!(
            "mc-launcher-lock-{}-{}-{}",
            tag,
            std::process::id(),
            now_secs()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Paths {
            config_dir: dir.clone(),
            data_dir: dir,
        }
    }

    #[test]
    fn second_try_acquire_fails_until_first_is_dropped() {
        let _serial = serialize();
        let paths = temp_paths("exclusive");
        let guard = try_acquire(&paths, "test").unwrap().expect("first");
        assert!(try_acquire(&paths, "test").unwrap().is_none());
        drop(guard);
        assert!(try_acquire(&paths, "test").unwrap().is_some());
    }

    #[test]
    fn file_lock_blocks_an_independent_file_handle() {
        let _serial = serialize();
        let paths = temp_paths("flock");
        let guard = try_acquire(&paths, "download").unwrap().expect("first");
        // 独立打开同一文件，应该拿不到（flock 跟 open file description 走）。
        let mut other = OpenOptions::new()
            .read(true)
            .write(true)
            .open(paths.lock_file())
            .unwrap();
        assert!(!other.try_lock_exclusive().unwrap_or(false));
        // 内容能读出 pid 与用途。
        let holder = read_holder(&mut other).expect("holder info");
        assert_eq!(holder.0, std::process::id());
        assert_eq!(holder.1, "download");
        drop(guard);
        assert!(other.try_lock_exclusive().unwrap_or(false));
    }

    #[test]
    fn dropping_guard_clears_holder_info() {
        let _serial = serialize();
        let paths = temp_paths("clear");
        let guard = try_acquire(&paths, "install").unwrap().expect("first");
        drop(guard);
        assert!(holder(&paths).is_none());
    }

    #[tokio::test]
    // 测试里用同一把全局串行锁是特意的；单线程运行时不会真死锁。
    #[allow(clippy::await_holding_lock)]
    async fn acquire_returns_immediately_when_free() {
        let _serial = serialize();
        let paths = temp_paths("async");
        let guard = acquire(&paths, "async").await.unwrap();
        drop(guard);
    }
}
