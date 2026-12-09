//! Interactive session: pty negotiation, raw mode, the stdin pump, the output
//! pump and window resizes. With trzsz enabled (the default for pty sessions)
//! the bytes pass through a `TrzszFilter`, like `tssh/trzsz.go` does.

use std::io::{IsTerminal, Read, Write};
use std::sync::Arc;

use anyhow::anyhow;
use std::time::Duration;

use anyhow::{Context, Result};
use russh::ChannelMsg;
use trzsz::filter::{FilterOptions, TrzszFilter};

use crate::bridge::{ChannelReader, ChannelWriter};
use crate::ssh::SshConnection;

/// Session knobs coming from the CLI.
#[derive(Debug, Clone, Default)]
pub struct SessionOptions {
    pub force_tty: bool,
    pub disable_tty: bool,
    /// `--no-tty`? no: `-o RequestTTY=auto|no|force|yes`.
    pub request_tty: Option<String>,
    /// `SendEnv` rules; the environment is filtered against them.
    pub send_env: Vec<String>,
    /// `SetEnv NAME=value` pairs, sent as-is.
    pub set_env: Vec<(String, String)>,
    pub trzsz: bool,
    pub zmodem: bool,
    pub drag_file: bool,
    pub osc52: bool,
    pub trace_log: bool,
    /// `-n`: do not read stdin (a shell session still starts, but no keys).
    pub no_stdin: bool,
    /// `-o EscapeChar=` / `-o ConsoleEscapeTime=`; `None` disables the console.
    pub escape: Option<crate::escape::EscapeConfig>,
    /// `-A` (or `ForwardAgent yes`): serve the local agent to the remote side.
    pub forward_agent: bool,
    /// `-s`: the command is a subsystem name.
    pub subsystem: bool,
    /// `Expect*` interactions, run once the shell has started.
    pub expect: Option<crate::expect::ExpectConfig>,
    /// Go `--relay`, or "no GUI": serve trzsz as a relay for the real client.
    pub relay: bool,
    /// What `%h`, `%p`, `%{name}` and friends expand to inside `Expect*`.
    pub expect_tokens: crate::tokens::Tokens,
    /// `--upload-file`: queued for the next upload trigger (`tssh -U`).
    pub upload_files: Vec<String>,
    /// `--download-path`: where received files go.
    pub download_path: Option<String>,
    /// `-X`, or `ForwardX11 yes`.
    pub x11_forward: bool,
    /// `-Y`.
    pub x11_trusted: bool,
    /// `ForwardX11Trusted` when `-Y` was not given.
    pub x11_trusted_config: Option<String>,
    /// `ForwardX11Timeout`.
    pub x11_timeout: Option<String>,
    /// `XAuthLocation`.
    pub xauth_location: Option<String>,
    /// Go's keep-alive task; russh's built-in one is only used without it.
    pub keepalive: Option<crate::keepalive::Config>,
}

impl SessionOptions {
    /// The defaults `tssh` uses: trzsz on for pty sessions.
    pub fn new() -> Self {
        Self {
            trzsz: true,
            ..Self::default()
        }
    }
}

/// Go `kExitCodeSignalKill`.
#[cfg(unix)]
const EXIT_CODE_SIGNAL_KILL: i32 = 206;

/// SIGTERM (from `kill`) and SIGHUP (terminal gone) end the session. Ctrl+C is
/// deliberately absent: in a raw-mode session it is a byte for the server, and
/// `-N` installs its own handler.
fn watch_exit_signals() {
    #[cfg(unix)]
    {
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let (Ok(mut terminate), Ok(mut hangup)) = (
                signal(SignalKind::terminate()),
                signal(SignalKind::hangup()),
            ) else {
                return;
            };
            tokio::select! {
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
            // The session owns the terminal, so hand it back before leaving.
            let _ = crossterm::terminal::disable_raw_mode();
            eprintln!("\r\ntssh: signal from the operating system");
            std::process::exit(EXIT_CODE_SIGNAL_KILL);
        });
    }
}

