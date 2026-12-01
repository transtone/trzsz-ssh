//! `tssh` entry point: parse the CLI, resolve the destination and run the
//! session.

use std::process::ExitCode;

use clap::Parser;

use tssh::args::Args;
use tssh::config::SshConfigFile;
use tssh::session::{self, SessionOptions};
use tssh::ssh::{ConnectOptions, HostKeyPolicy, SshConnection};
use tssh::version;

fn main() -> ExitCode {
    let args = Args::parse();

    if args.ver_short {
        println!("{}", version::short());
        return ExitCode::SUCCESS;
    }
    if args.ver_detailed {
        println!("{}", version::detailed());
        return ExitCode::SUCCESS;
    }

    match run(args) {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(err) => {
            eprintln!("tssh: {err}");
            ExitCode::from(1)
        }
    }
}

fn run(args: Args) -> anyhow::Result<i32> {
    let config = SshConfigFile::load(args.config_file.as_deref())?;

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
            // terminal on both ends.
            use std::io::IsTerminal;
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                anyhow::bail!("no destination given (try `tssh --help`)");
            }
            let hosts = config.host_names();
            match tssh::picker::pick(hosts)? {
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

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let connection = SshConnection::open(&options, &config, args.debug).await?;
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
                ..SessionOptions::new()
            },
        )
        .await
    })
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
