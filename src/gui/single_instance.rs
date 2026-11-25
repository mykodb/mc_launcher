//! 单实例：第二个 GUI 进程不能开窗，只能把第一个叫出来。
//!
//! 判定顺序（和 `docs/GUI规划.md` 里那张表一致）：
//!
//! 1. 拿到 `data/.gui.lock` → 我是唯一的界面，清掉残留的 socket 再重新 bind；
//! 2. 拿不到锁，但 socket 能连上 → 发一句 `{"cmd":"show"}`，退出码 0；
//! 3. 拿不到锁，连了一秒还是连不上 → 八成前一个进程正在启动，提示后退出 1；
//! 4. 锁文件里没内容 → 异常情况，按 3 处理。

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use fs4::fs_std::FileExt;

use crate::Paths;

/// 启动结果。
pub enum Start {
    /// 自己是唯一的界面。
    Primary {
        _lock: GuiLock,
        listener: UnixListener,
        socket: PathBuf,
    },
    /// 已经有一个界面在跑，并且已经把它叫出来了。
    Woke,
}

/// `data/.gui.lock` 的持有者。Drop 时解锁。
pub struct GuiLock {
    file: std::fs::File,
    path: PathBuf,
}

impl Drop for GuiLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = FileExt::unlock(&self.file);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn try_lock(path: &Path) -> Result<Option<GuiLock>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    if !file.try_lock_exclusive().unwrap_or(false) {
        return Ok(None);
    }
    file.set_len(0).ok();
    let _ = writeln!(file, "{}", std::process::id());
    Ok(Some(GuiLock {
        file,
        path: path.to_path_buf(),
    }))
}

/// 向已经在跑的界面发"出来"。
fn wake(socket: &Path) -> Result<()> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("failed to connect to {}", socket.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(b"{\"cmd\":\"show\"}\n")?;
    stream.flush()?;
    Ok(())
}

/// 判定这次启动该干什么。
pub fn claim(paths: &Paths) -> Result<Start> {
    let lock_path = paths.gui_lock_file();
    let socket = paths.gui_socket();

    match try_lock(&lock_path)? {
        Some(lock) => {
            // 上一个进程可能是被杀掉的，socket 文件还在。
            let _ = std::fs::remove_file(&socket);
            let listener = UnixListener::bind(&socket)
                .with_context(|| format!("failed to bind {}", socket.display()))?;
            Ok(Start::Primary {
                _lock: lock,
                listener,
                socket,
            })
        }
        None => {
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                match wake(&socket) {
                    Ok(()) => return Ok(Start::Woke),
                    Err(err) => {
                        if Instant::now() >= deadline {
                            let holder = std::fs::read_to_string(&lock_path).unwrap_or_default();
                            let holder = holder.trim();
                            if holder.is_empty() {
                                bail!("界面已经有一个在跑，但它没有响应（锁文件是空的）");
                            }
                            bail!("界面已经有一个在跑（pid {holder}），但它没有响应；本次启动放弃");
                        }
                        let _ = err;
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        }
    }
}

/// 在后台线程里等唤醒请求。
pub fn serve(listener: UnixListener, tx: Sender<()>) {
    std::thread::Builder::new()
        .name("mc-launcher-gui-wake".to_owned())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    continue;
                };
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                if line.contains("\"show\"") {
                    if tx.send(()).is_err() {
                        break;
                    }
                    // 上一条命令是第二个进程发来的，界面要立刻从托盘里出来。
                    crate::gui::request_repaint();
                }
            }
        })
        .ok();
}

/// 停止监听并删掉 socket 文件。
pub fn shutdown(socket: &Path) {
    let _ = std::fs::remove_file(socket);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(tag: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!(
            "mc-launcher-single-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Paths {
            config_dir: dir.clone(),
            data_dir: dir,
        }
    }

    #[test]
    fn second_claim_wakes_the_first() {
        let paths = temp_paths("wake");
        let Start::Primary {
            _lock: _keep,
            listener,
            ..
        } = claim(&paths).unwrap()
        else {
            panic!("first claim should be primary");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        serve(listener, tx);
        // 第二个进程（这里用同一个进程再调一次，锁被第一条占着）应该叫醒第一个。
        assert!(matches!(claim(&paths).unwrap(), Start::Woke));
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn stale_socket_is_replaced() {
        let paths = temp_paths("stale");
        std::fs::write(paths.gui_socket(), b"junk").unwrap();
        let Start::Primary { socket, .. } = claim(&paths).unwrap() else {
            panic!("should be primary");
        };
        assert!(socket.exists());
    }
}
