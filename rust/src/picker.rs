//! Host picker: an inline list printed below the current line, no alternate
//! screen — the shape of Go `tssh` `prompt.go` with the `tiny` theme.
//!
//! Layout, top to bottom:
//!
//! ```text
//! Use ← ↓ ↑ → h j k l to navigate, / toggles search, ? toggles help
//! ? SSH Alias: <query>
//! 🧨   office (192.168.13.101)
//!    ✔ kylinx
//! --------- SSH Details ----------
//! Alias:      github.com
//! Host:       ssh.github.com
//! ```
//!
//! Keys follow Go's `normalShortcuts`: `Enter` confirms, `Ctrl-C`/`Ctrl-Q` (or
//! `q`) quits, `Ctrl-K`/`Shift-Tab`/`↑` and `Ctrl-J`/`Tab`/`↓` move, `Ctrl-H`/
//! `Ctrl-U`/`Ctrl-B`/`PageUp`/`←` and `Ctrl-L`/`Ctrl-D`/`Ctrl-F`/`PageDown`/`→`
//! page, `Home`/`g` and `End`/`G` jump, `Ctrl-E`/`e` clears, `/` toggles search
//! and `?` toggles the help panel.

use std::io::{IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{self, disable_raw_mode, enable_raw_mode};

use crate::i18n::{Action, Field, Lang};

/// Rows per page (Go `PromptPageSize`).
pub const PAGE_SIZE: usize = 10;

/// One host as the picker shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Item {
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_file: String,
    pub proxy_jump: String,
    pub proxy_command: String,
    pub remote_command: String,
    pub group_labels: String,
    /// Other options this host sets in its ssh_config, already formatted and
    /// sorted (see `SshConfigFile::extra_options`).
    pub extras: Vec<(String, String)>,
    pub selected: bool,
}

impl Item {
    pub fn new(alias: impl Into<String>) -> Self {
        let alias = alias.into();
        Self {
            host: alias.clone(),
            port: 22,
            alias,
            ..Self::default()
        }
    }

    /// The ` (host)` suffix, shown only when it adds information.
    fn host_suffix(&self) -> Option<&str> {
        (!self.host.is_empty() && self.host != self.alias).then_some(self.host.as_str())
    }

    /// A details field, or `None` when it has nothing worth showing.
    fn field(&self, field: Field) -> Option<String> {
        match field {
            Field::Alias => Some(self.alias.clone()),
            Field::Host => Some(self.host.clone()).filter(|value| !value.is_empty()),
            Field::Port => Some(self.port.to_string()),
            Field::User => Some(self.user.clone()).filter(|value| !value.is_empty()),
            Field::GroupLabels => Some(self.group_labels.clone()).filter(|value| !value.is_empty()),
            Field::IdentityFile => {
                Some(self.identity_file.clone()).filter(|value| !value.is_empty())
            }
            Field::ProxyCommand => {
                Some(self.proxy_command.clone()).filter(|value| !value.is_empty())
            }
            Field::ProxyJump => Some(self.proxy_jump.clone()).filter(|value| !value.is_empty()),
            Field::RemoteCommand => {
                Some(self.remote_command.clone()).filter(|value| !value.is_empty())
            }
        }
    }
}

/// What the picker returned.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    Host(String),
    Cancelled,
}

/// A key, in the terms the picker cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Confirm,
    Quit,
    /// `Esc`: leaves search mode, otherwise quits.
    Escape,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    EraseKeys,
    ToggleSearch,
    ToggleHelp,
    Backspace,
    Char(char),
}

