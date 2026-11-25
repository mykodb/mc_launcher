//! Java / JDK 探测。
//!
//! 启动器要回答两个问题：
//!
//! 1. 这个版本**需要**哪个 Java？——版本 json 的 `javaVersion.majorVersion`
//!    （1.12.2 → 8，26.3 → 25；老到没有这个字段的版本按 8 算）。
//! 2. 本机**有**哪些 Java？——扫常见安装目录、读每个候选目录的 `release`
//!    文件（比 `java -version` 快，也不用起进程），挑一个主版本号对得上的。
//!
//! 这里只做探测，不下载。从 Mojang launchermeta 拉运行时包由 install 模块做，
//! 下回来放在 `<data>/runtimes/` 下，探测时一并扫。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::core::config::{Config, Paths};
use crate::core::platform::Platform;
use crate::core::version::VersionJson;

/// 一个可用的 Java 安装。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaInstall {
    /// JRE/JDK 根目录（里面有 `bin/java`）。
    pub home: PathBuf,
    /// 主版本号：8 / 17 / 21 / 25。
    pub major: u32,
    /// `release` 文件里的 `JAVA_VERSION` 原文，例如 `21.0.13`。
    pub version: String,
    /// `OS_ARCH` 原文：`amd64` / `aarch64`。
    pub arch: String,
    /// 厂商，`IMPLEMENTOR` 或 `JAVA_VENDOR`。
    pub vendor: Option<String>,
}

impl JavaInstall {
    /// 这个 Java 的可执行文件路径。
    pub fn java_exe(&self, platform: Platform) -> PathBuf {
        self.home.join("bin").join(platform.java_exe())
    }

    /// 可执行文件确实在。
    pub fn is_usable(&self, platform: Platform) -> bool {
        self.java_exe(platform).is_file()
    }

    /// 主版本号是否正好相等（MC 对 Java 大版本很挑，不做「高版本向下兼容」的假设）。
    pub fn satisfies(&self, required: u32) -> bool {
        self.major == required
    }
}

/// 版本 json 要求的 Java 主版本；老版本没有这个字段，按 8 处理。
pub fn required_major(json: &VersionJson) -> u32 {
    match &json.java_version {
        Some(java) if java.major_version > 0 => java.major_version,
        // 1.6 及更早的 json 没有 javaVersion 字段。
        _ => 8,
    }
}

/// 从 `release` 文件内容解析出安装信息（不含路径）。
pub fn parse_release(text: &str) -> Option<(u32, String, String, Option<String>)> {
    let mut version = None;
    let mut arch = None;
    let mut vendor = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "JAVA_VERSION" => version = Some(value.to_owned()),
            "OS_ARCH" => arch = Some(value.to_owned()),
            "IMPLEMENTOR" => vendor = Some(value.to_owned()),
            "JAVA_VENDOR" if vendor.is_none() => vendor = Some(value.to_owned()),
            _ => {}
        }
    }
    let version = version?;
    let major = major_from_version(&version)?;
    Some((major, version, arch.unwrap_or_default(), vendor))
}

/// `21.0.13` → 21，`1.8.0_202` → 8，`25-ea` → 25。
pub fn major_from_version(version: &str) -> Option<u32> {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty());
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 {
        // Java 8 及以前是 1.8.0_xxx 这种写法。
        parts.next()?.parse().ok()
    } else {
        Some(first)
    }
}

/// 规范化一个「可能是 JRE 根目录」的路径：
///
/// - 直接是 `java` 可执行文件 → 往上两级；
/// - macOS 的 `xxx.jvm/Contents/Home` → 保持 Home；
/// - 其它原样返回。
pub fn normalize_home(path: &Path, platform: Platform) -> PathBuf {
    if path.is_file() {
        // .../bin/java → .../
        if let Some(bin) = path.parent()
            && let Some(home) = bin.parent()
        {
            return home.to_path_buf();
        }
    }
    // macOS：.jvm 包里的真正 JDK 根在 Contents/Home。
    if platform.os_name() == "osx" && path.extension().is_some_and(|ext| ext == "jvm") {
        return path.join("Contents").join("Home");
    }
    if platform.os_name() == "osx" && path.ends_with("Contents/Home") {
        return path.to_path_buf();
    }
    path.to_path_buf()
}

