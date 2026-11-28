use std::time::Duration;

use anyhow::Result;

use crate::core::instance::LoaderKind;

/// 代理环境的处理（重要）：
///
/// 两个 HTTP 客户端都显式 `.no_proxy()`。Clash / v2ray 这类客户端默认会把「没匹配到规则」
/// 的域名丢给国外节点「加速」，`mod.mcimirror.top`（国内镜像）和 `forgecdn.net`（源站直连
/// 就够快）一旦被这么绕一圈，速度只会更慢、还更容易被中途断 TLS。市场接口和模组下载
/// 全都直连，不读 `HTTP(S)_PROXY`；要代理的（GitHub、登录等）仍走系统代理。
/// CurseForge 那套接口的根地址（MCIM 镜像，不需要 key）。
pub(super) const CURSEFORGE_BASE: &str = "https://mod.mcimirror.top/curseforge";

/// Modrinth v2 的根地址（同一个镜像）。
pub(super) const MODRINTH_BASE: &str = "https://mod.mcimirror.top/modrinth";

pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// CurseForge 单请求给它更长的读超时（镜像传 CF 的大响应比较慢）。
pub(super) const CURSEFORGE_TIMEOUT: Duration = Duration::from_secs(40);

pub(super) fn client() -> Result<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    // 访问的是境内镜像，绕过系统代理：走代理只会被绕到境外节点，更慢。
    let client = crate::core::http::client(crate::core::http::Proxy::Bypass, REQUEST_TIMEOUT)?;
    Ok(CLIENT.get_or_init(|| client))
}

/// 发请求，遇到传输层错误重试两次（镜像偶尔会断连接），错误里去掉超长 URL。
pub(super) async fn send_retry<F>(build: F, attempts: u64) -> Result<reqwest::Response>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let mut last: Option<String> = None;
    for attempt in 0..attempts.max(1) {
        match build().send().await {
            Ok(response) => {
                let status = response.status();
                // 镜像偶尔 5xx / 429，退一步再试；其余状态交给调用方判断。
                let retryable =
                    status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
                if retryable && attempt < 1 {
                    last = Some(format!("HTTP {status}"));
                    tokio::time::sleep(std::time::Duration::from_millis(250 * (attempt + 1))).await;
                    continue;
                }
                return Ok(response);
            }
            Err(err) => {
                last = Some(format!("{}", err.without_url()));
                tokio::time::sleep(std::time::Duration::from_millis(250 * (attempt + 1))).await;
            }
        }
    }
    Err(anyhow::anyhow!(
        "网络请求失败：{}",
        last.unwrap_or_else(|| "未知原因".to_owned())
    ))
}

pub(super) fn loader_slug(loader: LoaderKind) -> Option<&'static str> {
    match loader {
        LoaderKind::None => None,
        LoaderKind::Fabric => Some("fabric"),
        LoaderKind::Quilt => Some("quilt"),
        LoaderKind::NeoForge => Some("neoforge"),
        LoaderKind::Forge => Some("forge"),
    }
}

pub(super) fn curseforge_loader(loader: LoaderKind) -> Option<&'static str> {
    // 1=Forge，4=Fabric，5=Quilt，6=NeoForge
    match loader {
        LoaderKind::None => None,
        LoaderKind::Forge => Some("1"),
        LoaderKind::Fabric => Some("4"),
        LoaderKind::Quilt => Some("5"),
        LoaderKind::NeoForge => Some("6"),
    }
}
