//! 单个版本 json 的解析与求值。
//!
//! 这个模块**不联网、不碰文件系统**，只做三件事：
//!
//! 1. 把版本 json 解析成结构体（三种历史格式共用一个结构，字段全是可选的）；
//! 2. 按 `rules` 判断某个库/某条参数在当前平台和 features 下是否生效；
//! 3. 把 `arguments.game` / `arguments.jvm` 摊平成参数列表（旧格式则切
//!    `minecraftArguments`）。
//!
//! 变量替换（`${auth_player_name}` 这些）、classpath 组装、natives 解压、
//! 启动 Java 进程都在后面的 launch 模块做。
//!
//! 三种格式的判定：
//!
//! | 判定                           | 年代       | 差异                                |
//! |--------------------------------|------------|-------------------------------------|
//! | 有 `arguments` 对象            | 1.13+      | game/jvm 条件数组，natives 是独立库 |
//! | 有 `minecraftArguments` 字符串 | 1.6–1.12.2 | 空格分隔，natives 要解压            |
//! | 没有 `assetIndex`              | 1.6 之前   | `assets: legacy`，虚拟资源目录      |

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::core::platform::Platform;

/// 版本类型，JSON 里是 `release` / `snapshot` / `old_alpha` / `old_beta`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionKind {
    Release,
    Snapshot,
    OldAlpha,
    OldBeta,
}

impl VersionKind {
    /// 版本 json 里的写法，也是游戏参数 `--versionType` 的取值。
    pub fn mc_name(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Snapshot => "snapshot",
            Self::OldAlpha => "old_alpha",
            Self::OldBeta => "old_beta",
        }
    }

    /// 中文名，给 CLI 输出用。
    pub fn label(self) -> &'static str {
        match self {
            Self::Release => "Release",
            Self::Snapshot => "Snapshot",
            Self::OldAlpha => "Old alpha",
            Self::OldBeta => "Old beta",
        }
    }
}

/// 一个版本的完整 json。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionJson {
    pub id: String,
    #[serde(default, rename = "type")]
    pub kind: Option<VersionKind>,
    #[serde(default, rename = "mainClass")]
    pub main_class: String,
    /// 加载器版本会继承父版本，合并由 loader 模块处理。
    #[serde(default, rename = "inheritsFrom")]
    pub inherits_from: Option<String>,
    /// 老格式里是 `legacy` / `1.12` 这种；新格式里一般等于资源索引 id。
    #[serde(default)]
    pub assets: Option<String>,
    #[serde(default, rename = "assetIndex")]
    pub asset_index: Option<AssetIndex>,
    #[serde(default)]
    pub downloads: Downloads,
    #[serde(default)]
    pub libraries: Vec<Library>,
    /// 1.13+ 的格式。
    #[serde(default)]
    pub arguments: Option<Arguments>,
    /// 1.6–1.12.2 的格式。
    #[serde(default, rename = "minecraftArguments")]
    pub minecraft_arguments: Option<String>,
    #[serde(default, rename = "javaVersion")]
    pub java_version: Option<JavaVersion>,
    #[serde(default)]
    pub logging: Option<Logging>,
    #[serde(default, rename = "minimumLauncherVersion")]
    pub minimum_launcher_version: Option<u32>,
    #[serde(default, rename = "complianceLevel")]
    pub compliance_level: Option<u32>,
    #[serde(default, rename = "releaseTime")]
    pub release_time: Option<String>,
    #[serde(default)]
    pub time: Option<String>,
    /// 极少数快照用它指定「用哪个版本的客户端 jar」。
    #[serde(default)]
    pub jar: Option<String>,
}

impl VersionJson {
    /// 是否是新版 `arguments` 格式（1.13+）。
    pub fn is_modern_arguments(&self) -> bool {
        self.arguments.is_some()
    }

    /// 是否是 1.6 之前那种没有资源索引的格式。
    pub fn is_legacy_assets(&self) -> bool {
        self.asset_index.is_none()
    }