/// Go `parseCmdAndTTY`: the tty follows `-t`/`-T`, then `RequestTTY`.
fn want_pty(options: &SessionOptions, stdin_is_tty: bool, no_command: bool) -> Result<bool> {
    if options.disable_tty && options.force_tty {
        anyhow::bail!("cannot specify -t with -T");
    }
    if options.disable_tty {
        return Ok(false);
    }
    if options.force_tty {
        return Ok(true);
    }
    let request = options
        .request_tty
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    match request.as_str() {
        "" | "auto" => Ok(stdin_is_tty && no_command),
        "no" | "false" => Ok(false),
        "force" => Ok(true),
        "yes" | "true" => Ok(stdin_is_tty),
        other => Err(anyhow::anyhow!("unknown RequestTTY option: {other}")),
    }
}

/// Go logs a failed `env` request and carries on; servers are allowed to refuse.
fn debug_env(action: &str, name: &str, err: russh::Error) {
    if std::env::var("TRZSZ_DEBUG").is_ok() {
        eprintln!("tssh: {action} env {name} failed: {err}");
    }
}

/// Opens the pty (unless disabled), runs the shell or the command, and pumps
/// both directions until the channel closes.
pub async fn run(
    mut connection: SshConnection,
    command: Option<String>,
    options: SessionOptions,
) -> Result<i32> {
    // Go `handleExitSignals`: a kill or a closed terminal ends the session, and
    // the terminal must not be left in raw mode on the way out.
    watch_exit_signals();
    let stdin_is_tty = std::io::stdin().is_terminal();
    let want_pty = want_pty(&options, stdin_is_tty, command.is_none())?;

    // A queued upload only makes sense inside a pty session: the filter needs
    // the terminal to hand the file list to the remote `trz`.
    if !options.upload_files.is_empty() && !want_pty {
        anyhow::bail!("--upload-file needs a pty session (drop -T, or add -t)");
    }

    // `-A`: ask the server to open agent channels back to us, which
    // `ClientHandler::server_channel_open_agent_forward` then serves.
    if options.forward_agent {
        match connection.channel.agent_forward(true).await {
            Ok(()) => {
                if std::env::var("TRZSZ_DEBUG").is_ok() {
                    eprintln!("tssh: agent forwarding requested");
                }
            }
            Err(err) => eprintln!("tssh: agent forwarding refused: {err}"),
        }
    }

    // `-X`/`-Y`: ask the server to forward X11, and serve the channels it opens.
    if options.x11_forward || options.x11_trusted {
        let request = crate::x11::Request {
            x11_forward: options.x11_forward,
            x11_trusted: options.x11_trusted,
            forward_x11_trusted: options.x11_trusted_config.as_deref(),
            forward_x11_timeout: options.x11_timeout.as_deref(),
            xauth_location: options.xauth_location.as_deref(),
        };
        let _ = crate::x11::setup(&connection.channel, &request).await;
    }

    // Go `sendAndSetEnv`: `SendEnv` filters our environment, `SetEnv` adds pairs,
    // and both go to the server as `env` requests before the shell starts.
    for (name, value) in crate::config::send_env_values(&options.send_env) {
        if let Err(err) = connection.channel.set_env(false, name.clone(), value).await {
            debug_env("send", &name, err);
        }
    }
    let mut term = std::env::var("TERM").unwrap_or_default();
    for (name, value) in &options.set_env {
        if name == "TERM" {
            term = value.clone();
        }
        if let Err(err) = connection
            .channel
            .set_env(false, name.clone(), value.clone())
            .await
        {
            debug_env("set", name, err);
        }
    }
    if term.is_empty() {
        term = "xterm-256color".to_string();
    }

    let (cols, rows) = terminal_size();
    if want_pty {
        connection
            .channel
            .request_pty(true, term.as_str(), cols, rows, 0, 0, &[])
            .await
            .context("request pty")?;
    }

    // `SetTerminalTitle = rtt` needs a round trip. Go measures it per
    // keep-alive, but russh never surfaces the reply to a global request, so
    // the answer to the shell/exec request is timed instead: that is a real
    // round trip and costs the server nothing extra.
    let show_rtt = options
        .keepalive
        .as_ref()
        .is_some_and(|config| config.show_rtt);
    let mut shell_sent: Option<std::time::Instant> = None;

    // `-s` names a subsystem (sftp, ...) rather than a command.
    if options.subsystem {
        let name = command
            .clone()
            .ok_or_else(|| anyhow!("-s needs a subsystem name"))?;
        connection
            .channel
            .request_subsystem(true, name)
            .await
            .context("request subsystem")?;
    } else {
        match &command {
            Some(command) => connection
                .channel
                .exec(true, command.as_bytes().to_vec())
                .await
                .context("exec command")?,
            None => connection
                .channel
                .request_shell(true)
                .await
                .context("request shell")?,
        }
    }
    if show_rtt {
        shell_sent = Some(std::time::Instant::now());
    }

    // Go xecExpectInteractions: answer the login prompts before the session
    // takes over the terminal.
    if let Some(expect) = options.expect.clone() {
        crate::expect::run(&mut connection.channel, &expect, &options.expect_tokens).await;
    }

    let raw = want_pty && stdin_is_tty && crossterm::terminal::enable_raw_mode().is_ok();
    // `?` returns below must not leave the local terminal in raw mode.
    let _raw_guard = RawGuard::new(raw);

    // Terminal size: Go uses a real resize notification (SIGWINCH on Unix,
    // `WINDOW_BUFFER_SIZE_EVENT` on Windows). Unix gets the signal; Windows
    // keeps a light poll, because the console event would have to share the
    // input handle with the session reader.
    let (resize_tx, mut resize_rx) = tokio::sync::mpsc::unbounded_channel::<(u32, u32)>();
    if want_pty {
        #[cfg(unix)]
        {
            let tx = resize_tx.clone();
            std::thread::spawn(move || {
                let Ok(mut signal) =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
                else {
                    return;
                };
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let Ok(runtime) = runtime else { return };
                runtime.block_on(async move {
                    let mut last = terminal_size();
                    while signal.recv().await.is_some() {
                        let size = terminal_size();
                        if size != last {
                            last = size;
                            if tx.send(size).is_err() {
                                return;
                            }
                        }
                    }
                });
            });
        }
        #[cfg(not(unix))]
        {
            std::thread::spawn(move || {
                let mut last = terminal_size();
                loop {
                    std::thread::sleep(Duration::from_millis(200));
                    let size = terminal_size();
                    if size != last {
                        last = size;
                        if resize_tx.send(size).is_err() {
                            return;
                        }
                    }
                }
            });
        }
    }

    let mut channel = connection.channel;
    let handle = connection.handle;
    let mut exit_status: Option<u32> = None;
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();

    // The `~` console can ask for a disconnect from inside the input reader:
    // a blocking channel for the menu, a tokio one for the session loop.
    let (escape_quit_tx, escape_quit_rx) = std::sync::mpsc::channel::<()>();
    let (escape_quit_async_tx, mut escape_quit_async_rx) =
        tokio::sync::mpsc::unbounded_channel::<()>();
    std::thread::spawn(move || {
        if escape_quit_rx.recv().is_ok() {
            let _ = escape_quit_async_tx.send(());
        }
    });

    // The filter cannot open ssh channels itself; it asks the session loop for a
    // tunnel to a port on the server (Go `SetTunnelConnector`).
    let (tunnel_tx, mut tunnel_rx) =
        tokio::sync::mpsc::unbounded_channel::<crate::bridge::TunnelRequest>();

    // with trzsz: the filter owns stdin, and every request it makes travels to
    // the server through `requests`.
    let mut filter = if want_pty && options.trzsz {
        Some(FilterPump::spawn(
            cols,
            &options,
            tunnel_tx,
            escape_quit_tx.clone(),
        )?)
    } else {
        None
    };

    let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    if filter.is_none() {
        spawn_stdin_pump(stdin_tx.clone());
    }

    // Go's keep-alive goroutine: idle-only sending, `ServerAliveAlways`, the
    // round trip in the title, and exit code 205 on timeout.
    let keepalive_state = Arc::new(crate::keepalive::State::default());
    if let Some(config) = options.keepalive.clone().filter(|c| c.is_enabled()) {
        crate::keepalive::spawn(Arc::clone(&handle), config, Arc::clone(&keepalive_state));
    }

    loop {
        tokio::select! {
            message = channel.wait() => {
                // `TRZSZ_DEBUG=1` shows every channel event, which is how the
                // "subsystem request failed" hang was tracked down.
                if std::env::var("TRZSZ_DEBUG").is_ok()
                    && !matches!(message, Some(ChannelMsg::Data { .. }))
                {
                    eprintln!("tssh: channel event {message:?}");
                }
                // The first reply to the shell request is the round trip.
                if let Some(sent) = shell_sent
                    && matches!(message, Some(ChannelMsg::Success) | Some(ChannelMsg::Failure))
                {
                    keepalive_state.set_rtt(sent.elapsed().as_millis() as u64);
                    shell_sent = None;
                }
                match message {
                    // Go `forwardOutput`: the server's stdout goes through the trzsz
                    // filter to our stdout, its stderr straight to ours — so
                    // `tssh -T host cmd 2>/dev/null` behaves like ssh.
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        keepalive_state.touch();
                        let _ = stderr.write_all(&data);
                        let _ = stderr.flush();
                    }
                    Some(ChannelMsg::Data { data }) => {
                        keepalive_state.touch();
                        // The filter loop can stop on its own; never let that
                        // freeze the session — fall back to pass-through.
                        if filter.as_ref().is_some_and(|pump| !pump.alive()) {
                            let _ = write!(
                                stdout,
                                "\r\ntssh: the trzsz filter stopped, continuing without file transfer\r\n"
                            );
                            let _ = stdout.flush();
                            filter = None;
                            spawn_stdin_pump(stdin_tx.clone());
                        }
                        match filter.as_mut() {
                            Some(filter) => filter.feed(&data),
                            None => {
                                let _ = stdout.write_all(&data);
                                let _ = stdout.flush();
                            }
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status: status }) => {
                        exit_status = Some(status);
                    }
                    // A refused request (`-s nosuch`, a pty it will not give us)
                    // must end the session; ignoring it hangs forever, which is
                    // what `-s` used to do.
                    Some(ChannelMsg::Failure) => {
                        eprintln!("tssh: the server refused the request");
                        exit_status = Some(255);
                        break;
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
            }
            Some(()) = escape_quit_async_rx.recv() => {
                let _ = write!(stdout, "\r\ntssh: disconnected from the console\r\n");
                let _ = stdout.flush();
                break;
            }
            Some(chunk) = stdin_rx.recv() => {
                channel
                    .data(&chunk[..])
                    .await
                    .context("send input to the remote side")?;
            }
            Some(chunk) = async {
                match filter.as_mut() {
                    Some(filter) => filter.next_request().await,
                    None => std::future::pending().await,
                }
            } => {
                channel
                    .data(&chunk[..])
                    .await
                    .context("send filter output to the remote side")?;
            }
            Some(size) = resize_rx.recv() => {
                let _ = channel.window_change(size.0, size.1, 0, 0).await;
            }
            // The keep-alive gave up: Go exits with `kExitCodeKeepAlive`.
            _ = tokio::time::sleep(Duration::from_millis(200)), if options.keepalive.is_some() => {
                if let Some(reason) = keepalive_state.timed_out() {
                    let _ = write!(stdout, "\r\ntssh: {reason}\r\n");
                    let _ = stdout.flush();
                    exit_status = Some(crate::keepalive::EXIT_CODE_KEEPALIVE as u32);
                    break;
                }
            }
            Some((port, reply)) = tunnel_rx.recv() => {
                // Open the channel on a task: an unanswered `direct-tcpip` request
                // (a stalled server, a port nobody listens on) must never block
                // this loop, or the session freezes with no output and dead keys.
                let handle = Arc::clone(&handle);
                tokio::spawn(async move {
                    let mut bridge = None;
                    let mut reason = String::new();
                    // The trzsz client waits one second, so a retry only makes
                    // sense if it is cheap: the refusal is a single round trip.
                    for attempt in 0..2 {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            open_tunnel(&handle, port),
                        )
                        .await
                        {
                            Ok(Ok(opened)) => {
                                bridge = Some(opened);
                                break;
                            }
                            Ok(Err(err)) => reason = format!("{err:#}"),
                            Err(_) => reason = format!("no answer within 5s (attempt {})", attempt + 1),
                        }
                    }
                    if bridge.is_none() {
                        eprintln!(
                            "\r\ntssh: cannot open the trzsz tunnel port {port}: {reason}\r\n\
                             a transfer inside tmux/zellij needs that tunnel, so run `trz`/`tsz` \
                             outside the multiplexer if it stalls"
                        );
                    }
                    let _ = reply.send(bridge);
                });
            }
        }
    }

    // Dropping the inbound sender ends the filter's reader (EOF); joining it
    // lets it flush whatever it still holds.
    if let Some(filter) = filter {
        filter.finish();
    }
    Ok(exit_status.map_or(0, |status| status as i32))
}

