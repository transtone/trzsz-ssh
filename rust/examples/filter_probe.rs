//! Probe: run the filter against a real local `trz` (server side, receiver) over
//! plain pipes — the same topology tssh uses, minus ssh. Prints what the filter
//! writes to the client so we can see whether it returns after the transfer.
//!
//! Usage: cargo run --example filter_probe -- <path-to-trz> <file-to-upload>

use std::io::Write;
use std::process::{Command, Stdio};

use trzsz::filter::{FilterOptions, TrzszFilter};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let trz = args.next().expect("path to trz");
    let file = args.next().expect("file to upload");

    let dir = std::env::temp_dir().join("trzsz-probe");
    std::fs::create_dir_all(&dir)?;

    let mut child = Command::new(&trz)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");

    let mut filter = TrzszFilter::new(
        Box::new(std::io::Cursor::new(Vec::<u8>::new())),
        Box::new(std::io::stdout()),
        Box::new(stdin),
        Box::new(stdout),
        FilterOptions {
            detect_trace_log: true,
            ..FilterOptions::default()
        },
    );

    // `trz` on the server receives, so the client sends: hand it the file list.
    filter.one_time_upload(vec![file])?;
    eprintln!("probe: upload queued, running the filter");

    let result = filter.run();
    eprintln!("\nprobe: filter.run() -> {result:?}");

    // Does the peer exit on its own?
    let status = child.wait()?;
    eprintln!("probe: trz exited with {status}");

    let mut out = std::io::stdout();
    writeln!(out, "\r\nprobe: done")?;
    out.flush()?;
    Ok(())
}