    /// 资源索引 id：优先 `assetIndex.id`，否则退回 `assets` 字段。
    pub fn asset_index_id(&self) -> Option<&str> {
        self.asset_index
            .as_ref()
            .map(|index| index.id.as_str())
            .or(self.assets.as_deref())
    }

    /// jvm 参数（只来自 json；`-Xmx` 这类启动器自己的参数由 launch 追加）。
    pub fn jvm_arguments(&self, platform: &Platform, features: Features) -> Vec<String> {
        match &self.arguments {
            Some(arguments) => flatten(&arguments.jvm, platform, features),
            // 旧格式 json 里没有 jvm 参数，natives 目录等由 launch 拼。
            None => Vec::new(),
        }
    }

    /// 游戏参数。
    pub fn game_arguments(&self, platform: &Platform, features: Features) -> Vec<String> {
        if let Some(arguments) = &self.arguments {
            return flatten(&arguments.game, platform, features);
        }
        self.minecraft_arguments
            .as_deref()
            .map(|line| line.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// 某个库在当前平台是否需要。
    pub fn library_allowed(
        &self,
        library: &Library,
        platform: &Platform,
        features: Features,
    ) -> bool {
        library.allows(platform, features)
    }
}

/// 把加载器版本 json 和它 `inheritsFrom` 的父版本合起来。
///
/// 规则照官方启动器：库是父在前、子在后（同坐标以子为准），arguments 也照这个顺序拼；
/// 标量字段子版本覆盖父版本，缺了就用父的。合成后 `inherits_from` 清空，
/// `jar` 指向父版本，这样客户端 jar 去父版本目录找。
pub fn merge_inherited(child: &VersionJson, parent: &VersionJson) -> VersionJson {
    let mut libraries = parent.libraries.clone();
    libraries.extend(child.libraries.iter().cloned());
    // 同坐标去重：后出现的（子版本）赢，位置取最后一次出现的地方。
    let mut last_index = HashMap::new();
    for (index, library) in libraries.iter().enumerate() {
        last_index.insert(library.name.clone(), index);
    }
    let libraries = libraries
        .into_iter()
        .enumerate()
        .filter(|(index, library)| last_index.get(&library.name) == Some(index))
        .map(|(_, library)| library)
        .collect();

    let arguments = match (&child.arguments, &parent.arguments) {
        (Some(ours), Some(theirs)) => Some(Arguments {
            game: theirs
                .game
                .iter()
                .chain(ours.game.iter())
                .cloned()
                .collect(),
            jvm: theirs.jvm.iter().chain(ours.jvm.iter()).cloned().collect(),
        }),
        (Some(ours), None) => Some(ours.clone()),
        (None, Some(theirs)) => Some(theirs.clone()),
        (None, None) => None,
    };

    let main_class = if child.main_class.is_empty() {
        parent.main_class.clone()
    } else {
        child.main_class.clone()
    };

    VersionJson {
        id: child.id.clone(),
        kind: child.kind.or(parent.kind),
        main_class,
        inherits_from: None,
        assets: child.assets.clone().or_else(|| parent.assets.clone()),
        asset_index: child
            .asset_index
            .clone()
            .or_else(|| parent.asset_index.clone()),
        // 客户端/服务端下载项各自回退：加载器版本 json 只带 server 时，
        // 客户端 jar 仍然要从父版本继承（旧实现整份 replace，会丢掉 client）。
        downloads: Downloads {
            client: child
                .downloads
                .client
                .clone()
                .or_else(|| parent.downloads.client.clone()),
            server: child
                .downloads
                .server
                .clone()
                .or_else(|| parent.downloads.server.clone()),
        },
        libraries,
        arguments,
        minecraft_arguments: child
            .minecraft_arguments
            .clone()
            .or_else(|| parent.minecraft_arguments.clone()),
        java_version: child
            .java_version
            .clone()
            .or_else(|| parent.java_version.clone()),
        logging: child
            .logging
            .clone()
            .filter(|logging| !logging.client.file.url.is_empty())
            .or_else(|| parent.logging.clone()),
        minimum_launcher_version: child
            .minimum_launcher_version
            .max(parent.minimum_launcher_version),
        compliance_level: child.compliance_level.or(parent.compliance_level),
        release_time: child
            .release_time
            .clone()
            .or_else(|| parent.release_time.clone()),
        time: child.time.clone().or_else(|| parent.time.clone()),
        jar: child
            .jar
            .clone()
            .or_else(|| parent.jar.clone())
            .or_else(|| Some(parent.id.clone())),
    }
}

/// 资源索引（assets）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndex {
    pub id: String,
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, rename = "totalSize")]
    pub total_size: u64,
    #[serde(default)]
    pub url: String,
}