impl Key {
    /// Maps a crossterm key event to a picker key.
    ///
    /// Letters stay `Char` here; whether they navigate or type depends on the
    /// model's search state, and that decision belongs in [`PickerModel`].
    pub fn from_event(key: KeyEvent) -> Option<Key> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            return Some(match key.code {
                KeyCode::Char('c' | 'q') => Key::Quit,
                KeyCode::Char('k') | KeyCode::BackTab => Key::Up,
                KeyCode::Char('j') => Key::Down,
                KeyCode::Char('h' | 'u' | 'b') => Key::PageUp,
                KeyCode::Char('l' | 'd' | 'f') => Key::PageDown,
                KeyCode::Char('e') => Key::EraseKeys,
                KeyCode::Char('a') => Key::Home,
                KeyCode::Char(other) => Key::Char(other),
                _ => return None,
            });
        }
        let key = match key.code {
            KeyCode::Enter => Key::Confirm,
            // Some console states report the control characters as plain chars;
            // treat them as the keys they stand for.
            KeyCode::Char('\r' | '\n') => Key::Confirm,
            KeyCode::Char('\u{7f}' | '\u{8}') => Key::Backspace,
            KeyCode::Char('\u{1b}') => Key::Escape,
            KeyCode::Tab => Key::Down,
            KeyCode::BackTab => Key::Up,
            KeyCode::Esc => Key::Escape,
            KeyCode::Up => Key::Up,
            KeyCode::Down => Key::Down,
            KeyCode::Left => Key::PageUp,
            KeyCode::Right => Key::PageDown,
            KeyCode::PageUp => Key::PageUp,
            KeyCode::PageDown => Key::PageDown,
            KeyCode::Home => Key::Home,
            KeyCode::End => Key::End,
            KeyCode::Backspace => Key::Backspace,
            KeyCode::Char('/') => Key::ToggleSearch,
            KeyCode::Char('?') => Key::ToggleHelp,
            KeyCode::Char(ch) => Key::Char(ch),
            _ => return None,
        };
        Some(key)
    }
}

/// The letters Go binds outside search mode (Go `nonSearchKeys`).
fn navigation_char(ch: char) -> Option<Key> {
    Some(match ch {
        'q' | 'Q' => Key::Quit,
        'k' | 'K' => Key::Up,
        'j' | 'J' => Key::Down,
        'h' | 'H' | 'u' | 'U' | 'b' | 'B' => Key::PageUp,
        'l' | 'L' | 'd' | 'D' | 'f' | 'F' => Key::PageDown,
        'g' => Key::Home,
        'G' => Key::End,
        'e' | 'E' => Key::EraseKeys,
        _ => return None,
    })
}

/// Filter, selection and panel state — no terminal involved, so it is testable.
#[derive(Debug, Default)]
pub struct PickerModel {
    items: Vec<Item>,
    /// Indices into `items` that match the query.
    matches: Vec<usize>,
    selected: usize,
    query: String,
    searching: bool,
    help: bool,
}

