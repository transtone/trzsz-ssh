//! `~/.ssh/config` resolution: parse it with `ssh2-config`, then apply the
//! command line (`-p`, `-l`, `-i`, `-o key=value`) on top, the way `ssh` does.

use std::io::Cursor;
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
    /// `CertificateFile`, plus the implicit `<IdentityFile>-cert.pub`.
    pub certificate_files: Vec<PathBuf>,
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
    /// `ForwardAgent yes|no` from the config, when it says anything.
    pub forward_agent: Option<bool>,
    /// `Password` (or `PasswordCommand` output) from the extended config.
    pub password: Option<String>,
    /// Passphrase for an encrypted key, from the extended config.
    pub passphrase: Option<String>,
    /// `ServerAliveInterval` in seconds, 0 when the config says nothing.
    pub server_alive_interval: u64,
    /// `ServerAliveCountMax`, russh's default of 3 otherwise.
    pub server_alive_count_max: usize,
    /// `ServerAliveAlways yes`: keep sending even while data arrives.
    pub server_alive_always: bool,
    /// `-c` / `Ciphers` verbatim, operator included (`ssh.rs` applies it).
    pub cipher_spec: Option<String>,
    /// `KexAlgorithms` verbatim.
    pub kex_spec: Option<String>,
    /// `RemoteCommand` (`none` means none), tokens expand at use time.
    pub remote_command: Option<String>,
    /// `RequestTTY`: `auto`, `no`, `force`, `yes`, or unset.
    pub request_tty: Option<String>,
    /// `SendEnv` rules: `NAME`, `NAME_*`, `-NAME` to exclude.
    pub send_env: Vec<String>,
    /// `SetEnv` pairs, already split on the first `=`.
    pub set_env: Vec<(String, String)>,
    /// `--dns` / `CustomDnsServer`, parsed once at startup.
    pub dns: Option<crate::dnsq::Server>,
    /// `-4` / `-6`.
    pub ipv4_only: bool,
    pub ipv6_only: bool,
    /// X11 forwarding knobs, straight from the config (`-o` applied later).
    pub x11_forward: Option<String>,
    pub x11_trusted: Option<String>,
    pub x11_timeout: Option<String>,
    pub xauth_location: Option<String>,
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
    /// Go `ExConfigPath` (default `~/.ssh/password`): an ssh_config-format file
    /// whose values win over the main config — that is where saved passwords and
    /// per-host overrides live.
    extra: Option<ssh2_config::SshConfig>,
    /// tssh's own keys inside an ssh_config, written as `#!! key value` so
    /// OpenSSH ignores them (Go parses these with its own config fork).
    ext: Vec<ExtValue>,
    /// The file that was read, for `ssh -G -F` when `UseOpenSSHConfig` is on.
    path: Option<PathBuf>,
}

/// One `#!! key value` line and the `Host` pattern it belongs to.
#[derive(Debug, Clone)]
struct ExtValue {
    pattern: String,
    key: String,
    value: String,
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

