//! Log level detection: JSON `level`/`severity` fields (names or pino/bunyan numbers), logfmt
//! (`level=info`), klog and Ruby prefixes, and level words near the start of text lines, after a
//! timestamp, thread or logger name (`2026-09-25 10:25:01,798 WARN [x]`, `[error]`, `ERRO[0000]`).
//! Also syslog priorities, OpenTelemetry, MongoDB and journald JSON, Redis marks, the first line
//! of a crash, and the HTTP status of access logs. Lines come without terminal escapes
//! (see [`crate::ansi`]).
//! [`is_continuation`] recognizes stack-trace lines, which take the level of the line before.

use serde_json::Value;

use crate::ansi;

/// A detected (or unknown) log level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
    Unknown,
}

impl LogLevel {
    pub const ALL: [LogLevel; 7] = [
        LogLevel::Trace,
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Warn,
        LogLevel::Error,
        LogLevel::Fatal,
        LogLevel::Unknown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LogLevel::Trace => "TRACE",
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
            LogLevel::Fatal => "FATAL",
            LogLevel::Unknown => "—",
        }
    }

    /// Level names, their common abbreviations (`ERR`, logrus' `ERRO`) and the names of Java
    /// util logging, syslog and MySQL.
    fn from_word(word: &str) -> Option<LogLevel> {
        let upper = word.trim().to_ascii_uppercase();
        Some(match upper.as_str() {
            "TRACE" | "TRC" | "TRAC" | "TRCE" | "VRB" | "FINER" | "FINEST" => LogLevel::Trace,
            "DEBUG" | "DBG" | "DEBU" | "DBUG" | "FINE" | "VERBOSE" => LogLevel::Debug,
            "INFO" | "INF" | "INFORMATION" | "NOTICE" | "NOTE" | "SYSTEM" => LogLevel::Info,
            "WARN" | "WARNING" | "WRN" => LogLevel::Warn,
            "ERROR" | "ERR" | "ERRO" | "SEVERE" => LogLevel::Error,
            "FATAL" | "FATA" | "FTL" | "CRITICAL" | "CRIT" | "PANIC" | "PANI" | "EMERG"
            | "EMERGENCY" | "ALERT" => LogLevel::Fatal,
            _ => return None,
        })
    }

    /// pino/bunyan numeric levels, 10 trace … 60 fatal, and Google Cloud's severities, 100 debug
    /// … 800 emergency.
    fn from_number(number: f64) -> Option<LogLevel> {
        Some(match number as i64 {
            600.. => LogLevel::Fatal,
            500.. => LogLevel::Error,
            400.. => LogLevel::Warn,
            200.. => LogLevel::Info,
            100.. => LogLevel::Debug,
            60.. => LogLevel::Fatal,
            50.. => LogLevel::Error,
            40.. => LogLevel::Warn,
            30.. => LogLevel::Info,
            20.. => LogLevel::Debug,
            10.. => LogLevel::Trace,
            _ => return None,
        })
    }

    /// Syslog severities: 0 emergency … 7 debug.
    fn from_syslog(severity: u64) -> Option<LogLevel> {
        Some(match severity {
            0..=2 => LogLevel::Fatal,
            3 => LogLevel::Error,
            4 => LogLevel::Warn,
            5 | 6 => LogLevel::Info,
            7 => LogLevel::Debug,
            _ => return None,
        })
    }

    /// OpenTelemetry's `severityNumber`: 1 trace … 24 fatal.
    fn from_otel(number: u64) -> Option<LogLevel> {
        Some(match number {
            1..=4 => LogLevel::Trace,
            5..=8 => LogLevel::Debug,
            9..=12 => LogLevel::Info,
            13..=16 => LogLevel::Warn,
            17..=20 => LogLevel::Error,
            21..=24 => LogLevel::Fatal,
            _ => return None,
        })
    }

    /// How serious an answered HTTP request is: a server error, a client error, or neither.
    fn from_http_status(status: u64) -> Option<LogLevel> {
        Some(match status {
            500..=599 => LogLevel::Error,
            400..=499 => LogLevel::Warn,
            100..=399 => LogLevel::Info,
            _ => return None,
        })
    }
}

/// How far into a text line the level may be: a timestamp, a pid, a thread and a logger name
/// usually come first; words later belong to the message.
const PREFIX_WORDS: usize = 12;
const PREFIX_BYTES: usize = 200;
/// Larger JSON lines are not parsed for a level (the parse runs on the UI thread).
const MAX_JSON_BYTES: usize = 16 * 1024;

