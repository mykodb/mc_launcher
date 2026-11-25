//! 整合包：把 `.mrpack` / CurseForge zip / 老式整合包归一成一个 [`Pack`]。
//!
//! 设计见 `docs/整合包规划.md`。这一层只做「读包 + 校验 + 归一」，不下载、
//! 不建实例——那些在 [`crate::core::instance`] 和导入流程里做。
//!
//! 目前实现 `.mrpack`（公开格式，zip + `modrinth.index.json`）；
//! 其余格式能识别出来，给出明确的"暂不支持"错误，避免用户以为文件坏了。

pub mod curse;
pub mod import;
pub mod mrpack;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::core::instance::LoaderKind;

/// 整合包格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackKind {
    /// Modrinth `.mrpack`。
    Modrinth,
    /// CurseForge 整合包 zip（暂未实现）。
    CurseForge,
    /// zip 里是 `.minecraft/` 结构或裸 `mods/` 目录（暂未实现）。
    Plain,
    /// MultiMC / Prism 的 `mmc-pack.json`（暂未实现）。
    MultiMc,
}

impl PackKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Modrinth => "Modrinth",
            Self::CurseForge => "CurseForge",
            Self::Plain => "整合包",
            Self::MultiMc => "MultiMC",
        }
    }
}

/// 整合包加载器要求。`version = None` 表示"随便装个最新的"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderSpec {
    pub kind: LoaderKind,
    pub version: Option<String>,
}

impl LoaderSpec {
    pub fn new(kind: LoaderKind, version: Option<impl Into<String>>) -> Self {
        Self {
            kind,
            version: version.map(Into::into),
        }
    }
}

/// 需要下载的一个文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFile {
    /// 相对实例目录的路径，例如 `mods/sodium.jar`。
    pub path: String,
    /// 下载地址。mrpack 里自带；CF 的要先查 API 才有。
    pub url: String,
    /// sha1 十六进制（小写）；没有就只比大小。
    pub sha1: Option<String>,
    /// 期望大小，仅作提示。
    pub size: Option<u64>,
    /// 缺了它整合包就不完整的文件（`env.client == "unsupported"` 的会被过滤掉）。
    pub required: bool,
}

/// 需要从压缩包里解出来的覆盖目录，例如 `overrides` / `client-overrides`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideSet {
    /// zip 内的前缀（不带结尾 `/`）。
    pub prefix: String,
}

/// 归一后的整合包。
#[derive(Debug, Clone)]
pub struct Pack {
    pub kind: PackKind,
    pub name: String,
    pub summary: Option<String>,
    /// 整合包版本号（`versionId`），可能没有。
    pub version: Option<String>,
    /// MC 版本，必填。
    pub game_version: String,
    /// 加载器要求；`None` 表示原版整合包。
    pub loader: Option<LoaderSpec>,
    pub files: Vec<PackFile>,
    pub overrides: Vec<OverrideSet>,
    /// `pack.png` / `icon.png`，不保证有。
    pub icon: Option<Vec<u8>>,
}

impl Pack {
    /// 需要下载的总体积（只统计有 size 的）。
    pub fn known_size(&self) -> u64 {
        self.files.iter().filter_map(|file| file.size).sum()
    }

    /// 文件名去掉后缀，当作默认实例名：mrpack 自带 `name` 时用 `name`。
    pub fn default_instance_name(&self) -> String {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
        "整合包".to_owned()
    }
}

