//! `~/.ssh/config` resolution: parse it with `ssh2-config`, then apply the
//! command line (`-p`, `-l`, `-i`, `-o key=value`) on top, the way `ssh` does.

use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::args::Args;
use crate::destination::Destination;

/// What one connection needs, after merging the config file and the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHost {
    /// The name as typed (`alias` in the config, or the host itself).
    pub alias: String,
    pub host_name: String,
    pub user: String,
    pub port: u16,
    pub identity_files: Vec<PathBuf>,
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
    /// `ForwardAgent yes|no` from the config, when it says anything.
    pub forward_agent: Option<bool>,
}

impl ResolvedHost {
    /// `user@host:port`, for messages.
    pub fn target(&self) -> String {
        format!("{}@{}:{}", self.user, self.host_name, self.port)
    }
}

/// Parsed `ssh_config`. Unknown keys are tolerated (`AllowUnknownFields`): the
/// file usually contains options meant for OpenSSH.
pub struct SshConfigFile {
    config: ssh2_config::SshConfig,
}

impl SshConfigFile {
    /// Reads `-F path`, else `~/.ssh/config`, else an empty configuration.
    pub fn load(path: Option<&str>) -> Result<Self> {
        let file = match path {
            Some(path) => PathBuf::from(path),
            None => match dirs::home_dir() {
                Some(home) => home.join(".ssh").join("config"),
                None => return Ok(Self::empty()),
            },
        };
        if !file.exists() {
            if path.is_some() {
                return Err(anyhow!("config file [{}] not found", file.display()));
            }
            return Ok(Self::empty());
        }

        let mut reader = BufReader::new(
            std::fs::File::open(&file)
                .with_context(|| format!("open config file [{}]", file.display()))?,
        );
        let config = ssh2_config::SshConfig::default()
            .parse(
                &mut reader,
                ssh2_config::ParseRule::ALLOW_UNKNOWN_FIELDS
                    | ssh2_config::ParseRule::ALLOW_UNSUPPORTED_FIELDS,
            )
            .map_err(|e| anyhow!("parse config file [{}]: {e}", file.display()))?;
        Ok(Self { config })
    }

    pub fn empty() -> Self {
        Self {
            config: ssh2_config::SshConfig::default(),
        }
    }