/// Detects the level of one raw log line (without the pod/container prefix Kubyl adds).
pub fn detect_level(line: &str) -> LogLevel {
    let trimmed = line.trim_start();

    // JSON: {"level":"info", ...}, {"severity":"ERROR", ...}, {"level":50, ...}. Only the top
    // level, so this stays cheap on high-volume streams.
    if trimmed.starts_with('{')
        && trimmed.len() <= MAX_JSON_BYTES
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let mut named = false;
        for key in [
            "level",
            "severity",
            "loglevel",
            "logLevel",
            "log_level",
            "log.level",
            "levelname",
            "lvl",
            "@l",
            "Level",
            "LogLevel",
            "severityText",
            "severity_text",
            "SeverityText",
        ] {
            let level = match map.get(key) {
                Some(Value::String(s)) => {
                    named |= !s.is_empty();
                    // Some loggers color the word inside the JSON.
                    LogLevel::from_word(&ansi::parse(s).0)
                }
                Some(Value::Number(n)) => n.as_f64().and_then(LogLevel::from_number),
                _ => None,
            };
            if let Some(level) = level {
                return level;
            }
        }
        if let Some(level) = json_format_level(&map) {
            return level;
        }
        // A level of its own (Google Cloud's `DEFAULT`): words in the message don't change it.
        if named {
            return LogLevel::Unknown;
        }
    }

    // logfmt: `... level=info ...` or `... severity=ERROR ...`.
    for key in ["level=", "severity=", "loglevel=", "logLevel=", "lvl="] {
        if let Some(pos) = trimmed.find(key) {
            let rest = &trimmed[pos + key.len()..];
            let value = rest
                .trim_start_matches('"')
                .split(|c: char| c.is_whitespace() || c == '"')
                .next()
                .unwrap_or("");
            if let Some(level) = LogLevel::from_word(value) {
                return level;
            }
        }
    }

    let bytes = trimmed.as_bytes();
    // klog (Kubernetes components): `I0925 10:42:17.902123 ...`.
    if bytes.len() > 5
        && matches!(bytes[0], b'I' | b'W' | b'E' | b'F')
        && bytes[1..5].iter().all(u8::is_ascii_digit)
        && bytes[5] == b' '
    {
        return match bytes[0] {
            b'I' => LogLevel::Info,
            b'W' => LogLevel::Warn,
            b'E' => LogLevel::Error,
            _ => LogLevel::Fatal,
        };
    }
    // Ruby's Logger: `E, [2026-09-25T10:25:01.798 #1] ERROR -- : ...`.
    if bytes.len() > 3 && &bytes[1..4] == b", [" {
        match bytes[0] {
            b'D' => return LogLevel::Debug,
            b'I' => return LogLevel::Info,
            b'W' => return LogLevel::Warn,
            b'E' => return LogLevel::Error,
            b'F' => return LogLevel::Fatal,
            _ => {}
        }
    }

    syslog_level(trimmed)
        .or_else(|| crash_level(trimmed))
        .or_else(|| redis_level(trimmed))
        .or_else(|| access_log_level(trimmed))
        .or_else(|| text_level(trimmed))
        .or_else(|| logfmt_status_level(trimmed))
        .unwrap_or(LogLevel::Unknown)
}

/// The level of JSON lines that don't say it in a plain level field.
fn json_format_level(map: &serde_json::Map<String, Value>) -> Option<LogLevel> {
    let text = |key: &str| map.get(key).and_then(Value::as_str);
    let number = |key: &str| {
        let value = map.get(key)?;
        value.as_u64().or_else(|| value.as_str()?.parse().ok())
    };
    // ECS, nested: `{"log": {"level": "error"}}`.
    if let Some(Value::String(level)) = map.get("log").and_then(|log| log.get("level")) {
        return LogLevel::from_word(level);
    }
    if let Some(level) = ["severityNumber", "severity_number", "SeverityNumber"]
        .iter()
        .find_map(|key| number(key))
    {
        return LogLevel::from_otel(level);
    }
    // journald.
    if let Some(level) = number("PRIORITY") {
        return LogLevel::from_syslog(level);
    }
    // GELF counts like syslog. Elsewhere a small `level` may be a verbosity (Go's logr).
    if map.contains_key("short_message")
        && let Some(level) = number("level")
    {
        return LogLevel::from_syslog(level);
    }
    // MongoDB: `{"t": {"$date": …}, "s": "W", "c": "NETWORK", …}`.
    if map.contains_key("t")
        && map.contains_key("c")
        && let Some(severity) = text("s")
    {
        return Some(match severity.as_bytes().first()? {
            b'F' => LogLevel::Fatal,
            b'E' => LogLevel::Error,
            b'W' => LogLevel::Warn,
            b'I' => LogLevel::Info,
            b'D' => LogLevel::Debug,
            _ => return None,
        });
    }
    // Serilog's compact JSON leaves the level out when it's Information.
    if map.contains_key("@t")
        && (map.contains_key("@mt") || map.contains_key("@m"))
        && !map.contains_key("@l")
    {
        return Some(LogLevel::Info);
    }
    // ECS, nested: `{"http": {"response": {"status_code": 404}}}`.
    if let Some(status) = map
        .get("http")
        .and_then(|http| http.get("response")?.get("status_code")?.as_u64())
    {
        return LogLevel::from_http_status(status);
    }
    // An access log: a status only counts beside a request method.
    if ["method", "request_method", "http_method", "requestMethod"]
        .iter()
        .any(|key| text(key).is_some())
    {
        return ["status", "status_code", "statusCode"]
            .iter()
            .find_map(|key| number(key))
            .and_then(LogLevel::from_http_status);
    }
    None
}

