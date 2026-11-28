use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;

use super::MarketVersion;
use crate::core::download::hex_lower;
use crate::core::paths::safe_file_name;

/// 下载模组文件的最大尝试次数。CDN 偶尔在 TLS 握手里就被断开（用户网络里很常见），
/// 重试一次基本都能过；再失败才把原始错误交给用户，别让人为了一个抖动重新点一遍。
const DOWNLOAD_ATTEMPTS: u64 = 3;

/// 第 n 次重试前的等待：夹在 0.5–2 秒之间，避免「立刻重连又被断开」。
const DOWNLOAD_BACKOFF: Duration = Duration::from_millis(600);

/// 下载一个版本并落进实例的 `mods/`，返回落盘路径和实际 sha1。
///
/// 响应体边收边写 `tmp_dir` 下的 `<文件名>.part`，顺带增量算 sha1，不整份读进
/// 内存；写完 `sync_all`、和版本声明的 sha1 比对通过后才 rename 进 `mods/`。
/// `tmp_dir` 传实例的 `<instance>/.mc_launcher/tmp`，和 `mods/` 同文件系统，
/// rename 才是原子的。并发保护由调用方负责（先拿 mods 数据锁）。
pub async fn install_version(
    version: &MarketVersion,
    mods_dir: &Path,
    tmp_dir: &Path,
    reporter: &crate::core::progress::Reporter,
    cancel: &crate::core::progress::Cancel,
) -> Result<(PathBuf, String)> {
    // 平台返回的文件名只能当单个文件名用，不能借 `/`、`..` 写到 mods/ 外面。
    let file_name = safe_file_name(&version.file_name)
        .with_context(|| format!("下载文件名非法：{}", version.file_name))?;
    std::fs::create_dir_all(mods_dir)
        .with_context(|| format!("创建目录失败：{}", mods_dir.display()))?;
    let target = mods_dir.join(&file_name);
    // 先查一次：目标已存在就没必要把几十 MB 下下来。
    ensure_target_absent(&target, &file_name)?;
    std::fs::create_dir_all(tmp_dir)
        .with_context(|| format!("创建临时目录失败：{}", tmp_dir.display()))?;
    // 临时文件放在实例目录的 .mc_launcher/tmp 下，不要污染 mods/（那里会被当成模组扫描，
    // 下载失败时还会留下垃圾）。
    let temp = tmp_dir.join(format!("{file_name}.part"));
    // 报错返回、任务被取消（future 被 drop）都靠它清掉半截文件。
    let mut guard = TempGuard::new(temp.clone());

    let client = download_client()?;
    let response = client
        .get(&version.download_url)
        .send()
        .await
        .with_context(|| format!("下载模组失败：{}", version.download_url))?;
    let status = response.status();
    if !status.is_success() {
        bail!("下载模组失败：{file_name} 返回 HTTP {status}，请稍后重试。");
    }
    // 先报这个文件的总字节（有的 CDN 不给 Content-Length，界面就只显示已下载量）；
    // 再交给流式写入逐块报 Bytes，任务面板据此画单文件进度条和速度。
    reporter.send(crate::core::progress::Progress::FileStart {
        path: file_name.clone(),
        total_bytes: response.content_length().or(version.file_size),
    });
    let (_, actual) = match stream_to_temp(response.bytes_stream(), &temp, reporter, cancel).await {
        Ok(done) => done,
        Err(err) if cancel.is_cancelled() => return Err(err),
        Err(err) => {
            // 响应体读到一半断了（`peer closed connection without sending TLS
            // close_notify`、`unexpected eof` 都是这种）：换一次连接重来，不清进度，
            // 每个 chunk 的 Bytes 接着累加，界面上只是速度短暂掉一下。
            return retry_download(
                &version.download_url,
                &file_name,
                &temp,
                reporter,
                cancel,
                err,
            )
            .await
            .map(|sha1| (target, sha1));
        }
    };
    verify_sha1(&actual, version.sha1.as_deref(), &file_name)?;

    // 下载期间目标可能被别的操作创建出来（虽然调用方持锁，仍再查一次兜底）：
    // rename 之前确认不存在，不能悄悄覆盖用户已有的同名文件。
    ensure_target_absent(&target, &file_name)?;
    tokio::fs::rename(&temp, &target)
        .await
        .with_context(|| format!("改名失败：{} -> {}", temp.display(), target.display()))?;
    guard.disarm();
    Ok((target, actual))
}

