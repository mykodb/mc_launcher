//! 界面本地化。
//!
//! 文案放在 `locales/<语言>/main.json`（键值对扁平对象），编译时嵌进二进制，
//! 运行时用 [`init`] 选语言、用 [`text`] / [`tr!`] 取文案。占位符写成 `{name}`，
//! 没初始化时按系统语言探测，探测不到就用简体中文。
//!
//! 现在的约定：CLI / GUI 这类展示层的文本走这里；库内部的错误与日志消息一律英文，
//! 不进本地化（i18n 只负责给人看的界面文案）。

use std::collections::HashMap;
use std::sync::OnceLock;

/// 目前支持的语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    ZhCn,
    EnUs,
}

impl Language {
    /// 所有支持的语言（顺序就是 CLI 里展示的顺序）。
    pub const ALL: [Language; 2] = [Language::ZhCn, Language::EnUs];

    /// BCP 47 标签，同时用于找 `locales/<tag>/main.json`。
    pub fn tag(self) -> &'static str {
        match self {
            Language::ZhCn => "zh-CN",
            Language::EnUs => "en-US",
        }
    }

    /// 给用户看的语言名。
    pub fn label(self) -> &'static str {
        match self {
            Language::ZhCn => "简体中文",
            Language::EnUs => "English",
        }
    }

    /// 解析语言标签；`zh` / `zh_cn` / `en_US` 这类写法都认。
    pub fn parse(tag: &str) -> Option<Self> {
        let normalized = tag.trim().to_ascii_lowercase().replace('_', "-");
        match normalized.split('-').next()? {
            "zh" => Some(Language::ZhCn),
            "en" => Some(Language::EnUs),
            _ => None,
        }
    }

    /// 按系统语言探测，探测不到就简体中文。
    pub fn detect() -> Self {
        sys_locale::get_locale()
            .and_then(|locale| Self::parse(&locale))
            .unwrap_or(Language::ZhCn)
    }
}

const ZH_CN: &str = include_str!("../../locales/zh-CN/main.json");
const EN_US: &str = include_str!("../../locales/en-US/main.json");

fn catalog_source(language: Language) -> &'static str {
    match language {
        Language::ZhCn => ZH_CN,
        Language::EnUs => EN_US,
    }
}

fn parse_catalog(language: Language) -> HashMap<String, String> {
    let source = catalog_source(language);
    match serde_json::from_str::<HashMap<String, String>>(source) {
        Ok(catalog) => catalog,
        Err(err) => panic!(
            "failed to parse locales/{}/main.json: {err}",
            language.tag()
        ),
    }
}

/// 一种语言的文案表：查不到本语言就回退简体中文，再查不到把键名原样返回。
pub struct I18n {
    language: Language,
    active: HashMap<String, String>,
    fallback: HashMap<String, String>,
}

impl I18n {
    pub fn new(language: Language) -> Self {
        let fallback = parse_catalog(Language::ZhCn);
        let active = if language == Language::ZhCn {
            fallback.clone()
        } else {
            parse_catalog(language)
        };
        Self {
            language,
            active,
            fallback,
        }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// 取一条文案并把 `{name}` 占位符替换成参数。键不存在时返回键名本身，
    /// 这样界面不会因为漏翻译而空掉，也方便测试抓漏。
    pub fn text(&self, key: &str, args: &[(&str, String)]) -> String {
        let template = self.active.get(key).or_else(|| self.fallback.get(key));
        match template {
            Some(template) => fill(template, args),
            None => key.to_owned(),
        }
    }
}

/// 把 `{name}` 替换成参数值；不认识的占位符原样保留。
fn fill(template: &str, args: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('}').map(|offset| open + offset) else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &rest[open + 1..close];
        match args.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => out.push_str(&rest[open..=close]),
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

static CURRENT: OnceLock<I18n> = OnceLock::new();

/// 设置界面语言。整个进程只生效一次，重复调用会被忽略。
pub fn init(language: Language) {
    let _ = CURRENT.set(I18n::new(language));
}

/// 当前界面语言（没初始化就按系统探测）。
pub fn language() -> Language {
    CURRENT
        .get()
        .map(I18n::language)
        .unwrap_or_else(Language::detect)
}

/// 取一条文案。没初始化就按系统语言临时建一份。
pub fn text(key: &str, args: &[(&str, String)]) -> String {
    match CURRENT.get() {
        Some(i18n) => i18n.text(key, args),
        None => I18n::new(Language::detect()).text(key, args),
    }
}

/// 写文案的宏：`tr!("mods-enabled", file = name)`。
///
/// 变量名会原样填进 `{name}` 占位符。
#[macro_export]
macro_rules! tr {
    ($key:expr $(, $name:ident = $value:expr)* $(,)?) => {{
        $crate::core::i18n::text($key, &[$((stringify!($name), ($value).to_string())),*])
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_detects_language_tags() {
        assert_eq!(Language::parse("zh-CN"), Some(Language::ZhCn));
        assert_eq!(Language::parse("zh_CN"), Some(Language::ZhCn));
        assert_eq!(Language::parse("zh-tw"), Some(Language::ZhCn));
        assert_eq!(Language::parse("en_US"), Some(Language::EnUs));
        assert_eq!(Language::parse("fr-FR"), None);
    }

    #[test]
    fn renders_both_languages() {
        let zh = I18n::new(Language::ZhCn);
        assert_eq!(
            zh.text("mods-enabled", &[("file", "a.jar".to_owned())]),
            "已启用：a.jar"
        );
        let en = I18n::new(Language::EnUs);
        assert_eq!(
            en.text("mods-enabled", &[("file", "a.jar".to_owned())]),
            "Enabled: a.jar"
        );
    }

    #[test]
    fn missing_keys_fall_back_to_key_name() {
        let zh = I18n::new(Language::ZhCn);
        assert_eq!(zh.text("no-such-key", &[]), "no-such-key");
    }

    #[test]
    fn unknown_placeholders_stay_literal() {
        let zh = I18n::new(Language::ZhCn);
        assert_eq!(
            zh.text("mods-enabled", &[("missing", "x".to_owned())]),
            "已启用：{file}"
        );
    }

    #[test]
    fn both_catalogs_have_the_same_keys() {
        let zh = parse_catalog(Language::ZhCn);
        let en = parse_catalog(Language::EnUs);
        let mut zh_keys: Vec<_> = zh.keys().cloned().collect();
        let mut en_keys: Vec<_> = en.keys().cloned().collect();
        zh_keys.sort();
        en_keys.sort();
        assert_eq!(zh_keys, en_keys);
    }

    #[test]
    fn fills_count_placeholders() {
        let zh = I18n::new(Language::ZhCn);
        let text = zh.text(
            "mods-counts",
            &[
                ("enabled", "1".to_owned()),
                ("disabled", "0".to_owned()),
                ("nested", "2".to_owned()),
                ("info", "0".to_owned()),
                ("warn", "0".to_owned()),
                ("error", "3".to_owned()),
            ],
        );
        assert_eq!(
            text,
            "已启用 1 / 禁用 0 / 内嵌 2 / 提示 0 / 注意 0 / 错误 3"
        );
    }
}
