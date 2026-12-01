//! Interactive session: pty negotiation, raw mode, the stdin pump and window
//! resizes. Replaces the terminal half of `tssh/login.go`.

use std::io::{IsTerminal, Read, Write};
use std::time::Duration;

use anyhow::{Context, Result};
use russh::ChannelMsg;

use crate::ssh::SshConnection;

/// Opens the pty (unless disabled), runs the shell or the command, and pumps
/// both directions until the channel closes.
pub async fn run(
    connection: SshConnection,
    command: Option<String>,
    force_tty: bool,
    disable_tty: bool,
) -> Result<i32> {
    let stdin_is_tty = std::io::stdin().is_terminal();
    let want_pty = !disable_tty && (force_tty || stdin_is_tty || command.is_none());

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

    // Blocking stdin → async channel.
    let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if input_tx.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });

    // Polling thread → async channel, only meaningful with a pty.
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

    loop {
        tokio::select! {
            message = channel.wait() => {
                match message {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let _ = stdout.write_all(&data);
                        let _ = stdout.flush();
                    }
                    Some(ChannelMsg::ExitStatus { exit_status: status }) => {
                        exit_status = Some(status);
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
            }
            Some(chunk) = input_rx.recv() => {
                channel
                    .data(&chunk[..])
                    .await
                    .context("send input to the remote side")?;
            }
            Some(size) = resize_rx.recv() => {
                let _ = channel.window_change(size.0, size.1, 0, 0).await;
            }
        }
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