impl PickerModel {
    pub fn new(items: Vec<Item>) -> Self {
        let mut model = Self {
            items,
            ..Self::default()
        };
        model.refilter();
        model
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn searching(&self) -> bool {
        self.searching
    }

    pub fn help(&self) -> bool {
        self.help
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn total(&self) -> usize {
        self.items.len()
    }

    /// How many rows matched the query.
    pub fn matched(&self) -> usize {
        self.matches.len()
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.matches
            .get(self.selected)
            .map(|&index| &self.items[index])
    }

    /// The rows of the current page.
    pub fn page_rows(&self) -> &[usize] {
        let page = self.selected / PAGE_SIZE;
        let start = page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(self.matches.len());
        &self.matches[start..end]
    }

    /// 1-based page number and page count, for the indicator.
    pub fn item(&self, index: usize) -> &Item {
        &self.items[index]
    }

    /// Is this item (an index into `items`) the highlighted one?
    pub fn is_selected(&self, index: usize) -> bool {
        self.matches.get(self.selected) == Some(&index)
    }

    pub fn selected_host(&self) -> Option<String> {
        self.selected_item().map(|item| item.alias.clone())
    }

    /// Feed one key; `Some` once the key decides the session.
    pub fn on_key(&mut self, key: Key) -> Option<Choice> {
        if self.searching {
            // In search mode only the control keys act, everything else types.
            return match key {
                Key::ToggleSearch | Key::Confirm | Key::Escape => {
                    // Nothing shows the query once search is off, so leaving it
                    // also drops the filter — otherwise the list would look
                    // filtered for no visible reason.
                    self.searching = false;
                    self.query.clear();
                    self.refilter();
                    None
                }
                Key::Quit => Some(Choice::Cancelled),
                Key::Backspace => {
                    self.query.pop();
                    self.refilter();
                    None
                }
                Key::Char(ch) => {
                    self.query.push(ch);
                    self.refilter();
                    None
                }
                other => self.navigate(other),
            };
        }
        match key {
            Key::Confirm => Some(match self.selected_host() {
                Some(host) => Choice::Host(host),
                None => Choice::Cancelled,
            }),
            Key::Quit => Some(Choice::Cancelled),
            Key::Escape => Some(Choice::Cancelled),
            Key::ToggleSearch => {
                self.searching = true;
                None
            }
            Key::ToggleHelp => {
                self.help = !self.help;
                None
            }
            // Outside search mode letters are commands, never text.
            Key::Char(ch) => navigation_char(ch).and_then(|key| self.navigate(key)),
            other => self.navigate(other),
        }
    }

    fn navigate(&mut self, key: Key) -> Option<Choice> {
        let len = self.matches.len();
        match key {
            Key::Up => self.select(self.selected.saturating_sub(1)),
            Key::Down => self.select((self.selected + 1).min(len.saturating_sub(1))),
            Key::PageUp => self.select(self.selected.saturating_sub(PAGE_SIZE)),
            Key::PageDown => self.select((self.selected + PAGE_SIZE).min(len.saturating_sub(1))),
            Key::Home => self.select(0),
            Key::End => self.select(len.saturating_sub(1)),
            Key::EraseKeys => {
                self.query.clear();
                self.refilter();
            }
            _ => {}
        }
        None
    }

    fn select(&mut self, index: usize) {
        if self.matches.is_empty() {
            self.selected = 0;
            return;
        }
        self.selected = index.min(self.matches.len() - 1);
    }

    fn refilter(&mut self) {
        let needle = self.query.to_lowercase();
        self.matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                needle.is_empty()
                    || item.alias.to_lowercase().contains(&needle)
                    || item.host.to_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect();
        self.selected = 0;
    }
}

/// Colours of the `tiny` theme (Go `getThemeColor` defaults).
mod theme {
    pub const RESET: &str = "\x1b[0m";
    pub const FAINT: &str = "\x1b[2m";
    pub const BOLD: &str = "\x1b[1m";
    pub const BLUE: &str = "\x1b[34m";
    pub const GREEN_BOLD: &str = "\x1b[32m\x1b[1m";
    pub const CYAN: &str = "\x1b[36m";
    pub const CYAN_BOLD: &str = "\x1b[36m\x1b[1m";
    pub const MAGENTA: &str = "\x1b[35m";
    pub const MAGENTA_BOLD: &str = "\x1b[35m\x1b[1m";
    pub const DEFAULT: &str = "";
}

/// Go's default cursor icon (old Windows consoles fall back to `>>`).
pub const CURSOR_ICON: &str = "🧨";
/// Go's multi-select tick.
pub const SELECTED_ICON: &str = "✔";
/// Marks the search field on the tips line.
pub const SEARCH_ICON: &str = "🔍";

/// Renders one frame. Kept free of terminal calls so it can be tested.
pub fn render(model: &PickerModel, lang: Lang, size: (u16, u16)) -> Vec<String> {
    let width = usize::from(size.0).max(20);
    let mut lines = Vec::new();

    if model.help() {
        lines.push(format!(
            "{}{}{}",
            theme::FAINT,
            lang.shortcuts_title(),
            theme::RESET
        ));
        for line in shortcut_lines(model.searching(), lang) {
            lines.push(format!("{}{}{}", theme::FAINT, line, theme::RESET));
        }
        return lines;
    }

    // The tips line doubles as the search line: the query is appended to it, so
    // the list does not lose a row to a separate prompt.
    // While searching the line is only the search field: the key hints are not
    // needed then, and the blank space keeps the list where it was.
    if model.searching() {
        lines.push(format!(
            "{}{}{} {}{}{}▏",
            theme::BLUE,
            theme::BOLD,
            SEARCH_ICON,
            theme::RESET,
            theme::DEFAULT,
            model.query()
        ));
    } else {
        lines.push(format!(
            "{}{}{}",
            theme::FAINT,
            lang.help_tips(),
            theme::RESET
        ));
    }

    let rows = model.page_rows();
    for &index in rows {
        let item = model.item(index);
        let is_selected = model.is_selected(index);
        lines.push(render_row(item, is_selected, width));
    }
    if rows.is_empty() {
        lines.push(format!(
            "{}{}{}",
            theme::FAINT,
            lang.no_match(),
            theme::RESET
        ));
    }

    if let Some(item) = model.selected_item() {
        lines.push(format!(
            "{}{} {} {}{}",
            theme::FAINT,
            "---------",
            lang.details_title(),
            "----------",
            theme::RESET
        ));
        // Go's `PromptDetailItems` order first, then whatever else this host
        // sets in its ssh_config (already sorted by the caller).
        let mut fields: Vec<(String, String)> = Field::ALL
            .iter()
            .filter_map(|&field| {
                item.field(field)
                    .map(|value| (format!("{}:", lang.field_name(field)), value))
            })
            .collect();
        fields.extend(
            item.extras
                .iter()
                .map(|(name, value)| (format!("{name}:"), value.clone())),
        );
        let name_width = fields
            .iter()
            .map(|(name, _)| width_of(name))
            .max()
            .unwrap_or(0);
        // Two spaces of padding, like the tabwriter Go feeds the details through.
        let column = name_width + 2;
        for (name, value) in fields {
            let pad = column.saturating_sub(width_of(&name));
            let value = truncate(&value, width.saturating_sub(column));
            lines.push(format!(
                "{}{}{}{}{}{}",
                theme::FAINT,
                name,
                " ".repeat(pad),
                theme::RESET,
                theme::DEFAULT,
                value
            ));
        }
    }

    // Never draw more lines than the terminal has; the details go first.
    lines.truncate(usize::from(size.1).max(1));
    lines
}

fn render_row(item: &Item, is_selected: bool, width: usize) -> String {
    let icon = if is_selected {
        format!("{} {} {}", theme::GREEN_BOLD, CURSOR_ICON, theme::RESET)
    } else {
        // Two cells for the icon plus one, so aliases line up.
        "   ".to_string()
    };
    let tick = if item.selected {
        format!("{}{} {}", theme::GREEN_BOLD, SELECTED_ICON, theme::RESET)
    } else {
        "  ".to_string()
    };
    let (alias_style, host_style, group_style) = if is_selected {
        (theme::CYAN_BOLD, theme::MAGENTA_BOLD, theme::BLUE)
    } else {
        (theme::CYAN, theme::MAGENTA, theme::BLUE)
    };
    let mut line = format!(
        "{icon}{tick}{}{}{}{}",
        alias_style,
        item.alias,
        theme::RESET,
        host_style
    );
    if let Some(host) = item.host_suffix() {
        line.push_str(&format!(" ({host})"));
    }
    line.push_str(theme::RESET);
    if !item.group_labels.is_empty() {
        line.push_str(&format!(
            "  {}{}{}",
            group_style,
            item.group_labels,
            theme::RESET
        ));
    }
    truncate_keeping_ansi(&line, width)
}

fn shortcut_lines(searching: bool, lang: Lang) -> Vec<String> {
    let mut lines = Vec::new();
    let actions = [
        (Action::Confirm, "Enter", ""),
        (Action::Quit, "Ctrl+C  Ctrl+Q  Esc", "q"),
        (Action::MovePrev, "Ctrl+K  Shift+Tab  ↑", "k"),
        (Action::MoveNext, "Ctrl+J  Tab  ↓", "j"),
        (Action::PageUp, "Ctrl+H  Ctrl+U  Ctrl+B  PageUp  ←", "h u b"),
        (
            Action::PageDown,
            "Ctrl+L  Ctrl+D  Ctrl+F  PageDown  →",
            "l d f",
        ),
        (Action::Home, "Home", "g"),
        (Action::End, "End", "G"),
        (Action::EraseKeys, "Ctrl+E", "e"),
        (
            Action::ToggleSearch,
            "/",
            if searching { "Esc  Enter" } else { "" },
        ),
        (Action::ToggleHelp, "?", ""),
    ];
    for (action, global, extra) in actions {
        let mut keys = global.to_string();
        if !extra.is_empty() {
            keys.push_str("  ");
            keys.push_str(extra);
        }
        lines.push(format!(
            "  {}:  {}",
            lang.action_name(action),
            keys.trim_end()
        ));
    }
    lines
}

/// Display width, so CJK aliases and labels line up.
fn width_of(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

fn char_width(ch: char) -> usize {
    unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
}

fn truncate(text: &str, width: usize) -> String {
    if width_of(text) <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = char_width(ch);
        if used + w > width.saturating_sub(1) {
            break;
        }
        out.push(ch);
        used += w;
    }
    out + "…"
}

/// Truncation that leaves the escape sequences alone.
fn truncate_keeping_ansi(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut visible = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            out.push(ch);
            for next in chars.by_ref() {
                out.push(next);
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        let w = char_width(ch);
        if visible + w > width {
            continue;
        }
        out.push(ch);
        visible += w;
    }
    out
}

/// Draws the frame just below the current line, redrawing in place.
#[derive(Default)]
struct Screen {
    drawn: usize,
    dirty: bool,
}

/// How the terminal moves for one frame: back up over the previous frame, write
/// the new lines, wipe any rows the previous frame used and this one does not,
/// then park the cursor on the last new row.
///
/// Pure so it can be asserted without a terminal — the trailing wipe is exactly
/// what used to leave a previous host's details on screen when the panel shrank.
fn frame_output(previous: usize, lines: &[String]) -> String {
    let mut out = String::new();
    // Back to the first row of the previous frame (we sit on its last row).
    out.push('\r');
    if previous > 1 {
        out.push_str(&format!("\x1b[{}A", previous - 1));
    }
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push_str("\r\n");
        }
        out.push_str("\x1b[2K");
        out.push_str(line);
    }
    let stale = previous.saturating_sub(lines.len());
    for _ in 0..stale {
        out.push_str("\r\n\x1b[2K");
    }
    if stale > 0 {
        out.push_str(&format!("\r\x1b[{stale}A"));
    }
    out
}