/// 版本要求的 Java：`component` 是 Mojang 的运行时组件名（launchermeta 清单里能查到）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaVersion {
    #[serde(default)]
    pub component: String,
    #[serde(default, rename = "majorVersion")]
    pub major_version: u32,
}

/// 日志配置：客户端启动时要注入的 log4j 配置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Logging {
    #[serde(default)]
    pub client: LoggingClient,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggingClient {
    /// 完整 jvm 参数，形如 `-Dlog4j.configurationFile=${path}`。
    #[serde(default)]
    pub argument: String,
    #[serde(default)]
    pub file: LoggingFile,
    /// 配置类型，新版本是 `log4j2-xml`。
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggingFile {
    pub id: String,
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub url: String,
}

/// 版本自带的下载项（客户端 jar、服务端 jar）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Downloads {
    #[serde(default)]
    pub client: Option<Download>,
    #[serde(default)]
    pub server: Option<Download>,
}

/// 一个可下载文件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    /// 库文件在 `libraries/` 下的相对路径（新格式才有）。
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub url: String,
}

/// 一个库。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    pub name: String,
    #[serde(default)]
    pub downloads: LibraryDownloads,
    /// 旧格式：`{"linux": "natives-linux", "osx": "natives-osx", ...}`。
    #[serde(default)]
    pub natives: Option<HashMap<String, String>>,
    #[serde(default)]
    pub extract: Option<Extract>,
    #[serde(default)]
    pub rules: Option<Vec<Rule>>,
    /// 非官方库（Forge / Fabric 等）可能给一个 maven 根地址。
    #[serde(default)]
    pub url: Option<String>,
    /// 库自带的哈希和大小：Fabric/Quilt 的 profile json 不用 `downloads` 而直接用这些字段。
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub md5: Option<String>,
}

impl Library {
    /// 按 rules 判断这个库在当前平台是否生效；没有 rules 就总是生效。
    pub fn allows(&self, platform: &Platform, features: Features) -> bool {
        rules_allow(self.rules.as_deref().unwrap_or(&[]), platform, features)
    }

    /// 当前平台的 natives 分类器名（旧格式库才有）。
    pub fn natives_classifier(&self, platform: &Platform) -> Option<&str> {
        self.natives
            .as_ref()?
            .get(platform.native_classifier_os())
            .map(String::as_str)
    }

    /// 当前平台要解压的 natives 包。
    pub fn natives_download(&self, platform: &Platform) -> Option<&Download> {
        let classifier = self.natives_classifier(platform)?;
        self.downloads.classifiers.as_ref()?.get(classifier)
    }

