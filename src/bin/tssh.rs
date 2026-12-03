//! `tssh` entry point: parse the CLI, resolve the destination and run the
//! session.

use std::process::ExitCode;

use clap::Parser;

use anyhow::Context;

use tssh::args::Args;
use tssh::config::SshConfigFile;
use tssh::session::{self, SessionOptions};
use tssh::ssh::{ConnectOptions, HostKeyPolicy, SshConnection};
use tssh::version;

fn main() -> ExitCode {
    // Go `setupVirtualTerminal`: VT output processing, no newline auto-return and
    // UTF-8 code pages, restored on the way out. The VT *input* bit is switched
    // per mode instead (see `console`).
    let _console = tssh::console::ConsoleSetup::apply();
    let args = Args::parse();

    if args.ver_short {
        println!("{}", version::short());
        return ExitCode::SUCCESS;
    }
    if args.ver_detailed {
        println!("{}", version::detailed());
        return ExitCode::SUCCESS;
    }
    if args.enc_secret {
        return match encode_secret() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("tssh: {err}");
                ExitCode::from(1)
            }
        };
    }

    match run(args) {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(err) => {
            // `{:#}` keeps the causes: "context: cause", like Go's `%v` on a
            // wrapped error, so a failed lookup still says why.
            eprintln!("tssh: {err:#}");
            ExitCode::from(1)
        }
    }
}

/// Go `execEncodeSecret`: ask once and print the encoded value.
fn encode_secret() -> anyhow::Result<()> {
    let mut console = tssh::prompt::Console::open()
        .context("cannot prompt for a secret: no console available")?;
    console.write("Password or secret to be encoded: ")?;
    let secret = console.read_secret().context("read the secret")?;
    if secret.is_empty() {
        anyhow::bail!("empty password or secret");
    }
    let encoded = tssh::secret::encode(secret.as_bytes())?;
    println!("Encoded secret for configuration: {encoded}");
    Ok(())
}

fn run_new_host(args: &Args) -> anyhow::Result<i32> {
    let default = args.config_file.as_deref().map(std::path::Path::new);
    let (host, login) = tssh::newhost::run(default)?;
    if login {
        // Log straight into the new alias, using the config we just wrote.
        let mut args = args.clone();
        args.new_host = false;
        args.destination = Some(host.alias.clone());
        args.config_file = Some(host.config_path.display().to_string());
        return run(args);
    }
    Ok(0)
}

