//! Host picker: an inline list printed below the current line, no alternate
//! screen — the same shape as Go `tssh` `prompt.go`, and it keeps whatever the
//! shell had on screen above it.
//!
//! Keys: printable characters filter (case-insensitive), `Up`/`Down`,
//! `Ctrl-P`/`Ctrl-N`, `Ctrl-K`/`Ctrl-J`, `j`/`k` while the query is empty,
//! `PageUp`/`PageDown`, `Enter` connects, `Esc`/`Ctrl-C` quits.
//!
//! Keys are read from [`crate::input`] rather than straight from the console:
//! the ssh session reads the same stream, and only one reader may exist per
//! process or the first key after a session goes missing.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use crossterm::terminal::{self, disable_raw_mode, enable_raw_mode};

use crate::input;

/// Filter + selection state, kept free of terminal code so it can be tested.
#[derive(Debug, Default)]
pub struct PickerState {
    hosts: Vec<String>,
    query: String,
    selected: usize,
}

impl PickerState {
    pub fn new(hosts: Vec<String>) -> Self {
        Self {
            hosts,
            query: String::new(),
            selected: 0,
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Hosts matching the query (case-insensitive substring).
    pub fn visible(&self) -> Vec<&str> {
        if self.query.is_empty() {
            return self.hosts.iter().map(String::as_str).collect();
        }
        let needle = self.query.to_lowercase();
        self.hosts
            .iter()
            .filter(|host| host.to_lowercase().contains(&needle))
            .map(String::as_str)
            .collect()
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn selected_host(&self) -> Option<String> {
        self.visible()
            .get(self.selected)
            .map(|host| host.to_string())
    }

    /// Feed one key. Returns the outcome once a key decides the session.
    pub fn on_key(&mut self, key: Key) -> Option<Choice> {
        // `j`/`k` navigate only while the query is empty; otherwise they are
        // typed like any other character.
        let key = match key {
            Key::Char('j') if self.query.is_empty() => Key::Down,
            Key::Char('k') if self.query.is_empty() => Key::Up,
            other => other,
        };
        match key {
            Key::Cancel => return Some(Choice::Cancelled),
            Key::Enter => {
                return Some(match self.selected_host() {
                    Some(host) => Choice::Host(host),
                    None => Choice::Cancelled,
                });
            }
            Key::Up => self.move_by(-1),
            Key::Down => self.move_by(1),
            Key::PageUp => self.move_by(-10),
            Key::PageDown => self.move_by(10),
            Key::Home => self.selected = 0,
            Key::End => self.selected = self.visible().len().saturating_sub(1),
            Key::Clear => self.clear(),
            Key::Backspace => self.backspace(),
            Key::Char(ch) => self.push(ch),
        }
        None
    }

    fn clear(&mut self) {
        self.query.clear();
        self.selected = 0;
    }

    fn push(&mut self, ch: char) {
        self.query.push(ch);
        self.selected = 0;
    }

    fn backspace(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    fn move_by(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, len as isize - 1) as usize;
    }
}

/// A key, decoded from the raw byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Enter,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Clear,
    Cancel,
}

/// What the picker returned.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    Host(String),
    Cancelled,
}

/// Run the picker inline. `Cancelled` when there is nothing to show or the user
/// gave up.
pub fn pick(hosts: Vec<String>) -> anyhow::Result<Choice> {
    if hosts.is_empty() {
        return Ok(Choice::Cancelled);
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!("cannot show the host list: no terminal");
    }

    let mut state = PickerState::new(hosts);
    // Raw mode must be on *before* the shared reader is created: a console read
    // that is already pending in line mode waits for an Enter and swallows a
    // lone `Esc`.
    enable_raw_mode()?;
    // Bytes typed before the list appeared belong to the previous consumer.
    input::drain();
    let keys = input::receiver();
    let outcome = event_loop(&mut state, &keys);
    disable_raw_mode()?;

    // Report the choice the way Go does: leave a plain line behind.
    let mut stdout = std::io::stdout();
    match &outcome {
        Ok(Choice::Host(host)) => writeln!(stdout, "{host}")?,
        _ => writeln!(stdout)?,
    }
    stdout.flush()?;
    outcome
}

fn event_loop(
    state: &mut PickerState,
    keys: &crossbeam_channel::Receiver<Vec<u8>>,
) -> anyhow::Result<Choice> {
    let mut screen = Screen::default();
    let mut decoder = Decoder::default();
    loop {
        // Redraw only after the selection or the query changed, not 20 times a
        // second while waiting for a key.
        if screen.dirty {
            screen.draw(state)?;
            screen.dirty = false;
        }
        let Ok(chunk) = keys.recv_timeout(Duration::from_millis(50)) else {
            // A lone `ESC` has no terminator: after the quiet window it is Esc.
            if let Some(key) = decoder.flush()
                && let Some(choice) = state.on_key(key)
            {
                screen.erase();
                return Ok(choice);
            }
            continue;
        };
        if std::env::var("PICKER_DEBUG").is_ok() {
            eprintln!("[picker] bytes {:?}", String::from_utf8_lossy(&chunk));
        }
        for key in decoder.feed(&chunk) {
            screen.dirty = true;
            if let Some(choice) = state.on_key(key) {
                screen.erase();
                return Ok(choice);
            }
        }
    }
}

/// Turns raw terminal bytes into [`Key`]s.
#[derive(Default)]
struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    /// Bytes collected since the last complete key.
    fn feed(&mut self, chunk: &[u8]) -> Vec<Key> {
        self.pending.extend_from_slice(chunk);
        let mut keys = Vec::new();
        while let Some(key) = self.take_one() {
            keys.push(key);
        }
        keys
    }

