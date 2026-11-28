//! 启动器核心：所有业务逻辑（元数据、下载、实例、启动、加载器、mods…）。
//!
//! 这里只依赖文件系统和网络，不认识命令行参数，也不直接打印给用户看；
//! 想让界面看到「进度」的地方用 [`progress::Reporter`] 交出去，展示层在
//! [`crate::cli`]（以后还有 GUI）。写数据目录的互斥用 [`lock::acquire`]。等拆 workspace 时，这一层直接
//! 变成 `core` 包，纯逻辑的那部分（版本模型、rules、参数、镜像映射）再拆成
//! `mcmeta` 包。

pub mod assets;
pub mod auth;
pub mod config;
pub mod download;
pub mod http;
pub mod i18n;
pub mod identify;
pub mod install;
pub mod instance;
pub mod java;
pub mod launch;
pub mod loader;
pub mod loader_cache;
pub mod lock;
pub mod logging;
pub mod market;
pub mod meta;
pub mod modpack;
pub mod mods;
pub mod paths;
pub mod platform;
pub mod progress;
pub mod relations;
pub mod runtime;
pub mod version;

use anyhow::Result;

/// 把一段同步重活放到 tokio 的阻塞线程池里跑，别占着 async worker。
///
/// 读大文件、算哈希/指纹、解压 zip、遍历几万个文件这类操作在 worker 线程上
/// 同步执行会卡住同一 runtime 上的其它任务，统一从这里进 `spawn_blocking`。
/// `label` 用来在任务 panic / 被取消时给出能定位的中文错误。
pub(crate) async fn run_blocking<T, F>(label: &str, work: F) -> Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| anyhow::anyhow!("{label}的后台线程异常退出：{err}"))
}
