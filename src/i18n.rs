//! The handful of strings the host picker shows, in English and Chinese.
//!
//! Go keeps these in templates (English only) and has `lang.go` for the other
//! tools; the port keeps one table per language so the picker can be localised
//! too. The language comes from `TSSH_LANG`, then `LC_ALL` / `LANG`; anything
//! that is not Chinese falls back to English.

use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    English,
    Chinese,
}

/// The action names listed by `?` (Go `normalShortcuts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Confirm,
    Quit,
    MovePrev,
    MoveNext,
    PageUp,
    PageDown,
    Home,
    End,
    EraseKeys,
    ToggleSearch,
    ToggleHelp,
}

impl Lang {
    /// Detects the language once: an explicit `TSSH_LANG`, then the POSIX locale
    /// variables, then the operating system's own language.
    pub fn current() -> Lang {
        static LANG: OnceLock<Lang> = OnceLock::new();
        *LANG.get_or_init(|| {
            // `~/.tssh.conf`'s `Language = english|chinese` is the explicit
            // user choice, so it outranks the environment.
            if let Some(value) = crate::userconf::global().language.as_deref()
                && let Some(lang) = Lang::from_name_opt(value)
            {
                return lang;
            }
            if let Some(value) = std::env::var_os("TSSH_LANG") {
                return Lang::from_name(&value.to_string_lossy());
            }
            if let Some(lang) = Lang::from_posix_locale() {
                return lang;
            }
            if let Some(lang) = Lang::from_os() {
                return lang;
            }
            Lang::English
        })
    }

    /// Like [`Lang::from_name`] but `None` for an unknown name, so callers can
    /// fall through to the next source instead of forcing English.
    fn from_name_opt(name: &str) -> Option<Lang> {
        match name.trim().to_lowercase().as_str() {
            "zh" | "cn" | "chinese" | "zh_cn" | "zh-cn" => Some(Lang::Chinese),
            "en" | "english" | "en_us" | "en-us" => Some(Lang::English),
            _ => None,
        }
    }

