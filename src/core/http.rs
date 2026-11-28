//! HTTP 客户端的统一构造。
//!
//! 之前每个模块各建各的 `Client::builder()`（7 处）、各写一份 UA（6 份），最麻烦
//! 的是「要不要走系统代理」这件事散落在各处：境内镜像 `mod.mcimirror.top` 必须
//! 绕过代理，而 [`crate::core::identify`] 漏了 `.no_proxy()`，于是同一个镜像出现
//! 两套代理策略。现在统一从这里取客户端，代理策略由调用方**显式声明**，写错了
//! 也能在类型上看出意图。

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Client;

/// 所有请求共用的 UA。
pub const USER_AGENT: &str = concat!("mc_launcher/", env!("CARGO_PKG_VERSION"));

/// 客户端要不要走系统代理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proxy {
    /// 走系统代理（`reqwest` 默认行为）。
    ///
    /// 官方接口（Mojang / Microsoft）和它们的资源下载都在境外，靠代理才通。
    System,
    /// 绕过系统代理。
    ///
    /// 境内镜像与 CDN 直连用：流量被代理规则绕到境外节点只会更慢，还容易在
    /// TLS 握手里被断开。
    Bypass,
}

impl Proxy {
    fn apply(self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        match self {
            Self::System => builder,
            Self::Bypass => builder.no_proxy(),
        }
    }
}

/// 造一个客户端：统一 UA，`proxy` 决定代理策略。
pub fn client(proxy: Proxy, timeout: Duration) -> Result<Client> {
    proxy
        .apply(
            reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(timeout),
        )
        .build()
        .context("创建 HTTP 客户端失败")
}

/// 同 [`client`]，额外指定连接超时。
///
/// 大文件下载用：连不上要尽快失败，好换下一个源，而不是干等整个读超时。
pub fn client_with_connect_timeout(
    proxy: Proxy,
    timeout: Duration,
    connect: Duration,
) -> Result<Client> {
    proxy
        .apply(
            reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(timeout)
                .connect_timeout(connect),
        )
        .build()
        .context("创建 HTTP 客户端失败")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_carries_crate_version() {
        assert!(USER_AGENT.starts_with("mc_launcher/"));
        assert!(USER_AGENT.contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn both_proxy_modes_build_a_client() {
        // 这里只验证构造不报错、UA 一致；真正的代理行为由 reqwest 决定，
        // 不需要（也没法）在单测里连网验证。
        for proxy in [Proxy::System, Proxy::Bypass] {
            let built = client(proxy, Duration::from_secs(5)).expect("client should build");
            assert!(built.get("https://example.invalid/").build().is_ok());
        }
    }
}