fn run(mut args: Args) -> anyhow::Result<i32> {
    // `-f` implies `-n`: a background session has nobody to type into it.
    if args.background {
        args.no_command = true;
    }
    // `--new-host` is a standalone tool: prompt, write the config, maybe log in.
    if args.new_host {
        return run_new_host(&args);
    }

    // `~/.tssh.conf` first: it can name the ssh config file, the language and the
    // picker's look, all of which the rest of the startup asks for.
    let user_config = tssh::userconf::global();
    if args.debug {
        eprintln!("tssh: user config {user_config:?}");
    }
    let config = if user_config.disables_ssh_config() {
        // Go `ConfigPath = none`: run with no ssh config at all.
        SshConfigFile::empty()
    } else {
        let file = args.config_file.clone().or_else(|| {
            user_config
                .ssh_config_path()
                .map(|path| path.to_string_lossy().into_owned())
        });
        // Go `ExConfigPath`: an ssh_config-format file whose values win over
        // the main config (saved passwords, per-host overrides).
        SshConfigFile::load(file.as_deref())?.with_extra(user_config.ex_config_path().as_deref())
    };

    if args.list_hosts {
        // Go `execListHosts`: a JSON array of hosts, not plain names.
        // (Go also dumps a full `Args` object per host; that carries nothing a
        // caller can use and is left out on purpose.)
        let hosts = host_items(&config, &args)
            .into_iter()
            .map(|item| ListedHost {
                alias: item.alias,
                host: item.host,
                port: item.port.to_string(),
                user: item.user,
                identity_file: item.identity_file,
                proxy_command: item.proxy_command,
                proxy_jump: item.proxy_jump,
                remote_command: item.remote_command,
                group_labels: item.group_labels,
            })
            .collect::<Vec<_>>();
        println!("{}", serde_json::to_string_pretty(&hosts)?);
        return Ok(0);
    }

    let mut destination = match args.destination.clone() {
        Some(destination) => destination,
        None => {
            // No destination: show the picker, like tssh does. It needs a real
            // terminal on both ends, unless a frame is being dumped on purpose.
            use std::io::IsTerminal;
            let dumping = std::env::var_os("TSSH_PICKER_DUMP").is_some();
            if !dumping && (!std::io::stdin().is_terminal() || !std::io::stdout().is_terminal()) {
                anyhow::bail!("no destination given (try `tssh --help`)");
            }
            let items = host_items(&config, &args);
            let mut style = tssh::picker::PickerStyle::from_user_config(user_config);
            // Go only offers marking hosts when a terminal manager can open them.
            style.multi_select = tssh::tmgr::available();
            match tssh::picker::pick(items, style)? {
                tssh::picker::Choice::Host(host) => host,
                // `Space`/`x`: one pane or window per marked host, then done.
                tssh::picker::Choice::Hosts(hosts) => {
                    tssh::tmgr::open_terminals(&hosts, tssh::tmgr::OpenType::Default);
                    return Ok(0);
                }
                tssh::picker::Choice::Cancelled => return Ok(0),
            }
        }
    };

    // Go `predictDestination`: a destination that is not a host but matches
    // some hosts by keyword opens the picker with that keyword typed in.
    if let Some(alias) = predict_destination(&config, &args, user_config, &destination) {
        destination = alias;
    }

    let unimplemented = args.unimplemented_flags();
    if !unimplemented.is_empty() {
        anyhow::bail!(
            "not implemented yet: {} (the Rust port is in progress)",
            unimplemented.join(", ")
        );
    }

    let host = config.resolve(&destination, &args)?;

    // Go `execControlCmd`: `-O check|exit|stop` only talks to the master.
    if let Some(command) = args.control_cmd.as_deref() {
        return run_control_command(&args, &config, &host, &destination, command);
    }

    // Go `-f`: hand the job to a detached copy of ourselves, then return.
    if let Some(code) = spawn_background(&args)? {
        return Ok(code);
    }

    // Go `--reconnect`: a tiny supervisor that restarts the child on Enter.
    if let Some(code) = reconnect_loop(&args, &destination)? {
        return Ok(code);
    }
    if args.debug {
        eprintln!("tssh: resolved {}", host.target());
        eprintln!("tssh: identity files {:?}", host.identity_files);
        if host.password.is_some() {
            // The value itself is never printed.
            eprintln!("tssh: password taken from the extended config");
        }
        if let Some(jump) = &host.proxy_jump {
            eprintln!("tssh: proxy jump {jump}");
        }
        if let Some(command) = &host.proxy_command {
            eprintln!("tssh: proxy command {command}");
        }
    }

    let policy = host_key_policy(&config, &host.alias, &args);
    // Go `--remove-host-key`: clean the entry first, so a re-keyed server is not
    // rejected by the check below.
    let target = tssh::knownhosts::normalize(&host.host_name, host.port);
    tssh::knownhosts::remove_requested(&args, &config, &host.alias, &target)?;
    let mut options = ConnectOptions::from_resolved(&host, policy);
    // `-o UserKnownHostsFile` / `GlobalKnownHostsFile`, resolved once for both
    // verification and learning.
    options.known_hosts = tssh::knownhosts::verification_files(&config, &host.alias, &args);
    // `-N` never starts a session, so russh keeps the keep-alive there.
    options.keepalive_by_session = !args.no_command;
    let command = command_line(&args, &host)?;
    // Parsed before connecting, so a typo fails fast.
    let remote_binds = remote_bind_list(&args)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let remote_forwards = std::sync::Arc::new(tssh::forward::RemoteForwards::default());
        let connection = SshConnection::open(
            &options,
            &config,
            args.debug,
            &remote_binds,
            &remote_forwards,
        )
        .await?;

        // Installing a tool replaces the session entirely (Go `execInstall*`).
        if args.install_trzsz || args.install_tsshd {
            let tool = if args.install_trzsz {
                tssh::install::Tool::Trzsz
            } else {
                tssh::install::Tool::Tsshd
            };
            let mut connection = connection;
            return match tssh::install::install(&mut connection, &args, tool).await {
                Ok(()) => Ok(0),
                Err(err) => {
                    eprintln!("tssh: {err}");
                    Ok(1)
                }
            };
        }

        // `-W` borrows stdin and stdout for the channel, so nothing else runs.
        if let Some(target) = &args.stdio_forward {
            return tssh::forward::stdio(&connection.handle, target).await;
        }

        let _tasks = tssh::forward::start(&connection.handle, &args, remote_forwards).await?;

        // `-N`: forwards only, no shell or command.
        if args.no_command {
            eprintln!("tssh: no command, forwards only (Ctrl-C to quit)");
            wait_for_ctrl_c().await;
            return Ok(0);
        }

        // `SetTerminalTitle = yes`: the destination becomes the title.
        if title_shows_destination(user_config) {
            tssh::keepalive::set_terminal_title(&destination);
        }

        session::run(
            connection,
            command,
            SessionOptions {
                force_tty: args.force_tty,
                disable_tty: args.disable_tty,
                upload_files: args.upload_file.clone(),
                download_path: args.download_path.clone(),
                zmodem: args.zmodem,
                // Go enables drag-and-drop uploads by default.
                drag_file: true,
                osc52: true,
                trace_log: args.trace_log,
                no_stdin: args.no_stdin,
                escape: tssh::escape::EscapeConfig::from_options(&args.option),
                forward_agent: (args.forward_agent || options.forward_agent)
                    && !args.no_forward_agent,
                subsystem: args.subsystem,
                expect: tssh::expect::ExpectConfig::from_lookup(
                    |key| config.ex_option(&destination, &args, key),
                    |key| config.ex_options(&destination, &args, key),
                ),
                // Go `trzsz.go`: `--relay` wins, otherwise a session with no GUI
                // (jump host, docker, tmux over ssh) relays for the real client.
                relay: args.relay || (!args.client && tssh::envcheck::is_no_gui()),
                expect_tokens: tssh::tokens::Tokens {
                    host: host.host_name.clone(),
                    port: host.port,
                    user: host.user.clone(),
                    destination: destination.clone(),
                    host_key_alias: config
                        .ex_option(&destination, &args, "HostKeyAlias")
                        .filter(|value| !value.is_empty()),
                    // `%j` is the nearest jump host, the last one dialled first.
                    jump_host: host
                        .proxy_jump
                        .as_deref()
                        .and_then(|jump| jump.split(',').next())
                        .map(str::trim)
                        .filter(|hop| !hop.is_empty())
                        .map(str::to_string),
                },
                // `-X` and `ForwardX11 yes` both turn forwarding on; `-Y` is
                // trusted forwarding, and `ForwardX11Trusted` decides otherwise.
                x11_forward: (args.x11_forward
                    || tssh::x11::config_wants_forward(host.x11_forward.as_deref()))
                    && !args.no_x11_forward,
                x11_trusted: args.x11_trusted,
                x11_trusted_config: host.x11_trusted.clone(),
                x11_timeout: host.x11_timeout.clone(),
                xauth_location: host.xauth_location.clone(),
                // `RequestTTY` and the environment options, straight from the config.
                request_tty: host.request_tty.clone(),
                send_env: host.send_env.clone(),
                set_env: host.set_env.clone(),
                // Go's keep-alive goroutine, with `ServerAliveAlways` and the
                // optional round trip in the terminal title.
                keepalive: (host.server_alive_interval > 0).then(|| tssh::keepalive::Config {
                    interval: host.server_alive_interval,
                    count_max: host.server_alive_count_max,
                    always: host.server_alive_always,
                    show_rtt: title_shows_rtt(user_config),
                    title: destination.clone(),
                }),
                ..SessionOptions::new()
            },
        )
        .await
    })
}