    /// `LC_ALL` / `LC_MESSAGES` / `LANG`, when one of them names a language.
    fn from_posix_locale() -> Option<Lang> {
        for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(value) = std::env::var(name)
                && let Some(lang) = Lang::from_locale_value(&value)
            {
                return Some(lang);
            }
        }
        None
    }

    /// One `LANG` style value: `zh_CN.UTF-8`, `en_US`, `C`, `POSIX`, `zh-Hans`.
    fn from_locale_value(value: &str) -> Option<Lang> {
        let value = value.trim().to_lowercase();
        // `C`, `POSIX` and empty mean "no opinion".
        if value.is_empty() || value == "c" || value == "posix" {
            return None;
        }
        if value.starts_with("zh") {
            return Some(Lang::Chinese);
        }
        if value.starts_with("en") {
            return Some(Lang::English);
        }
        // Another language entirely: we only speak these two.
        None
    }

    /// The operating system's language, for shells where no POSIX locale is set
    /// (on Windows `LANG` is usually empty, which is why the picker used to
    /// come up in English on a Chinese machine).
    #[cfg(windows)]
    fn from_os() -> Option<Lang> {
        use windows_sys::Win32::Globalization::{
            GetSystemDefaultLCID, GetSystemDefaultUILanguage, GetUserDefaultUILanguage,
        };

        // SAFETY: both are argument-free kernel32 calls.
        let system_locale = unsafe { GetSystemDefaultLCID() };
        let system_ui = unsafe { GetSystemDefaultUILanguage() };
        let user_ui = unsafe { GetUserDefaultUILanguage() };
        // The regional/format setting first ("系统的语言"), then the UI languages.
        for primary in [
            system_locale & 0x3ff,
            u32::from(system_ui) & 0x3ff,
            u32::from(user_ui) & 0x3ff,
        ] {
            match primary {
                0x04 => return Some(Lang::Chinese),
                0x09 => return Some(Lang::English),
                _ => {}
            }
        }
        None
    }

    #[cfg(not(windows))]
    fn from_os() -> Option<Lang> {
        None
    }

    fn from_name(name: &str) -> Lang {
        match name.trim().to_lowercase().as_str() {
            "zh" | "cn" | "chinese" | "zh_cn" | "zh-cn" => Lang::Chinese,
            _ => Lang::English,
        }
    }

    /// `Use ← ↓ ↑ → h j k l to navigate, / toggles search, ? toggles help`
    pub fn help_tips(self) -> &'static str {
        match self {
            Lang::English => {
                "Use ← ↓ ↑ → h j k l to navigate, / toggles search, ? toggles help, Esc to quit"
            }
            Lang::Chinese => "使用 ← ↓ ↑ → h j k l 导航，/ 切换搜索，? 切换帮助，Esc 退出",
        }
    }

    /// The details panel title.
    pub fn details_title(self) -> &'static str {
        match self {
            Lang::English => "SSH Details",
            Lang::Chinese => "服务器详情",
        }
    }

    /// A details field name.
    pub fn field_name(self, field: Field) -> &'static str {
        match (self, field) {
            (Lang::English, Field::Alias) => "Alias",
            (Lang::English, Field::Host) => "Host",
            (Lang::English, Field::Port) => "Port",
            (Lang::English, Field::User) => "User",
            (Lang::English, Field::IdentityFile) => "IdentityFile",
            (Lang::English, Field::ProxyJump) => "ProxyJump",
            (Lang::English, Field::RemoteCommand) => "RemoteCommand",
            (Lang::English, Field::ProxyCommand) => "ProxyCommand",
            (Lang::English, Field::GroupLabels) => "GroupLabels",
            (Lang::Chinese, Field::Alias) => "别名",
            (Lang::Chinese, Field::Host) => "地址",
            (Lang::Chinese, Field::Port) => "端口",
            (Lang::Chinese, Field::User) => "用户名",
            (Lang::Chinese, Field::IdentityFile) => "私钥文件",
            (Lang::Chinese, Field::ProxyJump) => "跳板机",
            (Lang::Chinese, Field::RemoteCommand) => "远程命令",
            (Lang::Chinese, Field::ProxyCommand) => "代理命令",
            (Lang::Chinese, Field::GroupLabels) => "分组标签",
        }
    }

    /// An action name, padded the way Go pads its shortcut table.
    pub fn action_name(self, action: Action) -> &'static str {
        match (self, action) {
            (Lang::English, Action::Confirm) => "Confirm  ",
            (Lang::English, Action::Quit) => "Quit/Exit",
            (Lang::English, Action::MovePrev) => "Move Prev",
            (Lang::English, Action::MoveNext) => "Move Next",
            (Lang::English, Action::PageUp) => "Page   Up",
            (Lang::English, Action::PageDown) => "Page Down",
            (Lang::English, Action::Home) => "Goto Home",
            (Lang::English, Action::End) => "Goto  End",
            (Lang::English, Action::EraseKeys) => "EraseKeys",
            (Lang::English, Action::ToggleSearch) => "TglSearch",
            (Lang::English, Action::ToggleHelp) => "Tgl  Help",
            (Lang::Chinese, Action::Confirm) => "确认    ",
            (Lang::Chinese, Action::Quit) => "退出    ",
            (Lang::Chinese, Action::MovePrev) => "上一行  ",
            (Lang::Chinese, Action::MoveNext) => "下一行  ",
            (Lang::Chinese, Action::PageUp) => "上一页  ",
            (Lang::Chinese, Action::PageDown) => "下一页  ",
            (Lang::Chinese, Action::Home) => "到开头  ",
            (Lang::Chinese, Action::End) => "到末尾  ",
            (Lang::Chinese, Action::EraseKeys) => "清空搜索",
            (Lang::Chinese, Action::ToggleSearch) => "切换搜索",
            (Lang::Chinese, Action::ToggleHelp) => "切换帮助",
        }
    }

    /// `Shortcuts:` header of the `?` panel.
    pub fn shortcuts_title(self) -> &'static str {
        match self {
            Lang::English => "Shortcuts:",
            Lang::Chinese => "快捷键：",
        }
    }

    /// Shown when the query matches nothing.
    pub fn no_match(self) -> &'static str {
        match self {
            Lang::English => "no matching host",
            Lang::Chinese => "没有匹配的主机",
        }
    }
}