/// 从目录读 `release` 文件（也接受 `jrelease`？不，Mojang 运行时也是 release）。
pub fn from_home(home: &Path, platform: Platform) -> Option<JavaInstall> {
    let home = normalize_home(home, platform);
    if !home.join("bin").join(platform.java_exe()).is_file() {
        return None;
    }
    let release = std::fs::read_to_string(home.join("release")).ok()?;
    let (major, version, arch, vendor) = parse_release(&release)?;
    Some(JavaInstall {
        home,
        major,
        version,
        arch,
        vendor,
    })
}

/// 需要扫的候选目录（去重前的原材料）。
pub fn candidate_homes(platform: Platform, paths: &Paths, config: &Config) -> Vec<PathBuf> {
    let mut homes = Vec::new();

    // 1. 配置里手动指定的 Java（最高优先级）。
    if let Some(java_path) = &config.java_path
        && !java_path.as_os_str().is_empty()
    {
        homes.push(java_path.clone());
    }

    // 2. 手动添加过的目录：即使当前没选中具体 JRE，也一直参与扫描。
    for home in &config.java_homes {
        homes.push(home.clone());
    }

    // 3. JAVA_HOME。
    if let Ok(java_home) = std::env::var("JAVA_HOME")
        && !java_home.trim().is_empty()
    {
        homes.push(PathBuf::from(java_home.trim()));
    }

    // 3. 平台常见安装目录：根目录本身可能是 JDK，也可能是「装 JDK 的目录」。
    for root in platform.java_roots() {
        if !root.is_dir() {
            continue;
        }
        homes.push(root.clone());
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    homes.push(path);
                }
            }
        }
    }

    // 4. 启动器自己下载的 Mojang 运行时：<data>/runtimes/<component>/<platform>-<arch>/
    let runtimes = paths.runtimes_dir();
    if let Ok(entries) = std::fs::read_dir(&runtimes) {
        for entry in entries.flatten() {
            let component = entry.path();
            if !component.is_dir() {
                continue;
            }
            homes.push(component.clone());
            if let Ok(sub_entries) = std::fs::read_dir(&component) {
                for sub in sub_entries.flatten() {
                    if sub.path().is_dir() {
                        homes.push(sub.path());
                    }
                }
            }
        }
    }

    homes
}

/// 扫描结果的磁盘缓存：`<data>/cache/java.json`，跨进程复用。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaCache {
    /// 上次全量扫描的 unix 时间戳（秒）。
    pub scanned_at: u64,
    /// 扫描到的安装（路径未必还有效，读的时候要逐条校验）。
    pub entries: Vec<JavaInstall>,
    /// 扫描当时的候选目录快照：候选变了（新下载运行时、删掉 JDK）就要重扫。
    #[serde(default)]
    pub candidates: Vec<PathBuf>,
}

/// 缓存多久算过期。过期只是触发一次重扫，不是把列表清空。
pub const CACHE_TTL_SECS: u64 = 10 * 60;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 缓存文件路径。
pub fn cache_file(paths: &Paths) -> PathBuf {
    paths.cache_dir().join("java.json")
}

