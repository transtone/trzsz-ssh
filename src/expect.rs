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
//! ExpectSendTotp1 = <base32 secret>  # RFC 6238 code, sent like a password
//! ExpectSendOtp1 = <command>         # its stdout, sent like a password
//! ExpectCaseSendPass1 = *assword:* ****  # per-output case sends (repeatable)
//! ExpectSleepMS = 100                # pause between parts
//! ExpectPassSleep = each|enter       # pause per character / before the return
//! ```
//!
//! Not ported yet: capture groups (`%{name}` tokens).

use std::time::Duration;

use anyhow::{Result, anyhow};
use hmac::{Hmac, Mac};
use russh::ChannelMsg;
use sha1::Sha1;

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
    /// `ExpectCaseSend*`: send as soon as one of these matches the output.
    pub case_sends: Vec<CaseSend>,
}

/// One `ExpectCaseSendPass{idx}` / `ExpectCaseSendText{idx}` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseSend {
    /// Glob pattern, matched (unanchored) against the escaped output so far.
    pub pattern: String,
    pub send: Send,
}

/// What to type once the step matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Send {
    /// A secret: typed byte by byte, then a carriage return (Go `ExpectSendPass`).
    Pass(String),
    /// Literal text with escapes; `\|` splits it into timed parts.
    Text(String),
    /// A base32 TOTP secret: the code generated now is typed like a password.
    Totp(String),
    /// A command whose stdout is typed like a password; `%q` becomes the
    /// question (the output that matched).
    Otp(String),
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
    /// Reads `Expect*` values through `lookup` (`-o` first, then the config) and
    /// the repeatable ones (`ExpectCaseSend*`) through `lookup_all`.
    /// `None` when `ExpectCount` is unset or invalid.
    pub fn from_lookup(
        mut lookup: impl FnMut(&str) -> Option<String>,
        mut lookup_all: impl FnMut(&str) -> Vec<String>,
    ) -> Option<Self> {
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
            let send = expected_sender(&mut lookup, index);
            let case_sends = case_sends(&mut lookup_all, index);
            steps.push(Step {
                pattern,
                regex,
                send,
                case_sends,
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

/// Go `getExpectSender`: the first configured sender wins, in Go's order.
fn expected_sender(lookup: &mut impl FnMut(&str) -> Option<String>, index: usize) -> Option<Send> {
    let value = |lookup: &mut dyn FnMut(&str) -> Option<String>, key: &str| {
        lookup(&format!("{key}{index}"))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(secret) = value(lookup, "ExpectSendPass") {
        return Some(Send::Pass(decode_or_raw(&secret, "ExpectSendPass")));
    }
    if let Some(text) = value(lookup, "ExpectSendText") {
        return Some(Send::Text(text));
    }
    let encoded = |lookup: &mut dyn FnMut(&str) -> Option<String>, key: &str| {
        lookup(&format!("{key}{index}"))
            .filter(|value| !value.is_empty())
            .map(|value| decode_or_raw(&value, key))
    };
    if let Some(secret) = encoded(lookup, "ExpectSendEncTotp") {
        return Some(Send::Totp(secret));
    }
    if let Some(command) = encoded(lookup, "ExpectSendEncOtp") {
        return Some(Send::Otp(command));
    }
    if let Some(secret) = value(lookup, "ExpectSendTotp") {
        return Some(Send::Totp(secret));
    }
    value(lookup, "ExpectSendOtp").map(Send::Otp)
}

/// Go `decodeSecret` for `enc*` values, falling back to the literal value so a
/// plain password typed in the config still works.
fn decode_or_raw(value: &str, key: &str) -> String {
    match crate::secret::decode(value) {
        Ok(secret) if !secret.is_empty() => secret,
        _ => {
            if std::env::var("TRZSZ_DEBUG").is_ok() {
                eprintln!("tssh: {key} is not an encoded secret, using it literally");
            }
            value.to_string()
        }
    }
}

/// `ExpectCaseSendPass{idx}` / `ExpectCaseSendText{idx}`, each `pattern send`.
fn case_sends(lookup_all: &mut impl FnMut(&str) -> Vec<String>, index: usize) -> Vec<CaseSend> {
    let mut sends = Vec::new();
    for (key, is_pass) in [("ExpectCaseSendPass", true), ("ExpectCaseSendText", false)] {
        for entry in lookup_all(&format!("{key}{index}")) {
            let Some((pattern, payload)) = entry.trim().split_once(char::is_whitespace) else {
                eprintln!("tssh: invalid {key}{index}: {entry}");
                continue;
            };
            let (pattern, payload) = (pattern.trim(), payload.trim());
            if pattern.is_empty() || payload.is_empty() {
                eprintln!("tssh: invalid {key}{index}: {entry}");
                continue;
            }
            sends.push(CaseSend {
                pattern: pattern.to_string(),
                send: if is_pass {
                    Send::Pass(decode_or_raw(payload, key))
                } else {
                    Send::Text(payload.to_string())
                },
            });
        }
    }
    sends
}

/// Runs the interaction, then hands the output that arrived meanwhile to the
/// terminal — Go buffers it in a pipe and only the session shows it afterwards.
pub async fn run(
    channel: &mut russh::Channel<russh::client::Msg>,
    config: &ExpectConfig,
    tokens: &crate::tokens::Tokens,
) {
    let seen = interact(channel, config, tokens).await;
    if !seen.is_empty() {
        // The prompt that ended the interaction is usually in here; without it
        // the user stares at a blank screen until the server says something.
        use std::io::Write;
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(&seen);
        let _ = stdout.flush();
    }
}

/// The interaction itself; returns everything the server sent while it ran.
async fn interact(
    channel: &mut russh::Channel<russh::client::Msg>,
    config: &ExpectConfig,
    tokens: &crate::tokens::Tokens,
) -> Vec<u8> {
    if std::env::var("TRZSZ_DEBUG").is_ok() {
        eprintln!("tssh: expect running {} step(s)", config.steps.len());
    }
    let mut display: Vec<u8> = Vec::new();
    // Go `e.captures`: filled by `ExpectRegex*`, read by `%{name}` tokens.
    let mut captures: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut capture_count = 0usize;
    let deadline =
        (!config.timeout.is_zero()).then(|| tokio::time::Instant::now() + config.timeout);
    for (index, step) in config.steps.iter().enumerate() {
        let number = index + 1;
        // Go `expandTokensForRegex`: `%h` and friends inside `ExpectRegex`.
        let step = match &step.regex {
            Some(regex) => {
                let expanded = match tokens.expand(regex, &captures) {
                    Ok(expanded) => expanded,
                    Err(err) => {
                        eprintln!("tssh: expect {number}: expand regex [{regex}] failed: {err}");
                        regex.clone()
                    }
                };
                Step {
                    regex: Some(expanded),
                    ..step.clone()
                }
            }
            None => step.clone(),
        };
        let compiled = match compile(&step) {
            Ok(compiled) => compiled,
            Err(err) => {
                eprintln!("tssh: expect {number}: {err}");
                return display;
            }
        };
        let mut raw = Vec::new();
        let mut escaped = String::new();
        // Go builds one `caseSendList` per step: every entry keeps its own copy
        // of the escaped output and fires as soon as its pattern matches.
        let mut cases: Vec<(Option<regex_lite::Regex>, String)> = step
            .case_sends
            .iter()
            .map(|case| {
                (
                    regex_lite::Regex::new(&wildcard_to_regexp(&case.pattern)).ok(),
                    String::new(),
                )
            })
            .collect();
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
                            return display;
                        }
                    }
                }
                None => channel.wait().await,
            };
            let data = match message {
                Some(ChannelMsg::Data { data }) => data,
                Some(ChannelMsg::ExtendedData { data, .. }) => data,
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => return display,
                _ => continue,
            };
            raw.extend_from_slice(&data);
            display.extend_from_slice(&data);
            let chunk = escape_ascii(&data);
            escaped.push_str(&chunk);
            for (index, (regex, buffer)) in cases.iter_mut().enumerate() {
                let Some(regex) = regex.as_ref() else {
                    continue;
                };
                buffer.push_str(&chunk);
                if !regex.is_match(buffer) {
                    continue;
                }
                let case = &step.case_sends[index];
                if std::env::var("TRZSZ_DEBUG").is_ok() {
                    eprintln!("tssh: expect case match: {}", case.pattern);
                }
                send_input(channel, &case.send, config, buffer, tokens, &captures).await;
                buffer.clear();
            }
            if let Some(found) = compiled.matches(&raw, &escaped) {
                assign_captures(&compiled, found, &mut captures, &mut capture_count);
                break true;
            }
        };
        if !matched {
            return display;
        }
        match &step.send {
            // Go passes the escaped output so far as the OTP command's `%q`.
            Some(send) => send_input(channel, send, config, &escaped, tokens, &captures).await,
            None => eprintln!("tssh: expect {number} matched but sends nothing"),
        }
    }
    display
}