/// 打开一个整合包文件，识别格式并解析。
///
/// `.mrpack` 纯本地解析；CurseForge 的 zip 还要查一次镜像 API（有网络请求），所以是
/// `async`。其它格式返回带格式名的"暂不支持"错误。
pub async fn open(path: &Path, cache_dir: Option<&Path>) -> Result<Pack> {
    // 打开 zip 并遍历全部条目判断格式是纯同步 IO（包里几千个条目时能跑几十毫秒），
    // 放到阻塞线程池里做，别占着 async worker。
    let path_for_detect = path.to_path_buf();
    let kind = crate::core::run_blocking("识别整合包格式", move || -> Result<PackKind> {
        if !path_for_detect.exists() {
            bail!("整合包不存在：{}", path_for_detect.display());
        }
        if path_for_detect.is_dir() {
            bail!(
                "{} 是目录，暂不支持直接导入文件夹；请打包成 .mrpack 或 zip",
                path_for_detect.display()
            );
        }
        detect(&path_for_detect)
    })
    .await??;
    match kind {
        PackKind::Modrinth => {
            // mrpack 整份索引 + 图标 + overrides 都从 zip 里同步读，同样进阻塞线程池。
            let path_for_parse = path.to_path_buf();
            crate::core::run_blocking("解析 Modrinth 整合包", move || {
                mrpack::parse(&path_for_parse)
            })
            .await?
        }
        PackKind::CurseForge => {
            let client = reqwest::Client::builder()
                .user_agent(concat!("mc_launcher/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(8))
                .build()
                .context("创建 HTTP 客户端失败")?;
            curse::parse(path, &client, cache_dir).await
        }
        PackKind::Plain => bail!("老式整合包暂未支持（{}）", path.display()),
        PackKind::MultiMc => bail!("MultiMC / Prism 整合包暂未支持（{}）", path.display()),
    }
}

/// 只判断格式，不解析内容。
pub fn detect(path: &Path) -> Result<PackKind> {
    let file =
        std::fs::File::open(path).with_context(|| format!("打开整合包失败：{}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("不是有效的 zip：{}", path.display()))?;

    let mut has_modrinth = false;
    let mut has_curse = false;
    let mut has_multimc = false;
    let mut has_plain = false;
    for index in 0..zip.len() {
        let entry = zip
            .by_index(index)
            .with_context(|| format!("读取 zip 条目失败：{}", path.display()))?;
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let name = name.to_string_lossy().replace('\\', "/");
        match name.as_str() {
            "modrinth.index.json" => has_modrinth = true,
            "manifest.json" => has_curse = true,
            "mmc-pack.json" => has_multimc = true,
            _ => {
                if name.starts_with("mods/") || name.starts_with(".minecraft/") {
                    has_plain = true;
                }
            }
        }
    }

    Ok(if has_modrinth {
        PackKind::Modrinth
    } else if has_curse {
        PackKind::CurseForge
    } else if has_multimc {
        PackKind::MultiMc
    } else if has_plain {
        PackKind::Plain
    } else {
        bail!(
            "{} 里找不到整合包描述文件（modrinth.index.json / manifest.json）",
            path.display()
        )
    })
}

/// 校验包内路径：必须是相对路径，不能有 `..`、盘符、反斜杠穿越。
pub(crate) fn safe_relative(path: &str) -> Result<String> {
    let normalized = path.trim().replace('\\', "/");
    if normalized.is_empty() {
        bail!("包内路径为空");
    }
    if normalized.starts_with('/') {
        bail!("包内路径不能是绝对路径：{normalized}");
    }
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        bail!("包内路径不能带盘符：{normalized}");
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => continue,
            ".." => bail!("包内路径不能包含 `..`：{normalized}"),
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        bail!("包内路径为空：{normalized}");
    }
    Ok(parts.join("/"))
}

/// 从 zip 里读一个文本文件。
pub(crate) fn read_text(
    archive: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
) -> Result<String> {
    use std::io::Read;

    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("压缩包里没有 {name}"))?;
    let mut text = String::new();
    entry
        .read_to_string(&mut text)
        .with_context(|| format!("读取 {name} 失败"))?;
    Ok(text)
}

/// 把文件名变成可用的实例名：去掉扩展名，trim，空的话给个兜底。
pub fn name_from_path(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().trim().to_owned())
        // `.mrpack` 这种"没名字只有后缀"的隐藏文件，file_stem 会给出 `.mrpack`。
        .filter(|stem| !stem.is_empty() && !stem.starts_with('.'))
        .unwrap_or_else(|| "整合包".to_owned())
}

/// 把一个 Path 归一成绝对路径（用于在错误信息里显示来源）。
pub fn absolute(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(entries: &[(&str, &str)]) -> (PathBuf, PathBuf) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mc-launcher-modpack-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pack.zip");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in entries {
            zip.start_file(*name, options).unwrap();
            Write::write_all(&mut zip, body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        (dir, path)
    }

    #[test]
    fn detect_recognises_the_three_shapes() {
        let (_dir, mrpack) = zip_with(&[
            ("modrinth.index.json", "{}"),
            ("overrides/config/a.txt", "x"),
        ]);
        assert_eq!(detect(&mrpack).unwrap(), PackKind::Modrinth);

        let (_dir2, curse) = zip_with(&[("manifest.json", "{}"), ("mods/a.jar", "")]);
        assert_eq!(detect(&curse).unwrap(), PackKind::CurseForge);

        let (_dir3, plain) = zip_with(&[("mods/a.jar", "")]);
        assert_eq!(detect(&plain).unwrap(), PackKind::Plain);
    }

    #[test]
    fn detect_rejects_a_zip_without_any_marker() {
        let (_dir, path) = zip_with(&[("readme.txt", "hello")]);
        let error = detect(&path).unwrap_err().to_string();
        assert!(error.contains("modrinth.index.json"), "{error}");
    }

    #[test]
    fn safe_relative_strips_dot_segments_but_rejects_escapes() {
        assert_eq!(safe_relative("mods/./a.jar").unwrap(), "mods/a.jar");
        assert_eq!(safe_relative("mods\\a.jar").unwrap(), "mods/a.jar");
        for bad in ["/etc/passwd", "../escape", "a/../../b", "C:/x", ""] {
            assert!(safe_relative(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn name_from_path_falls_back_when_empty() {
        assert_eq!(
            name_from_path(Path::new("/tmp/Fabulously Optimized.mrpack")),
            "Fabulously Optimized"
        );
        assert_eq!(name_from_path(Path::new("/tmp/.mrpack")), "整合包");
    }
}