    /// classpath 上应该出现的那个 jar。
    ///
    /// 官方库用 `downloads.artifact`；Fabric/Quilt 的 profile json 只在库上给
    /// `url` + `sha1` + `size`，这里把两种形式统一成 [`Download`]。
    /// 只有分类器、没有本体也没有 maven 根的库（旧格式的 natives 包）返回 `None`。
    pub fn artifact_for_classpath(&self) -> Option<Download> {
        if let Some(artifact) = &self.downloads.artifact {
            return Some(artifact.clone());
        }
        let has_own_info =
            self.url.is_some() || self.sha1.as_deref().is_some_and(|sha1| !sha1.is_empty());
        if !has_own_info {
            return None;
        }
        let path = self.maven_path(None)?;
        let relative = path.to_string_lossy().into_owned();
        let base = self
            .url
            .as_deref()
            .unwrap_or("https://libraries.minecraft.net")
            .trim_end_matches('/');
        Some(Download {
            path: Some(relative.clone()),
            sha1: self.sha1.clone().unwrap_or_default(),
            size: self.size.unwrap_or(0),
            url: format!("{base}/{relative}"),
        })
    }

    /// maven 坐标 → `group/artifact/version/artifact-version[-classifier].jar`。
    ///
    /// 新格式的 artifact 自带 `path` 字段，这个函数是给旧格式和加载器库兜底的。
    pub fn maven_path(&self, classifier: Option<&str>) -> Option<PathBuf> {
        let parts: Vec<&str> = self.name.split(':').collect();
        if parts.len() < 3 {
            return None;
        }
        let group = parts[0];
        let artifact = parts[1];
        let version = parts[2];
        // 坐标自带第五段时（`g:a:v:classifier`），以坐标为准。
        let classifier = classifier.or_else(|| parts.get(3).copied());
        // 坐标来自远程 json：任何一段带 `..`（或路径分隔符）都可能让
        // `group` 的 `.`→`/` 替换拼出绝对路径 / 越界路径，整条坐标判为不可用。
        let segments = [Some(group), Some(artifact), Some(version), classifier];
        if segments.into_iter().flatten().any(|segment| {
            segment.is_empty() || segment.contains("..") || segment.contains(['/', '\\'])
        }) {
            return None;
        }
        // `group` 里出现空段（`.a` / `a.` / `a..b`）时，替换会多出 `/` 开头，
        // 同样要拒绝；正常的 `com.example` 不受影响。
        if group.split('.').any(str::is_empty) {
            return None;
        }
        let group = group.replace('.', "/");
        let mut file = format!("{artifact}-{version}");
        if let Some(classifier) = classifier {
            file.push('-');
            file.push_str(classifier);
        }
        file.push_str(".jar");
        Some(PathBuf::from(group).join(artifact).join(version).join(file))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryDownloads {
    #[serde(default)]
    pub artifact: Option<Download>,
    #[serde(default)]
    pub classifiers: Option<HashMap<String, Download>>,
}

/// natives 解压规则。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extract {
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// `arguments` 对象（1.13+）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<Argument>,
    #[serde(default)]
    pub jvm: Vec<Argument>,
}

/// 参数项：要么是纯字符串，要么带 rules 条件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Argument {
    Plain(String),
    Conditional {
        rules: Vec<Rule>,
        value: ArgumentValue,
    },
}

/// 条件参数的值：单个字符串或字符串数组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentValue {
    One(String),
    Many(Vec<String>),
}

/// rules 里的一条规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub action: RuleAction,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    Allow,
    Disallow,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsRule {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    /// 规范里是正则（例如 Windows 的 `^10\.`）；当前还没做系统版本探测，
    /// 命中 `os.version` 的规则按「不匹配」处理，避免误按别的平台规则。
    #[serde(default)]
    pub version: Option<String>,
}

impl Rule {
    /// 这条规则是否命中当前平台与 features。
    pub fn matches(&self, platform: &Platform, features: Features) -> bool {
        if let Some(os) = &self.os {
            if let Some(name) = &os.name
                && name != platform.os_name()
            {
                return false;
            }
            if let Some(arch) = &os.arch
                && arch != platform.arch_name()
            {
                return false;
            }
            // TODO(platform): 补系统版本探测后支持规范里的正则匹配。
            if os.version.is_some() {
                return false;
            }
        }
        if let Some(wanted) = &self.features {
            for (key, expected) in wanted {
                if features.get(key) != *expected {
                    return false;
                }
            }
        }
        true
    }
}

