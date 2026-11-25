//! 微软正版登录。
//!
//! 整条链路是四步，每一环只认上一环给的票据：
//!
//! 1. **设备码登录（MSA）**：`login.live.com/oauth20_connect.srf` 拿 user_code，让用户在浏览器里输；
//!    然后按 interval 去 `oauth20_token.srf` 轮询，直到用户完成登录拿到 MSA 的 access_token。
//! 2. **Xbox Live 用户认证（XBL）**：用 MSA token 换 Xbox 的 token 和用户哈希（uhs）。
//! 3. **XSTS 授权**：拿 XBL token 换 XSTS token，这里同时能拿到 xuid。
//! 4. **Minecraft Services 登录**：`XBL3.0 x=<uhs>;<xsts>` 换 Minecraft 的 access_token，
//!    再用它查 profile 拿 uuid / 名字。
//!
//! 沿用的是官方启动器那个 Live 应用（client id `00000000402b5328`），
//! 它允许设备码流程，不用自己注册 Azure 应用。

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::core::config::{Paths, atomic_write_private};
use crate::core::progress::Cancel;

/// 官方启动器的 Live 应用 id（公开 client，允许设备码流程）。
pub const CLIENT_ID: &str = "00000000402b5328";
/// MBI_SSL 才能换 Xbox Live 的票据；offline_access 才拿得到 refresh_token。
pub const SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL offline_access";

const DEVICE_CODE_URL: &str = "https://login.live.com/oauth20_connect.srf";
const TOKEN_URL: &str = "https://login.live.com/oauth20_token.srf";
const XBL_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MC_LOGIN_URL: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
const MC_PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";
const MC_ENTITLEMENTS_URL: &str = "https://api.minecraftservices.com/entitlements/mcstore";

const USER_AGENT: &str = concat!("mc_launcher/", env!("CARGO_PKG_VERSION"));
/// Minecraft 的 access token 大约 24 小时过期，提前 5 分钟当过期处理。
const TOKEN_MARGIN_SECS: u64 = 5 * 60;

/// 存进 `accounts.toml` 的账号。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    /// 游戏内名字。
    pub name: String,
    /// 带连字符的 uuid。
    pub uuid: String,
    /// Xbox 用户 id，启动参数 `--xuid` 用。
    #[serde(default)]
    pub xuid: String,
    /// `msa` 或 `legacy`。
    #[serde(default = "default_user_type")]
    pub user_type: String,
    /// 微软发的 refresh token，换新的 MSA token 用。
    #[serde(default)]
    pub refresh_token: String,
    /// Minecraft 的 access token（短命，缓存在这里省一次刷新）。
    #[serde(default)]
    pub access_token: Option<String>,
    /// Minecraft token 的过期时间（unix 秒）。
    #[serde(default)]
    pub expires_at: u64,
}

fn default_user_type() -> String {
    "msa".to_owned()
}

impl Account {
    /// 缓存的 Minecraft token 还能用吗？
    pub fn is_token_valid(&self, now: u64) -> bool {
        self.access_token.is_some() && self.expires_at > now + TOKEN_MARGIN_SECS
    }

    /// 启动参数里的 access token；没有就退回 "0"（离线）。
    pub fn access_token(&self) -> &str {
        self.access_token.as_deref().unwrap_or("0")
    }

    /// 还有多久过期（秒）；已经过期或没有 token 时是 0。
    pub fn token_remaining(&self, now: u64) -> u64 {
        if self.access_token.is_none() {
            return 0;
        }
        self.expires_at.saturating_sub(now)
    }
}

/// `accounts.toml` 的顶层结构。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Accounts {
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// 默认账号的 uuid。
    #[serde(default)]
    pub default: Option<String>,
}

impl Accounts {
    /// 读；文件不存在或坏了都返回空表（正版登录不能因为配置文件坏了就崩）。
    pub fn load(paths: &Paths) -> Self {
        let path = paths.accounts_file();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match toml::from_str(&text) {
            Ok(accounts) => accounts,
            Err(err) => {
                warn!(path = %path.display(), %err, "failed to parse accounts file; treating as signed out");
                Self::default()
            }
        }
    }

    /// 写；账号文件里有 refresh token，必须 0600。
    pub fn save(&self, paths: &Paths) -> Result<()> {
        let path = paths.accounts_file();
        let text = toml::to_string_pretty(self).context("failed to serialize accounts")?;
        atomic_write_private(&path, text.as_bytes())
            .with_context(|| format!("failed to write accounts file: {}", path.display()))?;
        Ok(())
    }