/// A details field, in the order Go renders `PromptDetailItems`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Alias,
    Host,
    Port,
    User,
    GroupLabels,
    IdentityFile,
    ProxyCommand,
    ProxyJump,
    RemoteCommand,
}

impl Field {
    pub const ALL: [Field; 9] = [
        Field::Alias,
        Field::Host,
        Field::Port,
        Field::User,
        Field::GroupLabels,
        Field::IdentityFile,
        Field::ProxyCommand,
        Field::ProxyJump,
        Field::RemoteCommand,
    ];

    /// A name from `PromptDetailItems`, case-insensitively.
    pub fn from_name(name: &str) -> Option<Field> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "alias" => Field::Alias,
            "host" | "hostname" => Field::Host,
            "port" => Field::Port,
            "user" => Field::User,
            "grouplabels" => Field::GroupLabels,
            "identityfile" => Field::IdentityFile,
            "proxycommand" => Field::ProxyCommand,
            "proxyjump" => Field::ProxyJump,
            "remotecommand" => Field::RemoteCommand,
            // `UdpMode`, `TsshdPath`, … are not modelled yet.
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_is_detected_from_the_usual_spellings() {
        for name in ["zh", "cn", "Chinese", "zh_CN", "zh-CN"] {
            assert_eq!(Lang::from_name(name), Lang::Chinese, "{name}");
        }
        assert_eq!(Lang::from_name("en_US"), Lang::English);
        assert_eq!(Lang::from_name("de"), Lang::English);
    }

    #[test]
    fn posix_locales_map_to_the_two_languages_we_speak() {
        for value in ["zh_CN.UTF-8", "zh_SG.utf8", "zh-Hans-CN", "ZH_TW"] {
            assert_eq!(
                Lang::from_locale_value(value),
                Some(Lang::Chinese),
                "{value}"
            );
        }
        for value in ["en_US.UTF-8", "en_GB"] {
            assert_eq!(
                Lang::from_locale_value(value),
                Some(Lang::English),
                "{value}"
            );
        }
        // No opinion, or a language we do not have.
        for value in ["", "C", "C.UTF-8", "POSIX", "de_DE.UTF-8", "ru_RU"] {
            assert_eq!(Lang::from_locale_value(value), None, "{value}");
        }
    }

    /// On Windows the POSIX variables are usually empty, so the OS has to answer.
    #[test]
    fn the_operating_system_answers_when_no_locale_is_set() {
        #[cfg(windows)]
        assert!(Lang::from_os().is_some(), "windows always has a language");
        #[cfg(not(windows))]
        assert_eq!(Lang::from_os(), None);
    }

    #[test]
    fn every_field_has_a_name_in_both_languages() {
        for field in Field::ALL {
            assert!(!Lang::English.field_name(field).is_empty());
            assert!(!Lang::Chinese.field_name(field).is_empty());
        }
    }

    #[test]
    fn every_action_has_a_name_in_both_languages() {
        for action in [
            Action::Confirm,
            Action::Quit,
            Action::MovePrev,
            Action::MoveNext,
            Action::PageUp,
            Action::PageDown,
            Action::Home,
            Action::End,
            Action::EraseKeys,
            Action::ToggleSearch,
            Action::ToggleHelp,
        ] {
            assert!(!Lang::English.action_name(action).is_empty());
            assert!(!Lang::Chinese.action_name(action).is_empty());
        }
    }

    #[test]
    fn the_no_match_line_exists_in_both_languages() {
        assert!(!Lang::English.no_match().is_empty());
        assert!(!Lang::Chinese.no_match().is_empty());
    }
}