    /// Every `Host` name in the file, in order, without wildcards.
    pub fn host_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for host in self.config.get_hosts() {
            for pattern in host.pattern.iter() {
                let pattern = pattern.to_string();
                if pattern.contains('*') || pattern.contains('?') || pattern.contains('!') {
                    continue;
                }
                if !names.contains(&pattern) {
                    names.push(pattern);
                }
            }
        }
        names
    }

    pub fn query(&self, alias: &str) -> ssh2_config::HostParams {
        self.config.query(alias)
    }

    /// The options this host sets beyond the handful the picker always shows:
    /// whatever `ssh_config` carries for it, formatted `Name: value` and sorted.
    ///
    /// Only what the host actually declares shows up, so two hosts look
    /// different — that is the point.
    pub fn extra_options(&self, alias: &str) -> Vec<(String, String)> {
        let params = self.query(alias);
        let mut extras: Vec<(String, String)> = Vec::new();
        let mut push = |name: &str, value: Option<String>| {
            if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
                extras.push((name.to_string(), value));
            }
        };
        push("BindAddress", params.bind_address.clone());
        push("BindInterface", params.bind_interface.clone());
        push(
            "CertificateFile",
            params
                .certificate_file
                .as_ref()
                .map(|path| path.display().to_string()),
        );
        push("Compression", params.compression.map(yes_no));
        push(
            "ConnectionAttempts",
            params.connection_attempts.map(|value| value.to_string()),
        );
        push("ConnectTimeout", params.connect_timeout.map(seconds));
        push(
            "PubkeyAuthentication",
            params.pubkey_authentication.map(yes_no),
        );
        push(
            "ServerAliveInterval",
            params.server_alive_interval.map(seconds),
        );
        push("TcpKeepAlive", params.tcp_keep_alive.map(yes_no));
        // Options `ssh2-config` does not model (`RemoteCommand`, `SetEnv`, extra
        // `LocalForward` lines, ...) are kept as their tokenized words.
        for (key, words) in &params.unsupported_fields {
            let name = camel_case(key);
            if name.eq_ignore_ascii_case("ProxyCommand") || name.eq_ignore_ascii_case("ProxyJump") {
                continue;
            }
            push(&name, Some(words.join(" ")));
        }
        extras.sort_by(|a, b| a.0.cmp(&b.0));
        extras.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
        extras
    }

    /// Resolves `destination` (alias or `[user@]host[:port]`) with the CLI
    /// overrides applied: `-o` first, then the dedicated flags, then the
    /// remaining config values and finally the built-in defaults.
    pub fn resolve(&self, destination: &str, args: &Args) -> Result<ResolvedHost> {
        let parsed = Destination::parse(destination).map_err(|e| anyhow!(e))?;

        // Is the destination an alias? `ssh` asks the config for it either way;
        // for a bare host the config usually has no matching Host block.
        let params = self.query(&parsed.host);

        let mut overrides = Overrides::default();
        for option in &args.option {
            overrides.apply_option(option)?;
        }
        if let Some(port) = args.port {
            overrides.port = Some(port);
        }
        if let Some(user) = &args.login_name {
            overrides.user = Some(user.clone());
        }
        if !args.identity.is_empty() {
            overrides.identity_files = args.identity.iter().map(PathBuf::from).collect();
        }
        if let Some(jump) = &args.proxy_jump {
            overrides.proxy_jump = Some(jump.clone());
        }

        let alias = parsed.host.clone();
        let host_name = overrides
            .host_name
            .clone()
            .or_else(|| params.host_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| alias.clone());
        let user = overrides
            .user
            .clone()
            .or(parsed.user.clone())
            .or_else(|| params.user.clone())
            .or_else(current_user)
            .ok_or_else(|| anyhow!("cannot determine the login user"))?;
        let port = overrides.port.or(parsed.port).or(params.port).unwrap_or(22);
        let identity_files = if overrides.identity_files.is_empty() {
            params
                .identity_file
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|path| {
                    expand_home(Path::new(&expand_tokens(
                        &path.to_string_lossy(),
                        &host_name,
                        port,
                        &user,
                    )))
                })
                .collect()
        } else {
            overrides.identity_files.clone()
        };

        Ok(ResolvedHost {
            alias,
            host_name,
            user,
            port,
            identity_files,
            proxy_jump: overrides
                .proxy_jump
                .clone()
                .or_else(|| unsupported(&params, "ProxyJump")),
            proxy_command: overrides
                .proxy_command
                .clone()
                .or_else(|| unsupported(&params, "ProxyCommand")),
            forward_agent: unsupported(&params, "ForwardAgent").map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "yes" | "true" | "on" | "1"
                )
            }),
        })
    }
}

/// `-o key=value` overrides that we understand.
#[derive(Debug, Default)]
struct Overrides {
    host_name: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_files: Vec<PathBuf>,
    proxy_jump: Option<String>,
    proxy_command: Option<String>,
}

impl Overrides {
    fn apply_option(&mut self, option: &str) -> Result<()> {
        let (key, value) = option
            .split_once('=')
            .ok_or_else(|| anyhow!("option [{option}] is not key=value"))?;
        let value = value.trim().trim_matches('"').to_string();
        match key.trim().to_ascii_lowercase().as_str() {
            "hostname" => self.host_name = Some(value),
            "user" => self.user = Some(value),
            "port" => {
                self.port = Some(
                    value
                        .parse()
                        .map_err(|_| anyhow!("invalid port [{value}] in -o Port"))?,
                )
            }
            "identityfile" | "identity_file" => self.identity_files.push(PathBuf::from(value)),
            "proxyjump" | "proxy_jump" => self.proxy_jump = Some(value),
            // `none` is how ssh spells "no proxy command".
            "proxycommand" | "proxy_command" => {
                self.proxy_command = if value.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(value)
                }
            }
            // Accepted and ignored for now; the rest of the CLI is what matters.
            _ => {}
        }
        Ok(())
    }
}