/// The addresses the server should listen on for `-R`.
fn remote_bind_list(args: &Args) -> anyhow::Result<Vec<(String, u16)>> {
    let mut binds = Vec::new();
    for spec in &args.remote_forward {
        if let tssh::forward::Forward::Remote { bind, port, .. } =
            tssh::forward::parse_forward(spec, args.gateway, true)?
        {
            binds.push((bind, port));
        }
    }
    Ok(binds)
}

/// Blocks until Ctrl-C, for `-N`.
async fn wait_for_ctrl_c() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let _ = ctrlc::set_handler(move || {
        if let Some(tx) = tx.take() {
            let _ = tx.send(());
        }
    });
    let _ = rx.await;
}

/// Go `background`: re-run ourselves with `TRZSZ-SSH-BACKGROUND=TRUE` and exit,
/// so the session outlives the terminal that started it. `Some(0)` means this
/// process was the parent and is done.
fn spawn_background(args: &Args) -> anyhow::Result<Option<i32>> {
    const MARKER: &str = "TRZSZ-SSH-BACKGROUND";
    if !args.background {
        return Ok(None);
    }
    if std::env::var(MARKER).is_ok_and(|value| value == "TRUE") {
        return Ok(None); // this is the child the parent spawned
    }
    let exe = std::env::current_exe().context("locate the tssh executable")?;
    std::process::Command::new(exe)
        // The destination was already resolved (picker included), so the copy
        // inherits the original words unchanged.
        .args(std::env::args_os().skip(1))
        .env(MARKER, "TRUE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        // Errors still reach the terminal that started us, like Go's
        // `cmd.Stderr = os.Stderr`.
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .context("run in background")?;
    Ok(Some(0))
}

/// Go `runWithReconnect`: run the child with `--reconnect` stripped, then ask
/// for Enter to run it again. `None` means "carry on in this process".
fn reconnect_loop(args: &Args, destination: &str) -> anyhow::Result<Option<i32>> {
    use std::io::IsTerminal;
    // Go only does this on a real terminal, and the child of `-f` has none.
    if !args.reconnect || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(None);
    }
    let exe = std::env::current_exe().context("locate the tssh executable")?;
    let mut argv: Vec<std::ffi::OsString> = std::env::args_os()
        .skip(1)
        .filter(|arg| arg.as_os_str() != "--reconnect")
        .collect();
    // The destination may have come from the picker or the fuzzy match, so it is
    // not always in the original words (Go `replaceOrAppendDest`).
    match args.destination.as_deref() {
        Some(original) => match argv.iter().position(|arg| arg == original) {
            Some(index) => argv[index] = destination.into(),
            None => argv.push(destination.into()),
        },
        None => argv.push(destination.into()),
    }

    loop {
        let status = std::process::Command::new(&exe)
            .args(&argv)
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .context("start the session")?
            .wait()
            .context("wait for the session")?;
        let code = if status.success() {
            0
        } else {
            status.code().unwrap_or(1)
        };
        if !prompt_restart(code)? {
            return Ok(Some(0));
        }
    }
}