impl Screen {
    fn draw(&mut self, lines: &[String]) -> std::io::Result<()> {
        let mut out = std::io::stdout();
        out.write_all(frame_output(self.drawn, lines).as_bytes())?;
        out.flush()?;
        self.drawn = lines.len();
        self.dirty = false;
        Ok(())
    }

    fn erase(&mut self) {
        let mut out = std::io::stdout();
        if self.drawn > 1 {
            let _ = write!(out, "\r\x1b[{}A", self.drawn - 1);
        }
        let _ = write!(out, "\r\x1b[J");
        let _ = out.flush();
        self.drawn = 0;
    }
}

/// Run the picker inline. `Cancelled` when there is nothing to show or the user
/// gave up.
pub fn pick(items: Vec<Item>) -> anyhow::Result<Choice> {
    if items.is_empty() {
        return Ok(Choice::Cancelled);
    }
    let lang = Lang::current();

    // `TSSH_PICKER_DUMP=1` renders one frame and exits: no terminal needed, so
    // the layout can be checked (and diffed) without a real one. Its value is
    // how many rows to move down first, e.g. `TSSH_PICKER_DUMP=3`;
    // `TSSH_PICKER_SEARCH=rock` also enters search mode with that query.
    if let Some(value) = std::env::var_os("TSSH_PICKER_DUMP") {
        let mut model = PickerModel::new(items);
        let downs: usize = value.to_string_lossy().parse().unwrap_or(0);
        for _ in 0..downs {
            model.on_key(Key::Down);
        }
        if let Ok(query) = std::env::var("TSSH_PICKER_SEARCH") {
            model.on_key(Key::ToggleSearch);
            for ch in query.chars() {
                model.on_key(Key::Char(ch));
            }
        }
        let size = terminal::size().unwrap_or((100, 30));
        for line in render(&model, lang, size) {
            println!("{line}");
        }
        return Ok(Choice::Cancelled);
    }

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!("cannot show the host list: no terminal");
    }

    let mut model = PickerModel::new(items);
    enable_raw_mode()?;
    // The picker reads console *events* (crossterm), not VT bytes, so the VT
    // input bit must be off. Setting it explicitly also undoes the bit a killed
    // session may have left behind — otherwise Enter arrives as a character
    // instead of a key and the list never confirms.
    crate::console::set_vt_input(false);
    let outcome = event_loop(&mut model, lang);
    disable_raw_mode()?;

    // Leave the choice on a plain line, like Go does.
    let mut stdout = std::io::stdout();
    match &outcome {
        Ok(Choice::Host(host)) => writeln!(stdout, "{host}")?,
        _ => writeln!(stdout)?,
    }
    stdout.flush()?;
    outcome
}

