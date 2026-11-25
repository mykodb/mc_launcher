//! 图形界面入口。

fn main() -> anyhow::Result<()> {
    let paths = mc_launcher::Paths::resolve()?;
    mc_launcher::gui::run(paths)
}
