//! The `~` escape console: press Enter, then the escape character within the
//! escape time, and a small menu opens — Go `forwardInput` reading a lone `\r`
//! followed by a lone `~`, then `console.go:runConsole`.
//!
//! Configured like Go: `-o EscapeChar=~` (or `^A`, or `none`) and
//! `-o ConsoleEscapeTime=1` (seconds, default 1).

use std::io::Read;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// The escape settings, from `-o EscapeChar=` / `-o ConsoleEscapeTime=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EscapeConfig {
    pub escape: u8,
    pub timeout: Duration,
}

impl Default for EscapeConfig {
    fn default() -> Self {
        Self {
            escape: b'~',
            timeout: Duration::from_secs(1),
        }
    }
}

impl EscapeConfig {
    /// Parses the two options; `None` when the console is disabled.
    pub fn from_options(options: &[String]) -> Option<Self> {
        let mut config = Self::default();
        for option in options {
            let Some((key, value)) = option.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            match key.trim().to_ascii_lowercase().as_str() {
                "escapechar" => match parse_escape_char(value) {
                    Esc::Char(ch) => config.escape = ch,
                    Esc::None => return None,
                    Esc::Invalid => {}
                },
                "consoleescapetime" => {
                    if let Ok(seconds) = value.parse::<u64>() {
                        config.timeout = Duration::from_secs(seconds);
                    }
                }
                _ => {}
            }
        }
        Some(config)
    }
}

enum Esc {
    Char(u8),
    None,
    Invalid,
}

/// `~`, `none`, `^A` … — the spellings Go accepts.
fn parse_escape_char(value: &str) -> Esc {
    if value.eq_ignore_ascii_case("none") {
        return Esc::None;
    }
    if let Some(letter) = value.strip_prefix('^') {
        let mut chars = letter.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            // `^A` .. `^Z`; `^z` and `^c` would fight the menu itself.
            if ch.is_ascii_alphabetic() && !matches!(ch, 'z' | 'Z' | 'c' | 'C') {
                return Esc::Char(ch.to_ascii_uppercase() as u8 - b'A' + 1);
            }
        }
        return Esc::Invalid;
    }
    let mut chars = value.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_graphic() || ch == ' ' => Esc::Char(ch as u8),
        _ => Esc::Invalid,
    }
}

/// Wraps stdin, watching for Enter-then-escape.
pub struct EscapeReader {
    inner: std::io::Stdin,
    config: Option<EscapeConfig>,
    /// The previous chunk was exactly one `\r` (Go `enterPressedFlag`).
    enter_pressed: Option<Instant>,
    /// Signals the session that the menu asked for a disconnect.
    quit: Sender<()>,
}

impl EscapeReader {
    pub fn new(config: Option<EscapeConfig>, quit: Sender<()>) -> Self {
        Self {
            inner: std::io::stdin(),
            config,
            enter_pressed: None,
            quit,
        }
    }
}

impl Read for EscapeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.inner.read(buf)?;
            if n == 0 {
                return Ok(0);
            }
            let Some(config) = self.config else {
                return Ok(n);
            };
            if let Some(action) = self.check(&buf[..n], config) {
                match action {
                    Action::SendByte(byte) => {
                        buf[0] = byte;
                        return Ok(1);
                    }
                    Action::Quit => {
                        let _ = self.quit.send(());
                        return Ok(0);
                    }
                    Action::Continue => continue,
                    Action::Suspend => {
                        // Blocks until the shell resumes us, then re-raws.
                        crate::termctl::suspend();
                        // The menu is gone; swallow this read like `q`.
                        continue;
                    }
                }
            }
            return Ok(n);
        }
    }
}

enum Action {
    /// Send this byte to the remote (`~` printed literally).
    SendByte(u8),
    /// `.` — the session should end.
    Quit,
    /// The menu closed; keep reading.
    Continue,
    /// `Ctrl+Z` in the menu: stop this process until the shell resumes it.
    Suspend,
}

impl EscapeReader {
    fn check(&mut self, chunk: &[u8], config: EscapeConfig) -> Option<Action> {
        if chunk == b"\r" {
            self.enter_pressed = Some(Instant::now());
            return None;
        }
        let at = self.enter_pressed.take()?;
        if chunk == [config.escape] && at.elapsed() <= config.timeout {
            return Some(self.console(config));
        }
        None
    }

    /// Draws the menu and acts on one key, like Go `runConsole`.
    fn console(&mut self, config: EscapeConfig) -> Action {
        use std::io::Write;

        let (key, shown) = describe_escape(config.escape);
        let mut err = std::io::stderr();
        let _ = write!(
            err,
            "\r\n*** tssh console ***\r\n\
             \x20{shown} : send the escape character\r\n\
             \x20. : terminate the session\r\n"
        );
        // Go adds the suspend item on everything but Windows.
        if cfg!(unix) {
            let _ = write!(err, "\x20Ctrl+Z : suspend the tssh process\r\n");
        }
        let _ = write!(err, "\x20q : return to the session\r\nPress a key: ");
        let _ = err.flush();

        let mut byte = [0u8; 1];
        let read = self.inner.read(&mut byte).unwrap_or(0);
        let _ = write!(err, "\r\n");
        let _ = err.flush();
        if read == 0 {
            return Action::Quit;
        }
        match byte[0] {
            b'.' => Action::Quit,
            // Go `console.go`: the stop happens after the menu has quit.
            0x1a if cfg!(unix) => Action::Suspend,
            b'q' | b'Q' | 0x1b | 0x03 => Action::Continue,
            other if other == config.escape => Action::SendByte(config.escape),
            other if other == key => Action::SendByte(config.escape),
            _ => Action::Continue,
        }
    }
}

/// How Go names the key: `~`, or `Ctrl+A` with `^A`.
fn describe_escape(escape: u8) -> (u8, String) {
    if escape <= 26 {
        (
            b'a' - 1 + escape,
            format!("^{}", (b'A' - 1 + escape) as char),
        )
    } else {
        (escape, (escape as char).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_match_go() {
        let config = EscapeConfig::default();
        assert_eq!(config.escape, b'~');
        assert_eq!(config.timeout, Duration::from_secs(1));
    }

    #[test]
    fn options_are_read_like_go() {
        let config = EscapeConfig::from_options(&["EscapeChar=^A".to_string()]).unwrap();
        assert_eq!(config.escape, 0x01);
        let config = EscapeConfig::from_options(&["ConsoleEscapeTime=3".to_string()]).unwrap();
        assert_eq!(config.timeout, Duration::from_secs(3));
        assert!(EscapeConfig::from_options(&["EscapeChar=none".to_string()]).is_none());
        // Invalid spellings keep the default, like Go warns and moves on.
        let config = EscapeConfig::from_options(&["EscapeChar=^z".to_string()]).unwrap();
        assert_eq!(config.escape, b'~');
    }

    #[test]
    fn escape_characters_are_described_like_go() {
        assert_eq!(describe_escape(b'~'), (b'~', "~".to_string()));
        assert_eq!(describe_escape(0x01), (b'a', "^A".to_string()));
    }
}