/// 断流后重下整个文件（最多 [`DOWNLOAD_ATTEMPTS`] 次），返回实际 sha1。
///
/// 半截文件用临时文件重新写，不追加；每次失败都重连，不在原连接上重试。
async fn retry_download(
    url: &str,
    file_name: &str,
    temp: &Path,
    reporter: &crate::core::progress::Reporter,
    cancel: &crate::core::progress::Cancel,
    first_error: anyhow::Error,
) -> Result<String> {
    let mut last_error = format!("{first_error:#}");
    for attempt in 2..=DOWNLOAD_ATTEMPTS {
        tracing::warn!(file = file_name, attempt, error = %last_error, "mod download interrupted, retrying");
        // 重试前知会任务：界面副标题会显示「第 2 次尝试」，不是卡住。
        reporter.send(crate::core::progress::Progress::Retrying {
            attempt: attempt as u32,
        });
        tokio::time::sleep(DOWNLOAD_BACKOFF * (attempt as u32)).await;
        cancel.check()?;
        let client = download_client()?;
        let response = match client.get(url).send().await {
            Ok(response) => response,
            Err(err) => {
                last_error = format!("{}", err.without_url());
                continue;
            }
        };
        let status = response.status();
        if !status.is_success() {
            last_error = format!("HTTP {status}");
            continue;
        }
        reporter.send(crate::core::progress::Progress::FileStart {
            path: file_name.to_owned(),
            total_bytes: response.content_length(),
        });
        match stream_to_temp(response.bytes_stream(), temp, reporter, cancel).await {
            Ok((_, sha1)) => return Ok(sha1),
            Err(err) if cancel.is_cancelled() => return Err(err),
            Err(err) => last_error = format!("{err:#}"),
        }
    }
    bail!(
        "下载失败（重试 {} 次仍断流）：{file_name}\n{last_error}",
        DOWNLOAD_ATTEMPTS - 1
    )
}

/// 目标已存在时报一条能直接指导用户处理的错误。
fn ensure_target_absent(target: &Path, file_name: &str) -> Result<()> {
    if target.exists() {
        bail!("安装失败：{file_name} 已存在同名文件，先删除或改名再装。");
    }
    Ok(())
}

/// 和版本声明的 sha1 比对；版本没声明就跳过校验。
fn verify_sha1(actual: &str, expected: Option<&str>, file_name: &str) -> Result<()> {
    if let Some(expected) = expected
        && !actual.eq_ignore_ascii_case(expected)
    {
        bail!("文件校验失败（sha1 不一致），可能下载不完整，请重试：{file_name}");
    }
    Ok(())
}

/// 把响应体分块写进 `temp` 并增量算 sha1，返回（字节数，sha1 十六进制串）。
///
/// 泛型是为了单测能直接喂一个内存里的块流，不必起 HTTP 服务。
async fn stream_to_temp<S, B, E>(
    stream: S,
    temp: &Path,
    reporter: &crate::core::progress::Reporter,
    cancel: &crate::core::progress::Cancel,
) -> Result<(u64, String)>
where
    S: futures_util::Stream<Item = std::result::Result<B, E>>,
    B: AsRef<[u8]>,
    E: std::error::Error + Send + Sync + 'static,
{
    let mut file = tokio::fs::File::create(temp)
        .await
        .with_context(|| format!("创建临时文件失败：{}", temp.display()))?;
    let mut hasher = Sha1::new();
    let mut written = 0u64;
    let mut stream = std::pin::pin!(stream);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(anyhow::Error::new)
            .context("下载响应读取失败")?;
        let bytes = chunk.as_ref();
        file.write_all(bytes)
            .await
            .with_context(|| format!("写临时文件失败：{}", temp.display()))?;
        hasher.update(bytes);
        written += bytes.len() as u64;
        // 边下边报：任务面板靠这个算速度和剩余时间。
        reporter.send(crate::core::progress::Progress::Bytes {
            delta: bytes.len() as u64,
        });
        // 每个 chunk 查一次取消，几十 MB 的 jar 也能及时停下。
        cancel.check()?;
    }
    file.flush()
        .await
        .with_context(|| format!("刷新临时文件失败：{}", temp.display()))?;
    // 落盘后再校验/rename：进程现在就崩，mods/ 里也不会出现半截 jar。
    file.sync_all()
        .await
        .with_context(|| format!("临时文件刷盘失败：{}", temp.display()))?;
    Ok((written, hex_lower(hasher.finalize().as_slice())))
}

