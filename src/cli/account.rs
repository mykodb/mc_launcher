//! 账号命令：微软登录、列出已保存账号。

use crate::Paths;
use crate::core::auth;
use crate::tr;

use super::render::require_paths;

pub(crate) async fn login(paths: Option<Paths>) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    paths.ensure()?;
    let account = auth::device_login(&paths).await?;
    println!(
        "{}",
        tr!("login-success", name = account.name, uuid = account.uuid)
    );
    Ok(())
}

pub(crate) fn list(paths: Option<Paths>) -> anyhow::Result<()> {
    let paths = require_paths(paths)?;
    let accounts = auth::Accounts::load(&paths);
    if accounts.accounts.is_empty() {
        println!("{}", tr!("accounts-empty"));
    } else {
        let default = accounts.default.as_deref();
        for account in &accounts.accounts {
            let mark = if Some(account.uuid.as_str()) == default {
                "*"
            } else {
                " "
            };
            println!("{mark} {}  {}", account.name, account.uuid);
        }
    }
    Ok(())
}
