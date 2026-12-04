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

use std::collections::HashMap;
use std::io::{IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{self, disable_raw_mode, enable_raw_mode};

use crate::i18n::{Action, Field, Lang};

/// Rows per page (Go `PromptPageSize`).
/// Go's default page size; `PromptPageSize` overrides it.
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
    /// Several hosts were marked (`Space`/`x`), Go's multi-select.
    Hosts(Vec<String>),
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
    /// `Space` / `x`: mark or unmark this host (needs a terminal manager).
    ToggleSelect,
    /// `Ctrl+Space`: mark everything on screen.
    SelectAll,
    /// `o`: swap marked and unmarked on screen.
    SelectOpposite,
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
            KeyCode::Char(' ') => Key::ToggleSelect,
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
        'x' | 'X' => Key::ToggleSelect,
        'o' | 'O' => Key::SelectOpposite,
        // Browsers send Ctrl+Space as NUL; Go binds it to "select all".
        '\0' => Key::SelectAll,
        _ => return None,
    })
}

/// Filter, selection and panel state — no terminal involved, so it is testable.
#[derive(Debug, Default)]
pub struct PickerModel {
    items: Vec<Item>,
    /// Go: marking hosts is only offered when a terminal manager can open them.
    multi_select: bool,
    /// Indices into `items` that match the query.
    matches: Vec<usize>,
    selected: usize,
    query: String,
    searching: bool,
    help: bool,
    /// Rows per page (`PromptPageSize`, 10 by default).
    page_size: usize,
}

impl PickerModel {
    pub fn new(items: Vec<Item>, page_size: usize) -> Self {
        let mut model = Self {
            items,
            page_size: page_size.max(1),
            ..Self::default()
        };
        model.refilter();
        model
    }

    /// Turns on Go's multi-select (`Space`/`x`/`o`), which only makes sense when
    /// a terminal manager can open the marked hosts.
    pub fn with_multi_select(mut self, multi_select: bool) -> Self {
        self.multi_select = multi_select;
        self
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
        let size = self.page_size.max(1);
        let start = (self.selected / size) * size;
        let end = (start + size).min(self.matches.len());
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
            Key::Confirm => Some(if self.multi_select {
                let marked = self.marked_hosts();
                match marked.len() {
                    0 => self.selected_host().map_or(Choice::Cancelled, Choice::Host),
                    1 => Choice::Host(marked[0].clone()),
                    _ => Choice::Hosts(marked),
                }
            } else {
                match self.selected_host() {
                    Some(host) => Choice::Host(host),
                    None => Choice::Cancelled,
                }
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
            Key::PageUp => self.select(self.selected.saturating_sub(self.page_size)),
            Key::PageDown => {
                self.select((self.selected + self.page_size).min(len.saturating_sub(1)))
            }
            Key::Home => self.select(0),
            Key::End => self.select(len.saturating_sub(1)),
            Key::EraseKeys => {
                self.query.clear();
                self.refilter();
            }
            Key::ToggleSelect => {
                if let Some(&index) = self.matches.get(self.selected) {
                    self.items[index].selected = !self.items[index].selected;
                }
            }
            Key::SelectAll => self.mark_visible(true),
            Key::SelectOpposite => {
                for &index in &self.matches.clone() {
                    self.items[index].selected = !self.items[index].selected;
                }
            }
            _ => {}
        }
        None
    }

    /// Marks or unmarks every host currently listed.
    fn mark_visible(&mut self, selected: bool) {
        for &index in &self.matches {
            self.items[index].selected = selected;
        }
    }

    /// The marked hosts, in list order; empty when nothing was marked.
    pub fn marked_hosts(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.alias.clone())
            .collect()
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

/// Go `PromptThemeLayout`: how the host list looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    /// Default: one line per host, host in parentheses when it differs.
    #[default]
    Tiny,
    /// One line per host with alias, host and labels in columns, then a gap.
    Simple,
    /// Go's `table` theme: a bordered table with a header row.
    Table,
}

impl Layout {
    pub fn parse(value: Option<&str>) -> Self {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "simple" => Self::Simple,
            "table" => Self::Table,
            _ => Self::Tiny,
        }
    }
}

