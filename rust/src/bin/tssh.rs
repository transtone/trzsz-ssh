//! `tssh` entry point. This first slice wires the CLI, the `~/.ssh/config`
//! resolution and the version/tool commands; the SSH transport lands next.

use std::process::ExitCode;

use clap::Parser;

use tssh::args::Args;
use tssh::config::SshConfigFile;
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

    if let Err(err) = run(args) {
        eprintln!("tssh: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn run(args: Args) -> anyhow::Result<()> {
    let config = SshConfigFile::load(args.config_file.as_deref())?;

    if args.list_hosts {
        for host in config.host_names() {
            println!("{host}");
        }
        return Ok(());
    }

    let Some(destination) = args.destination.clone() else {
        anyhow::bail!("no destination given (try `tssh --help`)");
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

    anyhow::bail!(
        "connecting to {} is not implemented yet (CLI and config resolution are in place)",
        host.target()
    )
}