/// A step's matcher, compiled once.
struct Compiled {
    regex: Option<regex_lite::Regex>,
    glob: Option<regex_lite::Regex>,
}

impl Compiled {
    /// The capture groups that matched, numbered as the regex numbers them
    /// (group 0 is the whole match and is skipped).
    fn matches(&self, raw: &[u8], escaped: &str) -> Option<Vec<(usize, String)>> {
        if let Some(regex) = &self.regex {
            // Regexes match the raw bytes, so borrow a lossy view for the call.
            let text = String::from_utf8_lossy(raw);
            let found = regex.captures(&text)?;
            let mut groups = Vec::new();
            for (group, value) in found.iter().enumerate().skip(1) {
                if let Some(value) = value {
                    groups.push((group, value.as_str().to_string()));
                }
            }
            return Some(groups);
        }
        match &self.glob {
            Some(glob) if glob.is_match(escaped) => Some(Vec::new()),
            _ => None,
        }
    }

    fn capture_name(&self, group: usize) -> Option<&str> {
        self.regex
            .as_ref()
            .and_then(|regex| regex.capture_names().nth(group))
            .flatten()
    }
}

/// Go `saveCaptures`: numbered captures keep counting across steps and are
/// never overwritten; a named capture may be replaced by a later match.
fn assign_captures(
    compiled: &Compiled,
    found: Vec<(usize, String)>,
    captures: &mut std::collections::HashMap<String, String>,
    capture_count: &mut usize,
) {
    for (group, value) in found {
        *capture_count += 1;
        captures.insert(capture_count.to_string(), value.clone());
        if let Some(name) = compiled.capture_name(group) {
            if captures.contains_key(name) {
                eprintln!("tssh: expect capture name [{name}] overwritten");
            }
            captures.insert(name.to_string(), value);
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
/// `question` is the escaped output that matched, handed to `%q`.
async fn send_input(
    channel: &mut russh::Channel<russh::client::Msg>,
    send: &Send,
    config: &ExpectConfig,
    question: &str,
    tokens: &crate::tokens::Tokens,
    captures: &std::collections::HashMap<String, String>,
) {
    match send {
        Send::Pass(secret) => send_pass(channel, secret, config).await,
        Send::Totp(secret) => match totp_code(secret, unix_seconds()) {
            Ok(code) => send_pass(channel, &code, config).await,
            Err(err) => eprintln!("tssh: generate totp code failed: {err}"),
        },
        Send::Otp(command) => {
            let code = otp_command_output(command, question);
            if code.is_empty() {
                eprintln!("tssh: otp command [{command}] produced nothing");
                return;
            }
            send_pass(channel, &code, config).await;
        }
        Send::Text(text) => {
            // Go `newSendText`: tokens and captures first, then the escapes.
            let expanded = match tokens.expand(text, captures) {
                Ok(expanded) => expanded,
                Err(err) => {
                    eprintln!("tssh: expand send text [{text}] failed: {err}");
                    text.clone()
                }
            };
            for (index, part) in decode_text(&expanded).into_iter().enumerate() {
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

/// Types a secret byte by byte, then a carriage return (Go's pass sender).
async fn send_pass(
    channel: &mut russh::Channel<russh::client::Msg>,
    secret: &str,
    config: &ExpectConfig,
) {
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

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Go `getTotpCode` (pquerna/otp): RFC 6238, SHA1, 6 digits, 30 second step.
fn totp_code(secret: &str, unix_seconds: u64) -> Result<String> {
    let key = base32_decode(secret)?;
    let counter = unix_seconds / 30;
    let mut mac = Hmac::<Sha1>::new_from_slice(&key).map_err(|_| anyhow!("invalid totp secret"))?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    if offset + 4 > digest.len() {
        return Err(anyhow!("totp digest too short"));
    }
    let binary = u32::from_be_bytes([
        digest[offset],
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) & 0x7fff_ffff;
    Ok(format!("{:06}", binary % 1_000_000))
}

/// RFC 4648 base32, tolerant of padding, spaces and lower case like Go's
/// `base32.StdEncoding.WithPadding(NoPadding)` in pquerna/otp.
fn base32_decode(secret: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(secret.len() * 5 / 8 + 1);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for ch in secret.chars() {
        let value = match ch.to_ascii_uppercase() {
            'A'..='Z' => ch.to_ascii_uppercase() as u32 - 'A' as u32,
            '2'..='7' => ch as u32 - '2' as u32 + 26,
            '=' | ' ' | '\t' => continue,
            other => return Err(anyhow!("invalid base32 character [{other}]")),
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    if out.is_empty() {
        return Err(anyhow!("empty totp secret"));
    }
    Ok(out)
}

/// Go `getOtpCommandOutput`: run the command, `%q` becomes the question, and
/// the trimmed stdout is the code.
fn otp_command_output(command: &str, question: &str) -> String {
    let argv = match crate::winargs::split_command_line(command) {
        Ok(argv) => argv,
        Err(err) => {
            eprintln!("tssh: split otp command failed: {err}");
            return String::new();
        }
    };
    let Some((program, args)) = argv.split_first() else {
        return String::new();
    };
    let args: Vec<String> = args
        .iter()
        .map(|arg| {
            if arg == "%q" {
                question.to_string()
            } else {
                arg.clone()
            }
        })
        .collect();
    match std::process::Command::new(program).args(&args).output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprintln!(
                "tssh: exec otp command failed: {} {}",
                output.status,
                stderr.trim()
            );
            String::new()
        }
        Err(err) => {
            eprintln!("tssh: exec otp command failed: {err}");
            String::new()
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
        let config = ExpectConfig::from_lookup(
            |key| {
                values
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value.to_string())
            },
            |_| Vec::new(),
        )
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
        assert!(ExpectConfig::from_lookup(|_| None, |_| Vec::new()).is_none());
        assert!(
            ExpectConfig::from_lookup(
                |key| (key == "ExpectCount").then(|| "0".into()),
                |_| Vec::new()
            )
            .is_none()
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
        let config = ExpectConfig::from_lookup(
            |key| match key {
                "ExpectCount" => Some("1".into()),
                "ExpectPattern1" => Some("*assword:*".into()),
                "ExpectSendText1" => Some("x".into()),
                _ => None,
            },
            |_| Vec::new(),
        )
        .expect("config");
        let compiled = compile(&config.steps[0]).expect("compile");
        assert!(compiled.matches(b"Password:", "Password:").is_some());
        assert!(compiled.matches(b"nope", "nope").is_none());
    }
}

#[cfg(test)]
mod sender_tests {
    use super::*;

    /// RFC 6238 vectors, six digits (SHA1, 30 second step).
    #[test]
    fn totp_matches_the_rfc_vectors() {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"; // "12345678901234567890"
        assert_eq!(totp_code(secret, 59).unwrap(), "287082");
        assert_eq!(totp_code(secret, 1_111_111_109).unwrap(), "081804");
        // Lower case, spaces and padding are tolerated.
        assert_eq!(
            totp_code("gezd gnbv gy3t qojq gezd gnbv gy3t qojq====", 59).unwrap(),
            "287082"
        );
        assert!(totp_code("not base32!", 59).is_err());
    }

    #[test]
    fn the_sender_order_follows_go() {
        let values = [
            ("ExpectCount", "1"),
            ("ExpectPattern1", "*"),
            ("ExpectSendPass1", "plain"),
            ("ExpectSendText1", "text"),
            ("ExpectSendTotp1", "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"),
        ];
        let step = |values: &[(&str, &str)]| {
            ExpectConfig::from_lookup(
                |key| {
                    values
                        .iter()
                        .find(|(name, _)| *name == key)
                        .map(|(_, value)| value.to_string())
                },
                |_| Vec::new(),
            )
            .expect("config")
            .steps
        };
        // Pass wins over the rest, then Text, then TOTP.
        assert_eq!(step(&values)[0].send, Some(Send::Pass("plain".into())));
        let without_pass: Vec<_> = values
            .iter()
            .filter(|(name, _)| *name != "ExpectSendPass1")
            .copied()
            .collect();
        assert_eq!(step(&without_pass)[0].send, Some(Send::Text("text".into())));
        let totp_only: Vec<_> = values
            .iter()
            .filter(|(name, _)| *name != "ExpectSendPass1" && *name != "ExpectSendText1")
            .copied()
            .collect();
        assert_eq!(
            step(&totp_only)[0].send,
            Some(Send::Totp("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".into()))
        );
    }

    #[test]
    fn case_sends_are_parsed_per_step() {
        let config = ExpectConfig::from_lookup(
            |key| match key {
                "ExpectCount" => Some("2".into()),
                "ExpectPattern1" => Some("*".into()),
                "ExpectPattern2" => Some("*".into()),
                _ => None,
            },
            |key| match key {
                "ExpectCaseSendText1" => {
                    vec!["*yes* yes-text".to_string(), "*no* no-text".to_string()]
                }
                "ExpectCaseSendPass2" => vec!["*assword:*  s3cret".to_string()],
                _ => Vec::new(),
            },
        )
        .expect("config");
        assert_eq!(config.steps[0].case_sends.len(), 2);
        assert_eq!(
            config.steps[0].case_sends[0],
            CaseSend {
                pattern: "*yes*".into(),
                send: Send::Text("yes-text".into())
            }
        );
        assert_eq!(
            config.steps[1].case_sends[0].send,
            Send::Pass("s3cret".into())
        );
        // An entry without a payload is dropped, not fatal.
        let config = ExpectConfig::from_lookup(
            |key| match key {
                "ExpectCount" => Some("1".into()),
                "ExpectPattern1" => Some("*".into()),
                _ => None,
            },
            |_| vec!["onlypattern".to_string()],
        )
        .expect("config");
        assert!(config.steps[0].case_sends.is_empty());
    }

    #[test]
    fn an_otp_command_gets_the_question_as_percent_q() {
        let output = if cfg!(windows) {
            otp_command_output("cmd /c echo %q", "Password:")
        } else {
            otp_command_output("echo %q", "Password:")
        };
        assert_eq!(output, "Password:");
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use std::collections::HashMap;

    fn compiled(regex: &str) -> Compiled {
        compile(&Step {
            pattern: None,
            regex: Some(regex.to_string()),
            send: None,
            case_sends: Vec::new(),
        })
        .expect("compile")
    }

    /// `%{1}` / `%{name}` feed later sends, Go's `expandTokensWithCaptures`.
    #[test]
    fn captures_are_numbered_and_named() {
        let matcher = compiled(r"user (\S+) from (?P<host>\S+)");
        let found = matcher
            .matches(b"user alice from web01", "")
            .expect("match");
        let mut captures = HashMap::new();
        let mut count = 0;
        assign_captures(&matcher, found, &mut captures, &mut count);

        assert_eq!(count, 2);
        assert_eq!(captures.get("1").map(String::as_str), Some("alice"));
        assert_eq!(captures.get("2").map(String::as_str), Some("web01"));
        assert_eq!(captures.get("host").map(String::as_str), Some("web01"));

        let tokens = crate::tokens::Tokens::default();
        assert_eq!(
            tokens.expand("%{1}@%{host}", &captures).unwrap(),
            "alice@web01"
        );
    }

    /// A second match keeps counting numbers, and overwrites the name.
    #[test]
    fn numbering_continues_across_steps() {
        let matcher = compiled(r"code (\d+)");
        let mut captures = HashMap::new();
        let mut count = 0;
        for input in [b"code 111".as_slice(), b"code 222".as_slice()] {
            let found = matcher.matches(input, "").expect("match");
            assign_captures(&matcher, found, &mut captures, &mut count);
        }
        assert_eq!(count, 2);
        assert_eq!(captures.get("1").map(String::as_str), Some("111"));
        assert_eq!(captures.get("2").map(String::as_str), Some("222"));
    }

    #[test]
    fn a_glob_step_has_no_captures() {
        let matcher = compiled("nope").glob;
        assert!(matcher.is_none());
        let matcher = compile(&Step {
            pattern: Some("*assword:*".into()),
            regex: None,
            send: None,
            case_sends: Vec::new(),
        })
        .expect("compile");
        assert_eq!(matcher.matches(b"ok", "Password:"), Some(Vec::new()));
    }
}