/// The picker's look. Go reads these from `~/.tssh.conf`
/// (`PromptPageSize`, `PromptCursorIcon`, `PromptSelectedIcon`,
/// `PromptDetailItems`, `PromptThemeColors`) with the `tiny` theme's defaults.
#[derive(Debug, Clone)]
pub struct PickerStyle {
    pub page_size: usize,
    /// `PromptThemeLayout`.
    pub layout: Layout,
    pub cursor_icon: String,
    pub selected_icon: String,
    /// Which fields the details panel shows, in this order.
    pub detail_items: Vec<Field>,
    /// `PromptSearchPointer = pipe`: a blinking pipe instead of the icon.
    pub search_pointer: Option<String>,
    /// Go multi-select is only offered when a terminal manager exists.
    pub multi_select: bool,
    /// `PromptDefaultMode = search`: start in search mode.
    pub default_mode_search: bool,
    /// A keyword the picker opens with (Go `predictDestination`).
    pub initial_query: Option<String>,
    /// Go colour keys mapped to what was configured, e.g.
    /// `active_alias -> "cyan|bold"`.
    colors: HashMap<String, String>,
}

impl Default for PickerStyle {
    fn default() -> Self {
        Self {
            page_size: 10,
            layout: Layout::Tiny,
            cursor_icon: "🧨".to_string(),
            selected_icon: "✔".to_string(),
            detail_items: Field::ALL.to_vec(),
            search_pointer: None,
            multi_select: false,
            default_mode_search: false,
            initial_query: None,
            colors: HashMap::new(),
        }
    }
}

impl PickerStyle {
    /// Applies `~/.tssh.conf` on top of Go's `tiny` defaults.
    pub fn from_user_config(config: &crate::userconf::UserConfig) -> Self {
        let mut style = Self {
            page_size: config.page_size(),
            layout: Layout::parse(config.prompt_theme_layout.as_deref()),
            ..Self::default()
        };
        if let Some(icon) = &config.prompt_cursor_icon {
            style.cursor_icon = icon.clone();
        }
        if let Some(icon) = &config.prompt_selected_icon {
            style.selected_icon = icon.clone();
        }
        if let Some(items) = &config.prompt_detail_items {
            let fields: Vec<Field> = items
                .iter()
                .filter_map(|name| Field::from_name(name))
                .collect();
            if !fields.is_empty() {
                style.detail_items = fields;
            }
        }
        style.default_mode_search = config
            .prompt_default_mode
            .as_deref()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("search"));
        style.search_pointer = config
            .prompt_search_pointer
            .as_deref()
            .filter(|value| value.trim().eq_ignore_ascii_case("pipe"))
            .map(|_| "[5m|[0m".to_string());
        style.colors = config.prompt_theme_colors.clone();
        style
    }

    /// The escape sequence for a Go theme colour key, with the `tiny` defaults.
    fn color(&self, key: &str) -> String {
        let default = default_color(key);
        match self.colors.get(key) {
            Some(value) => ansi_from_go_color(value).unwrap_or(default),
            None => default,
        }
    }
}

/// Go's `tiny` theme defaults, as escape sequences.
fn default_color(key: &str) -> String {
    match key {
        "help_tips" | "shortcuts" | "details_name" => "\x1b[2m".to_string(), // faint
        "label_icon" | "inactive_group" => "\x1b[34m".to_string(),           // blue
        "cursor_icon" | "active_selected" | "inactive_selected" => {
            "\x1b[32m\x1b[1m".to_string() // green|bold
        }
        "active_alias" => "\x1b[36m\x1b[1m".to_string(), // cyan|bold
        "inactive_alias" => "\x1b[36m".to_string(),      // cyan
        "active_host" => "\x1b[35m\x1b[1m".to_string(),  // magenta|bold
        "inactive_host" => "\x1b[35m".to_string(),       // magenta
        "active_group" => "\x1b[34m\x1b[1m".to_string(), // blue|bold
        _ => String::new(),
    }
}