/// Keys `ssh2-config` does not model (`ProxyJump` / `ProxyCommand`) are kept in
/// `unsupported_fields` as the tokenized words of the line; join them back.
fn unsupported(params: &ssh2_config::HostParams, key: &str) -> Option<String> {
    // `ssh2-config` stores these keys lowercased (`proxycommand`).
    let wanted = key.to_ascii_lowercase();
    params
        .unsupported_fields
        .iter()
        .find(|(name, _)| name.to_ascii_lowercase() == wanted)
        .map(|(_, words)| words.join(" "))
        .filter(|value| !value.trim().is_empty())
}

fn current_user() -> Option<String> {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|user| !user.is_empty())
}

/// `yes` / `no`, the way ssh writes booleans.
fn yes_no(value: bool) -> String {
    if value { "yes" } else { "no" }.to_string()
}

/// A duration as whole seconds, e.g. `ServerAliveInterval 60`.
fn seconds(value: std::time::Duration) -> String {
    value.as_secs().to_string()
}

/// `serveraliveinterval` -> `ServerAliveInterval`, for the keys `ssh2-config`
/// keeps as raw words.
fn camel_case(key: &str) -> String {
    // `ssh_config` spells these with inner capitals the key itself has lost.
    const SPELLINGS: [(&str, &str); 32] = [
        ("addressfamily", "AddressFamily"),
        ("addkeystoagent", "AddKeysToAgent"),
        ("canonicaldomains", "CanonicalDomains"),
        ("canonicalizehostname", "CanonicalizeHostname"),
        (
            "challengeresponseauthentication",
            "ChallengeResponseAuthentication",
        ),
        ("dynamicforward", "DynamicForward"),
        ("forwardagent", "ForwardAgent"),
        ("forwardx11", "ForwardX11"),
        ("forwardx11timeout", "ForwardX11Timeout"),
        ("forwardx11trusted", "ForwardX11Trusted"),
        ("globalknownhostsfile", "GlobalKnownHostsFile"),
        ("hostbasedauthentication", "HostbasedAuthentication"),
        ("hostkeyalias", "HostKeyAlias"),
        ("identitiesonly", "IdentitiesOnly"),
        (
            "kbdinteractiveauthentication",
            "KbdInteractiveAuthentication",
        ),
        ("localcommand", "LocalCommand"),
        ("localforward", "LocalForward"),
        ("loglevel", "LogLevel"),
        ("permitlocalcommand", "PermitLocalCommand"),
        ("preferredauthentications", "PreferredAuthentications"),
        ("proxycommand", "ProxyCommand"),
        ("proxyjump", "ProxyJump"),
        ("remoteforward", "RemoteForward"),
        ("remotecommand", "RemoteCommand"),
        ("requesttty", "RequestTTY"),
        ("sendenv", "SendEnv"),
        ("serveralivecountmax", "ServerAliveCountMax"),
        ("setenv", "SetEnv"),
        ("stricthostkeychecking", "StrictHostKeyChecking"),
        ("userknownhostsfile", "UserKnownHostsFile"),
        ("xauthlocation", "XAuthLocation"),
        ("escapechar", "EscapeChar"),
    ];
    let lower = key.to_lowercase().replace(['_', '-', ' '], "");
    if let Some((_, spelling)) = SPELLINGS.iter().find(|(name, _)| *name == lower) {
        return (*spelling).to_string();
    }
    // Unknown key: capitalise the first letter and keep the rest.
    let mut chars = key.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Expands a leading `~/` in an identity file path.
pub fn expand_home(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

/// Expands the `ssh_config` tokens (`%d`, `%h`, `%p`, `%r`, `%u`, `%%`) that may
/// appear in an `IdentityFile` path.
fn expand_tokens(path: &str, host: &str, port: u16, user: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut chars = path.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('d') => out.push_str(&dirs::home_dir().unwrap_or_default().to_string_lossy()),
            Some('h') => out.push_str(host),
            Some('p') => out.push_str(&port.to_string()),
            Some('r') => out.push_str(user),
            Some('u') => out.push_str(&current_user().unwrap_or_default()),
            // Unknown tokens pass through, like ssh does.
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}
