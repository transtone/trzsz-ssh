//! SSH transport: connect, verify the host key, authenticate, open a session.
//! Replaces the `golang.org/x/crypto/ssh` half of `tssh/ssh.go`, `login.go` and
//! `auth_method.go`.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use russh::client::{self, Handle, Msg};
use russh::keys::{self, PrivateKeyWithHashAlg, PublicKey, ssh_key};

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
    pub host_key_policy: HostKeyPolicy,
    /// Injected password (tests); otherwise the user is prompted.
    pub password: Option<String>,
    /// `ProxyJump` list (`user@host:port,...`), nearest hop first.
    pub proxy_jump: Option<String>,
    /// `ProxyCommand` for this hop.
    pub proxy_command: Option<String>,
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
            host_key_policy,
            password: None,
            proxy_jump: host.proxy_jump.clone(),
            proxy_command: host.proxy_command.clone(),
        }
    }
}

/// Port of Go's `ssh.ClientConfig.HostKeyCallback`: known_hosts first, then the
/// configured policy for unknown keys.
pub struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
}

impl client::Handler for ClientHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        let (host, port) = (self.host.clone(), self.port);
        match keys::check_known_hosts(&host, port, server_public_key) {
            Ok(true) => Ok(true),
            Ok(false) => match self.policy {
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
                    let _ = keys::known_hosts::learn_known_hosts(&host, port, server_public_key);
                    Ok(true)
                }
            },
            Err(keys::Error::KeyChanged { line }) => Err(anyhow!(
                "host key verification failed for {host}:{port}: the key changed \
                 (known_hosts line {line}); remove that line to trust the new key"
            )),
            Err(err) => Err(anyhow!("check known_hosts failed: {err}")),
        }
    }
}

