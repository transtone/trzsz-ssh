//! `~/.tssh.conf` — the global settings file (Go `config.go:loadTsshConfig`).
//!
//! Two paths are read in order, first non-empty value wins per key:
//!
//! 1. `$XDG_CONFIG_HOME/tssh/tssh.conf` (default `~/.config/tssh/tssh.conf`),
//! 2. `~/.tssh.conf`.
//!
//! Lines are `Key = Value`. Go cuts everything after `#`, splits on the first
//! `=` and lowercases the key; a missing `=` or an empty value is skipped.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// The parsed file. `None` means the key was not set, which is how Go tells
/// "unset" from an explicit default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserConfig {
    pub language: Option<String>,
    /// `~/.ssh/config` unless `ConfigPath` says otherwise; `none` disables it.
    pub config_path: Option<String>,
    /// Extra ssh_config-format file for secrets, `~/.ssh/password` by default.
    pub ex_config_path: Option<String>,
    pub use_openssh_config: Option<bool>,
    pub fuzzy_host_selection: Option<bool>,
    pub allowed_auto_upload_dirs: Option<String>,
    pub default_upload_path: Option<String>,
    pub default_download_path: Option<String>,
    pub drag_file_upload_command: Option<String>,
    pub progress_color_pair: Option<String>,
    pub zmodem_auto_rename: Option<String>,
    pub prompt_theme_layout: Option<String>,
    pub prompt_theme_colors: HashMap<String, String>,
    pub prompt_page_size: Option<usize>,
    pub prompt_default_mode: Option<String>,
    pub prompt_detail_items: Option<Vec<String>>,
    pub prompt_cursor_icon: Option<String>,
    pub prompt_selected_icon: Option<String>,
    pub prompt_search_pointer: Option<String>,
    pub set_terminal_title: Option<String>,
    pub custom_dns_server: Option<String>,
}

impl UserConfig {
    /// Reads both candidate paths; a missing file is not an error, like Go.
    pub fn load() -> Self {
        let mut config = Self::default();
        for path in paths() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                config.apply(&text);
            }
        }
        config
    }

    /// Applies one file's contents on top of what is already set.
    pub fn apply(&mut self, text: &str) {
        for (name, value) in parse_lines(text) {
            self.set(&name, &value);
        }
    }

    fn set(&mut self, name: &str, value: &str) {
        // Go's pattern: `case name == "x" && field == ""` — first value wins.
        let once = |slot: &mut Option<String>| {
            if slot.is_none() {
                *slot = Some(value.to_string());
                true
            } else {
                false
            }
        };
        match name {
            "language" => {
                once(&mut self.language);
            }
            "configpath" => {
                if once(&mut self.config_path) {
                    self.config_path = Some(expand_home_str(value));
                }
            }
            "exconfigpath" => {
                if once(&mut self.ex_config_path) {
                    self.ex_config_path = Some(expand_home_str(value));
                }
            }
            "useopensshconfig" => {
                if self.use_openssh_config.is_none() {
                    self.use_openssh_config = Some(parse_bool(value, false));
                }
            }
            "fuzzyhostselection" => {
                if self.fuzzy_host_selection.is_none() {
                    self.fuzzy_host_selection = Some(parse_bool(value, true));
                }
            }
            "allowedautouploaddirs" => {
                once(&mut self.allowed_auto_upload_dirs);
            }
            "defaultuploadpath" => {
                if once(&mut self.default_upload_path) {
                    self.default_upload_path = Some(expand_home_str(value));
                }
            }
            "defaultdownloadpath" => {
                if once(&mut self.default_download_path) {
                    self.default_download_path = Some(expand_home_str(value));
                }
            }
            "dragfileuploadcommand" => {
                once(&mut self.drag_file_upload_command);
            }
            "progresscolorpair" => {
                once(&mut self.progress_color_pair);
            }
            "zmodemautorename" => {
                once(&mut self.zmodem_auto_rename);
            }
            "promptthemelayout" => {
                once(&mut self.prompt_theme_layout);
            }
            "promptthemecolors" => {
                if self.prompt_theme_colors.is_empty()
                    && let Ok(colors) = serde_json::from_str::<HashMap<String, String>>(value)
                {
                    self.prompt_theme_colors = colors;
                }
            }
            "promptpagesize" => {
                if self.prompt_page_size.is_none()
                    && let Ok(size) = value.parse::<usize>()
                {
                    // Go stores it in a uint8.
                    self.prompt_page_size = Some(size.min(u8::MAX as usize));
                }
            }
            "promptdefaultmode" => {
                once(&mut self.prompt_default_mode);
            }
            "promptdetailitems" => {
                if self.prompt_detail_items.is_none() {
                    let items: Vec<String> = value.split_whitespace().map(str::to_string).collect();
                    if !items.is_empty() {
                        self.prompt_detail_items = Some(items);
                    }
                }
            }
            "promptcursoricon" => {
                once(&mut self.prompt_cursor_icon);
            }
            "promptselectedicon" => {
                once(&mut self.prompt_selected_icon);
            }
            "promptsearchpointer" => {
                once(&mut self.prompt_search_pointer);
            }
            "setterminaltitle" => {
                once(&mut self.set_terminal_title);
            }
            "customdnsserver" => {
                once(&mut self.custom_dns_server);
            }
            _ => {}
        }
    }

    /// `ConfigPath = none` disables the ssh config, like Go.
    pub fn ssh_config_path(&self) -> Option<PathBuf> {
        match self.config_path.as_deref() {
            Some(value) if value.eq_ignore_ascii_case("none") => None,
            Some(value) => Some(PathBuf::from(value)),
            None => None,
        }
    }

    /// True for an explicit `ConfigPath = none`: no ssh config at all.
    pub fn disables_ssh_config(&self) -> bool {
        self.config_path
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case("none"))
    }

    /// `ExConfigPath`, defaulting to `~/.ssh/password`.
    pub fn ex_config_path(&self) -> Option<PathBuf> {
        match self.ex_config_path.as_deref() {
            Some(value) => Some(PathBuf::from(value)),
            None => dirs::home_dir().map(|home| home.join(".ssh").join("password")),
        }
    }

    /// The page size for the picker (`PromptPageSize`, Go defaults to 10).
    pub fn page_size(&self) -> usize {
        self.prompt_page_size.unwrap_or(10).max(1)
    }
}