/// `red`, `cyan|bold`, `faint`, `#rrggbb`, `123` — the spellings Go's theme
/// accepts.
fn ansi_from_go_color(value: &str) -> Option<String> {
    let mut out = String::new();
    for part in value.split('|') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "bold" => out.push_str("\x1b[1m"),
            "faint" | "dim" => out.push_str("\x1b[2m"),
            "italic" => out.push_str("\x1b[3m"),
            "underline" => out.push_str("\x1b[4m"),
            "reverse" => out.push_str("\x1b[7m"),
            name => {
                if let Some(code) = named_color(name) {
                    out.push_str(&format!("\x1b[{code}m"));
                } else if let Some(hex) = part.strip_prefix('#') {
                    let (r, g, b) = parse_hex(hex)?;
                    out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
                } else if let Ok(index) = part.parse::<u8>() {
                    out.push_str(&format!("\x1b[38;5;{index}m"));
                } else {
                    return None;
                }
            }
        }
    }
    Some(out)
}

fn named_color(name: &str) -> Option<u8> {
    Some(match name {
        "black" => 30,
        "red" => 31,
        "green" => 32,
        "yellow" => 33,
        "blue" => 34,
        "magenta" | "purple" => 35,
        "cyan" => 36,
        "white" => 37,
        "default" => 39,
        _ => return None,
    })
}

