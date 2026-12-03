//! SSH transport: connect, verify the host key, authenticate, open a session.
//! Replaces the `golang.org/x/crypto/ssh` half of `tssh/ssh.go`, `login.go` and
//! `auth_method.go`.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use russh::client::{self, Handle, Msg};
use russh::keys::{self, PrivateKeyWithHashAlg, PublicKey};

use crate::config::ResolvedHost;

/// What `ssh` calls `StrictHostKeyChecking`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyPolicy {
    /// Refuse an unknown host key.
    Yes,
    /// Accept and record an unknown key, refuse a changed one (the default).
    AcceptNew,
    /// Accept anything.
    No,
}

impl HostKeyPolicy {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" => Some(Self::Yes),
            "accept-new" => Some(Self::AcceptNew),
            "no" | "false" | "off" => Some(Self::No),
            _ => None,
        }
    }
}

/// Everything a connection needs, assembled from the config file and the CLI.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_files: Vec<PathBuf>,
    /// `CertificateFile` entries, plus `<key>-cert.pub` per identity file.
    pub certificate_files: Vec<PathBuf>,
    pub host_key_policy: HostKeyPolicy,
    /// Injected password (tests); otherwise the user is prompted.
    pub password: Option<String>,
    /// Key passphrase from the config, so no prompt is needed.
    pub passphrase: Option<String>,
    /// `ProxyJump` list (`user@host:port,...`), nearest hop first.
    pub proxy_jump: Option<String>,
    /// `ProxyCommand` for this hop.
    pub proxy_command: Option<String>,
    /// `-A` or `ForwardAgent yes`: serve the ssh agent to the remote side.
    pub forward_agent: bool,
    /// `ServerAliveInterval` seconds; 0 disables the keepalive.
    pub server_alive_interval: u64,
    /// `ServerAliveCountMax`: unanswered keepalives before giving up.
    pub server_alive_count_max: usize,
    /// `-c` / `Ciphers` verbatim, `+`/`-`/`^` operator included.
    pub cipher_spec: Option<String>,
    /// `KexAlgorithms` verbatim.
    pub kex_spec: Option<String>,
    /// `--dns` or `~/.tssh.conf` `CustomDnsServer`: resolve the host with this
    /// server instead of the system resolver.
    pub dns: Option<crate::dnsq::Server>,
    /// `-4` / `-6`: only keep addresses of that family.
    pub ipv4_only: bool,
    pub ipv6_only: bool,
    /// The known_hosts files the verification and learning use.
    pub known_hosts: Vec<std::path::PathBuf>,
    /// The session owns the keep-alive task (Go semantics), so russh must not
    /// send its own; the `-N` path has no session and keeps russh's.
    pub keepalive_by_session: bool,
}

impl ConnectOptions {
    pub fn from_resolved(host: &ResolvedHost, host_key_policy: HostKeyPolicy) -> Self {
        Self {
            host: host.host_name.clone(),
            port: host.port,
            user: host.user.clone(),
            identity_files: host
                .identity_files
                .iter()
                .map(|path| crate::config::expand_home(path))
                .collect(),
            certificate_files: host
                .certificate_files
                .iter()
                .map(|path| crate::config::expand_home(path))
                .collect(),
            host_key_policy,
            password: host.password.clone(),
            passphrase: host.passphrase.clone(),
            proxy_jump: host.proxy_jump.clone(),
            proxy_command: host.proxy_command.clone(),
            forward_agent: host.forward_agent.unwrap_or(false),
            server_alive_interval: host.server_alive_interval,
            server_alive_count_max: host.server_alive_count_max,
            cipher_spec: host.cipher_spec.clone(),
            kex_spec: host.kex_spec.clone(),
            dns: host.dns.clone(),
            ipv4_only: host.ipv4_only,
            ipv6_only: host.ipv6_only,
            // Filled by the caller: it needs the config file and the alias.
            known_hosts: Vec::new(),
            keepalive_by_session: true,
        }
    }
}

/// Port of Go's `ssh.ClientConfig.HostKeyCallback`: known_hosts first, then the
/// configured policy for unknown keys.
pub struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    /// `UserKnownHostsFile` / `GlobalKnownHostsFile`, resolved once.
    known_hosts: Vec<std::path::PathBuf>,
    /// Targets for the `-R` forwards, keyed by what the server bound.
    remote_forwards: Arc<crate::forward::RemoteForwards>,
}

