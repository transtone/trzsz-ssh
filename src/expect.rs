//! `--expect` login interactions (Go `expect.go`).
//!
//! Configured through `-o` or the extended config (`~/.ssh/password`), like Go's
//! `getExOptionConfig`:
//!
//! ```text
//! ExpectCount = 1
//! ExpectTimeout = 30                 # seconds, 0 disables
//! ExpectPattern1 = *assword:*        # glob, matched against escaped output
//! ExpectSendPass1 = ********         # typed character by character
//! # or
//! ExpectRegex1  = Password:\s*$      # regex, matched against the raw bytes
//! ExpectSendText1 = yes\r            # escapes \r \n \t \\ , `\|` sends in parts
//! ExpectSleepMS = 100                # pause between parts
//! ExpectPassSleep = each|enter       # pause per character / before the return
//! ```
//!
//! Not ported yet: TOTP/OTP senders, `ExpectCaseSend*`, capture groups.

use std::time::Duration;

use anyhow::{Result, anyhow};
use russh::ChannelMsg;

const DEFAULT_TIMEOUT_SECONDS: u64 = 30;
const DEFAULT_SLEEP_MS: u64 = 100;

/// One expect step: what to wait for and what to send.
#[derive(Debug, Clone)]
pub struct Step {
    /// Glob pattern, matched against the ASCII-escaped output.
    pub pattern: Option<String>,
    /// Regex, matched against the raw output.
    pub regex: Option<String>,
    pub send: Option<Send>,
}

/// What to type once the step matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Send {
    /// A secret: typed byte by byte, then a carriage return (Go `ExpectSendPass`).
    Pass(String),
    /// Literal text with escapes; `\|` splits it into timed parts.
    Text(String),
}

/// The whole interaction.
#[derive(Debug, Clone)]
pub struct ExpectConfig {
    pub timeout: Duration,
    pub sleep: Duration,
    pub pass_sleep: PassSleep,
    pub steps: Vec<Step>,
}

/// Go `<prefix>ExpectPassSleep`: no pause, per character, or before the return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PassSleep {
    #[default]
    None,
    Each,
    Enter,
}

impl ExpectConfig {
    /// Reads `Expect*` values through `lookup` (`-o` first, then the config).
    /// `None` when `ExpectCount` is unset or invalid.
    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Option<Self> {
        let count: usize = lookup("ExpectCount")?.trim().parse().ok()?;
        if count == 0 {
            return None;
        }
        let timeout = match lookup("ExpectTimeout") {
            Some(value) => value
                .trim()
                .parse::<u64>()
                .unwrap_or(DEFAULT_TIMEOUT_SECONDS),
            None => DEFAULT_TIMEOUT_SECONDS,
        };
        let sleep = match lookup("ExpectSleepMS") {
            Some(value) => value
                .trim()
                .parse::<u64>()
                .map(Duration::from_millis)
                .unwrap_or(Duration::from_millis(DEFAULT_SLEEP_MS)),
            None => Duration::from_millis(DEFAULT_SLEEP_MS),
        };
        let pass_sleep = match lookup("ExpectPassSleep")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "each" => PassSleep::Each,
            "enter" => PassSleep::Enter,
            _ => PassSleep::None,
        };

