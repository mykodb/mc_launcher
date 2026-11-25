//! 集成测试的共用脚手架：临时目录 + fixtures 读取。
//!
//! 每个测试文件都会单独编译一份本模块，没用到的 helper 允许空着。

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use mc_launcher::Paths;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// 测试用的临时目录；`Drop` 时整个删掉。
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let unique = format!(
            "mc-launcher-test-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 便携模式：配置和数据在同一个目录，测试里最省事。
    pub fn paths(&self) -> Paths {
        Paths {
            config_dir: self.path.clone(),
            data_dir: self.path.clone(),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 读 `tests/fixtures/<name>.json`，当作从官方清单下载下来的 version json 用。
pub fn fixture(name: &str) -> mc_launcher::VersionJson {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read fixture {}: {err}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("parse fixture {}: {err}", path.display()))
}

/// 断言某个参数出现在参数表里，返回它的位置。
pub fn position_of(args: &[String], needle: &str) -> Option<usize> {
    args.iter().position(|arg| arg == needle)
}

/// 断言 `flag` 后面紧跟 `value`。
pub fn expect_pair(args: &[String], flag: &str, value: &str) {
    match position_of(args, flag) {
        Some(index) => {
            let actual = args.get(index + 1).map(String::as_str);
            assert_eq!(actual, Some(value), "{flag} should be followed by {value}");
        }
        None => panic!("argument {flag} not found in {args:?}"),
    }
}
