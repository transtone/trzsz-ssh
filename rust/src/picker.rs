//! Host picker: an inline list printed below the current line, no alternate
//! screen — the same shape as Go `tssh` `prompt.go`, and it keeps whatever the
//! shell had on screen above it.
//!
//! Keys: printable characters filter (case-insensitive), `Up`/`Down`,
//! `Ctrl-P`/`Ctrl-N`, `Ctrl-K`/`Ctrl-J`, `j`/`k` while the query is empty,
//! `PageUp`/`PageDown`, `Enter` connects, `Esc`/`Ctrl-C` quits.

use std::io::{IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{self, disable_raw_mode, enable_raw_mode};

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
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Choice> {
        match key.code {
            KeyCode::Esc => return Some(Choice::Cancelled),
            KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Some(Choice::Cancelled);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => self.clear(),
            KeyCode::Char('n' | 'j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_by(1)
            }
            KeyCode::Char('p' | 'k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_by(-1)
            }
            // Other Ctrl+ chords are reserved, never typed into the query.
            KeyCode::Char(_) if key.modifiers.contains(KeyModifiers::CONTROL) => {}
            KeyCode::Enter => {
                return Some(match self.selected_host() {
                    Some(host) => Choice::Host(host),
                    None => Choice::Cancelled,
                });
            }
            KeyCode::Up | KeyCode::Char('k') if self.arrow(key) => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') if self.arrow(key) => self.move_by(1),
            KeyCode::PageUp => self.move_by(-10),
            KeyCode::PageDown => self.move_by(10),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = self.visible().len().saturating_sub(1),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Char(ch) => self.push(ch),
            _ => {}
        }
        None
    }

    /// `j`/`k` navigate only while the query is empty; otherwise they are typed.
    fn arrow(&self, key: KeyEvent) -> bool {
        !matches!(key.code, KeyCode::Char(_)) || self.query.is_empty()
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
    enable_raw_mode()?;
    let outcome = event_loop(&mut state);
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

fn event_loop(state: &mut PickerState) -> anyhow::Result<Choice> {
    let mut screen = Screen::default();
    loop {
        screen.draw(state)?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if let Some(choice) = state.on_key(key) {
            screen.erase();
            return Ok(choice);
        }
    }
}

/// Draws the list just below the current line, redrawing in place.
#[derive(Default)]
struct Screen {
    /// How many rows the previous frame occupied (the prompt line is the last).
    drawn: usize,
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

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    #[test]
    fn filters_case_insensitively() {
        let mut state = state();
        state.on_key(key(KeyCode::Char('L')));
        state.on_key(key(KeyCode::Char('T')));
        assert_eq!(state.visible(), vec!["delta"]);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
    }

    #[test]
    fn backspace_restores_everything() {
        let mut state = state();
        state.on_key(key(KeyCode::Char('z')));
        assert!(state.visible().is_empty());
        state.on_key(key(KeyCode::Backspace));
        assert_eq!(state.visible().len(), 4);
    }

    #[test]
    fn selection_clamps_at_both_ends() {
        let mut state = state();
        state.on_key(key(KeyCode::Up));
        assert_eq!(state.selected_index(), 0);
        state.on_key(key(KeyCode::Down));
        state.on_key(key(KeyCode::Down));
        state.on_key(key(KeyCode::Down));
        state.on_key(key(KeyCode::Down));
        assert_eq!(state.selected_index(), 3);
        assert_eq!(state.selected_host().as_deref(), Some("delta"));
    }

    #[test]
    fn vim_keys_navigate_while_the_query_is_empty() {
        let mut state = state();
        state.on_key(key(KeyCode::Char('j')));
        state.on_key(key(KeyCode::Char('j')));
        assert_eq!(state.selected_index(), 2);
        assert_eq!(state.query(), "");
        state.on_key(key(KeyCode::Char('k')));
        assert_eq!(state.selected_index(), 1);
    }

    #[test]
    fn vim_keys_are_typed_once_searching() {
        let mut state = state();
        state.on_key(key(KeyCode::Char('g')));
        state.on_key(key(KeyCode::Char('a')));
        state.on_key(key(KeyCode::Char('m')));
        assert_eq!(state.query(), "gam");
        assert_eq!(state.selected_host().as_deref(), Some("gamma"));
        // `k` would be part of the query, not a move.
        state.on_key(key(KeyCode::Char('k')));
        assert_eq!(state.query(), "gamk");
    }

    #[test]
    fn ctrl_n_and_ctrl_k_move_without_adding_to_the_query() {
        let mut state = state();
        state.on_key(ctrl(KeyCode::Char('n')));
        assert_eq!(state.selected_index(), 1);
        assert_eq!(state.query(), "");
        state.on_key(ctrl(KeyCode::Char('p')));
        assert_eq!(state.selected_index(), 0);
    }

    #[test]
    fn selection_resets_when_the_query_changes() {
        let mut state = state();
        state.on_key(key(KeyCode::Down));
        state.on_key(key(KeyCode::Down));
        assert_eq!(state.selected_index(), 2);
        state.on_key(key(KeyCode::Char('m')));
        assert_eq!(state.selected_index(), 0);
        assert_eq!(state.selected_host().as_deref(), Some("gamma"));
    }

    #[test]
    fn enter_returns_the_highlighted_host_and_escape_cancels() {
        let mut state = state();
        state.on_key(key(KeyCode::Down));
        assert_eq!(
            state.on_key(key(KeyCode::Enter)),
            Some(Choice::Host("beta".into()))
        );
        assert_eq!(state.on_key(key(KeyCode::Esc)), Some(Choice::Cancelled));
    }

    #[test]
    fn ctrl_u_clears_the_query_and_right_arrow_does_not_move() {
        let mut state = state();
        state.on_key(key(KeyCode::Char('d')));
        state.on_key(ctrl(KeyCode::Char('u')));
        assert_eq!(state.query(), "");
        state.on_key(key(KeyCode::Right));
        assert_eq!(state.selected_index(), 0);
        assert_eq!(state.query(), "");
    }

    #[test]
    fn empty_match_selects_nothing() {
        let mut state = state();
        state.on_key(key(KeyCode::Char('q')));
        assert_eq!(state.selected_host(), None);
        state.on_key(key(KeyCode::Down));
        assert_eq!(state.selected_index(), 0);
    }
}