    /// 按 uuid 覆盖或追加，并设成默认。
    pub fn upsert(&mut self, account: Account) {
        self.default = Some(account.uuid.clone());
        match self
            .accounts
            .iter_mut()
            .find(|existing| existing.uuid == account.uuid)
        {
            Some(slot) => *slot = account,
            None => self.accounts.push(account),
        }
    }

    /// 取默认账号；没有默认就看第一个。
    pub fn default_account(&self) -> Option<&Account> {
        self.default
            .as_ref()
            .and_then(|uuid| self.accounts.iter().find(|a| &a.uuid == uuid))
            .or_else(|| self.accounts.first())
    }

    /// 把某个账号设成默认；账号不在表里返回 `false`。
    pub fn set_default(&mut self, uuid: &str) -> bool {
        if !self.accounts.iter().any(|account| account.uuid == uuid) {
            return false;
        }
        self.default = Some(uuid.to_owned());
        true
    }

    /// 删掉一个账号；删的是默认账号时把默认让给剩下的第一个。
    pub fn remove(&mut self, uuid: &str) -> bool {
        let before = self.accounts.len();
        self.accounts.retain(|account| account.uuid != uuid);
        if self.accounts.len() == before {
            return false;
        }
        if self.default.as_deref() == Some(uuid) {
            self.default = self.accounts.first().map(|account| account.uuid.clone());
        }
        true
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn http() -> Result<Client> {
    Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .context("failed to build HTTP client")
}

/// 设备码登录时打印给用户的那几条信息。
#[derive(Debug, Clone)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Debug, Clone)]
pub struct MsaToken {
    access_token: String,
    refresh_token: Option<String>,
}

/// 向微软申请设备码；打印 `user_code` 让用户去浏览器输。
pub async fn start_device_code(client: &Client) -> Result<DeviceCode> {
    let resp = client
        .post(DEVICE_CODE_URL)
        .form(&[
            ("client_id", CLIENT_ID),
            ("scope", SCOPE),
            ("response_type", "device_code"),
        ])
        .send()
        .await
        .context("failed to request Microsoft device code")?;
    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse Microsoft device code response")?;
    if let Some(err) = body.get("error").and_then(|v| v.as_str()) {
        let desc = body
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        bail!("Microsoft refused to issue a device code: {err} {desc}");
    }
    Ok(DeviceCode {
        device_code: body
            .get("device_code")
            .and_then(|v| v.as_str())
            .context("device code response is missing device_code")?
            .to_owned(),
        user_code: body
            .get("user_code")
            .and_then(|v| v.as_str())
            .context("device code response is missing user_code")?
            .to_owned(),
        verification_uri: body
            .get("verification_uri")
            .and_then(|v| v.as_str())
            .unwrap_or("https://www.microsoft.com/link")
            .to_owned(),
        interval: body.get("interval").and_then(|v| v.as_u64()).unwrap_or(5),
        expires_in: body
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(900),
    })
}

/// 轮询直到用户完成登录，或者设备码过期；`cancel` 置位就立刻放弃。
pub async fn poll_msa_token(
    client: &Client,
    code: &DeviceCode,
    cancel: &Cancel,
) -> Result<MsaToken> {
    let start = now();
    let mut interval = code.interval.max(1);
    loop {
        if cancel.is_cancelled() {
            bail!("login cancelled");
        }
        if now().saturating_sub(start) > code.expires_in {
            bail!("device code expired; run login again");
        }
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
        if cancel.is_cancelled() {
            bail!("login cancelled");
        }
        let resp = client
            .post(TOKEN_URL)
            .form(&[
                ("client_id", CLIENT_ID),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", code.device_code.as_str()),
            ])
            .send()
            .await
            .context("failed to poll Microsoft token")?;
        let body: serde_json::Value = resp
            .json()
            .await
            .context("failed to parse Microsoft token response")?;
        match body.get("error").and_then(|v| v.as_str()) {
            None => {
                return Ok(MsaToken {
                    access_token: body
                        .get("access_token")
                        .and_then(|v| v.as_str())
                        .context("token response is missing access_token")?
                        .to_owned(),
                    refresh_token: body
                        .get("refresh_token")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                });
            }
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval += 5;
                continue;
            }
            Some("expired_token") | Some("invalid_grant") => {
                bail!("device code expired or was revoked; run login again")
            }
            Some(other) => {
                let desc = body
                    .get("error_description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                bail!("Microsoft login failed: {other} {desc}");
            }
        }
    }
}

/// 用 refresh token 换新的 MSA token（会顺带轮换 refresh token）。
pub async fn refresh_msa_token(client: &Client, refresh_token: &str) -> Result<MsaToken> {
    let resp = client
        .post(TOKEN_URL)
        .form(&[
            ("client_id", CLIENT_ID),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("scope", SCOPE),
        ])
        .send()
        .await
        .context("failed to refresh Microsoft token")?;
    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse refresh response")?;
    if let Some(err) = body.get("error").and_then(|v| v.as_str()) {
        let desc = body
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        bail!("failed to refresh Microsoft token: {err} {desc}");
    }
    Ok(MsaToken {
        access_token: body
            .get("access_token")
            .and_then(|v| v.as_str())
            .context("refresh response is missing access_token")?
            .to_owned(),
        refresh_token: body
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(str::to_owned),
    })
}

/// MSA token → Xbox Live token + uhs。
async fn xbl_authenticate(client: &Client, msa_token: &str) -> Result<(String, String)> {
    let body = serde_json::json!({
        "Properties": {
            "AuthMethod": "RPS",
            "SiteName": "user.auth.xboxlive.com",
            "RpsTicket": format!("d={msa_token}"),
        },
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT",
    });
    let resp = client
        .post(XBL_URL)
        .json(&body)
        .send()
        .await
        .context("Xbox Live authentication request failed")?;
    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse Xbox Live response")?;
    if !status.is_success() {
        bail!("Xbox Live authentication failed (HTTP {status}): {body}");
    }
    let token = body
        .get("Token")
        .and_then(|v| v.as_str())
        .context("Xbox Live response is missing Token")?
        .to_owned();
    let uhs = body
        .pointer("/DisplayClaims/xui/0/uhs")
        .and_then(|v| v.as_str())
        .context("Xbox Live response is missing uhs")?
        .to_owned();
    Ok((token, uhs))
}

/// XBL token → XSTS token，顺带拿到 xuid。
async fn xsts_authorize(client: &Client, xbl_token: &str) -> Result<(String, String, String)> {
    let body = serde_json::json!({
        "Properties": {
            "SandboxId": "RETAIL",
            "UserTokens": [xbl_token],
        },
        "RelyingParty": "rp://api.minecraftservices.com/",
        "TokenType": "JWT",
    });
    let resp = client
        .post(XSTS_URL)
        .json(&body)
        .send()
        .await
        .context("XSTS authorization request failed")?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.context("failed to parse XSTS response")?;
    if !status.is_success() {
        // XErr 的几个常见码，照着官方文档翻成人话。
        let xerr = body.get("XErr").and_then(|v| v.as_i64()).unwrap_or(0);
        let hint = match xerr {
            2148916233 => {
                "this Microsoft account has no Xbox account; sign in at xbox.com once to create one"
            }
            2148916235 => "Xbox Live is not available in this region",
            2148916236 | 2148916237 => "this account needs adult verification",
            2148916238 => "this is a child account; it must be added to a family group",
            _ => "unknown error",
        };
        bail!("XSTS authorization failed (HTTP {status}, XErr={xerr}: {hint})");
    }
    let token = body
        .get("Token")
        .and_then(|v| v.as_str())
        .context("XSTS response is missing Token")?
        .to_owned();
    let uhs = body
        .pointer("/DisplayClaims/xui/0/uhs")
        .and_then(|v| v.as_str())
        .context("XSTS response is missing uhs")?
        .to_owned();
    let xuid = body
        .pointer("/DisplayClaims/xui/0/xid")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    Ok((token, uhs, xuid))
}

/// XSTS → Minecraft access token（`expires_in` 秒后过期）。
async fn mc_login(client: &Client, uhs: &str, xsts_token: &str) -> Result<(String, u64)> {
    let body = serde_json::json!({
        "identityToken": format!("XBL3.0 x={uhs};{xsts_token}"),
    });
    let resp = client
        .post(MC_LOGIN_URL)
        .json(&body)
        .send()
        .await
        .context("Minecraft login request failed")?;
    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse Minecraft login response")?;
    if !status.is_success() {
        bail!("Minecraft login failed (HTTP {status}): {body}");
    }
    Ok((
        body.get("access_token")
            .and_then(|v| v.as_str())
            .context("Minecraft login response is missing access_token")?
            .to_owned(),
        body.get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(86400),
    ))
}

/// 查 profile：uuid 和游戏内名字。
async fn mc_profile(client: &Client, mc_token: &str) -> Result<(String, String)> {
    let resp = client
        .get(MC_PROFILE_URL)
        .bearer_auth(mc_token)
        .send()
        .await
        .context("failed to query Minecraft profile")?;
    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .await
        .context("failed to parse profile response")?;
    if status == reqwest::StatusCode::NOT_FOUND {
        bail!("this account does not own Minecraft Java Edition (profile 404)");
    }
    if !status.is_success() {
        bail!("failed to query Minecraft profile (HTTP {status}): {body}");
    }
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .context("profile is missing id")?;
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .context("profile is missing name")?;
    Ok((dash_uuid(id), name.to_owned()))
}

/// 顺手查一下授权：没有 Java 版授权也允许启动（可能只是 profile 接口查不到）。
async fn warn_if_no_entitlement(client: &Client, mc_token: &str) {
    let Ok(resp) = client
        .get(MC_ENTITLEMENTS_URL)
        .bearer_auth(mc_token)
        .send()
        .await
    else {
        return;
    };
    let Ok(body) = resp.json::<serde_json::Value>().await else {
        return;
    };
    let empty = body
        .get("items")
        .and_then(|v| v.as_array())
        .is_none_or(|items| items.is_empty());
    if empty {
        warn!(
            "account entitlement list is empty: Minecraft Java Edition may not be owned, and the game may kick you after launch"
        );
    }
}

/// 极简 base64url 解码：JWT 的 payload 用。
fn b64url(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// 从 JWT 的 payload 里取一个字段。Minecraft token 里带着 xuid。
pub fn jwt_claim(token: &str, key: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = b64url(payload)?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims.get(key)?.as_str().map(str::to_owned)
}

/// 启动参数要的 xuid：账号里存了就用，没存就从 Minecraft token 的 JWT 里现抠。
pub fn xuid_of(account: &Account) -> String {
    if !account.xuid.is_empty() {
        return account.xuid.clone();
    }
    account
        .access_token
        .as_deref()
        .and_then(|token| jwt_claim(token, "xuid"))
        .unwrap_or_else(|| "0".to_owned())
}

/// 32 位无连字符的 uuid → 8-4-4-4-12。
pub fn dash_uuid(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| *c != '-').collect();
    if clean.len() != 32 || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return raw.to_owned();
    }
    format!(
        "{}-{}-{}-{}-{}",
        &clean[0..8],
        &clean[8..12],
        &clean[12..16],
        &clean[16..20],
        &clean[20..32]
    )
}

/// 完整跑一遍链路，拿到能启动的账号（refresh_token 由调用方补）。
async fn full_chain(client: &Client, msa_token: &MsaToken) -> Result<Account> {
    let (xbl_token, _) = xbl_authenticate(client, &msa_token.access_token).await?;
    let (xsts_token, uhs, xuid) = xsts_authorize(client, &xbl_token).await?;
    let (mc_token, expires_in) = mc_login(client, &uhs, &xsts_token).await?;
    warn_if_no_entitlement(client, &mc_token).await;
    let (uuid, name) = mc_profile(client, &mc_token).await?;
    info!(name = %name, uuid = %uuid, "Microsoft account login succeeded");
    let xuid = if xuid.is_empty() {
        jwt_claim(&mc_token, "xuid").unwrap_or_default()
    } else {
        xuid
    };
    Ok(Account {
        name,
        uuid,
        xuid,
        user_type: "msa".to_owned(),
        refresh_token: msa_token.refresh_token.clone().unwrap_or_default(),
        access_token: Some(mc_token),
        expires_at: now() + expires_in,
    })
}

/// 一次进行中的设备码登录。
///
/// 拆成两步是为了让界面也能用：`start` 拿到 `user_code` 先显示出来，
/// 用户去浏览器输完，`finish` 才等到账号。CLI 和 GUI 共用这条路径。
pub struct PendingLogin {
    client: Client,
    code: DeviceCode,
}

impl PendingLogin {
    /// 向微软要一个设备码（这一步只发一次请求，很快）。
    pub async fn start() -> Result<Self> {
        let client = http()?;
        let code = start_device_code(&client).await?;
        Ok(Self { client, code })
    }