        Ok(Self {
            config: parse_config_file(&file)?,
            extra: None,
            ext: parse_ext_values(&file),
            path: Some(file),
        })
    }

    pub fn empty() -> Self {
        Self {
            config: ssh2_config::SshConfig::default(),
            extra: None,
            ext: Vec::new(),
            path: None,
        }
    }

    /// Loads the extended file too: its values win, like Go's `getExConfig`.
    pub fn with_extra(mut self, path: Option<&std::path::Path>) -> Self {
        let Some(path) = path else {
            return self;
        };
        if !path.is_file() {
            return self;
        }
        match parse_config_file(path) {
            Ok(config) => self.extra = Some(config),
            Err(err) => eprintln!("tssh: {err}"),
        }
        self.ext.extend(parse_ext_values(path));
        self
    }

    /// The extended file's parameters for an alias, if any.
    fn query_extra(&self, alias: &str) -> Option<ssh2_config::HostParams> {
        self.extra.as_ref().map(|config| config.query(alias))
    }

    /// A `#!! key value` line for this alias, the last match wins.
    pub fn ext_value(&self, alias: &str, key: &str) -> Option<String> {
        let wanted = key.to_ascii_lowercase();
        let mut found = None;
        for entry in &self.ext {
            if entry.key.to_ascii_lowercase() != wanted || !host_matches(&entry.pattern, alias) {
                continue;
            }
            if !entry.value.trim().is_empty() {
                found = Some(entry.value.clone());
            }
        }
        found
    }

    /// The `#!!` secret trio: `enc<Key>`, `<Key>Command`, then the plain value.
    fn ext_secret(&self, alias: &str, key: &str) -> Option<String> {
        if let Some(encoded) = self.ext_value(alias, &format!("enc{key}")) {
            match crate::secret::decode(&encoded) {
                Ok(secret) if !secret.is_empty() => return Some(secret),
                Ok(_) => {}
                Err(err) => eprintln!("tssh: decode enc{key} failed: {err}"),
            }
        }
        if let Some(secret) = self
            .ext_value(alias, &format!("{key}Command"))
            .and_then(|command| run_command_output(&command))
        {
            return Some(secret);
        }
        self.ext_value(alias, key).filter(|value| !value.is_empty())
    }

    /// Go `getExOptionConfig`: an `-o key=value` first, then the value the
    /// extended config gives this alias. That is how `Expect*`, `UdpMode` and
    /// friends are read.
    pub fn ex_option(&self, alias: &str, args: &Args, key: &str) -> Option<String> {
        let from_option = args.option.iter().find_map(|option| {
            let (name, value) = option.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case(key)
                .then(|| value.trim().to_string())
        });
        from_option.or_else(|| {
            let extra = self.query_extra(alias)?;
            unsupported(&extra, key)
        })
    }

    /// Go `getAllExOptionConfig`: every value, so repeatable keys
    /// (`ExpectCaseSendPass1` and friends) keep all their entries. `-o` values
    /// come first, then the `#!!` lines of the config files.
    pub fn ex_options(&self, alias: &str, args: &Args, key: &str) -> Vec<String> {
        let mut values: Vec<String> = args
            .option
            .iter()
            .filter_map(|option| {
                let (name, value) = option.split_once('=')?;
                name.trim()
                    .eq_ignore_ascii_case(key)
                    .then(|| value.trim().to_string())
            })
            .collect();
        for entry in &self.ext {
            if entry.key.eq_ignore_ascii_case(key) && host_matches(&entry.pattern, alias) {
                let value = entry.value.trim();
                if !value.is_empty() {
                    values.push(value.to_string());
                }
            }
        }
        values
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
        let extra = self.query_extra(&parsed.host);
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
        // Go `getOptionConfig`: an `-o key=value` beats both config files.
        let from_option = |key: &str| {
            args.option.iter().find_map(|option| {
                let (name, value) = option.split_once('=')?;
                name.trim()
                    .eq_ignore_ascii_case(key)
                    .then(|| value.trim().to_string())
            })
        };
        let pick_str = |from_extra: Option<String>, from_main: Option<String>| {
            from_extra.filter(|v| !v.is_empty()).or(from_main)
        };
        let host_name = overrides
            .host_name
            .clone()
            .or_else(|| {
                pick_str(
                    extra.as_ref().and_then(|e| e.host_name.clone()),
                    params.host_name.clone(),
                )
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| alias.clone());
        let user = overrides
            .user
            .clone()
            .or(parsed.user.clone())
            .or_else(|| {
                pick_str(
                    extra.as_ref().and_then(|e| e.user.clone()),
                    params.user.clone(),
                )
            })
            .or_else(current_user)
            .ok_or_else(|| anyhow!("cannot determine the login user"))?;
        let port = overrides
            .port
            .or(parsed.port)
            .or_else(|| extra.as_ref().and_then(|e| e.port))
            .or(params.port)
            .unwrap_or(22);
        // Go tokens.go `%k`: the alias when `HostKeyAlias` is set, else the
        // destination; `%n` is the destination itself.
        let host_key_alias = from_option("HostKeyAlias")
            .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "HostKeyAlias")))
            .or_else(|| unsupported(&params, "HostKeyAlias"))
            .filter(|value| !value.is_empty());
        // `CertificateFile`: `-o` first, then the extended and main config.
        // OpenSSH's implicit `<IdentityFile>-cert.pub` is added in `ssh.rs`.
        let certificate_files = from_option("CertificateFile")
            .or_else(|| {
                extra
                    .as_ref()
                    .and_then(|e| e.certificate_file.as_ref())
                    .map(|path| path.display().to_string())
            })
            .or_else(|| {
                params
                    .certificate_file
                    .as_ref()
                    .map(|path| path.display().to_string())
            })
            .map(|value| {
                value
                    .split_whitespace()
                    .map(|path| {
                        expand_home(Path::new(&expand_tokens(
                            path,
                            &host_name,
                            port,
                            &user,
                            destination,
                            host_key_alias.as_deref(),
                        )))
                    })
                    .collect::<Vec<PathBuf>>()
            })
            .unwrap_or_default();
        let extra_identity = extra
            .as_ref()
            .and_then(|e| e.identity_file.clone())
            .unwrap_or_default();
        let identity_files = if overrides.identity_files.is_empty() {
            if !extra_identity.is_empty() {
                extra_identity
                    .into_iter()
                    .map(|path| {
                        expand_home(Path::new(&expand_tokens(
                            &path.to_string_lossy(),
                            &host_name,
                            port,
                            &user,
                            destination,
                            host_key_alias.as_deref(),
                        )))
                    })
                    .collect()
            } else {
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
                            destination,
                            host_key_alias.as_deref(),
                        )))
                    })
                    .collect()
            }
        } else {
            overrides.identity_files.clone()
        };

        let mut host = ResolvedHost {
            alias,
            host_name,
            user,
            port,
            identity_files,
            certificate_files,
            proxy_jump: overrides
                .proxy_jump
                .clone()
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "ProxyJump")))
                .or_else(|| unsupported(&params, "ProxyJump")),
            proxy_command: overrides
                .proxy_command
                .clone()
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "ProxyCommand")))
                .or_else(|| unsupported(&params, "ProxyCommand")),
            server_alive_interval: from_option("ServerAliveInterval")
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or_else(|| server_alive_seconds(&extra, &params, "ServerAliveInterval")),
            server_alive_count_max: from_option("ServerAliveCountMax")
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|count| *count > 0)
                .unwrap_or_else(|| server_alive_count(&extra, &params)),
            server_alive_always: from_option("ServerAliveAlways")
                .or_else(|| {
                    extra
                        .as_ref()
                        .and_then(|e| unsupported(e, "ServerAliveAlways"))
                })
                .or_else(|| unsupported(&params, "ServerAliveAlways"))
                .map(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "yes" | "true" | "on" | "1"
                    )
                })
                .unwrap_or(false),
            password: extra
                .as_ref()
                .and_then(|e| secret_option(e, "Password"))
                .or_else(|| self.ext_secret(&parsed.host, "Password")),
            // Go `getSecretConfig(param, "Passphrase")`: the same plain /
            // enc / Command trio, so an encrypted key need not be prompted for.
            passphrase: extra
                .as_ref()
                .and_then(|e| secret_option(e, "Passphrase"))
                .or_else(|| self.ext_secret(&parsed.host, "Passphrase")),
            forward_agent: extra
                .as_ref()
                .and_then(|e| unsupported(e, "ForwardAgent"))
                .or_else(|| unsupported(&params, "ForwardAgent"))
                .map(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "yes" | "true" | "on" | "1"
                    )
                }),
            // Go `getCiphersConfig`: `-c` first, then the option from the
            // config. The `+`/`-`/`^` operators are applied in `ssh.rs`.
            cipher_spec: args
                .cipher_spec
                .clone()
                .or_else(|| from_option("Ciphers"))
                .or_else(|| {
                    extra
                        .as_ref()
                        .and_then(|e| unsupported(e, "Ciphers"))
                        .or_else(|| unsupported(&params, "Ciphers"))
                }),
            kex_spec: from_option("KexAlgorithms")
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "KexAlgorithms")))
                .or_else(|| unsupported(&params, "KexAlgorithms")),
            // Go `parseRemoteCommand`: `none` disables it, tokens expand later.
            remote_command: from_option("RemoteCommand")
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "RemoteCommand")))
                .or_else(|| unsupported(&params, "RemoteCommand"))
                .filter(|value| !value.trim().is_empty())
                .filter(|value| !value.trim().eq_ignore_ascii_case("none")),
            request_tty: from_option("RequestTTY")
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "RequestTTY")))
                .or_else(|| unsupported(&params, "RequestTTY")),
            send_env: option_splits("SendEnv", &from_option, &extra, &params),
            set_env: set_env_pairs(&from_option, &extra, &params)?,
            // Go `setDNS`: `--dns` wins over `~/.tssh.conf`'s CustomDnsServer.
            dns: args
                .dns
                .clone()
                .or_else(|| crate::userconf::global().custom_dns_server.clone())
                .filter(|spec| !spec.trim().is_empty())
                .and_then(|spec| match crate::dnsq::Server::parse(&spec) {
                    Ok(server) => Some(server),
                    Err(err) => {
                        eprintln!("tssh: invalid DNS server [{spec}]: {err}");
                        None
                    }
                }),
            ipv4_only: args.ipv4_only,
            ipv6_only: args.ipv6_only,
            x11_forward: from_option("ForwardX11")
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "ForwardX11")))
                .or_else(|| unsupported(&params, "ForwardX11")),
            x11_trusted: from_option("ForwardX11Trusted")
                .or_else(|| {
                    extra
                        .as_ref()
                        .and_then(|e| unsupported(e, "ForwardX11Trusted"))
                })
                .or_else(|| unsupported(&params, "ForwardX11Trusted")),
            x11_timeout: from_option("ForwardX11Timeout")
                .or_else(|| {
                    extra
                        .as_ref()
                        .and_then(|e| unsupported(e, "ForwardX11Timeout"))
                })
                .or_else(|| unsupported(&params, "ForwardX11Timeout")),
            xauth_location: from_option("XAuthLocation")
                .or_else(|| extra.as_ref().and_then(|e| unsupported(e, "XAuthLocation")))
                .or_else(|| unsupported(&params, "XAuthLocation")),
        };

        // `UseOpenSSHConfig = yes`: OpenSSH's own reading of the config wins
        // over our parse, so `Match`, `Include` and `CanonicalizeHostname` work
        // without being re-implemented here. `-o` and the dedicated flags still
        // come first, exactly like Go's `getConfig`.
        if let Some(effective) = self.effective_config(destination, args) {
            if overrides.host_name.is_none()
                && let Some(name) = effective.get("hostname")
            {
                host.host_name = name.to_string();
            }
            if overrides.user.is_none()
                && parsed.user.is_none()
                && let Some(name) = effective.get("user")
            {
                host.user = name.to_string();
            }
            if overrides.port.is_none()
                && parsed.port.is_none()
                && let Some(port) = effective.get("port").and_then(|p| p.parse::<u16>().ok())
            {
                host.port = port;
            }
            if overrides.identity_files.is_empty() {
                let files = effective.get_all("identityfile");
                if !files.is_empty() {
                    host.identity_files = files
                        .iter()
                        .map(|path| expand_home(Path::new(path)))
                        .collect();
                }
            }
            if overrides.proxy_jump.is_none() {
                host.proxy_jump = effective.get("proxyjump").map(str::to_string);
            }
            if let Some(command) = effective.get("proxycommand") {
                host.proxy_command = Some(command.to_string());
            }
            if let Some(agent) = effective.get("forwardagent") {
                host.forward_agent = Some(agent.eq_ignore_ascii_case("yes"));
            }
            if let Some(interval) = effective
                .get("serveraliveinterval")
                .and_then(|value| value.parse::<u64>().ok())
            {
                host.server_alive_interval = interval;
            }
            if let Some(count) = effective
                .get("serveralivecountmax")
                .and_then(|value| value.parse::<usize>().ok())
            {
                host.server_alive_count_max = count.max(1);
            }
            if let Some(value) = effective.get("forwardx11") {
                host.x11_forward = Some(value.to_string());
            }
            if let Some(value) = effective.get("forwardx11trusted") {
                host.x11_trusted = Some(value.to_string());
            }
            if let Some(value) = effective.get("forwardx11timeout") {
                host.x11_timeout = Some(value.to_string());
            }
            if let Some(value) = effective.get("xauthlocation") {
                host.xauth_location = Some(value.to_string());
            }
        }
        Ok(host)
    }

    /// `ssh -G` for this destination, only when `UseOpenSSHConfig = yes`.
    fn effective_config(
        &self,
        destination: &str,
        args: &Args,
    ) -> Option<crate::effective::EffectiveConfig> {
        if !crate::userconf::global()
            .use_openssh_config
            .unwrap_or(false)
        {
            return None;
        }
        let login = args.login_name.clone();
        match crate::effective::load(
            destination,
            self.path.as_deref(),
            login.as_deref(),
            args.port,
        ) {
            Ok(config) => Some(config),
            Err(err) => {
                eprintln!("tssh: ssh -G did not answer, using the parsed config: {err}");
                None
            }
        }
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
/// A key `ssh2-config` does not model, from either bucket it keeps them in:
/// `unsupported_fields` holds keys it knows but cannot use, `ignored_fields` the
/// ones it has never heard of (`ForwardAgent`, `Password`, `ExpectCount`, …).
fn unsupported(params: &ssh2_config::HostParams, key: &str) -> Option<String> {
    let wanted = key.to_ascii_lowercase();
    let lookup = |fields: &std::collections::HashMap<String, Vec<String>>| {
        fields
            .iter()
            .find(|(name, _)| name.to_ascii_lowercase() == wanted)
            .map(|(_, words)| words.join(" "))
            .filter(|value| !value.trim().is_empty())
    };
    lookup(&params.unsupported_fields).or_else(|| lookup(&params.ignored_fields))
}

fn current_user() -> Option<String> {
    current_user_name()
}

/// The login name of whoever runs us (`%u`, and the `User` default).
pub fn current_user_name() -> Option<String> {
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
fn expand_tokens(
    path: &str,
    host: &str,
    port: u16,
    user: &str,
    destination: &str,
    host_key_alias: Option<&str>,
) -> String {
    let tokens = crate::tokens::Tokens {
        host: host.to_string(),
        port,
        user: user.to_string(),
        destination: destination.to_string(),
        host_key_alias: host_key_alias.map(str::to_string),
        jump_host: None,
    };
    // Unknown tokens stay literal, like OpenSSH.
    tokens.expand_lenient(path, &std::collections::HashMap::new())
}

/// `ServerAliveInterval` seconds from the extended config, then the main one.
fn server_alive_seconds(
    extra: &Option<ssh2_config::HostParams>,
    params: &ssh2_config::HostParams,
    key: &str,
) -> u64 {
    let from_extra = extra.as_ref().and_then(|e| unsupported(e, key));
    from_extra
        .or_else(|| unsupported(params, key))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// `ServerAliveCountMax`, russh's default of 3 when unset.
fn server_alive_count(
    extra: &Option<ssh2_config::HostParams>,
    params: &ssh2_config::HostParams,
) -> usize {
    let value = extra
        .as_ref()
        .and_then(|e| unsupported(e, "ServerAliveCountMax"))
        .or_else(|| unsupported(params, "ServerAliveCountMax"));
    value
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|count| *count > 0)
        .unwrap_or(3)
}

/// Go `getSecretConfig`: `enc<Key>` (decoded), then `<Key>Command` output, then
/// the plain `<Key>` value.
pub fn secret_option(params: &ssh2_config::HostParams, key: &str) -> Option<String> {
    if let Some(encoded) = unsupported(params, &format!("enc{key}")) {
        match crate::secret::decode(&encoded) {
            Ok(secret) if !secret.is_empty() => return Some(secret),
            Ok(_) => {}
            Err(err) => eprintln!("tssh: decode enc{key} failed: {err}"),
        }
    }
    if let Some(secret) = run_secret_command(params, &format!("{key}Command")) {
        let secret = secret.trim().to_string();
        if !secret.is_empty() {
            return Some(secret);
        }
    }
    unsupported(params, key).filter(|value| !value.is_empty())
}

/// Go `convertSshTime`: `30s`, `5m`, `2h`, `3d`, `1w` (and combinations such as
/// `1h30m`) into seconds.
pub fn parse_ssh_time(text: &str) -> Result<u32> {
    if text.is_empty() {
        anyhow::bail!("empty time string");
    }
    let bytes = text.as_bytes();
    let mut total: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            anyhow::bail!("invalid char '{}' at position {i}", bytes[i] as char);
        }
        let value: u32 = text[start..i]
            .parse()
            .map_err(|_| anyhow!("value overflow at position {start}"))?;
        let multiplier: u32 = match bytes.get(i) {
            None => 1,
            Some(b's' | b'S') => {
                i += 1;
                1
            }
            Some(b'm' | b'M') => {
                i += 1;
                60
            }
            Some(b'h' | b'H') => {
                i += 1;
                60 * 60
            }
            Some(b'd' | b'D') => {
                i += 1;
                24 * 60 * 60
            }
            Some(b'w' | b'W') => {
                i += 1;
                7 * 24 * 60 * 60
            }
            Some(other) => anyhow::bail!("invalid time unit '{}'", *other as char),
        };
        let scaled = value
            .checked_mul(multiplier)
            .ok_or_else(|| anyhow!("time value overflow"))?;
        total = total
            .checked_add(scaled)
            .ok_or_else(|| anyhow!("total seconds overflow"))?;
    }
    Ok(total)
}

