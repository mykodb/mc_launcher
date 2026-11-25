//! 把 Minecraft 的 log4j XML 日志拍平成一行一条，方便界面按级别上色。
//!
//! 原生日志长这样（每个事件四行以上，还带 CDATA 包装）：
//!
//! ```text
//!   <log4j:Event logger="bib" timestamp="1793497705643" level="INFO" thread="Client thread">
//!     <log4j:Message><![CDATA[Setting user: Steve]]></log4j:Message>
//!   </log4j:Event>
//! ```
//!
//! 拍平后是 `03:09:24  INFO  Client thread  Minecraft  Setting user: Steve`。解析是纯字符串处理，
//! 不认 XML：日志是流式 tail 出来的，可能从半个事件开始，也可能截断在中间。
//! 不认识的行原样保留一行一条，宁可难看也不丢内容。

/// 日志级别，只用来决定颜色和列的宽度。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    #[default]
    Other,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Other => "",
        }
    }

    fn parse(text: &str) -> Level {
        match text {
            "ERROR" | "FATAL" => Level::Error,
            "WARN" => Level::Warn,
            "INFO" => Level::Info,
            "DEBUG" | "TRACE" => Level::Debug,
            _ => Level::Other,
        }
    }
}

/// 从 `<log4j:Event>` 那一行读出来的元信息。
#[derive(Clone, Default)]
struct Event {
    level: Level,
    timestamp: Option<i64>,
    thread: String,
    logger: String,
}

/// 一行日志。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub level: Level,
    /// 事件时间（epoch 毫秒），1.12.2 和 26.x 都有。
    pub timestamp: Option<i64>,
    /// 线程名，MC 的日志里很有用（Render thread / Client thread / main）。
    pub thread: String,
    /// 来源类名。高版本不混淆，是 `net.minecraft.client.Minecraft` 这种全名。
    pub logger: String,
    pub message: String,
    /// 原始几行，留着给"复制"和排错用。
    pub raw: String,
}

/// 把 tail 出来的若干行拍平成条目。
pub fn parse(lines: &[String]) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut current: Option<Event> = None;
    // CDATA 里的消息可能跨行（栈、超长报错），这时后续行往最后一条上拼。
    let mut in_block = false;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if in_block {
            let (text, closed) = strip_close(trimmed);
            if let Some(last) = out.last_mut() {
                last.message.push('\n');
                last.message.push_str(text);
                last.raw.push('\n');
                last.raw.push_str(trimmed);
            }
            in_block = !closed;
            continue;
        }

        if let Some((body, closed)) = open_body(trimmed, "<log4j:Message>", "</log4j:Message>") {
            let event = current.clone().unwrap_or_default();
            out.push(Entry {
                level: event.level,
                timestamp: event.timestamp,
                thread: event.thread,
                logger: event.logger,
                message: strip_cdata(body).to_owned(),
                raw: trimmed.to_owned(),
            });
            in_block = !closed;
            continue;
        }

        if let Some((body, closed)) = open_body(trimmed, "<log4j:Throwable>", "</log4j:Throwable>")
        {
            // 栈直接按错误行渲染。
            let event = current.clone().unwrap_or_default();
            out.push(Entry {
                level: Level::Error,
                timestamp: event.timestamp,
                thread: event.thread,
                logger: event.logger,
                message: strip_cdata(body).to_owned(),
                raw: trimmed.to_owned(),
            });
            in_block = !closed;
            continue;
        }

        if trimmed.starts_with("<log4j:Event") {
            let level = attr(trimmed, "level")
                .map(Level::parse)
                .unwrap_or(Level::Other);
            let timestamp = attr(trimmed, "timestamp").and_then(|value| value.parse().ok());
            let thread = attr(trimmed, "thread").unwrap_or_default().to_owned();
            let logger = attr(trimmed, "logger").unwrap_or_default().to_owned();
            current = Some(Event {
                level,
                timestamp,
                thread,
                logger,
            });
            continue;
        }

        if trimmed.starts_with("</log4j:Event") {
            current = None;
            continue;
        }

        // 既不是标签也不是已知结构：原样留一行，宁可难看也不丢。
        let event = current.clone().unwrap_or_default();
        out.push(Entry {
            level: event.level,
            timestamp: event.timestamp,
            thread: event.thread,
            logger: event.logger,
            message: trimmed.to_owned(),
            raw: trimmed.to_owned(),
        });
    }

    out
}

/// 去掉行尾的闭合标签与 CDATA 尾巴，返回（剩下的文本，是否闭合）。
fn strip_close(text: &str) -> (&str, bool) {
    let mut text = text;
    let mut closed = false;
    if let Some(rest) = text.strip_suffix("</log4j:Message>") {
        text = rest;
        closed = true;
    }
    if let Some(rest) = text.strip_suffix("</log4j:Throwable>") {
        text = rest;
        closed = true;
    }
    if let Some(rest) = text.strip_suffix("]]>") {
        text = rest;
    }
    (text, closed)
}

/// 取出 `<open>…</close>` 之间的内容，返回（内容，是否在本行闭合）。
fn open_body<'a>(line: &'a str, open: &str, close: &str) -> Option<(&'a str, bool)> {
    let start = line.find(open)? + open.len();
    let rest = &line[start..];
    match rest.find(close) {
        Some(end) => Some((&rest[..end], true)),
        None => Some((rest, false)),
    }
}

fn strip_cdata(text: &str) -> &str {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_prefix("<![CDATA[").unwrap_or(trimmed);
    trimmed.strip_suffix("]]>").unwrap_or(trimmed)
}

fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn flattens_one_event_into_one_line() {
        let entries = parse(&lines(
            r#"  <log4j:Event logger="bib" timestamp="1793497705643" level="INFO" thread="Client thread">
    <log4j:Message><![CDATA[Setting user: Steve]]></log4j:Message>
  </log4j:Event>"#,
        ));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].level, Level::Info);
        assert_eq!(entries[0].thread, "Client thread");
        assert_eq!(entries[0].logger, "bib");
        assert_eq!(entries[0].timestamp, Some(1_793_497_705_643));
        assert_eq!(entries[0].message, "Setting user: Steve");
    }

    #[test]
    fn throwable_is_an_error_with_its_trace() {
        let entries = parse(&lines(
            r#"  <log4j:Event logger="x" timestamp="1" level="ERROR" thread="main">
    <log4j:Message><![CDATA[boom]]></log4j:Message>
    <log4j:Throwable><![CDATA[java.lang.RuntimeException: boom]]></log4j:Throwable>
  </log4j:Event>"#,
        ));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, Level::Error);
        assert!(entries[1].message.contains("RuntimeException"));
        assert_eq!(entries[1].level, Level::Error);
    }

    #[test]
    fn multibyte_continuation_lines_join_the_message() {
        let entries = parse(&lines(
            r#"  <log4j:Event logger="x" timestamp="1" level="INFO" thread="main">
    <log4j:Message><![CDATA[first line
second line]]></log4j:Message>
  </log4j:Event>"#,
        ));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "first line\nsecond line");
    }

    #[test]
    fn plain_lines_survive_untouched() {
        let entries = parse(&lines("hello\nworld"));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].level, Level::Other);
        assert_eq!(entries[1].message, "world");
    }

    #[test]
    fn truncated_tail_starting_mid_event_still_renders() {
        let entries = parse(&lines(
            r#"    <log4j:Message><![CDATA[orphan message]]></log4j:Message>"#,
        ));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "orphan message");
    }
}