/// 读缓存；文件不存在、坏了都当没有缓存。
pub fn load_cache(paths: &Paths) -> Option<JavaCache> {
    let bytes = std::fs::read(cache_file(paths)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 写缓存（临时文件 + rename，写一半崩了不会留下半个 json）。
pub fn save_cache(paths: &Paths, entries: &[JavaInstall], candidates: &[PathBuf]) {
    let cache = JavaCache {
        scanned_at: now_secs(),
        entries: entries.to_vec(),
        candidates: candidates.to_vec(),
    };
    let Ok(bytes) = serde_json::to_vec_pretty(&cache) else {
        return;
    };
    if std::fs::create_dir_all(paths.cache_dir()).is_err() {
        return;
    }
    if let Err(err) = crate::core::config::atomic_write(&cache_file(paths), &bytes) {
        debug!(error = %err, "failed to write Java cache");
    }
}

/// 拿一份可用的 Java 列表：优先读磁盘缓存并逐条校验路径还在；
/// 缓存过期或有条目失效时重新扫描并写回。`force` 跳过缓存。
pub fn scan_cached(
    platform: Platform,
    paths: &Paths,
    config: &Config,
    force: bool,
) -> Vec<JavaInstall> {
    // 候选目录很便宜（几次 read_dir），先算出来：缓存能不能用取决于它。
    let mut candidates: Vec<PathBuf> = candidate_homes(platform, paths, config)
        .into_iter()
        .map(|home| normalize_home(&home, platform))
        .filter_map(|home| home.canonicalize().ok())
        .collect();
    candidates.sort();
    candidates.dedup();

    if !force && let Some(cache) = load_cache(paths) {
        let mut kept = Vec::with_capacity(cache.entries.len());
        let mut stale = false;
        for entry in cache.entries {
            if entry.is_usable(platform) {
                kept.push(entry);
            } else {
                // 路径消失 / 没有 bin/java：缓存里的死条目，重扫时自然不会再出现。
                stale = true;
            }
        }
        // 候选集合变了（刚下完运行时 / 删了 JDK）也要重扫。
        if cache.candidates != candidates {
            stale = true;
        }
        // 上次还只是空目录的候选，现在长出 bin/java 或 release 了：运行时刚解压完，重扫。
        if !stale {
            let known: std::collections::HashSet<&PathBuf> =
                kept.iter().map(|entry| &entry.home).collect();
            let exe = platform.java_exe();
            for home in &candidates {
                if known.contains(home) {
                    continue;
                }
                if home.join("release").is_file() || home.join("bin").join(exe).is_file() {
                    stale = true;
                    break;
                }
            }
        }
        let fresh = now_secs().saturating_sub(cache.scanned_at) <= CACHE_TTL_SECS;
        if fresh && !stale {
            debug!(count = kept.len(), "Java scan cache hit");
            return kept;
        }
    }

    let installs = detect_all(platform, paths, config);
    save_cache(paths, &installs, &candidates);
    installs
}

/// 扫描并解析所有可用的 Java，按主版本号从大到小排序。
pub fn detect_all(platform: Platform, paths: &Paths, config: &Config) -> Vec<JavaInstall> {
    let mut found: HashMap<PathBuf, JavaInstall> = HashMap::new();
    for home in candidate_homes(platform, paths, config) {
        // 规范化后再判断是不是同一份安装，避免 JAVA_HOME 和扫描目录重复。
        let normalized = normalize_home(&home, platform);
        let Ok(canonical) = normalized.canonicalize() else {
            // 还没建出来的目录（例如 runtimes 下空目录）直接忽略。
            debug!(path = %home.display(), "candidate Java directory missing, skipping");
            continue;
        };
        if found.contains_key(&canonical) {
            continue;
        }
        if let Some(install) = from_home(&canonical, platform) {
            debug!(
                home = %install.home.display(),
                major = install.major,
                version = %install.version,
                vendor = install.vendor.as_deref().unwrap_or("?"),
                "found Java"
            );
            found.insert(canonical, install);
        }
    }

    let mut installs: Vec<JavaInstall> = found.into_values().collect();
    installs.sort_by(|a, b| b.major.cmp(&a.major).then_with(|| a.home.cmp(&b.home)));
    installs
}

/// 为指定主版本挑一个 Java：优先主版本完全相等的，其次挑「不低于要求里最小的」。
///
/// 高版本 Java 跑老 MC 经常直接崩（登录/反射问题），所以调用方拿到
/// [`Pick::Newer`] 时应该提示用户，而不是默默开跑。
pub fn pick(installs: &[JavaInstall], required: u32) -> Pick<'_> {
    if let Some(exact) = installs.iter().find(|java| java.major == required) {
        return Pick::Exact(exact);
    }
    if let Some(newer) = installs
        .iter()
        .filter(|java| java.major > required)
        .min_by_key(|java| java.major)
    {
        return Pick::Newer(newer);
    }
    Pick::Missing
}

/// [`pick`] 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick<'a> {
    /// 主版本正好。
    Exact(&'a JavaInstall),
    /// 只有更高的版本，能用但可能不兼容。
    Newer(&'a JavaInstall),
    /// 一个都没有。
    Missing,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_jre(root: &Path, name: &str, release: &str) -> PathBuf {
        let home = root.join(name);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin").join("java"), b"").unwrap();
        std::fs::write(home.join("release"), release).unwrap();
        home
    }

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mc_launcher_java_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cache_picks_up_a_runtime_that_appears_later() {
        let platform = Platform::current();
        let root = temp_root("cache_late");
        let paths = Paths::resolve_with(Some(&root)).unwrap();
        let config = Config::default();
        // 先扫一遍并写缓存（此时 runtimes 里还没有东西）。
        scan_cached(platform, &paths, &config, true);

        // 运行时解压完成：候选目录和 bin/java 一起出现。
        let home = fake_jre(
            &paths.runtimes_dir(),
            "jre-late/linux-x86_64",
            "JAVA_VERSION=\"1.8.0_202\"\nOS_ARCH=\"amd64\"\n",
        );
        let canonical = home.canonicalize().unwrap();
        let after = scan_cached(platform, &paths, &config, false);
        assert!(after.iter().any(|found| found.home == canonical));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cache_waits_for_a_runtime_that_is_still_extracting() {
        let platform = Platform::current();
        let root = temp_root("cache_partial");
        let paths = Paths::resolve_with(Some(&root)).unwrap();
        let config = Config::default();

        // 只有空目录（解压到一半）：先写一份缓存。
        let home = paths
            .runtimes_dir()
            .join("jre-partial")
            .join("linux-x86_64");
        std::fs::create_dir_all(home.join("bin")).unwrap();
        let partial = scan_cached(platform, &paths, &config, true);
        assert!(!partial.iter().any(|found| found.home == home));

        // 补上 bin/java 和 release：下一次读缓存要能发现并重扫。
        std::fs::write(home.join("bin").join(platform.java_exe()), b"").unwrap();
        std::fs::write(
            home.join("release"),
            "JAVA_VERSION=\"17.0.9\"\nOS_ARCH=\"amd64\"\n",
        )
        .unwrap();
        let canonical = home.canonicalize().unwrap();
        let done = scan_cached(platform, &paths, &config, false);
        assert!(done.iter().any(|found| found.home == canonical));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cache_round_trips_and_prunes_missing_homes() {
        let platform = Platform::current();
        let root = temp_root("cache");
        let paths = Paths::resolve_with(Some(&root)).unwrap();
        let config = Config::default();
        // 放在 runtimes 目录下，才算扫描候选（其它临时目录不会被扫到）。
        let home = fake_jre(
            &paths.runtimes_dir(),
            "jdk21/linux-x86_64",
            "JAVA_VERSION=\"21.0.13\"\nOS_ARCH=\"amd64\"\n",
        );
        let install = from_home(&home, platform).unwrap();
        save_cache(&paths, std::slice::from_ref(&install), &[]);
        assert!(load_cache(&paths).is_some());
        let cached = scan_cached(platform, &paths, &config, false);
        assert!(cached.iter().any(|found| found.home == install.home));

        // 目录被删掉：缓存里的条目校验失败，重扫后不再出现。
        std::fs::remove_dir_all(&home).unwrap();
        let after = scan_cached(platform, &paths, &config, false);
        assert!(!after.iter().any(|found| found.home == install.home));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn parses_release_versions() {
        assert_eq!(major_from_version("21.0.13"), Some(21));
        assert_eq!(major_from_version("1.8.0_202"), Some(8));
        assert_eq!(major_from_version("25-ea"), Some(25));
        assert_eq!(major_from_version("17"), Some(17));
        assert_eq!(major_from_version("abc"), None);
    }

    #[test]
    fn parses_release_file() {
        let text = "IMPLEMENTOR=\"Arch Linux\"\nJAVA_VERSION=\"21.0.13\"\nOS_ARCH=\"amd64\"\n";
        let (major, version, arch, vendor) = parse_release(text).unwrap();
        assert_eq!(major, 21);
        assert_eq!(version, "21.0.13");
        assert_eq!(arch, "amd64");
        assert_eq!(vendor.as_deref(), Some("Arch Linux"));

        let java8 = "JAVA_VERSION=\"1.8.0_202\"\nOS_ARCH=\"x86_64\"\n";
        assert_eq!(parse_release(java8).unwrap().0, 8);
    }

    #[test]
    fn detects_fake_installations_and_sorts_by_major() {
        let root = temp_root("detect");
        // 模仿 Mojang 运行时的目录形态：<data>/runtimes/<component>/<platform>-<arch>/
        let runtimes = root.join("data").join("runtimes");
        fake_jre(
            &runtimes.join("java-runtime-beta"),
            "linux-x64",
            "JAVA_VERSION=\"1.8.0_202\"\nOS_ARCH=\"x86_64\"\n",
        );
        fake_jre(
            &runtimes.join("java-runtime-epsilon"),
            "linux-x64",
            "IMPLEMENTOR=\"Arch Linux\"\nJAVA_VERSION=\"21.0.13\"\nOS_ARCH=\"amd64\"\n",
        );
        // 有 bin/java 但没有 release 的目录应当被忽略。
        std::fs::create_dir_all(runtimes.join("broken").join("linux-x64").join("bin")).unwrap();
        std::fs::write(
            runtimes
                .join("broken")
                .join("linux-x64")
                .join("bin")
                .join("java"),
            b"",
        )
        .unwrap();

        let platform = Platform::detect("linux", "x86_64").unwrap();
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        };
        let config = Config {
            java_path: None,
            ..Config::default()
        };

        let homes = candidate_homes(platform, &paths, &config);
        assert!(
            homes
                .iter()
                .any(|home| home.ends_with("java-runtime-epsilon/linux-x64")),
            "candidate dirs should include a runtime: {homes:?}"
        );

        // 本机可能有真的 JDK，这里只看测试目录里的。
        let installs: Vec<JavaInstall> = detect_all(platform, &paths, &config)
            .into_iter()
            .filter(|java| java.home.starts_with(&root))
            .collect();
        assert_eq!(installs.len(), 2, "actual: {installs:?}");
        assert_eq!(installs[0].major, 21);
        assert_eq!(installs[0].version, "21.0.13");
        assert_eq!(installs[0].vendor.as_deref(), Some("Arch Linux"));
        assert_eq!(installs[1].major, 8);
        assert_eq!(installs[1].version, "1.8.0_202");
        assert!(installs[0].is_usable(platform));
    }

    #[test]
    fn picks_exact_then_newer_then_missing() {
        let root = temp_root("pick");
        let java8 = from_home(
            &fake_jre(
                &root,
                "jdk-8",
                "JAVA_VERSION=\"1.8.0_202\"\nOS_ARCH=\"x86_64\"\n",
            ),
            Platform::detect("linux", "x86_64").unwrap(),
        )
        .unwrap();
        let java21 = from_home(
            &fake_jre(
                &root,
                "jdk-21",
                "JAVA_VERSION=\"21.0.13\"\nOS_ARCH=\"amd64\"\n",
            ),
            Platform::detect("linux", "x86_64").unwrap(),
        )
        .unwrap();
        let installs = vec![java21.clone(), java8.clone()];

        match pick(&installs, 8) {
            Pick::Exact(found) => assert_eq!(found.major, 8),
            other => panic!("expected an exact match, got {other:?}"),
        }
        match pick(&installs, 17) {
            Pick::Newer(found) => assert_eq!(found.major, 21),
            other => panic!("expected a newer fallback, got {other:?}"),
        }
        assert_eq!(pick(&installs, 25), Pick::Missing);
    }

    #[test]
    fn java_exe_lives_under_bin() {
        let root = temp_root("exe");
        let home = fake_jre(
            &root,
            "jdk-21",
            "JAVA_VERSION=\"21.0.13\"\nOS_ARCH=\"amd64\"\n",
        );
        let install = from_home(&home, Platform::detect("linux", "x86_64").unwrap()).unwrap();
        assert!(
            install
                .java_exe(Platform::detect("linux", "x86_64").unwrap())
                .ends_with("bin/java")
        );
        assert!(install.is_usable(Platform::detect("linux", "x86_64").unwrap()));

        let windows = Platform::detect("windows", "x86_64").unwrap();
        assert!(
            install
                .java_exe(windows)
                .to_string_lossy()
                .ends_with("bin\\java.exe")
                || install
                    .java_exe(windows)
                    .to_string_lossy()
                    .ends_with("bin/java.exe")
        );
    }

    #[test]
    fn required_major_defaults_to_eight() {
        let mut json: VersionJson = serde_json::from_str(
            r#"{"id": "1.6.4", "mainClass": "net.minecraft.client.main.Main"}"#,
        )
        .unwrap();
        assert_eq!(required_major(&json), 8);
        json.java_version = Some(crate::core::version::JavaVersion {
            component: "jre-legacy".to_owned(),
            major_version: 8,
        });
        assert_eq!(required_major(&json), 8);
    }
}