        let mut steps = Vec::new();
        for index in 1..=count {
            let pattern = lookup(&format!("ExpectPattern{index}"))
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let regex = lookup(&format!("ExpectRegex{index}"))
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let send =
                match lookup(&format!("ExpectSendPass{index}")).filter(|value| !value.is_empty()) {
                    Some(secret) => Some(Send::Pass(secret)),
                    None => lookup(&format!("ExpectSendText{index}"))
                        .filter(|value| !value.is_empty())
                        .map(Send::Text),
                };
            steps.push(Step {
                pattern,
                regex,
                send,
            });
        }
        Some(Self {
            timeout: Duration::from_secs(timeout),
            sleep,
            pass_sleep,
            steps,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// Runs the interaction against an already started shell/subsystem.
pub async fn run(channel: &mut russh::Channel<russh::client::Msg>, config: &ExpectConfig) {
    if std::env::var("TRZSZ_DEBUG").is_ok() {
        eprintln!("tssh: expect running {} step(s)", config.steps.len());
    }
    let deadline =
        (!config.timeout.is_zero()).then(|| tokio::time::Instant::now() + config.timeout);
    for (index, step) in config.steps.iter().enumerate() {
        let number = index + 1;
        let compiled = match compile(step) {
            Ok(compiled) => compiled,
            Err(err) => {
                eprintln!("tssh: expect {number}: {err}");
                return;
            }
        };
        let mut raw = Vec::new();
        let mut escaped = String::new();
        let matched = loop {
            let message = match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    match tokio::time::timeout(remaining, channel.wait()).await {
                        Ok(message) => message,
                        Err(_) => {
                            eprintln!(
                                "tssh: expect timeout after {} seconds",
                                config.timeout.as_secs()
                            );
                            return;
                        }
                    }
                }
                None => channel.wait().await,
            };
            let data = match message {
                Some(ChannelMsg::Data { data }) => data,
                Some(ChannelMsg::ExtendedData { data, .. }) => data,
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => return,
                _ => continue,
            };
            raw.extend_from_slice(&data);
            escaped.push_str(&escape_ascii(&data));
            if compiled.matches(&raw, &escaped) {
                break true;
            }
        };
        if !matched {
            return;
        }
        match &step.send {
            Some(send) => send_input(channel, send, config).await,
            None => eprintln!("tssh: expect {number} matched but sends nothing"),
        }
    }
}

/// A step's matcher, compiled once.
struct Compiled {
    regex: Option<regex_lite::Regex>,
    glob: Option<regex_lite::Regex>,
}

impl Compiled {
    fn matches(&self, raw: &[u8], escaped: &str) -> bool {
        if let Some(regex) = &self.regex {
            return regex.is_match(&String::from_utf8_lossy(raw));
        }
        match &self.glob {
            Some(glob) => glob.is_match(escaped),
            None => false,
        }
    }
}

fn compile(step: &Step) -> Result<Compiled> {
    if let Some(regex) = &step.regex {
        return Ok(Compiled {
            regex: Some(regex_lite::Regex::new(regex).map_err(|e| anyhow!("bad regex: {e}"))?),
            glob: None,
        });
    }
    match &step.pattern {
        Some(pattern) => Ok(Compiled {
            regex: None,
            glob: Some(
                regex_lite::Regex::new(&wildcard_to_regexp(pattern))
                    .map_err(|e| anyhow!("bad pattern: {e}"))?,
            ),
        }),
        None => Err(anyhow!("no ExpectPattern or ExpectRegex")),
    }
}

/// Go `wildcardToRegexp`: `*` and `?`, everything else literal.
pub fn wildcard_to_regexp(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    for ch in pattern.chars() {
        match ch {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '(' | ')' | '[' | ']' | '{' | '}' | '.' | '+' | ',' | '-' | '^' | '$' | '|' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Go `strconv.QuoteToASCII` without the surrounding quotes.
fn escape_ascii(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len());
    for &byte in data {
        match byte {
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => out.push(byte as char),
            other => out.push_str(&format!("\\x{other:02x}")),
        }
    }
    out
}

/// Types the step's payload through the channel, with the configured pauses.
async fn send_input(
    channel: &mut russh::Channel<russh::client::Msg>,
    send: &Send,
    config: &ExpectConfig,
) {
    match send {
        Send::Pass(secret) => {
            for byte in secret.bytes() {
                if channel.data(&[byte][..]).await.is_err() {
                    return;
                }
                if config.pass_sleep == PassSleep::Each {
                    tokio::time::sleep(config.sleep).await;
                }
            }
            if config.pass_sleep == PassSleep::Enter {
                tokio::time::sleep(config.sleep).await;
            }
            let _ = channel.data(&b"\r"[..]).await;
        }
        Send::Text(text) => {
            for (index, part) in decode_text(text).into_iter().enumerate() {
                if index > 0 {
                    tokio::time::sleep(config.sleep).await;
                }
                if !part.is_empty() && channel.data(part.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Go `decodeText`: `\\`, `\r`, `\n`, `\t`, and `\|` as a part separator.
fn decode_text(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            current.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => current.push('\\'),
            Some('r') => current.push('\r'),
            Some('n') => current.push('\n'),
            Some('t') => current.push('\t'),
            Some('|') => parts.push(std::mem::take(&mut current)),
            Some(other) => {
                // Unknown escape: keep it literally, like Go warns and does.
                current.push('\\');
                current.push(other);
            }
            None => current.push('\\'),
        }
    }
    parts.push(current);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_is_read_from_the_lookup() {
        let values = [
            ("ExpectCount", "2"),
            ("ExpectTimeout", "10"),
            ("ExpectPattern1", "*assword:*"),
            ("ExpectSendPass1", "hunter2"),
            ("ExpectRegex1", "^Password:$"),
            ("ExpectSendText2", "yes\\r"),
        ];
        let config = ExpectConfig::from_lookup(|key| {
            values
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
        })
        .expect("config");
        assert_eq!(config.timeout, Duration::from_secs(10));
        assert_eq!(config.steps.len(), 2);
        assert_eq!(config.steps[0].pattern.as_deref(), Some("*assword:*"));
        assert_eq!(config.steps[0].send, Some(Send::Pass("hunter2".into())));
        assert_eq!(config.steps[0].regex.as_deref(), Some("^Password:$"));
        assert_eq!(config.steps[0].send, Some(Send::Pass("hunter2".into())));
        assert_eq!(config.steps[1].send, Some(Send::Text("yes\\r".into())));
    }

    #[test]
    fn an_absent_count_disables_it() {
        assert!(ExpectConfig::from_lookup(|_| None).is_none());
        assert!(
            ExpectConfig::from_lookup(|key| (key == "ExpectCount").then(|| "0".into())).is_none()
        );
    }

    #[test]
    fn wildcards_become_a_regex() {
        assert_eq!(wildcard_to_regexp("*assword:*"), ".*assword:.*");
        assert_eq!(wildcard_to_regexp("a.b?"), "a\\.b.");
    }

    #[test]
    fn output_is_escaped_like_go() {
        assert_eq!(escape_ascii(b"Password:\r\n"), "Password:\\r\\n");
        assert_eq!(escape_ascii(b"a\\b"), "a\\\\b");
        assert_eq!(escape_ascii(&[0x01]), "\\x01");
    }

    #[test]
    fn text_escapes_and_parts_are_decoded() {
        assert_eq!(decode_text("yes\\r"), vec!["yes\r".to_string()]);
        assert_eq!(
            decode_text("a\\|b\\|c"),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(decode_text("x\\ty"), vec!["x\ty".to_string()]);
        // Unknown escapes stay literal.
        assert_eq!(decode_text("a\\qb"), vec!["a\\qb".to_string()]);
    }

    #[test]
    fn a_pattern_matches_escaped_output() {
        let config = ExpectConfig::from_lookup(|key| match key {
            "ExpectCount" => Some("1".into()),
            "ExpectPattern1" => Some("*assword:*".into()),
            "ExpectSendText1" => Some("x".into()),
            _ => None,
        })
        .expect("config");
        let compiled = compile(&config.steps[0]).expect("compile");
        assert!(compiled.matches(b"Password:", "Password:"));
        assert!(!compiled.matches(b"nope", "nope"));
    }
}