/// Hands the local terminal back however the session ends.
/// Keeps the local terminal in raw mode for the session, with VT input on so a
/// keystroke means what the remote expects (`0x7f` for Backspace, real escape
/// sequences for the arrows).
struct RawGuard {
    raw: bool,
    vt_input: bool,
}

impl RawGuard {
    fn new(raw: bool) -> Self {
        let vt_input = raw && crate::console::set_vt_input(true);
        if std::env::var("TRZSZ_DEBUG").is_ok() {
            eprintln!(
                "[tssh] console: raw={raw} vt_input={vt_input} (without it Backspace is 0x08, \
                 which a multiplexer reads as Ctrl-h)"
            );
        }
        Self { raw, vt_input }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        // A shell or multiplexer on the far side may have enabled the kitty
        // keyboard protocol (`CSI > 1 u`), which travels through the session
        // untouched. Left on, the local terminal keeps encoding every `Ctrl` and
        // `Alt` key as `CSI 117;5u`, and whatever runs next here (PowerShell)
        // reads that as literal text. Terminals without the protocol ignore it.
        if self.raw {
            let mut out = std::io::stdout();
            let _ = out.write_all(b"\x1b[<1u\x1b[=0;1u");
            let _ = out.flush();
        }
        // Order matters: the VT bit belongs to the same console mode that
        // `disable_raw_mode` restores.
        if self.vt_input {
            crate::console::set_vt_input(false);
        }
        if self.raw {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

fn terminal_size() -> (u32, u32) {
    crossterm::terminal::size()
        .map(|(cols, rows)| (u32::from(cols), u32::from(rows)))
        .unwrap_or((80, 24))
}

/// Opens the `direct-tcpip` channel the tunnel runs on.
async fn open_tunnel(
    handle: &russh::client::Handle<crate::ssh::ClientHandler>,
    port: u16,
) -> anyhow::Result<crate::bridge::Bridge> {
    use russh::ChannelMsg;

    // The reason matters: "nothing listens on the port" and "the server refused
    // the channel" look identical on screen otherwise, and the transfer hangs
    // either way inside tmux/zellij.
    let mut channel = handle
        .channel_open_direct_tcpip("127.0.0.1", u32::from(port), "127.0.0.1", 0)
        .await
        .map_err(|err| anyhow::anyhow!("direct-tcpip 127.0.0.1:{port} refused: {err}"))?;
    let (in_tx, in_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                message = channel.wait() => match message {
                    Some(ChannelMsg::Data { data })
                    | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if std::env::var("TRZSZ_DEBUG").is_ok() {
                            eprintln!("tssh: tunnel <- {} bytes", data.len());
                        }
                        if in_tx.send(data.to_vec()).is_err() {
                            break;
                        }
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    _ => {}
                },
                // `None` means the local side of the tunnel is gone (the transfer
                // finished, or the trzsz client gave up on the handshake). Leaving
                // this branch disabled used to keep the channel open forever: the
                // remote `trz`/`tsz` only accepts one tunnel connection per run, so
                // a leaked one made the next attempt report "cannot open the tunnel port"
                // with nothing on the wire to explain it.
                chunk = out_rx.recv() => match chunk {
                    Some(chunk) => {
                        if std::env::var("TRZSZ_DEBUG").is_ok() {
                            eprintln!("tssh: tunnel -> {} bytes", chunk.len());
                        }
                        if channel.data(&chunk[..]).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
        // Tell the server the tunnel is over, then close; dropping alone leaves
        // the remote side waiting on a connection nobody will use.
        let _ = channel.eof().await;
        let _ = channel.close().await;
    });

    Ok(crate::bridge::Bridge {
        incoming: in_rx,
        outgoing: out_tx,
    })
}

/// The closure the filter calls when a trigger advertises a tunnel port.
///
/// A local listener stands in for the ssh channel: the filter dials it and gets
/// a plain `TcpStream`, just like Go's `net.Conn` from `sshClient.Dial`.
fn tunnel_connector(
    requests: tokio::sync::mpsc::UnboundedSender<crate::bridge::TunnelRequest>,
) -> trzsz::relay::TunnelConnector {
    std::sync::Arc::new(move |port: u16| {
        // Visible on purpose: without it there is no way to tell "the filter
        // never saw a trigger" from "the tunnel failed" from the terminal.
        eprintln!("\r\ntssh: trzsz tunnel to 127.0.0.1:{port}\r");
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let local = listener.local_addr().ok()?;
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if requests.send((port, reply_tx)).is_err() {
            eprintln!("tssh: the session is gone, no tunnel for port {port}");
            return None;
        }
        // The trzsz client gives a connector one second before it falls back to
        // the terminal stream; waiting longer only hides the failure (inside
        // tmux/zellij that fallback stalls with no message at all).
        // The connector waits for the `direct-tcpip` channel, which is one round
        // trip (two when the first attempt is refused and retried). The client
        // gives the connector a few seconds, so 900 ms only failed every tunnel
        // on a slow link — and inside zellij the tunnel is the only way a
        // transfer survives at all.
        let bridge = match reply_rx.recv_timeout(Duration::from_millis(2500)) {
            Ok(bridge) => bridge?,
            Err(_) => {
                eprintln!(
                    "tssh: the tunnel to 127.0.0.1:{port} did not open in time; a transfer \
                     inside tmux/zellij needs it — run `trz`/`tsz` outside the multiplexer"
                );
                return None;
            }
        };
        std::thread::spawn(move || pump_tunnel(listener, bridge));
        std::net::TcpStream::connect(local).ok()
    })
}

/// Copies between the local socket and the ssh channel until either ends.
fn pump_tunnel(listener: std::net::TcpListener, bridge: crate::bridge::Bridge) {
    // The trzsz client gives its connector one second; if it never dials, this
    // thread must not sit in `accept()` forever holding the ssh channel open
    // (the remote `trz`/`tsz` takes one tunnel connection per run, so a leaked
    // one breaks the next attempt).
    let Ok(()) = listener.set_nonblocking(true) else {
        return;
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    if std::env::var("TRZSZ_DEBUG").is_ok() {
                        eprintln!("tssh: the trzsz tunnel was never dialled, closing it");
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return,
        }
    };
    // Back to blocking: the pump below reads from it synchronously.
    let _ = socket.set_nonblocking(false);
    let Ok(mut socket_reader) = socket.try_clone() else {
        return;
    };

    // socket → ssh
    let outgoing = bridge.outgoing;
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = socket_reader.read(&mut buf) {
            if n == 0 || outgoing.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    // ssh → socket
    let mut socket_writer = socket;
    for chunk in bridge.incoming.iter() {
        if socket_writer.write_all(&chunk).is_err() {
            break;
        }
    }
    let _ = socket_writer.shutdown(std::net::Shutdown::Both);
    let _ = reader.join();
}

/// Turns keystrokes into channel chunks until stdin ends.
fn spawn_stdin_pump(tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// The filter on its own thread: server bytes go in through a channel, and
/// what it wants to send back arrives on a tokio channel.
struct FilterPump {
    inbound: Option<crossbeam_channel::Sender<Vec<u8>>>,
    requests: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Cleared when the filter loop ends on its own.
    alive: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FilterPump {
    fn spawn(
        cols: u32,
        options: &SessionOptions,
        tunnels: tokio::sync::mpsc::UnboundedSender<crate::bridge::TunnelRequest>,
        escape_quit: std::sync::mpsc::Sender<()>,
    ) -> Result<Self> {
        let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let (requests_tx, requests_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

        // The ssh channel is byte-transparent, so none of the Windows console
        // quirks (`!\n` line endings, VT100 line reader) apply — Go tssh calls
        // `SetAffectedByWindows(false)` for exactly this reason.
        trzsz::proto::set_affected_by_windows(false);

        let client_in: Box<dyn std::io::Read + Send> = Box::new(crate::escape::EscapeReader::new(
            options.escape,
            escape_quit,
        ));

        // Go `trzsz.go`: `--relay`, or no GUI (a jump host, docker, tmux over
        // ssh), runs the relay half of the protocol instead of the client half.
        if options.relay {
            let relay = trzsz::relay::TrzszRelay::new(trzsz::relay::TmuxMode::NoTmux, cols as i32);
            let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let alive_thread = std::sync::Arc::clone(&alive);
            let thread = std::thread::spawn(move || {
                relay.run(
                    client_in,
                    Box::new(std::io::stdout()),
                    Box::new(ChannelWriter::new(requests_tx)),
                    Box::new(ChannelReader::new(inbound_rx)),
                );
                relay.close();
                alive_thread.store(false, std::sync::atomic::Ordering::SeqCst);
            });
            return Ok(Self {
                inbound: Some(inbound_tx),
                requests: requests_rx,
                thread: Some(thread),
                alive,
            });
        }

        let mut filter = TrzszFilter::new(
            client_in,
            Box::new(std::io::stdout()),
            Box::new(ChannelWriter::new(requests_tx)),
            Box::new(ChannelReader::new(inbound_rx)),
            FilterOptions {
                detect_trace_log: options.trace_log,
                enable_zmodem: options.zmodem,
                enable_drag_file: options.drag_file,
                enable_osc52: options.osc52,
                terminal_columns: cols as u16,
                // Go `TrzszOptions.Timeout`: without a client-side deadline a
                // dead tunnel blocks a read forever (the server's CFG, which
                // carries its own timeout, never arrives).
                timeout: std::time::Duration::from_secs(20),
            },
        );

        // Without a connector the tunnel cannot be dialled, and inside zellij
        // (or tmux with a re-rendering pane) that is the only way a transfer
        // survives: the protocol then runs over TCP, not through the pane.
        filter.set_tunnel_connector(tunnel_connector(tunnels));

        // `--download-path` decides where received files land; `~/.tssh.conf`'s
        // `DefaultDownloadPath` is the fallback (Go reads it the same way).
        if let Some(path) = &options.download_path {
            filter.set_default_download_path(path.clone());
        } else if let Some(path) = &crate::userconf::global().default_download_path {
            filter.set_default_download_path(path.clone());
        }
        // The rest of the transfer settings only come from `~/.tssh.conf`, like
        // Go's `DefaultUploadPath`, `DragFileUploadCommand`, and friends.
        let user = crate::userconf::global();
        if let Some(path) = &user.default_upload_path {
            filter.set_default_upload_path(path.clone());
        }
        if let Some(dirs) = &user.allowed_auto_upload_dirs {
            filter.set_allowed_auto_upload_dirs(dirs.clone());
        }
        if let Some(command) = &user.drag_file_upload_command {
            filter.set_drag_file_upload_command(command.clone());
        }
        if let Some(pair) = &user.progress_color_pair {
            filter.set_progress_color_pair(pair.clone());
        }
        if let Some(value) = &user.zmodem_auto_rename {
            filter.set_zmodem_auto_rename(matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ));
        }
        // `--upload-file` arms the next upload trigger (`tssh -U`); Go reports a
        // failure if the upload never starts, so surface it on stderr.
        if !options.upload_files.is_empty() {
            match filter.one_time_upload(options.upload_files.clone()) {
                Ok(result) => {
                    std::thread::spawn(move || {
                        if let Ok(Err(err)) = result.recv() {
                            eprintln!("tssh: upload failed: {err}");
                        }
                    });
                }
                Err(err) => eprintln!("tssh: cannot queue the upload: {err}"),
            }
        }

        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let alive_thread = std::sync::Arc::clone(&alive);
        let thread = std::thread::spawn(move || {
            let _ = filter.run();
            // Stop the filter's own input pump, then tell the session that its
            // pass-through is gone.
            filter.close();
            alive_thread.store(false, std::sync::atomic::Ordering::SeqCst);
        });

        Ok(Self {
            inbound: Some(inbound_tx),
            requests: requests_rx,
            thread: Some(thread),
            alive,
        })
    }

    /// False once the filter loop has stopped; the session then falls back to
    /// plain pass-through instead of hanging.
    fn alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Server bytes in, through the filter, out to the terminal.
    fn feed(&self, data: &[u8]) {
        if let Some(tx) = &self.inbound {
            let _ = tx.send(data.to_vec());
        }
    }

    /// What the filter wants to send to the server.
    async fn next_request(&mut self) -> Option<Vec<u8>> {
        self.requests.recv().await
    }

    /// Close the input side and wait for the filter to drain.
    fn finish(mut self) {
        self.inbound = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tty_tests {
    use super::*;

    fn options(request: Option<&str>, force: bool, disable: bool) -> SessionOptions {
        SessionOptions {
            request_tty: request.map(str::to_string),
            force_tty: force,
            disable_tty: disable,
            ..SessionOptions::new()
        }
    }

    /// Go `parseCmdAndTTY`: `-t`/`-T` win, then `RequestTTY`, default `auto`.
    #[test]
    fn the_tty_follows_the_go_rules() {
        assert!(want_pty(&options(None, false, false), true, true).unwrap());
        // `auto` (the default) wants a pty only for a terminal with no command.
        assert!(!want_pty(&options(None, false, false), true, false).unwrap());
        assert!(!want_pty(&options(None, false, false), false, true).unwrap());
        assert!(!want_pty(&options(Some("no"), false, false), true, true).unwrap());
        assert!(want_pty(&options(Some("force"), false, false), false, false).unwrap());
        // `yes` wants a pty whenever stdin is a terminal, command or not.
        assert!(want_pty(&options(Some("yes"), false, false), true, false).unwrap());
        assert!(!want_pty(&options(Some("yes"), false, false), false, false).unwrap());
        // `-t` and `-T` together is Go's error.
        assert!(want_pty(&options(None, true, true), true, true).is_err());
        assert!(
            want_pty(&options(Some("nonsense"), false, false), true, true)
                .unwrap_err()
                .to_string()
                .contains("unknown RequestTTY option")
        );
    }
}