/// 临时文件守卫：正常 rename 进 `mods/` 后 [`disarm`](TempGuard::disarm)，
/// 其余路径（报错返回、future 被取消 drop）都在 Drop 里把半截文件删掉。
struct TempGuard {
    path: PathBuf,
    armed: bool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            // Drop 里不能 await；删一个小文件用同步接口，代价可以忽略。
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 下载文件用的大超时客户端（模组 jar 可能上百 MB）。
fn download_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    // 模组 jar 直连 CDN（国内访问 forgecdn / modrinth 的 CDN 本来就快），
    // 不走系统代理：否则会被代理规则绕到国外节点，速度慢还容易在 TLS 里被断开。
    match CLIENT.get_or_init(|| {
        crate::core::http::client_with_connect_timeout(
            crate::core::http::Proxy::Bypass,
            Duration::from_secs(600),
            Duration::from_secs(15),
        )
        .map_err(|err| format!("http client init failed: {err:#}"))
    }) {
        Ok(client) => Ok(client),
        Err(message) => Err(anyhow::anyhow!("{message}")),
    }
}

// ---------------------------------------------------------------------------
// 跨平台对应关系：同一项目在 Modrinth 与 CurseForge 各有一份发布时，
// 名称和作者都完全一致才认为是同一个项目。找不到或不确定就返回 None。
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个用例一个独立临时目录（不依赖项目里的测试设施）。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mc-launcher-market-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn stream_to_temp_hashes_chunk_by_chunk() {
        let dir = temp_dir("stream");
        let temp = dir.join("demo.jar.part");
        let whole: &[u8] = b"modrinth jar bytes, split into uneven chunks";
        // 不等长分块：验证写盘内容完整、增量 sha1 和整段两次算一致。
        let chunks: Vec<std::result::Result<&[u8], std::io::Error>> =
            vec![Ok(&whole[..3]), Ok(&whole[3..10]), Ok(&whole[10..])];
        // 顺便核对「边下边报」：每个 chunk 都要发一条 Bytes，界面才算得出速度。
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        let sink = seen.clone();
        let reporter = crate::core::progress::Reporter::new(move |progress| {
            if let crate::core::progress::Progress::Bytes { delta } = progress {
                sink.lock().unwrap().push(delta);
            }
        });
        let cancel = crate::core::progress::Cancel::new();
        let (written, actual) = stream_to_temp(
            futures_util::stream::iter(chunks),
            &temp,
            &reporter,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(written, whole.len() as u64);
        assert_eq!(std::fs::read(&temp).unwrap(), whole);
        assert_eq!(actual, crate::core::download::sha1_hex(whole));
        let deltas = seen.lock().unwrap().clone();
        assert_eq!(deltas, vec![3, 7, whole.len() as u64 - 10]);
        assert_eq!(deltas.iter().sum::<u64>(), whole.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 下载途中按下取消：要立刻停下并报错，不能把整份下完。
    #[tokio::test]
    async fn stream_to_temp_honours_cancel() {
        let dir = temp_dir("stream-cancel");
        let temp = dir.join("demo.jar.part");
        let whole: &[u8] = b"cancel me halfway through please";
        let chunks: Vec<std::result::Result<&[u8], std::io::Error>> =
            vec![Ok(&whole[..5]), Ok(&whole[5..])];
        let cancel = crate::core::progress::Cancel::new();
        cancel.cancel();
        let err = stream_to_temp(
            futures_util::stream::iter(chunks),
            &temp,
            &crate::core::progress::Reporter::silent(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("operation cancelled"),
            "{err:#}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_target_is_rejected_with_clear_message() {
        let dir = temp_dir("exists");
        let target = dir.join("sodium.jar");
        std::fs::write(&target, b"old").unwrap();
        let err = ensure_target_absent(&target, "sodium.jar").unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("已存在同名文件，先删除或改名"),
            "unexpected message: {message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha1_verification_handles_mismatch_and_missing() {
        assert!(verify_sha1("aaaa", Some("bbbb"), "demo.jar").is_err());
        // 大小写不同算一致；版本没声明 sha1 就不校验。
        assert!(verify_sha1("ABCD", Some("abcd"), "demo.jar").is_ok());
        assert!(verify_sha1("anything", None, "demo.jar").is_ok());
    }

    #[test]
    fn temp_guard_cleans_up_unless_disarmed() {
        let dir = temp_dir("guard");
        let path = dir.join("demo.jar.part");
        std::fs::write(&path, b"half").unwrap();
        drop(TempGuard::new(path.clone()));
        assert!(!path.exists(), "armed guard should remove the temp file");

        std::fs::write(&path, b"done").unwrap();
        let mut guard = TempGuard::new(path.clone());
        guard.disarm();
        drop(guard);
        assert!(path.exists(), "disarmed guard must keep the file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