/// A connected, authenticated client with an open session channel.
pub struct SshConnection {
    pub handle: Handle<ClientHandler>,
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
    ) -> Result<Self> {
        let jumps = jump_targets(options, config_file)?;

        let client_config = Arc::new(client::Config {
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

        let mut current = Some(connect_first(&client_config, &first, verbose).await?);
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
                handler_for(target),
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

        let handle = current.expect("current connection");

        let channel = handle
            .channel_open_session()
            .await
            .context("open session")?;
        Ok(Self {
            handle,
            channel,
            _jumps: handles,
        })
    }
}

fn target_of(options: &ConnectOptions) -> String {
    format!("{}:{}", options.host, options.port)
}

fn handler_for(target: &ConnectOptions) -> ClientHandler {
    ClientHandler {
        host: target.host.clone(),
        port: target.port,
        policy: target.host_key_policy,
    }
}

/// First hop: `ProxyCommand` when configured, otherwise a plain TCP connect.
async fn connect_first(
    config: &Arc<client::Config>,
    target: &ConnectOptions,
    verbose: bool,
) -> Result<Handle<ClientHandler>> {
    if let Some(command) = &target.proxy_command {
        if verbose {
            eprintln!("tssh: ProxyCommand {command}");
        }
        let stream =
            crate::proxy::ProxyStream::spawn(command, &target.host, target.port, &target.user)
                .await?;
        return client::connect_stream(Arc::clone(config), stream, handler_for(target))
            .await
            .with_context(|| format!("handshake through ProxyCommand with {}", target_of(target)));
    }

    client::connect(
        Arc::clone(config),
        (target.host.as_str(), target.port),
        handler_for(target),
    )
    .await
    .with_context(|| format!("connect to {}", target_of(target)))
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
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    verbose: bool,
) -> Result<()> {
    for path in candidate_keys(options) {
        if !path.exists() {
            continue;
        }
        if verbose {
            eprintln!("tssh: trying key {}", path.display());
        }
        if try_key(handle, options, &path, None, verbose).await? {
            return Ok(());
        }
        // An encrypted key needs a passphrase: ask once.
        if let Ok(passphrase) = prompt(&format!("Enter passphrase for {}: ", path.display()))
            && try_key(handle, options, &path, Some(&passphrase), verbose).await?
        {
            return Ok(());
        }
    }

    if authenticate_with_agent(handle, options, verbose).await? {
        return Ok(());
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
        client::AuthResult::Failure { .. } => Err(anyhow!("authentication failed")),
    }
}

async fn try_key(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    path: &std::path::Path,
    passphrase: Option<&str>,
    verbose: bool,
) -> Result<bool> {
    let key = match keys::load_secret_key(path, passphrase) {
        Ok(key) => Arc::new(key),
        Err(err) => {
            if verbose {
                eprintln!("tssh: key {} unusable: {err}", path.display());
            }
            return Ok(false);
        }
    };
    let hash_alg = handle.best_supported_rsa_hash().await?.flatten();
    let result = handle
        .authenticate_publickey(
            options.user.clone(),
            PrivateKeyWithHashAlg::new(key, hash_alg),
        )
        .await;
    Ok(matches!(result, Ok(client::AuthResult::Success)))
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

#[cfg(unix)]
async fn authenticate_with_agent(
    handle: &mut Handle<ClientHandler>,
    options: &ConnectOptions,
    verbose: bool,
) -> Result<bool> {
    use russh::keys::agent::client::AgentClient;

    let mut agent = match AgentClient::connect_env().await {
        Ok(agent) => agent,
        Err(err) => {
            if verbose {
                eprintln!("tssh: no ssh agent: {err}");
            }
            return Ok(false);
        }
    };
    let identities = match agent.request_identities().await {
        Ok(identities) => identities,
        Err(err) => {
            if verbose {
                eprintln!("tssh: agent identities failed: {err}");
            }
            return Ok(false);
        }
    };
    for identity in identities {
        if verbose {
            eprintln!("tssh: trying agent key {}", identity.algorithm());
        }
        let result = handle
            .authenticate_publickey_with(options.user.clone(), identity, None, &mut agent)
            .await;
        if matches!(result, Ok(client::AuthResult::Success)) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(unix))]
async fn authenticate_with_agent(
    _handle: &mut Handle<ClientHandler>,
    _options: &ConnectOptions,
    _verbose: bool,
) -> Result<bool> {
    // Pageant support is a later step (Go uses github.com/trzsz/pageant).
    Ok(false)
}

fn prompt(text: &str) -> Result<String> {
    use std::io::IsTerminal;
    use std::io::Write;
    if !std::io::stdin().is_terminal() {
        return Err(anyhow!(
            "cannot prompt for a passphrase or password: stdin is not a tty"
        ));
    }
    let mut stderr = std::io::stderr();
    write!(stderr, "{text}")?;
    stderr.flush()?;
    rpassword::read_password().context("read password")
}

/// Algorithm name, for the debug output.
pub fn key_algorithm(key: &ssh_key::PublicKey) -> String {
    key.algorithm().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_policy_parses_the_ssh_spellings() {
        assert_eq!(HostKeyPolicy::parse("yes"), Some(HostKeyPolicy::Yes));
        assert_eq!(HostKeyPolicy::parse("YES"), Some(HostKeyPolicy::Yes));
        assert_eq!(
            HostKeyPolicy::parse("accept-new"),
            Some(HostKeyPolicy::AcceptNew)
        );
        assert_eq!(HostKeyPolicy::parse("no"), Some(HostKeyPolicy::No));
        assert_eq!(HostKeyPolicy::parse("off"), Some(HostKeyPolicy::No));
        assert_eq!(HostKeyPolicy::parse("whatever"), None);
    }

    #[test]
    fn connect_options_expand_the_home_directory() {
        let host = ResolvedHost {
            alias: "web".to_string(),
            host_name: "10.0.0.5".to_string(),
            user: "deploy".to_string(),
            port: 2222,
            identity_files: vec![PathBuf::from("~/.ssh/id_ed25519")],
            proxy_jump: None,
            proxy_command: None,
        };
        let options = ConnectOptions::from_resolved(&host, HostKeyPolicy::AcceptNew);
        assert_eq!(options.user, "deploy");
        assert_eq!(options.port, 2222);
        assert_eq!(options.identity_files.len(), 1);
        assert!(!options.identity_files[0].to_string_lossy().starts_with('~'));
    }
}