/// The two candidate paths, in Go's order.
pub fn paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")));
    if let Some(xdg) = xdg {
        let path = xdg.join("tssh").join("tssh.conf");
        if path.is_file() {
            paths.push(path);
        }
    }
    if let Some(home) = dirs::home_dir() {
        let path = home.join(".tssh.conf");
        if path.is_file() {
            paths.push(path);
        }
    }
    paths
}

/// The `Key = Value` pairs of one file, comments and blanks dropped.
fn parse_lines(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for line in text.lines() {
        // Go drops everything after the first `#`, values included.
        let line = match line.find('#') {
            Some(at) => &line[..at],
            None => line,
        };
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        pairs.push((name, value.to_string()));
    }
    pairs
}

/// `1`/`true`/`yes`/`on`, `0`/`false`/`no`/`off`, otherwise the default.
fn parse_bool(value: &str, default: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

fn expand_home_str(value: &str) -> String {
    if let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    value.to_string()
}

/// The process-wide settings, read once.
pub fn global() -> &'static UserConfig {
    static CONFIG: OnceLock<UserConfig> = OnceLock::new();
    CONFIG.get_or_init(UserConfig::load)
}

/// For tests: read a specific file instead of the user's.
#[cfg(test)]
pub fn set_for_test(config: UserConfig) {
    let _ = CONFIG_OVERRIDE.set(config);
}

#[cfg(test)]
static CONFIG_OVERRIDE: OnceLock<UserConfig> = OnceLock::new();

#[cfg(test)]
pub fn test_config() -> Option<&'static UserConfig> {
    CONFIG_OVERRIDE.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_case_insensitive_and_values_trimmed() {
        let text = "  Language =  Chinese  \nPromptPageSize=5\n";
        let mut config = UserConfig::default();
        config.apply(text);
        assert_eq!(config.language.as_deref(), Some("Chinese"));
        assert_eq!(config.prompt_page_size, Some(5));
    }

    #[test]
    fn comments_and_blank_values_are_dropped() {
        let text = "# Language = Chinese\nLanguage = English # trailing\nEmpty =\nNoEquals\n";
        let mut config = UserConfig::default();
        config.apply(text);
        assert_eq!(config.language.as_deref(), Some("English"));
    }

    #[test]
    fn the_first_value_wins() {
        let mut config = UserConfig::default();
        config.apply("Language = English\n");
        config.apply("Language = Chinese\n");
        assert_eq!(config.language.as_deref(), Some("English"));
    }

    #[test]
    fn booleans_accept_go_spellings() {
        for value in ["1", "true", "YES", "on"] {
            assert!(parse_bool(value, false), "{value}");
        }
        for value in ["0", "false", "no", "off"] {
            assert!(!parse_bool(value, true), "{value}");
        }
        assert!(parse_bool("nonsense", true));
        assert!(!parse_bool("nonsense", false));
    }

    #[test]
    fn theme_colors_are_json() {
        let mut config = UserConfig::default();
        config.apply(r#"PromptThemeColors = {"active_alias": "red"}"#);
        assert_eq!(
            config
                .prompt_theme_colors
                .get("active_alias")
                .map(String::as_str),
            Some("red")
        );
        // Broken JSON keeps the map empty, like Go warns and moves on.
        let mut config = UserConfig::default();
        config.apply("PromptThemeColors = {oops}");
        assert!(config.prompt_theme_colors.is_empty());
    }

    #[test]
    fn detail_items_are_whitespace_separated() {
        let mut config = UserConfig::default();
        config.apply("PromptDetailItems = Alias Host Port\n");
        assert_eq!(
            config.prompt_detail_items,
            Some(vec!["Alias".into(), "Host".into(), "Port".into()])
        );
    }

    #[test]
    fn the_page_size_fits_a_byte_like_go() {
        let mut config = UserConfig::default();
        config.apply("PromptPageSize = 300\n");
        assert_eq!(config.prompt_page_size, Some(255));
        assert_eq!(UserConfig::default().page_size(), 10);
    }

    #[test]
    fn config_path_none_disables_the_ssh_config() {
        let mut config = UserConfig::default();
        config.apply("ConfigPath = none\n");
        assert_eq!(config.ssh_config_path(), None);
        let mut config = UserConfig::default();
        config.apply("ConfigPath = /tmp/ssh_config\n");
        assert_eq!(
            config.ssh_config_path(),
            Some(PathBuf::from("/tmp/ssh_config"))
        );
    }

    #[test]
    fn paths_are_expanded() {
        let mut config = UserConfig::default();
        config.apply("DefaultUploadPath = ~/uploads\n");
        let path = config.default_upload_path.expect("path");
        if let Some(home) = dirs::home_dir() {
            assert!(
                path.starts_with(&home.to_string_lossy().into_owned()),
                "{path}"
            );
        }
    }
}