impl client::Handler for ClientHandler {
    type Error = anyhow::Error;

    /// A connection arrived on a remote forward: dial the local target and pump.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let port = u16::try_from(connected_port).unwrap_or(0);
        let Some((host, host_port)) = self.remote_forwards.lookup(connected_address, port) else {
            eprintln!("tssh: no forward for the server's {connected_address}:{connected_port}");
            let _ = channel.close().await;
            return Ok(());
        };
        tokio::spawn(async move {
            match tokio::net::TcpStream::connect((host.as_str(), host_port)).await {
                Ok(socket) => crate::forward::pump(channel, socket).await,
                Err(err) => {
                    eprintln!("tssh: remote forward cannot reach {host}:{host_port}: {err}");
                }
            }
        });
        Ok(())
    }

    /// `-A`: the server opened an agent channel; hand it the local agent.
    /// `-X`/`-Y`: the server opened an X11 channel; rewrite the cookie and
    /// pipe it to the local X server.
    async fn server_channel_open_x11(
        &mut self,
        channel: russh::Channel<Msg>,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        match crate::x11::current() {
            Some(session) => {
                tokio::spawn(Arc::clone(session).serve(channel));
            }
            None => {
                let _ = channel.close().await;
            }
        }
        Ok(())
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<Msg>,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        tokio::spawn(async move {
            match agent_stream(false).await {
                Some(stream) => {
                    let mut stream = stream;
                    let mut remote = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut remote).await;
                }
                None => {
                    eprintln!("tssh: agent forwarding requested but there is no local agent");
                    let _ = channel.close().await;
                }
            }
        });
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        let (host, port) = (self.host.clone(), self.port);
        match crate::knownhosts::check(&host, port, server_public_key, &self.known_hosts) {
            crate::knownhosts::KnownHost::Known => Ok(true),
            crate::knownhosts::KnownHost::Unknown => match self.policy {
                HostKeyPolicy::Yes => Err(anyhow!(
                    "host key verification failed for {host}:{port}: unknown key \
                     and StrictHostKeyChecking=yes"
                )),
                HostKeyPolicy::No => Ok(true),
                HostKeyPolicy::AcceptNew => {
                    eprintln!(
                        "Warning: Permanently added '[{host}]:{port}' ({}) to the list of known hosts.",
                        server_public_key.algorithm()
                    );
                    crate::knownhosts::learn(&host, port, server_public_key, &self.known_hosts);
                    Ok(true)
                }
            },
            crate::knownhosts::KnownHost::Changed { path, line } => Err(anyhow!(
                "host key verification failed for {host}:{port}: the key changed \
                 ({} line {line}); remove that line to trust the new key",
                path.display()
            )),
        }
    }
}

/// A connected, authenticated client with an open session channel.
pub struct SshConnection {
    /// Shared with the forwarding tasks; russh's handle is not cloneable.
    pub handle: Arc<Handle<ClientHandler>>,
    pub channel: russh::Channel<Msg>,
    /// Jump hosts stay alive for as long as the session does: the target's
    /// transport runs inside their channels.
    _jumps: Vec<Handle<ClientHandler>>,
}

