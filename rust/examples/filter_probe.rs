//! Probe: run the filter against a real local `trz` (server side) over plain
//! pipes, keeping the server stream open afterwards — the shape of an ssh
//! session. Also wires the tunnel connector, the way tssh does, so a zellij /
//! tmux-style trigger goes over TCP instead of the terminal stream.
//!
//! Usage: cargo run --example filter_probe -- <path-to-trz> <file-to-upload>

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use trzsz::filter::{FilterOptions, TrzszFilter};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Replays chunks pushed into a channel; EOF only when every sender is gone.
struct ChannelReader(crossbeam_channel::Receiver<Vec<u8>>);

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.recv() {
            Ok(chunk) => {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                Ok(n)
            }
            Err(_) => Ok(0),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let trz = args.next().expect("path to trz");
    let file = args.next().expect("file to upload");
    let tunnel = args.next().as_deref() != Some("--no-tunnel");

    let dir = std::env::temp_dir().join("trzsz-probe");
    std::fs::create_dir_all(&dir)?;

    let mut child = Command::new(&trz)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(std::fs::File::create(dir.join("server.log"))?))
        .spawn()?;
    let stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");

    let (server_tx, server_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let pump_tx = server_tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            let _ = pump_tx.send(buf[..n].to_vec());
        }
        eprintln!("probe: trz stdout closed, channel kept open (like ssh)");
        std::thread::sleep(Duration::from_secs(3600));
    });

    let client = Sink::default();
    let mut filter = TrzszFilter::new(
        Box::new(std::io::Cursor::new(Vec::<u8>::new())),
        Box::new(client.clone()),
        Box::new(stdin),
        Box::new(ChannelReader(server_rx)),
        FilterOptions {
            detect_trace_log: true,
            ..FilterOptions::default()
        },
    );
    if tunnel {
        // tssh dials the advertised port through a `direct-tcpip` channel; the
        // probe reaches it directly.
        filter.set_tunnel_connector(Arc::new(|port: u16| {
            std::net::TcpStream::connect(("127.0.0.1", port)).ok()
        }));
    }
    let upload = filter.one_time_upload(vec![file])?;
    eprintln!("probe: upload queued (tunnel: {tunnel})");

    let watcher_client = client.clone();
    std::thread::spawn(move || {
        match upload.recv_timeout(Duration::from_secs(60)) {
            Ok(status) => eprintln!("\nprobe: upload finished: {status:?}"),
            Err(err) => eprintln!("\nprobe: upload did not finish: {err}"),
        }
        // The shell prompt that follows the transfer.
        let _ = server_tx.send(b"\r\ndev@server:~$ ".to_vec());
        std::thread::sleep(Duration::from_secs(2));
        let seen = String::from_utf8_lossy(&watcher_client.0.lock().unwrap()).to_string();
        let prompt_seen = seen.contains("dev@server:~$ ");
        eprintln!("probe: prompt visible on the client: {prompt_seen}");
        if !prompt_seen {
            eprintln!("probe: --- client output tail ---");
            eprintln!("{}", &seen[seen.len().saturating_sub(400)..]);
        }
        std::process::exit(if prompt_seen { 0 } else { 1 });
    });

    let outcome = filter.run();
    eprintln!("probe: filter.run() returned {outcome:?}");
    let _ = child.wait();
    Ok(())
}
