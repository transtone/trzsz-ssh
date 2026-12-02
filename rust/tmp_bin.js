const fs = require('fs');
const p = 'C:/Users/dev/Documents/code/trzsz-ssh/rust/src/bin/tssh.rs';
let s = fs.readFileSync(p, 'utf8');

s = s.replace(
  `    let policy = host_key_policy(&args);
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
}`,
  `    let policy = host_key_policy(&args);
    let options = ConnectOptions::from_resolved(&host, policy);
    let command = command_line(&args);
    // Parsed before connecting, so a typo fails fast.
    let remote_binds = remote_bind_list(&args)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let connection = SshConnection::open(&options, &config, args.debug, &remote_binds).await?;

        // `-W` takes over stdin/stdout, so nothing else may run.
        if let Some(target) = &args.stdio_forward {
            return tssh::forward::stdio(&connection.handle, target).await;
        }

        let remote_forwards = std::sync::Arc::new(tssh::forward::RemoteForwards::default());
        let _tasks = tssh::forward::start(&connection.handle, &args, remote_forwards).await?;

        // `-N`: forwards only, no shell or command.
        if args.no_command {
            eprintln!("tssh: no command, waiting for forwards (Ctrl-C to quit)");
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

/// Blocks until Ctrl-C, for \`-N\`.
async fn wait_for_ctrl_c() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let _ = ctrlc::set_handler(move || {
        if let Some(tx) = tx.take() {
            let _ = tx.send(());
        }
    });
    let _ = rx.await;
}`,
);
fs.writeFileSync(p, s);
console.log('bin patched');