impl SshConnection {
    /// Connects, verifies the host keys, authenticates, and opens a session.
    ///
    /// With `ProxyJump` the connection is built hop by hop: SSH to the first
    /// jump host, then a `direct-tcpip` channel to the next one, and finally to
    /// the target. `ProxyCommand` replaces the TCP connect of the first hop.
    pub async fn open(
        options: &ConnectOptions,
        config_file: &crate::config::SshConfigFile,
        verbose: bool,
        remote_binds: &[(String, u16)],
        remote_forwards: &Arc<crate::forward::RemoteForwards>,
    ) -> Result<Self> {
        let jumps = jump_targets(options, config_file)?;

        let client_config = Arc::new(client::Config {
            // `-c` / `Ciphers`, `KexAlgorithms`: applied on top of russh's
            // defaults, the way Go's `setupAlgorithmsConfig` does it.
            preferred: preferred_algorithms(options)?,
            // `ServerAliveInterval` keepalives, like Go's keep-alive goroutine
            // (minus the RTT title, which needs a timed request of our own).
            keepalive_interval: (options.server_alive_interval > 0
                && !options.keepalive_by_session)
                .then(|| std::time::Duration::from_secs(options.server_alive_interval)),
            keepalive_max: options.server_alive_count_max.max(1),
            inactivity_timeout: None,
            ..Default::default()
        });

        if verbose {
            for hop in &jumps {
                eprintln!("tssh: jump host {}", target_of(hop));
            }
            eprintln!(
                "tssh: connecting to {} as {}",
                target_of(options),
                options.user
            );
        }

        let mut handles: Vec<Handle<ClientHandler>> = Vec::new();

        // hops first, then the target: the first entry is dialled directly (or
        // through ProxyCommand), every later one rides the previous connection.
        let mut chain = jumps;
        chain.push(options.clone());
        let first = chain.remove(0);

        let mut current =
            Some(connect_first(&client_config, &first, verbose, remote_forwards).await?);
        if let Some(handle) = current.as_mut() {
            authenticate(handle, &first, verbose).await?;
        }

        for target in &chain {
            let channel = current
                .as_ref()
                .expect("current connection")
                .channel_open_direct_tcpip(
                    target.host.clone(),
                    u32::from(target.port),
                    "127.0.0.1",
                    0,
                )
                .await
                .with_context(|| format!("open a channel to {}", target_of(target)))?;

            let previous = current.take().expect("current connection");
            let mut next = client::connect_stream(
                Arc::clone(&client_config),
                channel.into_stream(),
                handler_for(target, remote_forwards),
            )
            .await
            .with_context(|| format!("handshake with {}", target_of(target)))?;
            authenticate(&mut next, target, verbose).await?;
            if verbose {
                eprintln!("tssh: connected {}", target_of(target));
            }
            handles.push(previous);
            current = Some(next);
        }

        let mut handle = current.expect("current connection");

        // Remote forwards must be registered while this handle is still ours to
        // borrow mutably; afterwards it is shared with the forwarding tasks.
        for (address, port) in remote_binds {
            let bound = handle
                .tcpip_forward(address.clone(), u32::from(*port))
                .await
                .with_context(|| format!("the server refused to listen on {address}:{port}"))?;
            if verbose {
                eprintln!("tssh: remote {address}:{bound} accepted");
            }
        }

        let channel = handle
            .channel_open_session()
            .await
            .context("open session")?;
        Ok(Self {
            handle: Arc::new(handle),
            channel,
            _jumps: handles,
        })
    }
}

fn target_of(options: &ConnectOptions) -> String {
    format!("{}:{}", options.host, options.port)
}

fn handler_for(
    target: &ConnectOptions,
    remote_forwards: &Arc<crate::forward::RemoteForwards>,
) -> ClientHandler {
    ClientHandler {
        host: target.host.clone(),
        port: target.port,
        policy: target.host_key_policy,
        known_hosts: target.known_hosts.clone(),
        remote_forwards: Arc::clone(remote_forwards),
    }
}

/// First hop: `ProxyCommand` when configured, otherwise a plain TCP connect.
async fn connect_first(
    config: &Arc<client::Config>,
    target: &ConnectOptions,
    verbose: bool,
    remote_forwards: &Arc<crate::forward::RemoteForwards>,
) -> Result<Handle<ClientHandler>> {
    if let Some(command) = &target.proxy_command {
        if verbose {
            eprintln!("tssh: ProxyCommand {command}");
        }
        let stream =
            crate::proxy::ProxyStream::spawn(command, &target.host, target.port, &target.user)
                .await?;
        return client::connect_stream(
            Arc::clone(config),
            stream,
            handler_for(target, remote_forwards),
        )
        .await
        .with_context(|| format!("handshake through ProxyCommand with {}", target_of(target)));
    }

    dial_with_dns(config, target, remote_forwards).await
}

