//! Interactive session: pty negotiation, raw mode, the stdin pump, the output
//! pump and window resizes. With trzsz enabled (the default for pty sessions)
//! the bytes pass through a `TrzszFilter`, like `tssh/trzsz.go` does.

use std::io::{IsTerminal, Read, Write};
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
    pub trzsz: bool,
    pub zmodem: bool,
    pub drag_file: bool,
    pub osc52: bool,
    pub trace_log: bool,
    /// `--upload-file`: queued for the next upload trigger (`tssh -U`).
    pub upload_files: Vec<String>,
    /// `--download-path`: where received files go.
    pub download_path: Option<String>,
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

/// Opens the pty (unless disabled), runs the shell or the command, and pumps
/// both directions until the channel closes.
pub async fn run(
    connection: SshConnection,
    command: Option<String>,
    options: SessionOptions,
) -> Result<i32> {
    let stdin_is_tty = std::io::stdin().is_terminal();
    let want_pty = !options.disable_tty && (options.force_tty || stdin_is_tty || command.is_none());

    // A queued upload only makes sense inside a pty session: the filter needs
    // the terminal to hand the file list to the remote `trz`.
    if !options.upload_files.is_empty() && !want_pty {
        anyhow::bail!("--upload-file needs a pty session (drop -T, or add -t)");
    }

    let (cols, rows) = terminal_size();
    if want_pty {
        connection
            .channel
            .request_pty(true, "xterm-256color", cols, rows, 0, 0, &[])
            .await
            .context("request pty")?;
    }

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

    let raw = want_pty && stdin_is_tty && crossterm::terminal::enable_raw_mode().is_ok();

    // Pole the terminal size; only meaningful with a pty.
    let (resize_tx, mut resize_rx) = tokio::sync::mpsc::unbounded_channel::<(u32, u32)>();
    if want_pty {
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

    let mut channel = connection.channel;
    let mut exit_status: Option<u32> = None;
    let mut stdout = std::io::stdout();

    // with trzsz: the filter owns stdin, and every request it makes travels to
    // the server through `requests`.
    let mut filter = if want_pty && options.trzsz {
        Some(FilterPump::spawn(cols, &options)?)
    } else {
        None
    };

    let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    if filter.is_none() {
        spawn_stdin_pump(stdin_tx.clone());
    }

    loop {
        tokio::select! {
            message = channel.wait() => {
                match message {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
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
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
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
        }
    }

    // Dropping the inbound sender ends the filter's reader (EOF); joining it
    // lets it flush whatever it still holds.
    if let Some(filter) = filter {
        filter.finish();
    }
    if raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    Ok(exit_status.map_or(0, |status| status as i32))
}

fn terminal_size() -> (u32, u32) {
    crossterm::terminal::size()
        .map(|(cols, rows)| (u32::from(cols), u32::from(rows)))
        .unwrap_or((80, 24))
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
    fn spawn(cols: u32, options: &SessionOptions) -> Result<Self> {
        let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let (requests_tx, requests_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

        let mut filter = TrzszFilter::new(
            Box::new(std::io::stdin()),
            Box::new(std::io::stdout()),
            Box::new(ChannelWriter::new(requests_tx)),
            Box::new(ChannelReader::new(inbound_rx)),
            FilterOptions {
                detect_trace_log: options.trace_log,
                enable_zmodem: options.zmodem,
                enable_drag_file: options.drag_file,
                enable_osc52: options.osc52,
                terminal_columns: cols as u16,
            },
        );

        // `--download-path` decides where received files land.
        if let Some(path) = &options.download_path {
            filter.set_default_download_path(path.clone());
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
