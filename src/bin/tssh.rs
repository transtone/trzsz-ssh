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
            eprintln!("tssh: {err}");
            ExitCode::from(1)
        }
    }
}

/// Go `execEncodeSecret`: ask once and print the encoded value.
fn encode_secret() -> anyhow::Result<()> {
    use std::io::Write;
    let mut stderr = std::io::stderr();
    write!(stderr, "Password or secret to be encoded: ")?;
    stderr.flush()?;
    let secret = rpassword::read_password().context("read the secret")?;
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

fn run(args: Args) -> anyhow::Result<i32> {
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
        for host in config.host_names() {
            println!("{host}");
        }
        return Ok(0);
    }

    let destination = match args.destination.clone() {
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
            let style = tssh::picker::PickerStyle::from_user_config(user_config);
            match tssh::picker::pick(items, style)? {
                tssh::picker::Choice::Host(host) => host,
                tssh::picker::Choice::Cancelled => return Ok(0),
            }
        }
    };

    let unimplemented = args.unimplemented_flags();
    if !unimplemented.is_empty() {
        anyhow::bail!(
            "not implemented yet: {} (the Rust port is in progress)",
            unimplemented.join(", ")
        );
    }

    let host = config.resolve(&destination, &args)?;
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

    let policy = host_key_policy(&args);
    let options = ConnectOptions::from_resolved(&host, policy);
    let command = command_line(&args);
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
                expect: tssh::expect::ExpectConfig::from_lookup(|key| {
                    config.ex_option(&destination, &args, key)
                }),
                // `-X` and `ForwardX11 yes` both turn forwarding on; `-Y` is
                // trusted forwarding, and `ForwardX11Trusted` decides otherwise.
                x11_forward: (args.x11_forward
                    || tssh::x11::config_wants_forward(host.x11_forward.as_deref()))
                    && !args.no_x11_forward,
                x11_trusted: args.x11_trusted,
                x11_trusted_config: host.x11_trusted.clone(),
                x11_timeout: host.x11_timeout.clone(),
                xauth_location: host.xauth_location.clone(),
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

/// `[command [arguments...]]` joined the way `ssh` passes it to the remote shell.
fn command_line(args: &Args) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(command) = &args.command {
        parts.push(command.clone());
    }
    parts.extend(args.arguments.iter().cloned());
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// `-o StrictHostKeyChecking=...`, defaulting to accept-new like OpenSSH 8+.
fn host_key_policy(args: &Args) -> HostKeyPolicy {
    for option in &args.option {
        if let Some((key, value)) = option.split_once('=')
            && key.trim().eq_ignore_ascii_case("StrictHostKeyChecking")
            && let Some(policy) = HostKeyPolicy::parse(value)
        {
            return policy;
        }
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