    /// 给用户看的那几项：输入码、验证地址、有效期。
    pub fn code(&self) -> &DeviceCode {
        &self.code
    }

    /// 等用户输完码，再跑完 XBL → XSTS → Minecraft 整条链。
    pub async fn finish(self, cancel: &Cancel) -> Result<Account> {
        let msa = poll_msa_token(&self.client, &self.code, cancel).await?;
        full_chain(&self.client, &msa).await
    }
}

/// 把登录好的账号写进 `accounts.toml`（并设成默认）。
///
/// 调用方负责先拿数据写锁；这里只做「读-改-写」。
pub fn save_account(paths: &Paths, account: &Account) -> Result<()> {
    paths.ensure()?;
    let mut accounts = Accounts::load(paths);
    accounts.upsert(account.clone());
    accounts.save(paths)
}

/// 用保存的 refresh token 重新走一遍登录，刷新某个账号。
pub async fn refresh_account(paths: &Paths, uuid: &str) -> Result<Account> {
    let mut accounts = Accounts::load(paths);
    let stored = accounts
        .accounts
        .iter()
        .find(|account| account.uuid == uuid)
        .cloned()
        .with_context(|| format!("account not found: {uuid}"))?;
    if stored.refresh_token.is_empty() {
        bail!("this account has no refresh token; sign in again");
    }
    let client = http()?;
    let refreshed = refresh_msa_token(&client, &stored.refresh_token).await?;
    let mut account = full_chain(&client, &refreshed).await?;
    if account.refresh_token.is_empty() {
        account.refresh_token = stored.refresh_token.clone();
    }
    accounts.upsert(account.clone());
    accounts.save(paths)?;
    Ok(account)
}

/// 交互式设备码登录，成功后写进 `accounts.toml`。
pub async fn device_login(paths: &Paths) -> Result<Account> {
    let pending = PendingLogin::start().await?;
    {
        let code = pending.code();
        println!();
        println!("Open this URL in your browser: {}", code.verification_uri);
        println!("Enter this code: {}", code.user_code);
        println!(
            "({} minutes remaining; this continues automatically after you sign in)",
            code.expires_in / 60
        );
        println!();
        crate::core::platform::open_url(&code.verification_uri);
    }

    let account = pending.finish(&Cancel::new()).await?;
    save_account(paths, &account)?;
    info!(file = %paths.accounts_file().display(), "account saved");
    Ok(account)
}

/// 取一个可用的正版账号；token 过期就用 refresh token 换新的。
///
/// 刷新失败只警告并返回 `None`（调用方退回离线），不阻断启动。
pub async fn ensure_account(paths: &Paths) -> Result<Option<Account>> {
    let mut accounts = Accounts::load(paths);
    let Some(stored) = accounts.default_account().cloned() else {
        return Ok(None);
    };
    if stored.is_token_valid(now()) {
        return Ok(Some(stored));
    }
    let client = http()?;
    let refreshed = match refresh_msa_token(&client, &stored.refresh_token).await {
        Ok(token) => token,
        Err(err) => {
            warn!(%err, "failed to refresh Microsoft token; using offline account this time");
            return Ok(None);
        }
    };
    let mut account = match full_chain(&client, &refreshed).await {
        Ok(account) => account,
        Err(err) => {
            warn!(%err, "login failed; using offline account this time");
            return Ok(None);
        }
    };
    if account.refresh_token.is_empty() {
        account.refresh_token = stored.refresh_token.clone();
    }
    accounts.upsert(account.clone());
    if let Err(err) = accounts.save(paths) {
        warn!(%err, "failed to save refreshed account");
    }
    Ok(Some(account))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!(
            "mc_launcher_auth_{tag}_{}_{}",
            std::process::id(),
            now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Paths::resolve_with(Some(&dir)).expect("temp directory should resolve")
    }

    #[test]
    fn dash_uuid_formats_or_passes_through() {
        assert_eq!(
            dash_uuid("5627dd98e6be3c21b8a8e92344183641"),
            "5627dd98-e6be-3c21-b8a8-e92344183641"
        );
        assert_eq!(dash_uuid("not-a-uuid"), "not-a-uuid");
        assert_eq!(
            dash_uuid("5627dd98-e6be-3c21-b8a8-e92344183641"),
            "5627dd98-e6be-3c21-b8a8-e92344183641"
        );
    }

    #[test]
    fn jwt_claim_reads_payload() {
        // {"xuid":"2535434718268334","xid":"2535434718268334"}
        let token = "eyJhbGciOiJSUzI1NiJ9.eyJ4dWlkIjoiMjUzNTQzNDcxODI2ODMzNCIsInhpZCI6IjI1MzU0MzQ3MTgyNjgzMzQifQ.sig";
        assert_eq!(
            jwt_claim(token, "xuid").as_deref(),
            Some("2535434718268334")
        );
        assert_eq!(jwt_claim(token, "nope"), None);
        assert_eq!(jwt_claim("not-a-jwt", "xuid"), None);
    }

    #[test]
    fn token_validity_respects_margin() {
        let account = Account {
            name: "Steve".into(),
            uuid: "5627dd98-e6be-3c21-b8a8-e92344183641".into(),
            xuid: "0".into(),
            user_type: "msa".into(),
            refresh_token: "r".into(),
            access_token: Some("t".into()),
            expires_at: 1000,
        };
        assert!(account.is_token_valid(100));
        // 剩不到 5 分钟就当过期，避免启动一半失效。
        assert!(!account.is_token_valid(800));
        assert!(!account.is_token_valid(2000));
    }

    #[test]
    fn accounts_roundtrip_and_upsert() {
        let paths = temp_home("roundtrip");
        let mut accounts = Accounts::default();
        let account = Account {
            name: "Steve".into(),
            uuid: "5627dd98-e6be-3c21-b8a8-e92344183641".into(),
            xuid: "2535".into(),
            user_type: "msa".into(),
            refresh_token: "refresh".into(),
            access_token: Some("mc".into()),
            expires_at: 42,
        };
        accounts.upsert(account.clone());
        accounts.save(&paths).unwrap();

        let loaded = Accounts::load(&paths);
        assert_eq!(loaded.accounts.len(), 1);
        let active = loaded
            .default_account()
            .expect("should have a default account");
        assert_eq!(active.name, "Steve");
        assert_eq!(active.refresh_token, "refresh");

        // 账号文件是 refresh token，权限必须是 600（Windows 上不检查）。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.accounts_file())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // 同 uuid 再存一次是覆盖，不新增。
        let mut updated = account;
        updated.name = "Alex".into();
        let mut loaded = loaded;
        loaded.upsert(updated);
        assert_eq!(loaded.accounts.len(), 1);
        assert_eq!(loaded.accounts[0].name, "Alex");
    }

    #[test]
    fn set_default_and_remove_keep_the_table_sane() {
        let mut accounts = Accounts::default();
        for (name, uuid) in [("Steve", "u1"), ("Alex", "u2")] {
            accounts.upsert(Account {
                name: name.into(),
                uuid: uuid.into(),
                xuid: String::new(),
                user_type: "msa".into(),
                refresh_token: "r".into(),
                access_token: None,
                expires_at: 0,
            });
        }
        // upsert 每次都会把默认指到刚写进去的那个。
        assert_eq!(accounts.default.as_deref(), Some("u2"));
        assert!(accounts.set_default("u1"));
        assert_eq!(accounts.default.as_deref(), Some("u1"));
        assert!(!accounts.set_default("nope"));

        // 删默认账号：默认让给剩下的第一个。
        assert!(accounts.remove("u1"));
        assert_eq!(accounts.default.as_deref(), Some("u2"));
        assert!(!accounts.remove("u1"));
        // 删光了就没有默认。
        assert!(accounts.remove("u2"));
        assert!(accounts.default.is_none());
    }

    #[test]
    fn token_remaining_never_underflows() {
        let account = Account {
            name: "Steve".into(),
            uuid: "u".into(),
            xuid: String::new(),
            user_type: "msa".into(),
            refresh_token: "r".into(),
            access_token: Some("t".into()),
            expires_at: 1000,
        };
        assert_eq!(account.token_remaining(400), 600);
        assert_eq!(account.token_remaining(1200), 0);
    }

    #[test]
    fn broken_accounts_file_is_ignored() {
        let paths = temp_home("broken");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.accounts_file(), "this is not toml {{{").unwrap();
        let accounts = Accounts::load(&paths);
        assert!(accounts.accounts.is_empty());
        assert!(accounts.default.is_none());
        // 文件和类型都对得上。
        assert_eq!(
            paths.accounts_file(),
            paths.config_dir.join("accounts.toml")
        );
    }
}