/// Go `waitForEnter`: Enter restarts, Ctrl-C (or EOF, or a read error) stops.
fn prompt_restart(code: i32) -> anyhow::Result<bool> {
    use std::io::Write;
    let color = if code == 0 { "\x1b[32m" } else { "\x1b[31m" };
    let mut stdout = std::io::stdout();
    write!(
        stdout,
        "{color}[tssh child process exited with code {code}]\x1b[0m\r\n\
         Press Enter to restart and log in again, or Ctrl+C to exit.\r\n"
    )?;
    stdout.flush()?;

    let _raw = RawMode::enable();
    read_enter_or_ctrl_c()
}

/// Raw mode is required to see Ctrl-C as a byte instead of a signal.
struct RawMode;

impl RawMode {
    fn enable() -> Self {
        let _ = crossterm::terminal::enable_raw_mode();
        Self
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

fn read_enter_or_ctrl_c() -> anyhow::Result<bool> {
    use std::io::Read;
    let mut stdin = std::io::stdin();
    let mut buf = [0u8; 1];
    loop {
        match stdin.read(&mut buf) {
            Ok(0) | Err(_) => return Ok(false),
            Ok(_) => match buf[0] {
                b'\r' | b'\n' => return Ok(true),
                0x03 => return Ok(false),
                _ => {}
            },
        }
    }
}

/// Go `parseRemoteCommand`: the command line wins, `RemoteCommand` fills in when
/// there is none, and asking for both is an error (unless it is `none`).
fn command_line(args: &Args, host: &tssh::config::ResolvedHost) -> anyhow::Result<Option<String>> {
    let mut parts = Vec::new();
    if let Some(command) = &args.command {
        parts.push(command.clone());
    }
    parts.extend(args.arguments.iter().cloned());
    let cli = (!parts.is_empty()).then(|| parts.join(" "));
    match (cli, &host.remote_command) {
        (Some(_), Some(_)) => Err(anyhow::anyhow!(
            "cannot execute command-line and remote command"
        )),
        (Some(cli), None) => Ok(Some(cli)),
        (None, Some(remote)) => {
            // Go `expandTokens(command, param, "%CdhijkLlnpru")`.
            let tokens = tssh::tokens::Tokens {
                host: host.host_name.clone(),
                port: host.port,
                user: host.user.clone(),
                destination: host.alias.clone(),
                host_key_alias: None,
                jump_host: host
                    .proxy_jump
                    .as_deref()
                    .and_then(|jump| jump.split(',').next())
                    .map(str::trim)
                    .map(str::to_string),
            };
            let expanded = tokens
                .expand(remote, &Default::default())
                .map_err(|err| anyhow::anyhow!("expand RemoteCommand [{remote}]: {err}"))?;
            Ok(Some(expanded))
        }
        (None, None) => Ok(None),
    }
}

/// Go `predictDestination`: a destination that is neither a configured alias
/// nor a resolvable host, but does match some hosts by keyword, opens the
/// picker with that keyword typed in. Returns the chosen alias, if any.
fn predict_destination(
    config: &SshConfigFile,
    args: &Args,
    user: &tssh::userconf::UserConfig,
    destination: &str,
) -> Option<String> {
    use std::io::IsTerminal;
    // The picker needs a terminal, and `UseOpenSSHConfig` hands the decision to
    // `ssh -G`, which knows nothing about our alias list.
    if !std::io::stdin().is_terminal() || user.use_openssh_config.unwrap_or(false) {
        return None;
    }
    if !user.fuzzy_host_selection.unwrap_or(true) {
        return None;
    }
    // `user@host`, `host:port`, `[v6]`, an address or a pattern: real
    // destinations, not keywords.
    if destination
        .chars()
        .any(|ch| ".:[]@*?".contains(ch) || ch.is_ascii_digit())
    {
        return None;
    }
    if config.host_names().iter().any(|name| name == destination) {
        return None;
    }

    let items = host_items(config, args);
    let keywords: Vec<String> = destination
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let matches = |item: &tssh::picker::Item| {
        let haystack = format!(
            "{}\n{}\n{}",
            item.alias.to_lowercase(),
            item.host.to_lowercase(),
            item.group_labels.to_lowercase()
        );
        keywords.iter().all(|keyword| haystack.contains(keyword))
    };
    if !items.iter().any(matches) {
        return None;
    }
    // Go gives DNS 200 ms; a name that resolves is a real host after all.
    if resolves_quickly(destination) {
        return None;
    }

    let mut style = tssh::picker::PickerStyle::from_user_config(user);
    style.initial_query = Some(destination.to_string());
    match tssh::picker::pick(items, style) {
        Ok(tssh::picker::Choice::Host(host)) => Some(host),
        _ => None,
    }
}

/// Go `lookupHostWithTimeout(dest, 200ms)`.
fn resolves_quickly(host: &str) -> bool {
    use std::net::ToSocketAddrs;
    let (tx, rx) = std::sync::mpsc::channel();
    let name = host.to_string();
    std::thread::spawn(move || {
        let found = (name.as_str(), 22)
            .to_socket_addrs()
            .map(|mut addrs| addrs.next().is_some())
            .unwrap_or(false);
        let _ = tx.send(found);
    });
    // A lookup that is still running counts as resolving: never hijack a name
    // the resolver may know.
    rx.recv_timeout(std::time::Duration::from_millis(200))
        .unwrap_or(true)
}

/// `SetTerminalTitle = rtt`: put the keep-alive round trip in the title.
fn title_shows_rtt(config: &tssh::userconf::UserConfig) -> bool {
    config
        .set_terminal_title
        .as_deref()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("rtt"))
}

/// `SetTerminalTitle = yes`: put the destination in the title once.
fn title_shows_destination(config: &tssh::userconf::UserConfig) -> bool {
    config
        .set_terminal_title
        .as_deref()
        .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "yes" | "true"))
}