/// Go `setDNS`: when a custom server is configured, ask it for the host's
/// addresses and dial those, instead of leaving the name to the system.
async fn dial_with_dns(
    config: &Arc<client::Config>,
    target: &ConnectOptions,
    remote_forwards: &Arc<crate::forward::RemoteForwards>,
) -> Result<Handle<ClientHandler>> {
    let addresses = match &target.dns {
        // A literal address never needs the resolver.
        Some(server) if target.host.parse::<std::net::IpAddr>().is_err() => {
            // Go replaces the whole resolver, so a failure fails the connection
            // instead of silently falling back to the system one.
            crate::dnsq::lookup_addresses(server, &target.host, std::time::Duration::from_secs(5))
                .with_context(|| format!("{server} lookup for {}", target.host))?
        }
        _ => Vec::new(),
    };
    let addresses: Vec<std::net::IpAddr> = addresses
        .into_iter()
        .filter(|address| {
            if target.ipv4_only {
                address.is_ipv4()
            } else if target.ipv6_only {
                address.is_ipv6()
            } else {
                true
            }
        })
        .collect();

    if addresses.is_empty() {
        if target.dns.is_some() && target.host.parse::<std::net::IpAddr>().is_err() {
            anyhow::bail!("{} has no A or AAAA record", target.host);
        }
        return client::connect(
            Arc::clone(config),
            (target.host.as_str(), target.port),
            handler_for(target, remote_forwards),
        )
        .await
        .with_context(|| format!("connect to {}", target_of(target)));
    }

    let mut last: Option<anyhow::Error> = None;
    for address in addresses {
        match client::connect(
            Arc::clone(config),
            (address, target.port),
            handler_for(target, remote_forwards),
        )
        .await
        {
            Ok(handle) => return Ok(handle),
            Err(err) => last = Some(anyhow!(err)),
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("connect to {}", target_of(target))))
}

/// Go `modifyAlgorithmList`: `+` appends, `^` prepends, `-` removes (wildcards
/// allowed), anything else replaces the whole list.
fn modify_algorithm_list(base: &[String], spec: &str) -> Result<Vec<String>> {
    let (operator, list) = match spec.chars().next() {
        Some(op @ ('+' | '-' | '^')) => (op, &spec[1..]),
        _ => ('=', spec),
    };
    let elements: Vec<String> = list
        .split(',')
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();

    let unique = |items: Vec<String>| {
        let mut seen = std::collections::HashSet::new();
        items
            .into_iter()
            .filter(|item| seen.insert(item.clone()))
            .collect::<Vec<String>>()
    };

    Ok(match operator {
        '+' => {
            let mut items = base.to_vec();
            items.extend(elements);
            unique(items)
        }
        '^' => {
            let mut items = elements;
            items.extend_from_slice(base);
            unique(items)
        }
        '-' => {
            if elements.is_empty() {
                return Ok(base.to_vec());
            }
            let pattern = elements
                .iter()
                .map(|item| format!("(^{}$)", crate::expect::wildcard_to_regexp(item)))
                .collect::<Vec<_>>()
                .join("|");
            let regex = regex_lite::Regex::new(&pattern)
                .with_context(|| format!("compile algorithm pattern [{pattern}]"))?;
            base.iter()
                .filter(|item| !regex.is_match(item))
                .cloned()
                .collect()
        }
        _ => elements,
    })
}

/// `-c` / `Ciphers` and `KexAlgorithms`, resolved against russh's defaults.
fn preferred_algorithms(options: &ConnectOptions) -> Result<russh::Preferred> {
    let mut preferred = russh::Preferred::default();

    if let Some(spec) = options.cipher_spec.as_deref().filter(|s| !s.is_empty()) {
        let base: Vec<String> = preferred
            .cipher
            .iter()
            .map(|name| name.as_ref().to_string())
            .collect();
        let chosen = modify_algorithm_list(&base, spec)?;
        let mut names = Vec::with_capacity(chosen.len());
        for name in chosen {
            let cipher = russh::cipher::Name::try_from(name.as_str())
                .map_err(|_| anyhow!("unsupported cipher [{name}]"))?;
            names.push(cipher);
        }
        if names.is_empty() {
            anyhow::bail!("no cipher left after applying [{spec}]");
        }
        preferred.cipher = std::borrow::Cow::Owned(names);
    }

    if let Some(spec) = options.kex_spec.as_deref().filter(|s| !s.is_empty()) {
        let base: Vec<String> = preferred
            .kex
            .iter()
            .map(|name| name.as_ref().to_string())
            .collect();
        let chosen = modify_algorithm_list(&base, spec)?;
        let mut names = Vec::with_capacity(chosen.len());
        for name in chosen {
            let kex = russh::kex::Name::try_from(name.as_str())
                .map_err(|_| anyhow!("unsupported key exchange [{name}]"))?;
            names.push(kex);
        }
        if names.is_empty() {
            anyhow::bail!("no key exchange left after applying [{spec}]");
        }
        preferred.kex = std::borrow::Cow::Owned(names);
    }

    Ok(preferred)
}