fn parse_hex(hex: &str) -> Option<(u8, u8, u8)> {
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Marks the search field on the tips line.
pub const SEARCH_ICON: &str = "🔍";

/// Renders one frame. Kept free of terminal calls so it can be tested.
pub fn render(
    model: &PickerModel,
    lang: Lang,
    size: (u16, u16),
    style: &PickerStyle,
) -> Vec<String> {
    let width = usize::from(size.0).max(20);
    let reset = "\x1b[0m";
    let faint = style.color("help_tips");
    let mut lines = Vec::new();
    // Column widths are shared by the `simple` and `table` layouts.
    let columns = ColumnWidths::measure(model.page_rows(), model);

    if model.help() {
        let tint = style.color("shortcuts");
        lines.push(format!("{tint}{}{reset}", lang.shortcuts_title()));
        for line in shortcut_lines(model.searching(), lang) {
            lines.push(format!("{tint}{line}{reset}"));
        }
        return lines;
    }

    // The tips line doubles as the search line: while searching it is only the
    // search field, otherwise it carries the key hints.
    if model.searching() {
        lines.push(format!(
            "{}{} {}▏{reset}",
            style.color("label_icon"),
            style.search_pointer.as_deref().unwrap_or(SEARCH_ICON),
            model.query(),
        ));
    } else {
        lines.push(format!("{faint}{}{reset}", lang.help_tips()));
    }

    if style.layout == Layout::Table {
        lines.push(render_table_header(&columns, style));
    }

    for &index in model.page_rows() {
        let item = model.item(index);
        let is_selected = model.is_selected(index);
        match style.layout {
            Layout::Tiny => lines.push(render_row(item, is_selected, width, style)),
            Layout::Simple => {
                lines.push(render_simple_row(item, is_selected, &columns, style));
                // Go's `simple` template ends each item with an empty line.
                lines.push(String::new());
            }
            Layout::Table => lines.push(render_table_row(item, is_selected, &columns, style)),
        }
    }
    if model.page_rows().is_empty() {
        lines.push(format!("{faint}{}{reset}", lang.no_match()));
    }

    if let Some(item) = model.selected_item() {
        lines.push(format!(
            "{}{} {} {}{reset}",
            style.color("details_title"),
            "---------",
            lang.details_title(),
            "----------"
        ));
        // The configured detail items first, then whatever else this host sets
        // in its ssh_config (already sorted by the caller).
        let mut fields: Vec<(String, String)> = style
            .detail_items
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
        let name_style = style.color("details_name");
        let value_style = style.color("details_value");
        for (name, value) in fields {
            let pad = column.saturating_sub(width_of(&name));
            let value = truncate(&value, width.saturating_sub(column));
            lines.push(format!(
                "{name_style}{name}{}{reset}{value_style}{value}{reset}",
                " ".repeat(pad)
            ));
        }
    }

    // Never draw more lines than the terminal has.
    lines.truncate(usize::from(size.1).max(1));
    lines
}

fn render_row(item: &Item, is_selected: bool, width: usize, style: &PickerStyle) -> String {
    let reset = "\x1b[0m";
    let icon = if is_selected {
        format!(
            "{} {} {reset}",
            style.color("cursor_icon"),
            style.cursor_icon
        )
    } else {
        // Two cells for the icon plus one, so aliases line up.
        "   ".to_string()
    };
    let tick = if item.selected {
        format!(
            "{}{} {reset}",
            style.color(if is_selected {
                "active_selected"
            } else {
                "inactive_selected"
            }),
            style.selected_icon
        )
    } else {
        "  ".to_string()
    };
    let (alias_key, host_key, group_key) = if is_selected {
        ("active_alias", "active_host", "active_group")
    } else {
        ("inactive_alias", "inactive_host", "inactive_group")
    };
    let mut line = format!(
        "{icon}{tick}{}{}{}",
        style.color(alias_key),
        item.alias,
        reset
    );
    if let Some(host) = item.host_suffix() {
        line.push_str(&format!("{} ({host}){reset}", style.color(host_key)));
    }
    if !item.group_labels.is_empty() {
        line.push_str(&format!(
            "  {}{}{reset}",
            style.color(group_key),
            item.group_labels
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
        // Go draws the picker on **stderr** (`Stdout: &bellFilter{os.Stderr}`),
        // so a redirected stdout stays clean.
        let mut out = std::io::stderr();
        out.write_all(frame_output(self.drawn, lines).as_bytes())?;
        out.flush()?;
        self.drawn = lines.len();
        self.dirty = false;
        Ok(())
    }

    fn erase(&mut self) {
        let mut out = std::io::stderr();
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
/// `PromptDefaultMode = search`, or a keyword the picker was opened with.
fn enter_search_mode(model: &mut PickerModel, style: &PickerStyle) {
    if let Some(query) = style.initial_query.clone().filter(|q| !q.is_empty()) {
        model.on_key(Key::ToggleSearch);
        for ch in query.chars() {
            model.on_key(Key::Char(ch));
        }
    } else if style.default_mode_search {
        model.on_key(Key::ToggleSearch);
    }
}

pub fn pick(items: Vec<Item>, style: PickerStyle) -> anyhow::Result<Choice> {
    if items.is_empty() {
        return Ok(Choice::Cancelled);
    }
    let lang = Lang::current();

    // `TSSH_PICKER_DUMP=1` renders one frame and exits: no terminal needed, so
    // the layout can be checked (and diffed) without a real one. Its value is
    // how many rows to move down first, e.g. `TSSH_PICKER_DUMP=3`;
    // `TSSH_PICKER_SEARCH=rock` also enters search mode with that query.
    if let Some(value) = std::env::var_os("TSSH_PICKER_DUMP") {
        let mut model =
            PickerModel::new(items, style.page_size).with_multi_select(style.multi_select);
        let downs: usize = value.to_string_lossy().parse().unwrap_or(0);
        for _ in 0..downs {
            model.on_key(Key::Down);
        }
        if let Ok(query) = std::env::var("TSSH_PICKER_SEARCH") {
            model.on_key(Key::ToggleSearch);
            for ch in query.chars() {
                model.on_key(Key::Char(ch));
            }
        } else {
            enter_search_mode(&mut model, &style);
        }
        let size = terminal::size().unwrap_or((100, 30));
        for line in render(&model, lang, size, &style) {
            println!("{line}");
        }
        return Ok(Choice::Cancelled);
    }

    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!("cannot show the host list: no terminal");
    }

    let mut model = PickerModel::new(items, style.page_size).with_multi_select(style.multi_select);
    // `PromptDefaultMode = search` / a predicted keyword opens in search mode.
    enter_search_mode(&mut model, &style);
    enable_raw_mode()?;
    // The picker reads console *events* (crossterm), not VT bytes, so the VT
    // input bit must be off. Setting it explicitly also undoes the bit a killed
    // session may have left behind — otherwise Enter arrives as a character
    // instead of a key and the list never confirms.
    crate::console::set_vt_input(false);
    let outcome = event_loop(&mut model, lang, &style);
    disable_raw_mode()?;

    // Go `prompt.go`: the chosen aliases go to **stderr**, in green, each with
    // the selected icon and a CRLF — so `tssh > file` captures only the session,
    // and the line starts at column 0 on a console without auto return.
    let mut stderr = std::io::stderr();
    match &outcome {
        Ok(Choice::Host(host)) => write_selection(&mut stderr, &style, std::slice::from_ref(host))?,
        Ok(Choice::Hosts(hosts)) => write_selection(&mut stderr, &style, hosts)?,
        _ => {}
    }
    stderr.flush()?;
    outcome
}

/// `✔ web01` in Go's green, one line per chosen host.
fn write_selection(
    out: &mut impl Write,
    style: &PickerStyle,
    hosts: &[String],
) -> std::io::Result<()> {
    let reset = "\x1b[0m";
    let tint = style.color("active_selected");
    for host in hosts {
        write!(out, "{tint}{} {host}{reset}\r\n", style.selected_icon)?;
    }
    Ok(())
}

fn event_loop(model: &mut PickerModel, lang: Lang, style: &PickerStyle) -> anyhow::Result<Choice> {
    let mut screen = Screen {
        dirty: true,
        ..Screen::default()
    };
    loop {
        if screen.dirty {
            let size = terminal::size().unwrap_or((80, 24));
            let lines = render(model, lang, size, style);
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

    fn style() -> PickerStyle {
        PickerStyle::default()
    }

    fn model() -> PickerModel {
        PickerModel::new(items(), PAGE_SIZE)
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
        let model = model();
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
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
        let mut model = model();
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
        assert!(
            !frame[0].contains(SEARCH_ICON),
            "not searching, so no icon: {:?}",
            frame[0]
        );
        model.on_key(Key::ToggleSearch);
        for ch in "rock".chars() {
            model.on_key(Key::Char(ch));
        }
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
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
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
        assert!(!frame[0].contains(SEARCH_ICON), "{:?}", frame[0]);
        assert!(frame[0].contains("toggles"), "{:?}", frame[0]);
        assert!(frame[1].contains("office"), "{:?}", frame[1]);
    }

    #[test]
    fn the_details_show_the_selected_host_options() {
        let mut model = model();
        model.on_key(Key::Down);
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
        let details = frame.join("\n");
        assert!(details.contains("ProxyCommand:"), "{details}");
        assert!(details.contains("ncat.exe"), "{details}");
        assert!(details.contains("443"), "{details}");
        assert!(details.contains("ssh.github.com"), "{details}");
    }

    #[test]
    fn the_selected_row_carries_the_cursor_icon_and_the_others_do_not() {
        let model = model();
        let frame = render(&model, Lang::English, (100, 30), &style());
        assert!(
            frame[1].contains(style().cursor_icon.as_str()),
            "first row is selected"
        );
        assert!(!frame[2].contains(style().cursor_icon.as_str()));
    }

    #[test]
    fn moving_down_moves_the_icon_and_the_details() {
        let mut model = model();
        model.on_key(Key::Down);
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
        assert!(frame[2].contains("github.com"));
        let details = frame.join("\n");
        assert!(details.contains("ssh.github.com"), "{details}");
        assert!(details.contains("443"), "{details}");
        assert!(details.contains("git"), "{details}");
        assert!(details.contains("ncat.exe"), "{details}");
    }

    #[test]
    fn searching_filters_and_escape_leaves_search() {
        let mut model = model();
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
        let mut model = model();
        model.on_key(Key::ToggleHelp);
        let frame = plain(&render(&model, Lang::English, (100, 30), &style()));
        assert!(frame[0].contains("Shortcuts:"));
        assert!(frame.iter().any(|line| line.contains("Move Next")));
        assert!(frame.iter().any(|line| line.contains("Tgl  Help")));
    }

    #[test]
    fn pages_hold_ten_rows() {
        let items: Vec<Item> = (0..25).map(|i| Item::new(format!("host{i}"))).collect();
        let mut model = PickerModel::new(items, PAGE_SIZE);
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
        let mut picker = model();
        picker.on_key(Key::Down);
        assert_eq!(
            picker.on_key(Key::Confirm),
            Some(Choice::Host("github.com".into()))
        );
        let mut picker = model();
        assert_eq!(picker.on_key(Key::Quit), Some(Choice::Cancelled));
    }

    /// Esc quits, but leaves search mode first (one key, one meaning).
    #[test]
    fn escape_leaves_search_then_quits() {
        let mut model = model();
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
        let model = PickerModel::new(vec![item], PAGE_SIZE);
        let frame = plain(&render(&model, Lang::English, (100, 40), &style()));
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
        let mut model = model();
        model.on_key(Key::Char('j'));
        assert_eq!(model.selected_index(), 1);
        assert_eq!(model.query(), "");
        model.on_key(Key::ToggleSearch);
        model.on_key(Key::Char('j'));
        assert_eq!(model.query(), "j");
    }

    #[test]
    fn the_chinese_frame_is_translated() {
        let model = model();
        let frame = plain(&render(&model, Lang::Chinese, (100, 30), &style()));
        assert!(frame[0].contains("导航"), "{frame:?}");
        assert!(frame.join("\n").contains("服务器详情"));
        assert!(frame.join("\n").contains("别名:"));
    }

    #[test]
    fn a_narrow_terminal_truncates_the_rows() {
        let frame = render(&model(), Lang::English, (20, 30), &style());
        for line in frame.iter().filter(|line| line.contains('(')) {
            let visible = plain(std::slice::from_ref(line))[0].chars().count();
            assert!(visible <= 20, "{:?} is {visible} wide", visible);
        }
    }
}

/// Column widths for the `simple` and `table` layouts, measured over the rows
/// currently on screen (Go feeds the same cells through a tabwriter).
struct ColumnWidths {
    alias: usize,
    host: usize,
    labels: usize,
}

impl ColumnWidths {
    fn measure(rows: &[usize], model: &PickerModel) -> Self {
        // Header words are the minimum, so the table layout lines up.
        let mut widths = Self {
            alias: width_of("Alias"),
            host: width_of("Host Name"),
            labels: width_of("Group Labels"),
        };
        for &index in rows {
            let item = model.item(index);
            widths.alias = widths.alias.max(width_of(&item.alias));
            widths.host = widths.host.max(width_of(&item.host));
            widths.labels = widths.labels.max(width_of(&item.group_labels));
        }
        widths
    }
}

fn pad(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(width_of(text));
    format!("{text}{}", " ".repeat(pad))
}

/// Go's `simple` theme: alias, host and labels in columns, one host per line.
fn render_simple_row(
    item: &Item,
    is_selected: bool,
    columns: &ColumnWidths,
    style: &PickerStyle,
) -> String {
    let reset = "\x1b[0m";
    let (icon, tick) = selection_marks(item, is_selected, style);
    let (alias_key, host_key, group_key) = row_color_keys(is_selected);
    format!(
        "{icon}{tick}{}{}{reset}  {}{}{reset}  {}{}{reset}",
        style.color(alias_key),
        pad(&item.alias, columns.alias),
        style.color(host_key),
        pad(&item.host, columns.host),
        style.color(group_key),
        item.group_labels,
    )
}

/// Go's `table` theme: the same cells, wrapped in a box with a header row.
fn render_table_row(
    item: &Item,
    is_selected: bool,
    columns: &ColumnWidths,
    style: &PickerStyle,
) -> String {
    let reset = "\x1b[0m";
    let border = style.color(if is_selected {
        "selected_border"
    } else {
        "default_border"
    });
    let (icon, tick) = selection_marks(item, is_selected, style);
    if is_selected {
        // The selected row uses its own four colours, all bold in Go's theme.
        format!(
            "{border}│{reset} {icon}{tick}{}{}{reset} {border}│{reset} {}{}{reset} {border}│{reset} {}{}{reset} {border}│{reset}",
            style.color("selected_alias"),
            pad(&item.alias, columns.alias),
            style.color("selected_host"),
            pad(&item.host, columns.host),
            style.color("selected_group"),
            pad(&item.group_labels, columns.labels),
        )
    } else {
        format!(
            "{border}│{reset} {icon}{tick}{}{}{reset} {border}│{reset} {}{}{reset} {border}│{reset} {}{}{reset} {border}│{reset}",
            style.color("default_alias"),
            pad(&item.alias, columns.alias),
            style.color("default_host"),
            pad(&item.host, columns.host),
            style.color("default_group"),
            pad(&item.group_labels, columns.labels),
        )
    }
}

/// The header row of the `table` layout (Go: `"", "Alias", "Host Name", "Group Labels"`).
fn render_table_header(columns: &ColumnWidths, style: &PickerStyle) -> String {
    let reset = "\x1b[0m";
    let border = style.color("default_border");
    let header = style.color("table_header");
    format!(
        "{border}│{reset} {header}{}{reset} {border}│{reset} {header}{}{reset} {border}│{reset} {header}{}{reset} {border}│{reset} {header}{}{reset} {border}│{reset}",
        pad("", 3),
        pad("Alias", columns.alias),
        pad("Host Name", columns.host),
        pad("Group Labels", columns.labels),
    )
}

fn selection_marks(item: &Item, is_selected: bool, style: &PickerStyle) -> (String, String) {
    let reset = "\x1b[0m";
    let icon = if is_selected {
        format!(
            "{} {} {reset}",
            style.color("cursor_icon"),
            style.cursor_icon
        )
    } else {
        "   ".to_string()
    };
    let tick = if item.selected {
        format!(
            "{}{} {reset}",
            style.color(if is_selected {
                "active_selected"
            } else {
                "inactive_selected"
            }),
            style.selected_icon
        )
    } else {
        "  ".to_string()
    };
    (icon, tick)
}

fn row_color_keys(is_selected: bool) -> (&'static str, &'static str, &'static str) {
    if is_selected {
        ("active_alias", "active_host", "active_group")
    } else {
        ("inactive_alias", "inactive_host", "inactive_group")
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    fn items() -> Vec<Item> {
        let mut first = Item::new("web01");
        first.host = "192.0.2.5".to_string();
        first.group_labels = "prod lab".to_string();
        let mut second = Item::new("db01");
        second.host = "db01.example.com".to_string();
        vec![first, second]
    }

    fn strip(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for next in chars.by_ref() {
                    if next == 'm' {
                        break;
                    }
                }
                continue;
            }
            out.push(ch);
        }
        out
    }

    /// `PromptThemeLayout` picks the renderer; `simple` puts alias, host and
    /// labels in columns and leaves a blank line after each host.
    #[test]
    fn the_simple_layout_lines_up_its_columns() {
        let style = PickerStyle {
            layout: Layout::Simple,
            ..PickerStyle::default()
        };
        let model = PickerModel::new(items(), 10);
        let frame: Vec<String> = render(&model, Lang::English, (100, 30), &style)
            .iter()
            .map(|line| strip(line))
            .collect();
        // Tips line, then the first host, then its blank spacer line.
        assert!(frame[1].contains("web01"), "{:?}", frame[1]);
        assert!(frame[1].contains("192.0.2.5"), "{:?}", frame[1]);
        assert!(frame[1].contains("prod lab"), "{:?}", frame[1]);
        assert_eq!(frame[2], "");
        assert!(frame[3].contains("db01"), "{:?}", frame[3]);
        assert!(frame[3].contains("db01.example.com"), "{:?}", frame[3]);
    }

    /// The table layout adds Go's header row above the hosts.
    #[test]
    fn the_table_layout_has_a_header_and_borders() {
        let style = PickerStyle {
            layout: Layout::Table,
            ..PickerStyle::default()
        };
        let model = PickerModel::new(items(), 10);
        let frame: Vec<String> = render(&model, Lang::English, (100, 30), &style)
            .iter()
            .map(|line| strip(line))
            .collect();
        let header = &frame[1];
        assert!(header.contains("Alias"), "{header}");
        assert!(header.contains("Host Name"), "{header}");
        assert!(header.contains("Group Labels"), "{header}");
        assert!(header.contains('│'), "{header}");
        // Host rows keep the same borders and show the host even when it differs.
        assert!(frame[2].contains("192.0.2.5"), "{:?}", frame[2]);
        assert!(frame[3].contains("db01.example.com"), "{:?}", frame[3]);
    }

    #[test]
    fn the_layout_name_is_parsed_like_go() {
        assert_eq!(Layout::parse(None), Layout::Tiny);
        assert_eq!(Layout::parse(Some("TINY")), Layout::Tiny);
        assert_eq!(Layout::parse(Some("simple")), Layout::Simple);
        assert_eq!(Layout::parse(Some("Table")), Layout::Table);
        assert_eq!(Layout::parse(Some("nonsense")), Layout::Tiny);
    }
}

#[cfg(test)]
mod multi_select_tests {
    use super::*;

    fn model() -> PickerModel {
        let mut items = Vec::new();
        for alias in ["web01", "web02", "db01"] {
            items.push(Item::new(alias));
        }
        PickerModel::new(items, 10).with_multi_select(true)
    }

    /// `Space`/`x` marks the highlighted host; `Enter` then returns all marks.
    #[test]
    fn marking_hosts_returns_them_on_confirm() {
        let mut model = model();
        assert_eq!(model.marked_hosts(), Vec::<String>::new());
        model.on_key(Key::ToggleSelect);
        assert_eq!(model.marked_hosts(), vec!["web01".to_string()]);
        model.on_key(Key::Down);
        model.on_key(Key::Char('x'));
        assert_eq!(
            model.marked_hosts(),
            vec!["web01".to_string(), "web02".to_string()]
        );
        assert_eq!(
            model.on_key(Key::Confirm),
            Some(Choice::Hosts(vec!["web01".into(), "web02".into()]))
        );
    }

    /// One mark behaves like a plain pick, like Go's `len(hosts) < 2` check.
    #[test]
    fn a_single_mark_confirms_one_host() {
        let mut model = model();
        model.on_key(Key::ToggleSelect);
        assert_eq!(
            model.on_key(Key::Confirm),
            Some(Choice::Host("web01".to_string()))
        );
        // Unmarking falls back to the highlighted row.
        model.on_key(Key::ToggleSelect);
        assert_eq!(
            model.on_key(Key::Confirm),
            Some(Choice::Host("web01".to_string()))
        );
    }

    #[test]
    fn select_all_and_opposite_work_on_the_visible_rows() {
        let mut model = model();
        model.on_key(Key::ToggleSearch);
        for ch in "web".chars() {
            model.on_key(Key::Char(ch));
        }
        model.on_key(Key::SelectAll);
        assert_eq!(
            model.marked_hosts(),
            vec!["web01".to_string(), "web02".to_string()]
        );
        model.on_key(Key::SelectOpposite);
        assert_eq!(model.marked_hosts(), Vec::<String>::new());
        model.on_key(Key::SelectOpposite);
        assert_eq!(model.marked_hosts().len(), 2);
    }

    /// Without a terminal manager Go never offers marking, so Enter ignores it.
    #[test]
    fn marking_is_disabled_without_a_terminal_manager() {
        let mut items = Vec::new();
        for alias in ["web01", "web02"] {
            items.push(Item::new(alias));
        }
        let mut model = PickerModel::new(items, 10);
        model.on_key(Key::ToggleSelect);
        assert_eq!(
            model.on_key(Key::Confirm),
            Some(Choice::Host("web01".to_string()))
        );
    }
}