/// `-o StrictHostKeyChecking=...`, defaulting to accept-new like OpenSSH 8+.
/// Go `getOptionConfig` for `StrictHostKeyChecking`: `-o` first, then the config
/// (`yes` blocks unknown keys, `no` accepts anything, `ask`/`accept-new` add).
fn host_key_policy(config: &SshConfigFile, alias: &str, args: &Args) -> HostKeyPolicy {
    for option in &args.option {
        if let Some((key, value)) = option.split_once('=')
            && key.trim().eq_ignore_ascii_case("StrictHostKeyChecking")
            && let Some(policy) = HostKeyPolicy::parse(value)
        {
            return policy;
        }
    }
    if let Some(value) = config.ex_option(alias, args, "StrictHostKeyChecking")
        && let Some(policy) = HostKeyPolicy::parse(&value)
    {
        return policy;
    }
    HostKeyPolicy::AcceptNew
}

/// The picker rows: every `Host` with the details the panel shows.
fn host_items(config: &SshConfigFile, args: &Args) -> Vec<tssh::picker::Item> {
    config
        .host_names()
        .into_iter()
        .map(|alias| {
            let mut item = tssh::picker::Item::new(alias.clone());
            // `resolve` never fails for a plain alias: it falls back to the
            // alias itself, port 22 and the current user.
            if let Ok(host) = config.resolve(&alias, args) {
                item.host = host.host_name;
                item.port = host.port;
                item.user = host.user;
                item.identity_file = host
                    .identity_files
                    .first()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                item.proxy_jump = host.proxy_jump.unwrap_or_default();
                item.proxy_command = host.proxy_command.unwrap_or_default();
            }
            // Everything else this host declares in its ssh_config; `RemoteCommand`
            // has a slot of its own, the rest lands below the standard fields.
            for (name, value) in config.extra_options(&alias) {
                if name.eq_ignore_ascii_case("RemoteCommand") {
                    item.remote_command = value;
                } else {
                    item.extras.push((name, value));
                }
            }
            item
        })
        .collect()
}