/// Syslog's `<11>` in front: the facility times eight plus the severity.
fn syslog_level(line: &str) -> Option<LogLevel> {
    let (priority, _) = line.strip_prefix('<')?.split_once('>')?;
    if priority.len() > 3 {
        return None;
    }
    let priority: u64 = priority.parse().ok()?;
    (priority <= 191)
        .then(|| LogLevel::from_syslog(priority % 8))
        .flatten()
}

/// The first line of a crash: a Rust panic, a Java, .NET or Python exception, a Go stack.
fn crash_level(line: &str) -> Option<LogLevel> {
    if line.contains("' panicked at ") || line.starts_with("fatal error: ") {
        return Some(LogLevel::Fatal);
    }
    // The goroutine that crashed. A dump lists the others too, in other states.
    if line.starts_with("goroutine ") && line.contains(" [running") {
        return Some(LogLevel::Error);
    }
    let starts = [
        "Exception in thread ",
        "Unhandled exception",
        "Unhandled Exception",
        "Traceback (most recent call last)",
    ];
    if starts.iter().any(|start| line.starts_with(start)) {
        return Some(LogLevel::Error);
    }
    // `ValueError: …`, `java.lang.IllegalStateException: …`.
    let (name, _) = line.split_once(": ")?;
    let named = name.ends_with("Error") || name.ends_with("Exception");
    let identifier = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'$'));
    (named && identifier).then_some(LogLevel::Error)
}

/// Redis' mark after the time: `1:M 14 Oct 2026 13:45:01.123 * Ready to accept connections`.
fn redis_level(line: &str) -> Option<LogLevel> {
    let mut words = line.split(' ');
    let (pid, role) = words.next()?.split_once(':')?;
    if pid.is_empty()
        || !pid.bytes().all(|b| b.is_ascii_digit())
        || !matches!(role, "M" | "S" | "C" | "X")
    {
        return None;
    }
    match words.nth(4)? {
        "." => Some(LogLevel::Debug),
        "-" | "*" => Some(LogLevel::Info),
        "#" => Some(LogLevel::Warn),
        _ => None,
    }
}

/// The status after the quoted request of an access log: `"GET /x HTTP/1.1" 502 157`.
fn access_log_level(line: &str) -> Option<LogLevel> {
    line.match_indices("HTTP/").find_map(|(at, _)| {
        let rest = line[at + 5..].trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        let status = rest.strip_prefix("\" ")?.split(' ').next()?;
        LogLevel::from_http_status(status.parse().ok()?)
    })
}

/// The status of a logfmt request line: `method=GET path=/x status=502`.
fn logfmt_status_level(line: &str) -> Option<LogLevel> {
    let value = |key: &str| {
        line.split_whitespace()
            .filter_map(|pair| pair.split_once('='))
            .find_map(|(k, value)| (k == key).then(|| value.trim_matches('"')))
    };
    let status = value("status")?.parse().ok()?;
    value("method")?;
    LogLevel::from_http_status(status)
}

/// Level names that are also everyday words (`Note that…`, `(fine)`).
const EVERYDAY: [&str; 5] = ["fine", "note", "notice", "system", "alert"];