fn event_loop(model: &mut PickerModel, lang: Lang) -> anyhow::Result<Choice> {
    let mut screen = Screen {
        dirty: true,
        ..Screen::default()
    };
    loop {
        if screen.dirty {
            let size = terminal::size().unwrap_or((80, 24));
            let lines = render(model, lang, size);
            screen.draw(&lines)?;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let Some(key) = Key::from_event(key) else {
            continue;
        };
        if let Some(choice) = model.on_key(key) {
            screen.erase();
            return Ok(choice);
        }
        screen.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Item> {
        let mut office = Item::new("office");
        office.host = "192.168.13.101".into();
        office.user = "dev".into();
        let mut github = Item::new("github.com");
        github.host = "ssh.github.com".into();
        github.port = 443;
        github.user = "git".into();
        github.proxy_command = "ncat.exe --proxy 127.0.0.1:10807".into();
        vec![office, github, Item::new("rocky-dev")]
    }

    fn plain(lines: &[String]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                let mut out = String::new();
                let mut chars = line.chars().peekable();
                while let Some(ch) = chars.next() {
                    if ch == '\x1b' {
                        for next in chars.by_ref() {
                            if next.is_ascii_alphabetic() {
                                break;
                            }
                        }
                        continue;
                    }
                    out.push(ch);
                }
                out
            })
            .collect()
    }

    #[test]
    fn the_frame_matches_the_go_layout() {
        let model = PickerModel::new(items());
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        assert_eq!(
            frame[0],
            "Use ← ↓ ↑ → h j k l to navigate, / toggles search, ? toggles help, Esc to quit"
        );
        // No separate prompt line: the rows start right below the tips.
        assert!(
            frame[1].contains("office (192.168.13.101)"),
            "{:?}",
            frame[1]
        );
        assert!(frame[2].contains("github.com (ssh.github.com)"));
        let details_at = frame
            .iter()
            .position(|line| line.contains("SSH Details"))
            .expect("details title");
        assert!(frame[details_at + 1].starts_with("Alias:"), "{frame:?}");
    }

    /// The query shares the tips line, and shows a caret while editing.
    #[test]
    fn the_query_only_shows_while_searching() {
        let mut model = PickerModel::new(items());
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        assert!(
            !frame[0].contains(SEARCH_ICON),
            "not searching, so no icon: {:?}",
            frame[0]
        );
        model.on_key(Key::ToggleSearch);
        for ch in "rock".chars() {
            model.on_key(Key::Char(ch));
        }
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        assert!(
            frame[0].starts_with(SEARCH_ICON),
            "search line starts with the icon: {:?}",
            frame[0]
        );
        assert!(
            !frame[0].contains("toggles"),
            "the key hints are hidden while searching: {:?}",
            frame[0]
        );
        assert!(frame[0].ends_with(" rock▏"), "{:?}", frame[0]);
        // Leaving search hides the query and drops the filter with it.
        model.on_key(Key::Escape);
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        assert!(!frame[0].contains(SEARCH_ICON), "{:?}", frame[0]);
        assert!(frame[0].contains("toggles"), "{:?}", frame[0]);
        assert!(frame[1].contains("office"), "{:?}", frame[1]);
    }

    #[test]
    fn the_details_show_the_selected_host_options() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::Down);
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        let details = frame.join("\n");
        assert!(details.contains("ProxyCommand:"), "{details}");
        assert!(details.contains("ncat.exe"), "{details}");
        assert!(details.contains("443"), "{details}");
        assert!(details.contains("ssh.github.com"), "{details}");
    }

    #[test]
    fn the_selected_row_carries_the_cursor_icon_and_the_others_do_not() {
        let model = PickerModel::new(items());
        let frame = render(&model, Lang::English, (100, 30));
        assert!(frame[1].contains(CURSOR_ICON), "first row is selected");
        assert!(!frame[2].contains(CURSOR_ICON));
    }

    #[test]
    fn moving_down_moves_the_icon_and_the_details() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::Down);
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        assert!(frame[2].contains("github.com"));
        let details = frame.join("\n");
        assert!(details.contains("ssh.github.com"), "{details}");
        assert!(details.contains("443"), "{details}");
        assert!(details.contains("git"), "{details}");
        assert!(details.contains("ncat.exe"), "{details}");
    }

    #[test]
    fn searching_filters_and_escape_leaves_search() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::ToggleSearch);
        assert!(model.searching());
        for ch in "rock".chars() {
            model.on_key(Key::Char(ch));
        }
        assert_eq!(model.matched(), 1);
        assert_eq!(model.selected_host().as_deref(), Some("rocky-dev"));
        model.on_key(Key::ToggleSearch);
        assert!(!model.searching());
        // Leaving search clears the query, since nothing displays it then.
        assert_eq!(model.query(), "");
        assert_eq!(model.matched(), 3);
    }

    #[test]
    fn the_help_panel_lists_the_shortcuts() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::ToggleHelp);
        let frame = plain(&render(&model, Lang::English, (100, 30)));
        assert!(frame[0].contains("Shortcuts:"));
        assert!(frame.iter().any(|line| line.contains("Move Next")));
        assert!(frame.iter().any(|line| line.contains("Tgl  Help")));
    }

    #[test]
    fn pages_hold_ten_rows() {
        let items: Vec<Item> = (0..25).map(|i| Item::new(format!("host{i}"))).collect();
        let mut model = PickerModel::new(items);
        assert_eq!(model.page_rows().len(), PAGE_SIZE);
        assert_eq!(model.page_rows()[0], 0);
        model.on_key(Key::PageDown);
        assert_eq!(model.page_rows()[0], PAGE_SIZE);
        model.on_key(Key::End);
        // The last page holds the remaining five rows.
        assert_eq!(model.page_rows().len(), 5);
        assert_eq!(model.selected_index(), 24);
        model.on_key(Key::Home);
        assert_eq!(model.page_rows()[0], 0);
    }

    /// Moving from a host with extra options to one without must wipe the
    /// rows the longer panel used — that is the ghost this once left behind.
    #[test]
    fn a_shrinking_frame_wipes_the_rows_it_no_longer_uses() {
        let tall: Vec<String> = (0..6).map(|i| format!("line {i}")).collect();
        let short: Vec<String> = (0..4).map(|i| format!("line {i}")).collect();
        let output = frame_output(tall.len(), &short);
        // Three separators between the four new rows, plus two wiped rows.
        assert_eq!(output.matches("\r\n\x1b[2K").count(), 5, "{output:?}");
        // Back up over the two it cleared, so the cursor sits on the last row.
        assert!(output.ends_with("\r\x1b[2A"), "{output:?}");
    }

    #[test]
    fn a_growing_frame_starts_at_the_first_row_of_the_old_one() {
        let short: Vec<String> = (0..4).map(|i| format!("line {i}")).collect();
        let tall: Vec<String> = (0..6).map(|i| format!("line {i}")).collect();
        let output = frame_output(short.len(), &tall);
        assert!(output.starts_with("\r\x1b[3A"), "{output:?}");
        assert!(!output.contains("\r\x1b[2A\r\x1b[2K"), "{output:?}");
        assert_eq!(output.matches("\x1b[2K").count(), 6, "{output:?}");
    }

    #[test]
    fn enter_returns_the_alias_and_quit_cancels() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::Down);
        assert_eq!(
            model.on_key(Key::Confirm),
            Some(Choice::Host("github.com".into()))
        );
        let mut model = PickerModel::new(items());
        assert_eq!(model.on_key(Key::Quit), Some(Choice::Cancelled));
    }

    /// Esc quits, but leaves search mode first (one key, one meaning).
    #[test]
    fn escape_leaves_search_then_quits() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::ToggleSearch);
        assert!(model.searching());
        assert_eq!(model.on_key(Key::Escape), None);
        assert!(!model.searching());
        assert_eq!(model.on_key(Key::Escape), Some(Choice::Cancelled));
    }

    /// The console can report Enter/Backspace as control characters; they still
    /// have to act like the keys.
    #[test]
    fn control_characters_map_to_keys() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(
            Key::from_event(key(KeyCode::Char('\r'))),
            Some(Key::Confirm)
        );
        assert_eq!(
            Key::from_event(key(KeyCode::Char('\u{8}'))),
            Some(Key::Backspace)
        );
        assert_eq!(
            Key::from_event(key(KeyCode::Char('\u{1b}'))),
            Some(Key::Escape)
        );
    }

    /// The panel shows Go's fields first, then whatever else the host sets.
    #[test]
    fn extra_options_are_listed_after_the_standard_ones() {
        let mut item = Item::new("web");
        item.host = "10.0.0.1".into();
        item.extras = vec![
            ("Compression".to_string(), "yes".to_string()),
            ("ServerAliveInterval".to_string(), "30".to_string()),
        ];
        let model = PickerModel::new(vec![item]);
        let frame = plain(&render(&model, Lang::English, (100, 40)));
        let details: Vec<&String> = frame.iter().filter(|line| line.contains(":")).collect();
        let port_at = details
            .iter()
            .position(|line| line.starts_with("Port:"))
            .expect("port");
        let compression_at = details
            .iter()
            .position(|line| line.starts_with("Compression:"))
            .expect("compression");
        assert!(port_at < compression_at, "{details:?}");
        assert!(
            details
                .iter()
                .any(|line| line.starts_with("ServerAliveInterval:"))
        );
    }

    #[test]
    fn letters_navigate_only_outside_search_mode() {
        let mut model = PickerModel::new(items());
        model.on_key(Key::Char('j'));
        assert_eq!(model.selected_index(), 1);
        assert_eq!(model.query(), "");
        model.on_key(Key::ToggleSearch);
        model.on_key(Key::Char('j'));
        assert_eq!(model.query(), "j");
    }

    #[test]
    fn the_chinese_frame_is_translated() {
        let model = PickerModel::new(items());
        let frame = plain(&render(&model, Lang::Chinese, (100, 30)));
        assert!(frame[0].contains("导航"), "{frame:?}");
        assert!(frame.join("\n").contains("服务器详情"));
        assert!(frame.join("\n").contains("别名:"));
    }

    #[test]
    fn a_narrow_terminal_truncates_the_rows() {
        let frame = render(&PickerModel::new(items()), Lang::English, (20, 30));
        for line in frame.iter().filter(|line| line.contains('(')) {
            let visible = plain(std::slice::from_ref(line))[0].chars().count();
            assert!(visible <= 20, "{:?} is {visible} wide", visible);
        }
    }
}