    /// Give up waiting for the rest of an escape sequence.
    fn flush(&mut self) -> Option<Key> {
        if self.pending.is_empty() {
            return None;
        }
        // An unterminated escape sequence is a lone `ESC` from the user.
        let key = self.pending[0] == 0x1b;
        self.pending.clear();
        key.then_some(Key::Cancel)
    }

    fn take_one(&mut self) -> Option<Key> {
        let first = *self.pending.first()?;
        match first {
            0x1b => {
                if self.pending.len() == 1 {
                    return None; // maybe the start of an escape sequence
                }
                if !matches!(self.pending.get(1), Some(b'[') | Some(b'O')) {
                    // Alt+key and friends: ignore the modifier.
                    self.pending.drain(..2);
                    return Some(Key::Cancel);
                }
                // Wait for the rest of a `CSI` / `SS3` sequence.
                let code = self.pending.get(2).copied()?;
                let (key, used) = match code {
                    b'A' => (Key::Up, 1),
                    b'B' => (Key::Down, 1),
                    b'H' => (Key::Home, 1),
                    b'F' => (Key::End, 1),
                    b'5' | b'6' => match self.pending.get(3).copied() {
                        None => return None,
                        Some(b'~') => (
                            if code == b'5' {
                                Key::PageUp
                            } else {
                                Key::PageDown
                            },
                            2,
                        ),
                        Some(_) => {
                            self.pending.drain(..2);
                            return self.take_one();
                        }
                    },
                    _ => {
                        // Unknown sequence: drop `ESC [` and keep going.
                        self.pending.drain(..2);
                        return self.take_one();
                    }
                };
                self.pending.drain(..2 + used);
                Some(key)
            }
            0x7f | 0x08 => {
                self.pending.remove(0);
                Some(Key::Backspace)
            }
            b'\r' | b'\n' => {
                self.pending.remove(0);
                Some(Key::Enter)
            }
            0x03 => {
                self.pending.remove(0);
                Some(Key::Cancel)
            }
            0x15 => {
                self.pending.remove(0);
                Some(Key::Clear)
            }
            0x0e => {
                self.pending.remove(0);
                Some(Key::Down)
            }
            0x10 => {
                self.pending.remove(0);
                Some(Key::Up)
            }
            0x00..=0x1f => {
                // Other control chords are swallowed.
                self.pending.remove(0);
                self.take_one()
            }
            _ => {
                // Decode one UTF-8 character.
                let len = utf8_len(first);
                if self.pending.len() < len {
                    return None;
                }
                let bytes: Vec<u8> = self.pending.drain(..len).collect();
                let text = String::from_utf8_lossy(&bytes);
                let ch = text.chars().next().unwrap_or('\u{fffd}');
                // `j`/`k` navigate only while the query is empty.
                Some(Key::Char(ch))
            }
        }
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

/// Draws the list just below the current line, redrawing in place.
#[derive(Default)]
struct Screen {
    /// How many rows the previous frame occupied (the prompt line is the last).
    drawn: usize,
    /// Set when the list has to be repainted.
    dirty: bool,
}

impl Screen {
    fn draw(&mut self, state: &PickerState) -> std::io::Result<()> {
        let mut out = std::io::stdout();
        let visible = state.visible();
        let selected = state.selected_index();
        let selected = selected.min(visible.len().saturating_sub(1));
        let rows = self.rows(visible.len());

        // Start of the region: the prompt line is where the cursor stopped.
        if self.drawn > 1 {
            write!(out, "\r\x1b[{}A", self.drawn - 1)?;
        }

        let start = if selected < rows {
            0
        } else {
            selected + 1 - rows
        };
        let end = (start + rows).min(visible.len());
        let mut printed = 0;
        for (index, host) in visible.iter().enumerate().take(end).skip(start) {
            let marker = if index == selected { "> " } else { "  " };
            write!(out, "\r\x1b[2K{marker}{host}\n")?;
            printed += 1;
        }

        let query = if state.query().is_empty() {
            format!(
                "({} hosts) type to search, j/k or ↑/↓, Enter, Esc",
                visible.len()
            )
        } else {
            format!("{}▏", state.query())
        };
        write!(out, "\r\x1b[2K{query}")?;
        printed += 1;
        out.flush()?;

        self.drawn = printed;
        Ok(())
    }

    /// Erase the region and leave the cursor where the terminal started it.
    fn erase(&mut self) {
        let mut out = std::io::stdout();
        if self.drawn > 1 {
            let _ = write!(out, "\r\x1b[{}A", self.drawn - 1);
        }
        let _ = write!(out, "\r\x1b[J");
        let _ = out.flush();
        self.drawn = 0;
    }

    /// How many host rows fit above the prompt line.
    fn rows(&self, available: usize) -> usize {
        let height = terminal::size()
            .map(|(_, height)| usize::from(height))
            .unwrap_or(24);
        available.min(height.saturating_sub(4)).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> PickerState {
        PickerState::new(vec![
            "alpha".into(),
            "beta".into(),
            "gamma".into(),
            "delta".into(),
        ])
    }

    #[test]
    fn filters_case_insensitively() {
        let mut state = state();
        state.on_key(Key::Char('L'));
        state.on_key(Key::Char('T'));
        assert_eq!(state.visible(), vec!["delta"]);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
    }

    #[test]
    fn backspace_restores_everything() {
        let mut state = state();
        state.on_key(Key::Char('z'));
        assert!(state.visible().is_empty());
        state.on_key(Key::Backspace);
        assert_eq!(state.visible().len(), 4);
    }

    #[test]
    fn selection_clamps_at_both_ends() {
        let mut state = state();
        state.on_key(Key::Up);
        assert_eq!(state.selected_index(), 0);
        for _ in 0..4 {
            state.on_key(Key::Down);
        }
        assert_eq!(state.selected_index(), 3);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
    }

    #[test]
    fn vim_keys_navigate_while_the_query_is_empty() {
        let mut state = state();
        state.on_key(Key::Char('j'));
        state.on_key(Key::Char('j'));
        assert_eq!(state.selected_index(), 2);
        assert_eq!(state.query(), "");
        state.on_key(Key::Char('k'));
        assert_eq!(state.selected_index(), 1);
    }

    #[test]
    fn vim_keys_are_typed_once_searching() {
        let mut state = state();
        for ch in "gam".chars() {
            state.on_key(Key::Char(ch));
        }
        assert_eq!(state.query(), "gam");
        assert_eq!(state.selected_host().as_deref(), Some("gamma"));
        state.on_key(Key::Char('k'));
        assert_eq!(state.query(), "gamk");
    }

    #[test]
    fn enter_returns_the_highlighted_host_and_escape_cancels() {
        let mut state = state();
        state.on_key(Key::Down);
        assert_eq!(state.on_key(Key::Enter), Some(Choice::Host("beta".into())));
        assert_eq!(state.on_key(Key::Cancel), Some(Choice::Cancelled));
    }

    #[test]
    fn clear_and_home_end_behave() {
        let mut state = state();
        state.on_key(Key::Char('d'));
        state.on_key(Key::Clear);
        assert_eq!(state.query(), "");
        state.on_key(Key::End);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
        state.on_key(Key::Home);
        assert_eq!(state.selected_host().as_deref(), Some("alpha"));
    }

    #[test]
    fn empty_match_selects_nothing() {
        let mut state = state();
        state.on_key(Key::Char('q'));
        assert_eq!(state.selected_host(), None);
        state.on_key(Key::Down);
        assert_eq!(state.selected_index(), 0);
    }

    /// The whole loop, not just the decoder: a lone ESC must end it.
    #[test]
    fn a_lone_escape_in_the_stream_cancels() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut state = PickerState::new(vec!["alpha".into()]);
        tx.send(vec![0x1b]).unwrap();
        assert_eq!(event_loop(&mut state, &rx).unwrap(), Choice::Cancelled);
    }

    /// Enter over the shared stream still picks the highlighted host.
    #[test]
    fn enter_over_the_stream_picks_a_host() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut state = PickerState::new(vec!["alpha".into(), "beta".into()]);
        tx.send(vec![b'j']).unwrap();
        tx.send(vec![b'\r']).unwrap();
        assert_eq!(
            event_loop(&mut state, &rx).unwrap(),
            Choice::Host("beta".into())
        );
    }

    #[test]
    fn decodes_arrows_backspace_and_utf8() {
        let mut decoder = Decoder::default();
        assert_eq!(decoder.feed(b"\x1b[A"), vec![Key::Up]);
        assert_eq!(decoder.feed(b"\x1b[6~"), vec![Key::PageDown]);
        assert_eq!(decoder.feed(&[0x7f]), vec![Key::Backspace]);
        assert_eq!(decoder.feed(b"a"), vec![Key::Char('a')]);
        assert_eq!(decoder.feed("中".as_bytes()), vec![Key::Char('中')]);
    }

    #[test]
    fn an_escape_split_across_reads_is_an_arrow() {
        let mut decoder = Decoder::default();
        assert!(decoder.feed(b"\x1b").is_empty());
        assert!(decoder.feed(b"[").is_empty());
        assert_eq!(decoder.feed(b"B"), vec![Key::Down]);
    }

    /// A lone `ESC` only becomes Esc after the quiet window (`flush`).
    #[test]
    fn a_lone_escape_cancels() {
        let mut decoder = Decoder::default();
        assert!(decoder.feed(b"\x1b").is_empty());
        assert_eq!(decoder.flush(), Some(Key::Cancel));
    }

    #[test]
    fn control_chords_other_than_the_supported_ones_are_swallowed() {
        let mut decoder = Decoder::default();
        assert!(decoder.feed(&[0x01]).is_empty());
        assert_eq!(decoder.feed(b"x"), vec![Key::Char('x')]);
    }
}