/// 启动器支持的 features 开关（对应 json 里的 `features` 键）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    pub demo_user: bool,
    pub custom_resolution: bool,
    pub quick_play_singleplayer: bool,
    pub quick_play_multiplayer: bool,
    pub quick_play_realms: bool,
}

impl Features {
    /// 按 json 里的键取值；不认识的键一律 false。
    pub fn get(self, key: &str) -> bool {
        match key {
            "is_demo_user" => self.demo_user,
            "has_custom_resolution" => self.custom_resolution,
            "has_quick_plays_support" => false,
            "is_quick_play_singleplayer" => self.quick_play_singleplayer,
            "is_quick_play_multiplayer" => self.quick_play_multiplayer,
            "is_quick_play_realms" => self.quick_play_realms,
            _ => false,
        }
    }
}

/// rules 求值：按顺序应用，最后一条命中的规则决定结果；空 rules 视为允许。
pub fn rules_allow(rules: &[Rule], platform: &Platform, features: Features) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        if rule.matches(platform, features) {
            allowed = rule.action == RuleAction::Allow;
        }
    }
    allowed
}

fn flatten(list: &[Argument], platform: &Platform, features: Features) -> Vec<String> {
    let mut out = Vec::new();
    for argument in list {
        match argument {
            Argument::Plain(value) => out.push(value.clone()),
            Argument::Conditional { rules, value } => {
                if !rules_allow(rules, platform, features) {
                    continue;
                }
                match value {
                    ArgumentValue::One(value) => out.push(value.clone()),
                    ArgumentValue::Many(values) => out.extend(values.iter().cloned()),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::platform::Platform;

    const V26: &str = include_str!("../../tests/fixtures/26.3.json");
    const V1122: &str = include_str!("../../tests/fixtures/1.12.2.json");

    fn linux() -> Platform {
        Platform::detect("linux", "x86_64").unwrap()
    }

    fn windows() -> Platform {
        Platform::detect("windows", "x86_64").unwrap()
    }

    fn osx() -> Platform {
        Platform::detect("osx", "x86_64").unwrap()
    }

    #[test]
    fn parses_modern_263() {
        let json: VersionJson = serde_json::from_str(V26).unwrap();
        assert_eq!(json.id, "26.3");
        assert_eq!(json.kind, Some(VersionKind::Release));
        assert_eq!(json.main_class, "net.minecraft.client.main.Main");
        assert!(json.is_modern_arguments());
        assert!(!json.is_legacy_assets());
        assert_eq!(json.assets.as_deref(), Some("34"));
        assert_eq!(json.asset_index_id(), Some("34"));
        assert_eq!(json.libraries.len(), 114);
        assert_eq!(json.java_version.as_ref().unwrap().major_version, 25);
        assert_eq!(
            json.logging.as_ref().unwrap().client.file.id,
            "client-1.21.2.xml"
        );
        assert_eq!(json.downloads.client.as_ref().unwrap().size, 41_483_720);
        assert_eq!(json.arguments.as_ref().unwrap().game.len(), 26);
        assert_eq!(json.arguments.as_ref().unwrap().jvm.len(), 15);
    }

    #[test]
    fn modern_arguments_follow_platform_and_features() {
        let json: VersionJson = serde_json::from_str(V26).unwrap();
        let features = Features::default();

        let jvm = json.jvm_arguments(&linux(), features);
        assert!(jvm.contains(&"-cp".to_owned()));
        assert!(jvm.contains(&"${classpath}".to_owned()));
        // macOS / Windows / 32 位专属参数不能出现在 Linux x86_64 上。
        assert!(!jvm.iter().any(|a| a.contains("XstartOnFirstThread")));
        assert!(!jvm.iter().any(|a| a.contains("HeapDumpPath")));
        assert!(!jvm.contains(&"-Xss1M".to_owned()));

        let game = json.game_arguments(&linux(), features);
        assert!(game.contains(&"--username".to_owned()));
        assert!(game.contains(&"${auth_player_name}".to_owned()));
        assert!(!game.contains(&"--demo".to_owned()));
        assert!(!game.contains(&"--width".to_owned()));

        // 打开 demo 与自定义分辨率后，对应参数才出现。
        let features = Features {
            demo_user: true,
            custom_resolution: true,
            ..Features::default()
        };
        let game = json.game_arguments(&linux(), features);
        assert!(game.contains(&"--demo".to_owned()));
        assert!(game.contains(&"--width".to_owned()));
        assert!(game.contains(&"${resolution_width}".to_owned()));
    }

    #[test]
    fn merging_empty_child_logging_falls_back_to_parent() {
        let parent: VersionJson = serde_json::from_str(V26).unwrap();
        // Forge 这类安装器生成的 json 会带一个空的 logging 对象。
        let child: VersionJson = serde_json::from_str(
            r#"{"id":"26.3-forge-test","inheritsFrom":"26.3","mainClass":"x","libraries":[],"logging":{}}"#,
        )
        .unwrap();
        let merged = merge_inherited(&child, &parent);
        assert_eq!(
            merged.logging.unwrap().client.file.url,
            parent.logging.unwrap().client.file.url
        );
    }

    /// 客户端/服务端下载项要各自继承父版本：加载器 json 只写 server 时不能丢 client。
    #[test]
    fn merge_inherited_downloads_fall_back_per_field() {
        let parent: VersionJson = serde_json::from_str(
            r#"{"id":"1.20.1","downloads":{"client":{"sha1":"aaa","size":10,"url":"https://example/client.jar"},"server":{"sha1":"bbb","size":20,"url":"https://example/server.jar"}}}"#,
        )
        .unwrap();
        let parent_client = parent.downloads.client.clone().unwrap();
        let parent_server = parent.downloads.server.clone().unwrap();

        // 子版本只给 server：client 从父版本继承，server 用子版本自己的。
        let child: VersionJson = serde_json::from_str(
            r#"{"id":"1.20.1-forge-test","mainClass":"x","libraries":[],"downloads":{"server":{"sha1":"ccc","size":30,"url":"https://example/child-server.jar"}}}"#,
        )
        .unwrap();
        let merged = merge_inherited(&child, &parent);
        assert_eq!(merged.downloads.client, Some(parent_client.clone()));
        assert_eq!(merged.downloads.server, child.downloads.server.clone());

        // 子版本完全没有 download 信息：两份都继承。
        let empty: VersionJson =
            serde_json::from_str(r#"{"id":"1.20.1-forge-test","mainClass":"x","libraries":[]}"#)
                .unwrap();
        let merged = merge_inherited(&empty, &parent);
        assert_eq!(merged.downloads.client, Some(parent_client.clone()));
        assert_eq!(merged.downloads.server, Some(parent_server.clone()));

        // 子版本都给了：用自己的。
        let full: VersionJson = serde_json::from_str(
            r#"{"id":"1.20.1-forge-test","mainClass":"x","libraries":[],"downloads":{"client":{"sha1":"ddd","size":40,"url":"https://example/child-client.jar"},"server":{"sha1":"eee","size":50,"url":"https://example/child-server.jar"}}}"#,
        )
        .unwrap();
        let merged = merge_inherited(&full, &parent);
        assert_eq!(merged.downloads, full.downloads);
    }

    #[test]
    fn parses_legacy_1122() {
        let json: VersionJson = serde_json::from_str(V1122).unwrap();
        assert_eq!(json.id, "1.12.2");
        assert!(!json.is_modern_arguments());
        assert_eq!(json.asset_index_id(), Some("1.12"));
        assert_eq!(json.libraries.len(), 39);
        assert_eq!(json.java_version.as_ref().unwrap().major_version, 8);
        assert!(
            json.minecraft_arguments
                .as_deref()
                .unwrap()
                .contains("${auth_player_name}")
        );

        // 旧格式参数按空格切开。
        let game = json.game_arguments(&linux(), Features::default());
        assert_eq!(game.first().map(String::as_str), Some("--username"));
        assert!(game.contains(&"${version_name}".to_owned()));

        // 旧格式 json 没有 jvm 参数，natives 由 launch 处理。
        assert!(json.jvm_arguments(&linux(), Features::default()).is_empty());

        // 旧格式里有一个 natives 库：Linux 上拿到 natives-linux 分类器与下载项。
        let natives: Vec<&Library> = json
            .libraries
            .iter()
            .filter(|lib| lib.natives.is_some())
            .collect();
        assert_eq!(natives.len(), 5);
        let lwjgl_platform = natives
            .iter()
            .find(|lib| lib.name.contains("lwjgl-platform"))
            .expect("should have lwjgl-platform");
        assert_eq!(
            lwjgl_platform.natives_classifier(&linux()),
            Some("natives-linux")
        );
        assert_eq!(
            lwjgl_platform.natives_download(&linux()).unwrap().sha1,
            "931074f46c795d2f7b30ed6395df5715cfd7675b"
        );
        // 规则里 disallow osx 的库在 Linux 上仍然生效。
        assert!(lwjgl_platform.allows(&linux(), Features::default()));
        assert!(!lwjgl_platform.allows(&osx(), Features::default()));
    }

    #[test]
    fn os_rules_disable_libraries_on_wrong_platform() {
        let rule: Rule =
            serde_json::from_str(r#"{"action": "allow", "os": {"name": "windows"}}"#).unwrap();
        assert!(rules_allow(
            std::slice::from_ref(&rule),
            &windows(),
            Features::default()
        ));
        assert!(!rules_allow(&[rule], &linux(), Features::default()));

        // 空 rules 视为允许。
        assert!(rules_allow(&[], &linux(), Features::default()));
    }

    #[test]
    fn os_version_rules_are_conservatively_skipped() {
        let rule: Rule = serde_json::from_str(
            r#"{"action": "allow", "os": {"name": "windows", "version": "^10\\."}}"#,
        )
        .unwrap();
        assert!(!rules_allow(&[rule], &windows(), Features::default()));
    }

    #[test]
    fn maven_path_is_computed_from_coordinate() {
        let library: Library =
            serde_json::from_str(r#"{"name": "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209"}"#)
                .unwrap();
        assert_eq!(
            library.maven_path(None).unwrap(),
            PathBuf::from(
                "org/lwjgl/lwjgl/lwjgl/2.9.4-nightly-20150209/lwjgl-2.9.4-nightly-20150209.jar"
            )
        );
        assert_eq!(
            library.maven_path(Some("natives-linux")).unwrap(),
            PathBuf::from(
                "org/lwjgl/lwjgl/lwjgl/2.9.4-nightly-20150209/lwjgl-2.9.4-nightly-20150209-natives-linux.jar"
            )
        );
    }

    #[test]
    fn maven_path_rejects_traversal_in_coordinate() {
        let bad = [
            "org..evil:artifact:1.0",
            "../evil:artifact:1.0",
            "org.example:..:1.0",
            "org.example:artifact:../1.0",
            "org.example:artifact:1.0:../classifier",
            ".example:artifact:1.0",
        ];
        for name in bad {
            let library: Library =
                serde_json::from_str(&format!(r#"{{"name": "{name}"}}"#)).unwrap();
            assert!(
                library.maven_path(None).is_none(),
                "{name} should be rejected"
            );
        }
        // 正常的 group 仍然把 `.` 换成 `/`。
        let library: Library = serde_json::from_str(r#"{"name": "com.example:lib:1.0"}"#).unwrap();
        assert_eq!(
            library.maven_path(None).unwrap(),
            PathBuf::from("com/example/lib/1.0/lib-1.0.jar")
        );
    }
}
