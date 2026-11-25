//! `mc_launcher` 的命令行入口；实际逻辑在库里的 [`mc_launcher::cli`]。

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    mc_launcher::cli::run().await
}