/// A level word near the start of a text line. Accepted when it's uppercase (`WARN`, `ERRO[0000]`,
/// `SEVERE:`), enclosed in brackets or angle brackets in any case (`[error]`, `[Warning]`,
/// `<warn>`, Apache's `[core:error]`), between tabs (`\twarn\t`), or the line's first word (`Error: …`). Postgres'
/// `LOG:` counts as info.
fn text_level(line: &str) -> Option<LogLevel> {
    let prefix = match line.char_indices().nth(PREFIX_BYTES) {
        Some((end, _)) => &line[..end],
        None => line,
    };
    let bytes = prefix.as_bytes();
    let mut words = 0;
    let mut start = None;
    for (ix, c) in prefix
        .char_indices()
        .chain(std::iter::once((prefix.len(), ' ')))
    {
        if c.is_ascii_alphabetic() {
            start.get_or_insert(ix);
            continue;
        }
        let Some(from) = start.take() else {
            continue;
        };
        let word = &prefix[from..ix];
        let before = from.checked_sub(1).map(|i| bytes[i]);
        // The character after the word, skipping the padding of `[WARN ]`.
        let after = prefix[ix..].trim_start_matches(' ').bytes().next();
        let uppercase = word.bytes().all(|b| b.is_ascii_uppercase());
        let enclosed =
            matches!(before, Some(b'[' | b'<' | b'(')) && matches!(after, Some(b']' | b'>' | b')'));
        // Apache's `[module:level]`.
        let in_module = before == Some(b':')
            && prefix[ix..].starts_with(']')
            && prefix[..from - 1]
                .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_')
                .ends_with('[')
            && !prefix[..from - 1].ends_with('[');
        let everyday = !uppercase
            && !matches!((before, after), (Some(b'['), Some(b']')))
            && !(words == 0 && after == Some(b':'))
            && EVERYDAY.iter().any(|w| w.eq_ignore_ascii_case(word));
        // Tab-separated console encoders (zap, Istio): `…Z\tinfo\tads\t…`.
        let tabbed = before == Some(b'\t') && prefix[ix..].starts_with('\t');
        // Part of a longer token (`com.example.Error`, `ErrorHandler`, `x_error`) isn't a level.
        let glued = matches!(before, Some(b'.' | b'_' | b'/' | b'$'))
            || prefix[ix..].starts_with(|c: char| c.is_ascii_digit() && !uppercase);
        if !glued {
            if uppercase && word == "LOG" && after == Some(b':') {
                return Some(LogLevel::Info);
            }
            // .NET's `fail: `. Elsewhere `FAIL` is a result (`3 FAIL`), not a level.
            if words == 0 && word.eq_ignore_ascii_case("fail") && prefix[ix..].starts_with(':') {
                return Some(LogLevel::Error);
            }
            if (uppercase || enclosed || in_module || tabbed || words == 0)
                && !everyday
                && let Some(level) = LogLevel::from_word(word)
            {
                return Some(level);
            }
        }
        words += 1;
        if words >= PREFIX_WORDS {
            break;
        }
    }
    None
}