/// Expands `ProxyJump` (`user@host:port,user@host:port` or the config's
/// `ProxyJump`) into resolved targets, nearest first.
fn jump_targets(
    options: &ConnectOptions,
    config_file: &crate::config::SshConfigFile,
) -> Result<Vec<ConnectOptions>> {
    let Some(jump) = options.proxy_jump.as_deref() else {
        return Ok(Vec::new());
    };
    if jump.trim().eq_ignore_ascii_case("none") || jump.trim().is_empty() {
        return Ok(Vec::new());
    }

    let mut targets = Vec::new();
    for hop in jump.split(',') {
        let hop = hop.trim();
        if hop.is_empty() {
            continue;
        }
        let resolved = config_file
            .resolve(hop, &crate::args::Args::default())
            .with_context(|| format!("resolve jump host [{hop}]"))?;
        targets.push(ConnectOptions::from_resolved(
            &resolved,
            options.host_key_policy,
        ));
    }
    Ok(targets)
}

/// Key files, then the ssh agent, then a password prompt — the order `ssh` uses
/// when `PreferredAuthentications` is not set.
///
/// Nothing is prompted for unless it is really needed: a passphrase only for an
/// *encrypted* key, a password only when the server still offers that method.
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    verbose: bool,
) -> Result<()> {
    let mut remaining: Option<Vec<String>> = None;

    for path in candidate_keys(options) {
        if !path.exists() {
            continue;
        }
        let key = match keys::load_secret_key(&path, None) {
            Ok(key) => key,
            Err(keys::Error::KeyIsEncrypted) => {
                match load_encrypted_key(&path, options, verbose).await {
                    Some(key) => key,
                    None => continue,
                }
            }
            Err(err) => {
                if verbose {
                    eprintln!("tssh: key {} unusable: {err}", path.display());
                }
                continue;
            }
        };
        if verbose {
            eprintln!("tssh: trying key {}", path.display());
        }
        match publickey(handle, options, key.clone()).await? {
            client::AuthResult::Success => return Ok(()),
            client::AuthResult::Failure {
                remaining_methods, ..
            } => {
                if verbose {
                    eprintln!(
                        "tssh: server rejected {} (server accepts: {})",
                        path.display(),
                        methods(&remaining_methods).join(", ")
                    );
                }
                remaining = Some(methods(&remaining_methods));
            }
        }

        // Go `appendSignerCerts`: the same key can also speak as a certificate
        // (`CertificateFile`, and OpenSSH's implicit `<key>-cert.pub`).
        for cert in certificate_candidates(options, &path) {
            let certificate = match load_certificate(&cert, &key) {
                Ok(certificate) => certificate,
                Err(err) => {
                    if verbose {
                        eprintln!("tssh: certificate {} unusable: {err}", cert.display());
                    }
                    continue;
                }
            };
            if verbose {
                eprintln!("tssh: trying certificate {}", cert.display());
            }
            match cert_publickey(handle, options, key.clone(), certificate).await? {
                client::AuthResult::Success => return Ok(()),
                client::AuthResult::Failure {
                    remaining_methods, ..
                } => {
                    remaining = Some(methods(&remaining_methods));
                }
            }
        }
    }

    if let Some(agent) = agent_client(verbose).await
        && try_agent(agent, handle, options, verbose, &mut remaining).await?
    {
        return Ok(());
    }

    // keyboard-interactive is what 2FA and OTP servers use (Go `login.go`'s
    // auth chain). Try it when the server offers it.
    if offers_keyboard_interactive(&remaining)
        && keyboard_interactive(handle, options, verbose).await?
    {
        return Ok(());
    }

    // Ask for a password only when the server still accepts one.
    if let Some(methods) = &remaining
        && !methods.iter().any(|method| method == "password")
    {
        return Err(anyhow!(
            "authentication failed (the server accepts: {})",
            methods.join(", ")
        ));
    }

    let password = match &options.password {
        Some(password) => password.clone(),
        None => prompt(&format!("{}@{}'s password: ", options.user, options.host))?,
    };
    match handle
        .authenticate_password(options.user.clone(), password)
        .await
        .context("password authentication")?
    {
        client::AuthResult::Success => Ok(()),
        client::AuthResult::Failure {
            remaining_methods, ..
        } => Err(anyhow!(
            "password authentication failed (the server still accepts: {})",
            methods(&remaining_methods).join(", ")
        )),
    }
}