/// Collects `#!! key value` lines with the `Host` patterns they follow.
fn parse_ext_values(path: &Path) -> Vec<ExtValue> {
    let Ok(text) = read_config_text(path) else {
        return Vec::new();
    };
    let mut values = Vec::new();
    let mut patterns: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#!!") {
            let mut words = rest.trim().splitn(2, char::is_whitespace);
            let key = words.next().unwrap_or_default().trim();
            let value = words.next().unwrap_or_default().trim();
            if key.is_empty() || value.is_empty() {
                continue;
            }
            for pattern in &patterns {
                values.push(ExtValue {
                    pattern: pattern.clone(),
                    key: key.to_string(),
                    value: value.to_string(),
                });
            }
            continue;
        }
        if trimmed.len() > 5 && trimmed[..5].eq_ignore_ascii_case("host ") {
            patterns = trimmed[5..]
                .split_whitespace()
                .map(str::to_string)
                .collect();
            continue;
        }
        if trimmed.eq_ignore_ascii_case("match all") {
            patterns = vec!["*".to_string()];
        }
    }
    values
}

/// Does an ssh_config `Host` pattern cover this alias?
fn host_matches(pattern: &str, alias: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let Ok(regex) = regex_lite::Regex::new(&format!(
        "^(?i){}$",
        crate::expect::wildcard_to_regexp(pattern)
    )) else {
        return pattern.eq_ignore_ascii_case(alias);
    };
    regex.is_match(alias)
}

