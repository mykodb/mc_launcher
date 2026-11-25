//! 路径安全：把远程 / 上游字符串拼进本地目录之前统一校验。
//!
//! 版本 json、资源索引、整合包 manifest、模组市场接口里的路径和文件名都是
//! 「别人给的字符串」，直接 `base.join(remote)` 会被 `..`、绝对路径、盘符或
//! UNC 带出数据目录。这里把三种常见需求收敛成三个函数：
//!
//! - [`safe_join`]：多段相对路径（`a/b/c.jar`），允许子目录；
//! - [`safe_file_name`]：只要一个文件名（下载文件名只能落在指定目录里）；
//! - [`safe_component`]：运行时目录名这类希望字符集也干净的单个组件。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// 把远程来的相对路径安全地拼到 `base` 下。
///
/// 允许 `a/b/c` 这样的多段相对路径；拒绝空路径、绝对路径（含 `/` 开头和
/// UNC 的 `//server/share`）、Windows 盘符（`C:`）以及任何 `..` 段。
/// `.` 和空段会被忽略（与 zip 包内路径的处理保持一致）。
pub fn safe_join(base: &Path, relative: &str) -> Result<PathBuf> {
    let normalized = relative.trim().replace('\\', "/");
    if normalized.is_empty() {
        bail!("路径为空");
    }
    // UNC 归一后是 `//server/share`，以 `/` 开头的都按绝对路径处理。
    if normalized.starts_with('/') {
        bail!("路径不能是绝对路径：{normalized}");
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        bail!("路径不能带盘符：{normalized}");
    }
    let mut result = base.to_path_buf();
    let mut depth = 0;
    for part in normalized.split('/') {
        match part {
            "" | "." => continue,
            ".." => bail!("路径不能包含 `..`：{normalized}"),
            other => {
                result.push(other);
                depth += 1;
            }
        }
    }
    if depth == 0 {
        bail!("路径为空：{normalized}");
    }
    Ok(result)
}

/// 校验「只需要落一个文件」的远程文件名，返回可安全 `join` 的名字。
///
/// 拒绝路径分隔符、`.` / `..`、空串和控制字符；其余按原样保留（下载文件名
/// 可能带空格、`+`、非 ASCII，不该因为字符集被误杀）。
pub fn safe_file_name(name: &str) -> Result<String> {
    if name.is_empty() {
        bail!("文件名为空");
    }
    if name == "." || name == ".." {
        bail!("文件名不能是 `{name}`");
    }
    if name.contains('/') || name.contains('\\') {
        bail!("文件名不能包含路径分隔符：{name}");
    }
    if name.chars().any(char::is_control) {
        bail!("文件名含有控制字符：{name:?}");
    }
    Ok(name.to_owned())
}

/// 校验运行时目录名这类单段组件：只允许 `[A-Za-z0-9._+-]`。
///
/// 比 [`safe_file_name`] 更严，避免把奇怪字符带进 `<data>/runtimes/<component>/`。
pub fn safe_component(name: &str) -> Result<String> {
    if name.is_empty() {
        bail!("目录名为空");
    }
    if name == "." || name == ".." {
        bail!("目录名不能是 `{name}`");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        bail!("目录名只能包含 [A-Za-z0-9._+-]：{name}");
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> PathBuf {
        PathBuf::from("/tmp/mc-launcher-data")
    }

    #[test]
    fn safe_join_allows_normal_relative_paths() {
        assert_eq!(
            safe_join(&base(), "libraries/com/example/a.jar").unwrap(),
            base().join("libraries/com/example/a.jar")
        );
        // 反斜杠按分隔符归一（上游偶尔给 Windows 风格路径）。
        assert_eq!(
            safe_join(&base(), "mods\\a.jar").unwrap(),
            base().join("mods/a.jar")
        );
        // `.` 和空段被忽略。
        assert_eq!(
            safe_join(&base(), "mods/./a.jar").unwrap(),
            base().join("mods/a.jar")
        );
    }

    #[test]
    fn safe_join_rejects_absolute_paths() {
        assert!(safe_join(&base(), "/etc/passwd").is_err());
        assert!(safe_join(&base(), "//server/share/a.jar").is_err());
        assert!(safe_join(&base(), "\\\\server\\share\\a.jar").is_err());
    }

    #[test]
    fn safe_join_rejects_drive_letters() {
        assert!(safe_join(&base(), "C:/Windows/a.jar").is_err());
        assert!(safe_join(&base(), "c:temp/a.jar").is_err());
        // 不是盘符的普通路径要放行。
        assert!(safe_join(&base(), "mods/1.0/a.jar").is_ok());
    }

    #[test]
    fn safe_join_rejects_parent_traversal() {
        assert!(safe_join(&base(), "../evil").is_err());
        assert!(safe_join(&base(), "mods/../../evil").is_err());
        assert!(safe_join(&base(), "mods/..").is_err());
        // 名字里带 `..` 但不是独立段，不算穿越。
        assert!(safe_join(&base(), "mods/a..b.jar").is_ok());
    }

    #[test]
    fn safe_join_rejects_empty() {
        assert!(safe_join(&base(), "").is_err());
        assert!(safe_join(&base(), "   ").is_err());
        assert!(safe_join(&base(), "./").is_err());
    }

    #[test]
    fn safe_file_name_accepts_plain_names() {
        assert_eq!(
            safe_file_name("sodium-0.5.8.jar").unwrap(),
            "sodium-0.5.8.jar"
        );
        assert_eq!(
            safe_file_name("我的模组 v1.jar").unwrap(),
            "我的模组 v1.jar"
        );
    }

    #[test]
    fn safe_file_name_rejects_separators_and_dots() {
        assert!(safe_file_name("").is_err());
        assert!(safe_file_name("..").is_err());
        assert!(safe_file_name(".").is_err());
        assert!(safe_file_name("../evil.jar").is_err());
        assert!(safe_file_name("mods/evil.jar").is_err());
        assert!(safe_file_name("mods\\evil.jar").is_err());
        assert!(safe_file_name("bad\nname.jar").is_err());
    }

    #[test]
    fn safe_component_accepts_expected_names() {
        assert_eq!(safe_component("jre-legacy").unwrap(), "jre-legacy");
        assert_eq!(
            safe_component("java-runtime-delta").unwrap(),
            "java-runtime-delta"
        );
        assert_eq!(safe_component("v1.2_3+a").unwrap(), "v1.2_3+a");
    }

    #[test]
    fn safe_component_rejects_anything_else() {
        assert!(safe_component("").is_err());
        assert!(safe_component(".").is_err());
        assert!(safe_component("..").is_err());
        assert!(safe_component("jre/../legacy").is_err());
        assert!(safe_component("jre legacy").is_err());
        assert!(safe_component("jre\\legacy").is_err());
        assert!(safe_component("jre:legacy").is_err());
    }
}