/// An encrypted key: the configured `Passphrase` is tried first (Go
/// `getSecretConfig`), and only then is the user asked.
async fn load_encrypted_key(
    path: &std::path::Path,
    options: &ConnectOptions,
    verbose: bool,
) -> Option<keys::PrivateKey> {
    if let Some(passphrase) = &options.passphrase {
        match keys::load_secret_key(path, Some(passphrase)) {
            Ok(key) => return Some(key),
            Err(err) => {
                if verbose {
                    eprintln!(
                        "tssh: passphrase from the config did not open {}: {err}",
                        path.display()
                    );
                }
            }
        }
    }
    let passphrase = prompt(&format!("Enter passphrase for {}: ", path.display())).ok()?;
    match keys::load_secret_key(path, Some(&passphrase)) {
        Ok(key) => Some(key),
        Err(err) => {
            if verbose {
                eprintln!("tssh: key {} unusable: {err}", path.display());
            }
            None
        }
    }
}

/// True when the server lists `keyboard-interactive`, or when it has not told
/// us anything yet (the first attempt's `remaining_methods` is empty).
fn offers_keyboard_interactive(remaining: &Option<Vec<String>>) -> bool {
    match remaining {
        Some(methods) => methods
            .iter()
            .any(|method| method == "keyboard-interactive"),
        None => true,
    }
}

/// `keyboard-interactive`: the server asks, we answer, repeat until it decides.
async fn keyboard_interactive(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    verbose: bool,
) -> Result<bool> {
    use russh::client::KeyboardInteractiveAuthResponse as Response;

    let mut response = handle
        .authenticate_keyboard_interactive_start(options.user.clone(), None::<String>)
        .await
        .context("keyboard-interactive authentication")?;
    loop {
        match response {
            Response::Success => return Ok(true),
            Response::Failure { .. } => return Ok(false),
            Response::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                if verbose || !name.is_empty() {
                    if !name.is_empty() {
                        eprintln!("{name}");
                    }
                    if !instructions.is_empty() {
                        eprintln!("{instructions}");
                    }
                }
                let mut answers = Vec::with_capacity(prompts.len());
                for prompt in &prompts {
                    answers.push(ask(&prompt.prompt, prompt.echo)?);
                }
                response = handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .context("keyboard-interactive response")?;
            }
        }
    }
}

/// A single answer: `echo` decides whether the terminal shows what is typed.
fn ask(text: &str, echo: bool) -> Result<String> {
    // Go `getKeyboardInput` + `getStderrOutput`: the question goes to the real
    // console, so a piped stdin (scp -S tssh) can still be answered.
    let mut console = crate::prompt::Console::open()
        .with_context(|| format!("cannot answer \"{text}\": no console available"))?;
    console.write(text)?;
    let answer = if echo {
        console.read_line()
    } else {
        console.read_secret()
    };
    answer.context("read answer")
}

/// A single public-key attempt.
async fn publickey(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    key: keys::PrivateKey,
) -> Result<client::AuthResult> {
    let hash_alg = handle.best_supported_rsa_hash().await?.flatten();
    handle
        .authenticate_publickey(
            options.user.clone(),
            PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg),
        )
        .await
        .context("public key authentication")
}

/// The certificates to try for one key: the configured `CertificateFile`
/// entries plus OpenSSH's implicit `<key path>-cert.pub`.
fn certificate_candidates(options: &ConnectOptions, key: &std::path::Path) -> Vec<PathBuf> {
    let mut files = options.certificate_files.clone();
    let implicit = PathBuf::from(format!("{}-cert.pub", key.display()));
    if !files.contains(&implicit) {
        files.push(implicit);
    }
    files.into_iter().filter(|path| path.is_file()).collect()
}