/// Parses one ssh_config file, tolerating keys meant for OpenSSH.
fn parse_config_file(path: &Path) -> Result<ssh2_config::SshConfig> {
    let text = read_config_text(path)?;
    ssh2_config::SshConfig::default()
        .parse(
            &mut Cursor::new(text),
            ssh2_config::ParseRule::ALLOW_UNKNOWN_FIELDS
                | ssh2_config::ParseRule::ALLOW_UNSUPPORTED_FIELDS,
        )
        .map_err(|e| anyhow!("parse config file [{}]: {e}", path.display()))
}

/// OpenSSH caps `Include` nesting; a cycle would otherwise never end.
const MAX_INCLUDE_DEPTH: usize = 16;

/// Reads an ssh_config file with every `Include` spliced in place, so included
/// `Host` blocks land where the directive was written (ssh_config(5)).
fn read_config_text(path: &Path) -> Result<String> {
    let mut out = String::new();
    expand_config_file(path, 0, &mut out)?;
    Ok(out)
}

fn expand_config_file(path: &Path, depth: usize, out: &mut String) -> Result<()> {
    if depth > MAX_INCLUDE_DEPTH {
        anyhow::bail!("Include nesting is too deep at [{}]", path.display());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("open config file [{}]", path.display()))?;
    let dir = path.parent().map(Path::to_path_buf);
    for line in text.lines() {
        let trimmed = line.trim_start();
        let (keyword, rest) = match trimmed.split_once(char::is_whitespace) {
            Some(parts) => parts,
            None => {
                out.push_str(line);
                out.push('\n');
                continue;
            }
        };
        if !keyword.eq_ignore_ascii_case("include") {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        for pattern in rest.split_whitespace() {
            let expanded = include_path(pattern, dir.as_deref());
            let globbed = expanded.to_string_lossy().contains(['*', '?']);
            for file in include_matches(&expanded) {
                expand_config_file(&file, depth + 1, out)?;
            }
            if !globbed && !expanded.exists() {
                // OpenSSH fails on a missing literal file; a glob that matches
                // nothing is silently skipped.
                anyhow::bail!("Include file [{}] not found", expanded.display());
            }
        }
    }
    Ok(())
}

/// `Include` paths: `~` expands, a relative path is relative to `~/.ssh`,
/// unlike `ssh -F`, where it is relative to the working directory.
fn include_path(pattern: &str, dir: Option<&Path>) -> PathBuf {
    let path = expand_home(Path::new(pattern));
    if path.is_absolute() {
        return path;
    }
    let base = match dir {
        Some(dir) => dir.to_path_buf(),
        None => dirs::home_dir().unwrap_or_default().join(".ssh"),
    };
    base.join(path)
}

/// The files a (possibly wildcarded) `Include` pattern names, in a stable order.
fn include_matches(pattern: &Path) -> Vec<PathBuf> {
    let Some(name) = pattern
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return Vec::new();
    };
    if !name.contains(['*', '?']) {
        return pattern
            .is_file()
            .then(|| pattern.to_path_buf())
            .into_iter()
            .collect();
    }
    let Ok(regex) = regex_lite::Regex::new(&format!(
        "^(?i){}$",
        crate::expect::wildcard_to_regexp(&name)
    )) else {
        return Vec::new();
    };
    let Some(parent) = pattern.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| regex.is_match(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    files
}

/// Go `<key>Command`: run the command and take its stdout, trimmed. That is how
/// `PasswordCommand` fetches a secret from a password manager.
fn run_secret_command(params: &ssh2_config::HostParams, key: &str) -> Option<String> {
    run_command_output(&unsupported(params, key)?)
}

/// Runs a command line and returns its stdout, trimmed.
fn run_command_output(command: &str) -> Option<String> {
    let argv = crate::winargs::split_command_line(command).ok()?;
    let (program, args) = argv.split_first()?;
    let output = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        eprintln!("tssh: [{command}] failed: {}", output.status);
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod secret_config_tests {
    use super::*;
    use crate::args::Args;

    fn temp_file(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tssh-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// `encPassword` in the extended config is decoded, and `PasswordCommand`
    /// runs, in Go's order (`getSecretConfig`).
    #[test]
    fn an_encoded_password_is_decoded_from_the_extended_config() {
        let encoded = crate::secret::encode(b"s3cret").expect("encode");
        let main = temp_file(
            "config",
            "Host encoded\n    HostName 192.0.2.1\n    User dev\n",
        );
        let extra = temp_file(
            "password",
            &format!("Host encoded\n    encPassword {encoded}\n"),
        );
        let config = SshConfigFile::load(Some(main.to_str().unwrap()))
            .unwrap()
            .with_extra(Some(&extra));
        let host = config
            .resolve("encoded", &Args::default())
            .expect("resolve");
        assert_eq!(host.password.as_deref(), Some("s3cret"));
    }

    #[test]
    fn a_password_command_is_used_when_there_is_no_encoded_value() {
        let main = temp_file("config2", "Host cmd\n    HostName 192.0.2.2\n");
        let extra = temp_file(
            "password2",
            "Host cmd\n    PasswordCommand echo from-command\n",
        );
        let config = SshConfigFile::load(Some(main.to_str().unwrap()))
            .unwrap()
            .with_extra(Some(&extra));
        let host = config.resolve("cmd", &Args::default()).expect("resolve");
        assert_eq!(host.password.as_deref(), Some("from-command"));
    }

    #[test]
    fn a_plain_password_still_works() {
        let main = temp_file("config3", "Host plain\n    HostName 192.0.2.3\n");
        let extra = temp_file("password3", "Host plain\n    Password plain-text\n");
        let config = SshConfigFile::load(Some(main.to_str().unwrap()))
            .unwrap()
            .with_extra(Some(&extra));
        let host = config.resolve("plain", &Args::default()).expect("resolve");
        assert_eq!(host.password.as_deref(), Some("plain-text"));
    }

    /// A fresh directory, so `Include` can point at sibling files.
    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tssh-include-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn include_splices_host_blocks_in_place() {
        let dir = temp_dir();
        std::fs::write(
            dir.join("hosts.conf"),
            "Host included\n    HostName 192.0.2.10\n    User from-include\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("config"),
            "Include hosts.conf\nHost after\n    HostName 192.0.2.11\n",
        )
        .unwrap();

        let config = SshConfigFile::load(Some(dir.join("config").to_str().unwrap())).unwrap();
        let host = config
            .resolve("included", &Args::default())
            .expect("resolve included");
        assert_eq!(host.host_name, "192.0.2.10");
        assert_eq!(host.user, "from-include");
        // The main file keeps working around the directive.
        assert_eq!(
            config.resolve("after", &Args::default()).unwrap().host_name,
            "192.0.2.11"
        );
    }

    #[test]
    fn include_takes_a_glob_and_carries_ext_values() {
        let dir = temp_dir();
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        std::fs::write(
            dir.join("conf.d").join("10-a.conf"),
            "Host globbed\n    HostName 192.0.2.12\n    #!! ExpectCount 2\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("config"),
            "Include conf.d/*.conf\nInclude missing.conf.d/*.conf\n",
        )
        .unwrap();

        let config = SshConfigFile::load(Some(dir.join("config").to_str().unwrap())).unwrap();
        assert_eq!(
            config
                .resolve("globbed", &Args::default())
                .unwrap()
                .host_name,
            "192.0.2.12"
        );
        assert_eq!(
            config.ext_value("globbed", "ExpectCount").as_deref(),
            Some("2")
        );
        assert!(config.host_names().contains(&"globbed".to_string()));
    }

    #[test]
    fn a_missing_literal_include_is_an_error() {
        let dir = temp_dir();
        std::fs::write(dir.join("config"), "Include nope.conf\n").unwrap();
        let err = match SshConfigFile::load(Some(dir.join("config").to_str().unwrap())) {
            Ok(_) => panic!("a missing literal Include must fail"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("nope.conf"), "{err}");
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

    #[test]
    fn expands_the_go_tokens() {
        assert_eq!(
            expand_tokens("id_%r@%h:%p", "web01", 2222, "dev", "alias", None),
            "id_dev@web01:2222"
        );
        // `%n` is the destination, `%k` follows `HostKeyAlias` when set.
        assert_eq!(
            expand_tokens("%n", "web01", 22, "dev", "alias", None),
            "alias"
        );
        assert_eq!(
            expand_tokens("%k", "web01", 22, "dev", "alias", None),
            "alias"
        );
        assert_eq!(
            expand_tokens("%k", "web01", 22, "dev", "alias", Some("kh")),
            "kh"
        );
        // Unknown tokens and a trailing `%` pass through, like ssh.
        assert_eq!(
            expand_tokens("%Z%", "web01", 22, "dev", "alias", None),
            "%Z%"
        );
    }
}

#[cfg(test)]
mod passphrase_tests {
    use super::*;

    fn temp_file(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tssh-passphrase-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// Go `getSecretConfig(param, "Passphrase")`: plain, `enc`, or `Command`.
    #[test]
    fn a_passphrase_comes_from_the_extended_config() {
        let encoded = crate::secret::encode(b"open sesame").expect("encode");
        let main = temp_file("config", "Host locked\n    HostName 192.0.2.20\n");
        let extra = temp_file(
            "password",
            &format!("Host locked\n    encPassphrase {encoded}\n"),
        );
        let config = SshConfigFile::load(Some(main.to_str().unwrap()))
            .unwrap()
            .with_extra(Some(&extra));
        let host = config.resolve("locked", &Args::default()).expect("resolve");
        assert_eq!(host.passphrase.as_deref(), Some("open sesame"));
        assert!(host.password.is_none());
    }

    #[test]
    fn a_passphrase_command_runs_last() {
        let main = temp_file("config2", "Host locked2\n    HostName 192.0.2.21\n");
        let extra = temp_file(
            "password2",
            "Host locked2\n    PassphraseCommand echo from-command\n",
        );
        let config = SshConfigFile::load(Some(main.to_str().unwrap()))
            .unwrap()
            .with_extra(Some(&extra));
        let host = config
            .resolve("locked2", &Args::default())
            .expect("resolve");
        assert_eq!(host.passphrase.as_deref(), Some("from-command"));
    }
}

/// Go `getAllOptionConfigSplits` for one key: `-o` values first, then the
/// config file's, each possibly holding a space-separated list.
fn option_splits(
    key: &str,
    from_option: &impl Fn(&str) -> Option<String>,
    extra: &Option<ssh2_config::HostParams>,
    params: &ssh2_config::HostParams,
) -> Vec<String> {
    let mut values = Vec::new();
    for value in [
        from_option(key),
        extra.as_ref().and_then(|e| unsupported(e, key)),
        unsupported(params, key),
    ]
    .into_iter()
    .flatten()
    {
        values.extend(value.split_whitespace().map(str::to_string));
    }
    values
}

/// `SetEnv NAME=value NAME2=value2`; a token without `=` is an error, like Go.
fn set_env_pairs(
    from_option: &impl Fn(&str) -> Option<String>,
    extra: &Option<ssh2_config::HostParams>,
    params: &ssh2_config::HostParams,
) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for token in option_splits("SetEnv", from_option, extra, params) {
        let Some((name, value)) = token.split_once('=') else {
            return Err(anyhow!("invalid SetEnv: {token}"));
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(anyhow!("invalid SetEnv: {token}"));
        }
        pairs.push((name.to_string(), value.trim().to_string()));
    }
    Ok(pairs)
}

/// Go `getSendEnvs`: which of the current environment variables may go to the
/// server. Rules are matched in order, the first hit decides, `-NAME` excludes.
pub fn send_env_values(rules: &[String]) -> Vec<(String, String)> {
    let mut compiled: Vec<(regex_lite::Regex, bool)> = Vec::new();
    for rule in rules {
        let (negate, pattern) = match rule.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, rule.as_str()),
        };
        if pattern.is_empty() {
            continue;
        }
        let expr = format!("^{}$", crate::expect::wildcard_to_regexp(pattern));
        if let Ok(regex) = regex_lite::Regex::new(&expr) {
            compiled.push((regex, negate));
        }
    }
    if compiled.is_empty() {
        return Vec::new();
    }
    let mut envs = Vec::new();
    for (name, value) in std::env::vars() {
        for (regex, negate) in &compiled {
            if regex.is_match(&name) {
                if !*negate {
                    envs.push((name.clone(), value.clone()));
                }
                break;
            }
        }
    }
    envs
}