/// Go `kExitCodeToolsError`: a tool/control command failed.
const EXIT_CODE_TOOLS_ERROR: i32 = 101;

/// Go `execControlCmd` for `check`, `exit` and `stop`: resolve the socket from
/// `-S` / `ControlPath`, speak the mux protocol to it, print the answer.
fn run_control_command(
    args: &Args,
    config: &SshConfigFile,
    host: &tssh::config::ResolvedHost,
    destination: &str,
    command: &str,
) -> anyhow::Result<i32> {
    let Some(command) = tssh::mux::ControlCommand::parse(command) else {
        // Go hands anything else to OpenSSH itself; we have no such binary path.
        anyhow::bail!(
            "unsupported -O command [{command}]: only check, exit and stop are implemented"
        );
    };
    let path = args
        .control_path
        .clone()
        .or_else(|| config.ex_option(destination, args, "ControlPath"))
        .unwrap_or_default();
    if path.is_empty() || path.eq_ignore_ascii_case("none") {
        eprintln!("tssh: no ControlPath specified for [{destination}]");
        return Ok(EXIT_CODE_TOOLS_ERROR);
    }
    let tokens = tssh::tokens::Tokens {
        host: host.host_name.clone(),
        port: host.port,
        user: host.user.clone(),
        destination: destination.to_string(),
        host_key_alias: config.ex_option(destination, args, "HostKeyAlias"),
        jump_host: host
            .proxy_jump
            .as_deref()
            .and_then(|jump| jump.split(',').next())
            .map(str::trim)
            .map(str::to_string),
    };
    let socket = tokens
        .expand(&path, &Default::default())
        .map_err(|err| anyhow::anyhow!("expand ControlPath [{path}]: {err}"))?;
    let socket = tssh::config::expand_home(std::path::Path::new(&socket));

    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        use std::time::Duration;
        let mut stream = match UnixStream::connect(&socket) {
            Ok(stream) => stream,
            Err(err) => {
                eprintln!("tssh: Control socket connect({}): {err}", socket.display());
                return Ok(EXIT_CODE_TOOLS_ERROR);
            }
        };
        // Go bounds the handshake and the command with the same deadline.
        let timeout = Some(Duration::from_secs(10));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        match tssh::mux::control_command(&mut stream, command) {
            Ok(message) => {
                eprintln!("{message}");
                Ok(0)
            }
            Err(err) => {
                eprintln!("tssh: Control socket {}: {err}", socket.display());
                Ok(EXIT_CODE_TOOLS_ERROR)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        let _ = socket;
        anyhow::bail!("control sockets are not supported on this platform yet")
    }
}

/// One row of `--list-hosts`, in Go's field order (`sshHost` minus `Args`).
#[derive(serde::Serialize)]
struct ListedHost {
    #[serde(rename = "Alias")]
    alias: String,
    #[serde(rename = "Host")]
    host: String,
    #[serde(rename = "Port")]
    port: String,
    #[serde(rename = "User")]
    user: String,
    #[serde(rename = "IdentityFile")]
    identity_file: String,
    #[serde(rename = "ProxyCommand")]
    proxy_command: String,
    #[serde(rename = "ProxyJump")]
    proxy_jump: String,
    #[serde(rename = "RemoteCommand")]
    remote_command: String,
    #[serde(rename = "GroupLabels")]
    group_labels: String,
}