/// Reads a `*-cert.pub`, and refuses one that was not issued for this key
/// (Go gets that check from `ssh.NewCertSigner`).
fn load_certificate(
    path: &std::path::Path,
    key: &keys::PrivateKey,
) -> Result<keys::ssh_key::Certificate> {
    let certificate = read_certificate(path)?;
    if certificate.public_key() != key.public_key().key_data() {
        anyhow::bail!(
            "certificate [{}] was not issued for this key",
            path.display()
        );
    }
    Ok(certificate)
}

fn read_certificate(path: &std::path::Path) -> Result<keys::ssh_key::Certificate> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read public certificate [{}]", path.display()))?;
    keys::ssh_key::Certificate::from_openssh(text.trim())
        .map_err(|err| anyhow!("parse public certificate [{}]: {err}", path.display()))
}

async fn cert_publickey(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    key: keys::PrivateKey,
    certificate: keys::ssh_key::Certificate,
) -> Result<client::AuthResult> {
    handle
        .authenticate_openssh_cert(options.user.clone(), Arc::new(key), certificate)
        .await
        .context("certificate authentication")
}

fn methods(set: &russh::MethodSet) -> Vec<String> {
    set.iter().map(String::from).collect()
}

/// `-i` files first, then the usual `~/.ssh/id_*` defaults.
fn candidate_keys(options: &ConnectOptions) -> Vec<PathBuf> {
    let mut keys = options.identity_files.clone();
    if let Some(home) = dirs::home_dir() {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa", "id_dsa"] {
            let path = home.join(".ssh").join(name);
            if !keys.contains(&path) {
                keys.push(path);
            }
        }
    }
    keys
}

/// Whatever stream the agent listens on, so one code path covers both platforms.
pub(crate) trait AgentIo:
    tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send
{
}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AgentIo for T {}
pub(crate) type AgentStream = Box<dyn AgentIo>;