/// A line that continues the one before (a stack trace): indented, or a Java `Caused by:` /
/// `Suppressed:` / `... 12 more`, or the start of a Python traceback. It takes the level of
/// the line before it from the same container.
pub fn is_continuation(line: &str) -> bool {
    if line.trim().is_empty() {
        return false;
    }
    line.starts_with([' ', '\t'])
        || line.starts_with("Caused by:")
        || line.starts_with("Suppressed:")
        || line.starts_with("Traceback (most recent call last)")
        || (line.starts_with("... ") && line.trim_end().ends_with(" more"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_json_level() {
        assert_eq!(
            detect_level(r#"{"level":"warn","msg":"disk low"}"#),
            LogLevel::Warn
        );
        assert_eq!(
            detect_level(r#"{"severity":"ERROR","msg":"boom"}"#),
            LogLevel::Error
        );
        // pino / bunyan.
        assert_eq!(detect_level(r#"{"level":50,"msg":"x"}"#), LogLevel::Error);
        assert_eq!(detect_level(r#"{"level":30,"msg":"x"}"#), LogLevel::Info);
        // ECS.
        assert_eq!(
            detect_level(r#"{"@timestamp":"2026","log.level":"warn","message":"x"}"#),
            LogLevel::Warn
        );
    }

    #[test]
    fn huge_json_lines_are_not_parsed() {
        let pad = "x".repeat(MAX_JSON_BYTES);
        let line = format!(r#"{{"level":"error","msg":"{pad}"}}"#);
        assert_eq!(detect_level(&line), LogLevel::Unknown);
    }

    #[test]
    fn detects_logfmt_level() {
        assert_eq!(
            detect_level(r#"time=2026-09-25 level=info msg="started""#),
            LogLevel::Info
        );
    }

    #[test]
    fn detects_bracketed_and_prefixed_text() {
        assert_eq!(detect_level("[ERROR] connection refused"), LogLevel::Error);
        assert_eq!(detect_level("WARN: retrying in 5s"), LogLevel::Warn);
        assert_eq!(detect_level("FATAL could not bind port"), LogLevel::Fatal);
        assert_eq!(detect_level("Error: listen EADDRINUSE"), LogLevel::Error);
    }

    #[test]
    fn detects_klog_prefixes() {
        assert_eq!(
            detect_level("E0925 10:42:17.902123       1 reflector.go:123] failed"),
            LogLevel::Error
        );
        assert_eq!(
            detect_level("I0925 10:42:17.902123 1 main.go:1] ok"),
            LogLevel::Info
        );
    }

    #[test]
    fn detects_levels_after_timestamps_and_threads() {
        let cases = [
            // Keycloak / Quarkus (JBoss log manager).
            (
                "2026-09-25 10:25:01,798 WARN  [org.keycloak.events] (executor-thread-88) type=\"REFRESH_TOKEN_ERROR\"",
                LogLevel::Warn,
            ),
            (
                "2026-09-25 10:25:16,400 ERROR [org.keycloak.services.resources.IdentityBrokerService] (executor-thread-97) invalidRequestMessage",
                LogLevel::Error,
            ),
            // Spring Boot / Logback.
            (
                "2026-09-25T10:25:01.798Z  INFO 1 --- [main] o.s.b.w.e.tomcat.TomcatWebServer : Tomcat started",
                LogLevel::Info,
            ),
            // log4j pattern with the thread first.
            (
                "10:25:01.798 [http-nio-8080-exec-1] ERROR c.e.web.Controller - request failed",
                LogLevel::Error,
            ),
            // Python logging.
            (
                "2026-09-25 10:25:01,798 - payments.worker - WARNING - retrying",
                LogLevel::Warn,
            ),
            ("ERROR:root:something broke", LogLevel::Error),
            // Go zap console encoder.
            (
                "2026-09-25T10:25:01.798Z\tDEBUG\tcontroller/reconcile.go:88\tqueued",
                LogLevel::Debug,
            ),
            // logrus text formatter.
            (
                "ERRO[0003] failed to pull image                 image=nginx",
                LogLevel::Error,
            ),
            // nginx error log.
            (
                "2026/09/25 10:25:01 [error] 29#29: *1 connect() failed",
                LogLevel::Error,
            ),
            // Envoy.
            (
                "[2026-09-25 10:25:01.798][1][warning][config] [source/common/config/grpc.cc:91] gRPC config stream closed",
                LogLevel::Warn,
            ),
            // Elasticsearch.
            (
                "[2026-09-25T10:25:01,798][WARN ][o.e.c.r.a.DiskThresholdMonitor] [node-1] high disk watermark",
                LogLevel::Warn,
            ),
            // MySQL.
            (
                "2026-09-25T10:25:01.798Z 0 [Warning] [MY-010068] [Server] CA certificate is self signed.",
                LogLevel::Warn,
            ),
            (
                "2026-09-25T10:25:01.798Z 0 [System] [MY-010931] [Server] ready for connections",
                LogLevel::Info,
            ),
            // PostgreSQL.
            (
                "2026-09-25 10:25:01.798 UTC [1] LOG:  database system is ready to accept connections",
                LogLevel::Info,
            ),
            (
                "2026-09-25 10:25:01.798 UTC [42] ERROR:  relation \"users\" does not exist",
                LogLevel::Error,
            ),
            // Java util logging.
            ("SEVERE: Servlet.service() threw exception", LogLevel::Error),
            // Ruby Logger.
            (
                "E, [2026-09-25T10:25:01.798 #1] ERROR -- : boom",
                LogLevel::Error,
            ),
            // Istio / zap production console.
            (
                "2026-09-25T10:25:01.798Z\twarn\tads\tADS: \"10.0.0.1:43210\" terminated",
                LogLevel::Warn,
            ),
            // pino-pretty.
            (
                "[10:25:01.798] WARN (payments/123): slow request",
                LogLevel::Warn,
            ),
        ];
        for (line, level) in cases {
            assert_eq!(detect_level(line), level, "{line}");
        }
    }

    #[test]
    fn detects_formats_with_their_own_levels() {
        let cases = [
            // .NET console logger.
            ("fail: Microsoft.AspNetCore.Server[13]", LogLevel::Error),
            ("dbug: Microsoft.Extensions.Hosting[1]", LogLevel::Debug),
            // OpenTelemetry, ECS, MongoDB, journald, GELF.
            (r#"{"severityText":"ERROR","body":"x"}"#, LogLevel::Error),
            (r#"{"severityNumber":13,"body":"x"}"#, LogLevel::Warn),
            (
                r#"{"log":{"level":"error"},"message":"x"}"#,
                LogLevel::Error,
            ),
            (
                r#"{"t":{"$date":"x"},"s":"W","c":"NETWORK","msg":"x"}"#,
                LogLevel::Warn,
            ),
            (r#"{"PRIORITY":"3","MESSAGE":"x"}"#, LogLevel::Error),
            (
                r#"{"version":"1.1","short_message":"x","level":4}"#,
                LogLevel::Warn,
            ),
            // Access logs.
            (
                r#"10.0.0.1 - - [13/Oct/2026:05:04:45 +0000] "GET /x HTTP/1.1" 502 157"#,
                LogLevel::Error,
            ),
            (
                r#"10.0.0.1 - - [13/Oct/2026:05:04:45 +0000] "GET /x HTTP/2.0" 404 0"#,
                LogLevel::Warn,
            ),
            (
                r#"{"status":503,"method":"GET","path":"/x"}"#,
                LogLevel::Error,
            ),
            // Crashes.
            (
                "thread 'main' panicked at src/main.rs:4:5:",
                LogLevel::Fatal,
            ),
            (
                r#"Exception in thread "main" java.lang.NullPointerException"#,
                LogLevel::Error,
            ),
            ("ValueError: invalid literal for int()", LogLevel::Error),
            ("Traceback (most recent call last):", LogLevel::Error),
            // Syslog, Redis.
            (
                "<11>1 2026-10-13T05:04:45Z host app - - - boom",
                LogLevel::Error,
            ),
            (
                "1:M 13 Oct 2026 05:04:45.000 * Ready to accept connections",
                LogLevel::Info,
            ),
        ];
        for (line, level) in cases {
            assert_eq!(detect_level(line), level, "{line}");
        }
    }

    /// Lines as the common loggers and servers write them.
    #[test]
    fn detects_the_formats_of_common_loggers() {
        let samples = [
            // JSON: zap, logrus, winston, pino and bunyan's numbers, GELF's and
            // journald's syslog numbers, Google Cloud's severity, ECS's nested
            // level, OpenTelemetry, Serilog's CLEF, MongoDB, .NET.
            (r#"{"level":"error","ts":1,"msg":"boom"}"#, LogLevel::Error),
            (r#"{"level":30,"time":1,"msg":"listening"}"#, LogLevel::Info),
            (r#"{"level":50,"msg":"failed"}"#, LogLevel::Error),
            (r#"{"level":20,"msg":"polled"}"#, LogLevel::Debug),
            (
                r#"{"version":"1.1","short_message":"x","level":4}"#,
                LogLevel::Warn,
            ),
            (r#"{"PRIORITY":"3","MESSAGE":"x"}"#, LogLevel::Error),
            (r#"{"severity":"WARNING","message":"slow"}"#, LogLevel::Warn),
            (r#"{"severity":500,"message":"x"}"#, LogLevel::Error),
            (
                r#"{"severity":"DEFAULT","message":"ERROR in text"}"#,
                LogLevel::Unknown,
            ),
            (
                r#"{"@timestamp":"x","log":{"level":"warn"},"message":"x"}"#,
                LogLevel::Warn,
            ),
            (
                r#"{"Timestamp":"x","SeverityText":"Error","Body":"x"}"#,
                LogLevel::Error,
            ),
            (r#"{"severityNumber":13,"body":"x"}"#, LogLevel::Warn),
            (
                r#"{"@t":"x","@mt":"Started {App}","App":"web"}"#,
                LogLevel::Info,
            ),
            (r#"{"@t":"x","@mt":"Slow","@l":"Warning"}"#, LogLevel::Warn),
            (
                r#"{"t":{"$date":"x"},"s":"W","c":"NETWORK","id":1,"msg":"x"}"#,
                LogLevel::Warn,
            ),
            (
                r#"{"EventId":0,"LogLevel":"Information","Category":"x"}"#,
                LogLevel::Info,
            ),
            (r#"{"levelname":"CRITICAL","name":"app"}"#, LogLevel::Fatal),
            (
                r#"{"level":"\u001b[31merror\u001b[39m","message":"x"}"#,
                LogLevel::Error,
            ),
            (
                r#"{"method":"GET","path":"/x","status":503}"#,
                LogLevel::Error,
            ),
            (
                r#"{"http":{"response":{"status_code":404}},"message":"x"}"#,
                LogLevel::Warn,
            ),
            (r#"{"msg":"x","job":{"priority":1}}"#, LogLevel::Unknown),
            // logfmt, its level any of the ways it's named, or its status.
            (r#"time=2026 level=debug msg="polled""#, LogLevel::Debug),
            ("ts=1 lvl=warn msg=slow", LogLevel::Warn),
            (r#"time="2026" level=warning msg="x""#, LogLevel::Warn),
            ("method=GET path=/x status=502 took=3ms", LogLevel::Error),
            // Text, the word set off: Python, nginx, Elixir, .NET, winston,
            // Serilog, zerolog, logrus, Postgres, MySQL, Apache, java.util.logging,
            // Spring Boot, Rust's tracing, Ruby, gunicorn.
            ("WARNING:root:disk is filling", LogLevel::Warn),
            (
                "2026/10/14 13:45:01 [error] 29#29: *1 open() failed",
                LogLevel::Error,
            ),
            ("13:45:01.123 [info] Running App.Endpoint", LogLevel::Info),
            ("13:45:01.123 [warning] retrying", LogLevel::Warn),
            ("info: Microsoft.Hosting.Lifetime[14]", LogLevel::Info),
            ("fail: Microsoft.AspNetCore.Server[13]", LogLevel::Error),
            ("dbug: App.Worker[0]", LogLevel::Debug),
            ("warn: cache is cold", LogLevel::Warn),
            ("[13:45:01 INF] Starting web host", LogLevel::Info),
            ("[13:45:01 WRN] Slow request", LogLevel::Warn),
            (
                "1:45PM ERR connect failed error=\"refused\"",
                LogLevel::Error,
            ),
            ("ERRO[0000] cannot connect", LogLevel::Error),
            ("DEBU[0001] tick", LogLevel::Debug),
            (
                "2026-10-14 13:45:01.123 UTC [1] LOG:  database system is ready",
                LogLevel::Info,
            ),
            (
                "2026-10-14 13:45:01.123 UTC [9] FATAL:  password authentication failed",
                LogLevel::Fatal,
            ),
            (
                "2026-10-14T13:45:01.123456Z 0 [Warning] [MY-010068] [Server] x",
                LogLevel::Warn,
            ),
            (
                "2026-10-14T13:45:01.123456Z 0 [Note] [MY-010931] [Server] ready",
                LogLevel::Info,
            ),
            (
                "[Tue Oct 14 13:45:01 2026] [core:error] [pid 1] AH00037",
                LogLevel::Error,
            ),
            ("SEVERE: Servlet.service() threw exception", LogLevel::Error),
            ("FINE: cache hit", LogLevel::Debug),
            (
                "2026-10-14T13:45:01.123Z  INFO 1 --- [main] o.s.b.App : Started",
                LogLevel::Info,
            ),
            (
                "2026-10-14T13:45:01.123456Z  WARN app::db: slow query",
                LogLevel::Warn,
            ),
            (
                "E, [2026-10-14T13:45:01.123 #1] ERROR -- : boom",
                LogLevel::Error,
            ),
            (
                "[2026-10-14 13:45:01 +0000] [1] [INFO] Booting worker",
                LogLevel::Info,
            ),
            ("13:45:01 WARN cache is cold", LogLevel::Warn),
            ("\u{1b}[32mINFO\u{1b}[0m server started", LogLevel::Info),
            // Formats of their own.
            (
                "E1014 13:45:01.123456 1 reflector.go:1] failed",
                LogLevel::Error,
            ),
            ("I1014 13:45:01.123456 1 scraper.go:149] ok", LogLevel::Info),
            ("W1014 13:45:01.123456 1 x.go:1] slow", LogLevel::Warn),
            (
                "<11>1 2026-10-14T13:45:01Z host app 1 - - failed",
                LogLevel::Error,
            ),
            ("<134>Oct 14 13:45:01 host app: ok", LogLevel::Info),
            (
                "1:M 14 Oct 2026 13:45:01.123 * Ready to accept connections",
                LogLevel::Info,
            ),
            (
                "1:M 14 Oct 2026 13:45:01.123 # WARNING overcommit_memory",
                LogLevel::Warn,
            ),
            (
                r#"10.0.0.1 - - [14/Oct/2026:13:45:01 +0000] "GET /x HTTP/1.1" 502 120"#,
                LogLevel::Error,
            ),
            (
                r#"10.0.0.1 - - [14/Oct/2026:13:45:01 +0000] "GET /x HTTP/2" 404 0"#,
                LogLevel::Warn,
            ),
            (
                r#"10.0.0.1 - - [14/Oct/2026:13:45:01 +0000] "GET /x HTTP/1.0" 200 0"#,
                LogLevel::Info,
            ),
            // Crashes.
            (
                "panic: runtime error: invalid memory address",
                LogLevel::Fatal,
            ),
            ("goroutine 41 [running]:", LogLevel::Error),
            ("Traceback (most recent call last):", LogLevel::Error),
            ("ValueError: invalid literal for int()", LogLevel::Error),
            ("java.lang.IllegalStateException: closed", LogLevel::Error),
            (
                "Exception in thread \"main\" java.lang.NullPointerException",
                LogLevel::Error,
            ),
            (
                "thread 'main' panicked at src/main.rs:2:5:",
                LogLevel::Fatal,
            ),
            // Nothing said, or a word only in a sentence.
            ("hello world", LogLevel::Unknown),
            ("a=b c=d", LogLevel::Unknown),
            (
                "Retrying in 5s, the last error was a timeout",
                LogLevel::Unknown,
            ),
            (
                "Loaded 3 plugins without any information",
                LogLevel::Unknown,
            ),
            (
                "Retrying the upload (fine) after a pause",
                LogLevel::Unknown,
            ),
            ("suite done: 3 FAIL, 12 PASS", LogLevel::Unknown),
            ("wrote the release notes: done", LogLevel::Unknown),
            // Google Cloud's numbers, and everyday words that are level names too.
            (r#"{"severity":200,"message":"x"}"#, LogLevel::Info),
            (r#"{"severity":100,"message":"x"}"#, LogLevel::Debug),
            ("Note that the cache is cold", LogLevel::Unknown),
            ("System started in 3s", LogLevel::Unknown),
            ("goroutine 7 [select]:", LogLevel::Unknown),
            ("status=500 rows copied", LogLevel::Unknown),
        ];
        let wrong: Vec<String> = samples
            .iter()
            .map(|(line, want)| (line, want, detect_level(&ansi::parse(line).0)))
            .filter(|(_, want, got)| got != *want)
            .map(|(line, want, got)| format!("{line}: {got:?}, not {want:?}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn does_not_guess_a_level_from_lookalikes() {
        for line in [
            // logr's verbosity, not syslog's emergency.
            r#"{"level":0,"msg":"reconciled"}"#,
            // Not a request's status, and not MongoDB's severity.
            r#"{"status":500,"msg":"batch size"}"#,
            r#"{"s":"E","msg":"x"}"#,
            "tests finished: 3 FAIL",
            "failed over to node-2",
            "<b>bold</b>",
            "Retry on NetworkError: see docs",
        ] {
            assert_eq!(detect_level(line), LogLevel::Unknown, "{line}");
        }
    }

    #[test]
    fn ignores_level_words_inside_names_and_messages() {
        // Lowercase words in the message aren't levels…
        assert_eq!(
            detect_level("2026-09-25 10:25:01 connection error from 10.0.0.1"),
            LogLevel::Unknown
        );
        // …nor parts of class or file names.
        assert_eq!(
            detect_level("2026-09-25 10:25:01 [com.example.ErrorHandler] started"),
            LogLevel::Unknown
        );
        assert_eq!(detect_level("GET /api/errors 200 12ms"), LogLevel::Unknown);
        // A level word far into the message doesn't count.
        let late = format!("{} ERROR", "word ".repeat(20));
        assert_eq!(detect_level(&late), LogLevel::Unknown);
        assert_eq!(detect_level("hello world"), LogLevel::Unknown);
    }

    #[test]
    fn recognizes_stack_trace_continuations() {
        assert!(is_continuation("\tat org.keycloak.Foo.bar(Foo.java:12)"));
        assert!(is_continuation("    at async handler (/app/index.js:4:10)"));
        assert!(is_continuation("Caused by: java.io.IOException: closed"));
        assert!(is_continuation("... 42 more"));
        assert!(is_continuation("Traceback (most recent call last):"));
        assert!(!is_continuation("2026-09-25 10:25:01 INFO next line"));
        assert!(!is_continuation("   "));
    }
}
