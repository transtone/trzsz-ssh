//! Go `tokens.go`: the `%h`-style placeholders `ssh_config` and `--expect` use.

use std::collections::HashMap;

use anyhow::{Result, anyhow};

/// Everything a token can expand to, assembled once per destination.
#[derive(Debug, Clone, Default)]
pub struct Tokens {
    /// `%h`: the host being connected to (after `HostName`).
    pub host: String,
    /// `%p`.
    pub port: u16,
    /// `%r`: the login user.
    pub user: String,
    /// `%n`: the destination as typed, before `HostName` replaced it.
    pub destination: String,
    /// `%k`: `HostKeyAlias` when set, else the destination.
    pub host_key_alias: Option<String>,
    /// `%j`: the nearest jump host, when `ProxyJump` is in play.
    pub jump_host: Option<String>,
}

impl Tokens {
    /// Expand one string, leaving tokens we do not know alone (OpenSSH's
    /// behaviour for most options).
    pub fn expand_lenient(&self, text: &str, captures: &HashMap<String, String>) -> String {
        self.run(text, captures, false)
            .unwrap_or_else(|_| text.to_string())
    }

    /// Go `expandTokensWithCaptures`: an unknown token is an error, and the
    /// caller decides whether to fall back to the raw text.
    pub fn expand(&self, text: &str, captures: &HashMap<String, String>) -> Result<String> {
        self.run(text, captures, true)
    }

    fn run(&self, text: &str, captures: &HashMap<String, String>, strict: bool) -> Result<String> {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            let Some(token) = chars.next() else {
                out.push('%');
                break;
            };
            if token == '{' {
                // `%{1}`, `%{name}`: a value captured by an earlier ExpectRegex.
                let mut name = String::new();
                let mut closed = false;
                for ch in chars.by_ref() {
                    if ch == '}' {
                        closed = true;
                        break;
                    }
                    name.push(ch);
                }
                match (closed, name.is_empty(), captures.get(&name)) {
                    (true, false, Some(value)) => out.push_str(value),
                    (true, false, None) if strict => {
                        return Err(anyhow!("capture [%{{{name}}}] is not set"));
                    }
                    _ => {
                        out.push_str("%{");
                        out.push_str(&name);
                        if closed {
                            out.push('}');
                        }
                    }
                }
                continue;
            }
            let value = match token {
                '%' => Some("%".to_string()),
                'h' => Some(self.host.clone()),
                'p' => Some(self.port.to_string()),
                'r' => Some(self.user.clone()),
                'n' => Some(self.destination.clone()),
                'k' => Some(
                    self.host_key_alias
                        .clone()
                        .unwrap_or_else(|| self.destination.clone()),
                ),
                'j' => self.jump_host.clone(),
                'd' => Some(
                    dirs::home_dir()
                        .map(|home| home.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                'u' => Some(crate::config::current_user_name().unwrap_or_default()),
                'l' => local_hostname(),
                // `%L`: the local hostname up to the first dot.
                'L' => local_hostname().map(|name| {
                    name.split_once('.')
                        .map(|(short, _)| short.to_string())
                        .unwrap_or(name)
                }),
                // `%C`: a hash of the connection, as OpenSSH 9.6 does it.
                'C' => local_hostname().map(|name| {
                    use sha1::{Digest, Sha1};
                    let mut hash = Sha1::new();
                    hash.update(name.as_bytes());
                    hash.update(self.host.as_bytes());
                    hash.update(self.port.to_string().as_bytes());
                    hash.update(self.user.as_bytes());
                    format!("{:x}", hash.finalize())
                }),
                _ => None,
            };
            match value {
                Some(value) => out.push_str(&value),
                None if strict => return Err(anyhow!("token [%{token}] is not supported")),
                None => {
                    out.push('%');
                    out.push(token);
                }
            }
        }
        Ok(out)
    }

    /// All the tokens a command is allowed to use, for a one-line error.
    pub fn supported() -> &'static str {
        "% %, %h, %p, %r, %n, %k, %j, %d, %u, %l, %L, %C, %{name}"
    }
}

/// The local hostname, without a new dependency: the environment first (both
/// platforms export it), then Linux's kernel file.
fn local_hostname() -> Option<String> {
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Some(value) = std::env::var_os(key) {
            let value = value.to_string_lossy().trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(name) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
            let name = name.trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens() -> Tokens {
        Tokens {
            host: "192.0.2.5".to_string(),
            port: 2222,
            user: "dev".to_string(),
            destination: "web01".to_string(),
            host_key_alias: None,
            jump_host: Some("jump1".to_string()),
        }
    }

    #[test]
    fn expands_the_simple_tokens() {
        let expanded = tokens()
            .expand("%h:%p as %r -> %n", &HashMap::new())
            .unwrap();
        assert_eq!(expanded, "192.0.2.5:2222 as dev -> web01");
        assert_eq!(tokens().expand("%%", &HashMap::new()).unwrap(), "%");
        assert_eq!(tokens().expand("%j", &HashMap::new()).unwrap(), "jump1");
        assert_eq!(tokens().expand("%k", &HashMap::new()).unwrap(), "web01");
    }

    #[test]
    fn captures_fill_the_braced_tokens() {
        let mut captures = HashMap::new();
        captures.insert("1".to_string(), "first".to_string());
        captures.insert("user".to_string(), "alice".to_string());
        let expanded = tokens().expand("%{1}/%{user}", &captures).expect("expand");
        assert_eq!(expanded, "first/alice");
        // Unknown captures fail strictly and stay literal otherwise.
        assert!(tokens().expand("%{nope}", &captures).is_err());
        assert_eq!(tokens().expand_lenient("%{nope}", &captures), "%{nope}");
    }

    #[test]
    fn unknown_tokens_follow_the_caller() {
        assert!(tokens().expand("%Z", &HashMap::new()).is_err());
        assert_eq!(tokens().expand_lenient("%Z", &HashMap::new()), "%Z");
    }

    #[test]
    fn percent_c_hashes_the_connection() {
        // Only checkable when the host has a name to hash.
        if let Some(name) = local_hostname() {
            assert!(!name.is_empty());
            let hashed = tokens().expand("%C", &HashMap::new()).unwrap();
            assert_eq!(hashed.len(), 40, "{hashed}");
        }
    }
}