/// The raw agent stream: `SSH_AUTH_SOCK` on Unix, the OpenSSH agent named pipe
/// on Windows (that is what the Windows `ssh-agent` service exposes).
///
/// Used both for key authentication and for `-A` forwarding.
pub(crate) async fn agent_stream(verbose: bool) -> Option<AgentStream> {
    #[cfg(unix)]
    {
        let path = match std::env::var("SSH_AUTH_SOCK") {
            Ok(path) if !path.is_empty() => path,
            _ => {
                if verbose {
                    eprintln!("tssh: no ssh agent (SSH_AUTH_SOCK is not set)");
                }
                return None;
            }
        };
        match tokio::net::UnixStream::connect(&path).await {
            Ok(stream) => Some(Box::new(stream) as AgentStream),
            Err(err) => {
                if verbose {
                    eprintln!("tssh: no ssh agent at {path}: {err}");
                }
                None
            }
        }
    }

    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        // The named pipe the Windows `ssh-agent` service creates.
        const PIPE: &str = r"\\.\pipe\openssh-ssh-agent";
        match ClientOptions::new().open(PIPE) {
            Ok(stream) => Some(Box::new(stream) as AgentStream),
            Err(err) => {
                if verbose {
                    eprintln!("tssh: no ssh agent on {PIPE}: {err}");
                }
                None
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = verbose;
        None
    }
}

/// The agent as a client, for key authentication.
async fn agent_client(
    verbose: bool,
) -> Option<russh::keys::agent::client::AgentClient<AgentStream>> {
    Some(russh::keys::agent::client::AgentClient::connect(
        agent_stream(verbose).await?,
    ))
}

async fn try_agent(
    mut agent: russh::keys::agent::client::AgentClient<AgentStream>,
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    verbose: bool,
    remaining: &mut Option<Vec<String>>,
) -> Result<bool> {
    let identities = match agent.request_identities().await {
        Ok(identities) => identities,
        Err(err) => {
            if verbose {
                eprintln!("tssh: agent identities failed: {err}");
            }
            return Ok(false);
        }
    };
    if verbose && identities.is_empty() {
        eprintln!("tssh: the ssh agent has no identities");
    }
    for identity in identities {
        if verbose {
            eprintln!("tssh: trying agent key {}", identity.algorithm());
        }
        let result = handle
            .authenticate_publickey_with(options.user.clone(), identity, None, &mut agent)
            .await;
        match result {
            Ok(client::AuthResult::Success) => return Ok(true),
            Ok(client::AuthResult::Failure {
                remaining_methods, ..
            }) => *remaining = Some(methods(&remaining_methods)),
            Err(err) => {
                if verbose {
                    eprintln!("tssh: agent key failed: {err}");
                }
            }
        }
    }
    Ok(false)
}

fn prompt(text: &str) -> Result<String> {
    let mut console = crate::prompt::Console::open()
        .context("cannot prompt for a passphrase or password: no console available")?;
    console.write(text)?;
    console.read_secret().context("read password")
}

#[cfg(test)]
mod algorithm_tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn operators_build_the_list_like_go() {
        let base = names(&["aes256-ctr", "aes128-ctr"]);
        assert_eq!(
            modify_algorithm_list(&base, "aes192-ctr").unwrap(),
            names(&["aes192-ctr"])
        );
        assert_eq!(
            modify_algorithm_list(&base, "+aes128-cbc").unwrap(),
            names(&["aes256-ctr", "aes128-ctr", "aes128-cbc"])
        );
        assert_eq!(
            modify_algorithm_list(&base, "^aes128-cbc").unwrap(),
            names(&["aes128-cbc", "aes256-ctr", "aes128-ctr"])
        );
        assert_eq!(
            modify_algorithm_list(&base, "-aes*").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            modify_algorithm_list(&base, "-aes128*").unwrap(),
            names(&["aes256-ctr"])
        );
        // Duplicates are dropped, order of first appearance kept.
        assert_eq!(
            modify_algorithm_list(&base, "+aes256-ctr").unwrap(),
            names(&["aes256-ctr", "aes128-ctr"])
        );
    }

    #[test]
    fn prefers_the_requested_cipher_and_rejects_unknown_ones() {
        let mut options = ConnectOptions {
            host: "web01".to_string(),
            port: 22,
            user: "dev".to_string(),
            identity_files: Vec::new(),
            certificate_files: Vec::new(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            password: None,
            passphrase: None,
            proxy_jump: None,
            proxy_command: None,
            forward_agent: false,
            server_alive_interval: 0,
            server_alive_count_max: 3,
            dns: None,
            ipv4_only: false,
            ipv6_only: false,
            known_hosts: Vec::new(),
            cipher_spec: Some("+aes128-ctr".to_string()),
            kex_spec: None,
            keepalive_by_session: true,
        };
        let preferred = preferred_algorithms(&options).unwrap();
        assert_eq!(
            preferred.cipher.last().map(|name| name.as_ref()),
            Some("aes128-ctr")
        );

        options.cipher_spec = Some("rot13".to_string());
        let err = preferred_algorithms(&options).unwrap_err().to_string();
        assert!(err.contains("unsupported cipher [rot13]"), "{err}");

        options.cipher_spec = None;
        options.kex_spec = Some("rot13".to_string());
        let err = preferred_algorithms(&options).unwrap_err().to_string();
        assert!(err.contains("unsupported key exchange [rot13]"), "{err}");
    }
}

#[cfg(test)]
mod certificate_tests {
    use super::*;

    #[test]
    fn an_implicit_certificate_path_is_tried() {
        let dir = std::env::temp_dir().join(format!(
            "tssh-cert-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("id_ed25519");
        std::fs::write(&key, "not a key").unwrap();
        let cert = dir.join("id_ed25519-cert.pub");
        std::fs::write(&cert, "ssh-ed25519-cert-v01@openssh.com AAAA\n").unwrap();

        let mut options = ConnectOptions {
            host: "web01".to_string(),
            port: 22,
            user: "dev".to_string(),
            identity_files: vec![key.clone()],
            certificate_files: Vec::new(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            password: None,
            passphrase: None,
            proxy_jump: None,
            proxy_command: None,
            forward_agent: false,
            server_alive_interval: 0,
            server_alive_count_max: 3,
            dns: None,
            ipv4_only: false,
            ipv6_only: false,
            known_hosts: Vec::new(),
            cipher_spec: None,
            kex_spec: None,
            keepalive_by_session: true,
        };
        assert_eq!(certificate_candidates(&options, &key), vec![cert.clone()]);

        // A file that is not a certificate is reported, not crashed on.
        let err = read_certificate(&cert).unwrap_err();
        assert!(
            err.to_string().contains("parse public certificate"),
            "{err}"
        );

        options.certificate_files = vec![dir.join("missing-cert.pub")];
        assert_eq!(certificate_candidates(&options, &key), vec![cert]);
    }
}
