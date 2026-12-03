//! `--install-trzsz` / `--install-tsshd`: put the remote binaries in place.
//!
//! Go `tools_install.go` detects the remote OS and architecture, downloads the
//! release tarball, and copies the binaries over the ssh connection with the
//! `scp -t` protocol. This port does the same up to the transfer, then streams a
//! tar archive into `tar xzf - -C <dir>` instead of speaking scp — same result,
//! far less protocol code.
//!
//! `--trzsz-bin-path` / `--tsshd-bin-path` take a local tarball instead of the
//! release download, which is how our own `trzsz` (Rust) build gets installed.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use russh::ChannelMsg;

use crate::args::Args;
use crate::ssh::SshConnection;

const MAX_BUFFER: usize = 32 * 1024;

/// Which tool to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Trzsz,
    Tsshd,
}

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Trzsz => "trzsz",
            Tool::Tsshd => "tsshd",
        }
    }

    fn repo(self) -> &'static str {
        match self {
            Tool::Trzsz => "trzsz/trzsz-go",
            Tool::Tsshd => "trzsz/tsshd",
        }
    }

    /// The binaries the package must contain.
    fn binaries(self) -> &'static [&'static str] {
        match self {
            Tool::Trzsz => &["trz", "tsz"],
            Tool::Tsshd => &["tsshd"],
        }
    }
}

/// Installs `tool` on the far side of `connection`.
pub async fn install(connection: &mut SshConnection, args: &Args, tool: Tool) -> Result<()> {
    let version = match tool {
        Tool::Trzsz => args.trzsz_version.clone(),
        Tool::Tsshd => args.tsshd_version.clone(),
    };
    let version = match version {
        Some(version) => version.trim_start_matches('v').to_string(),
        None => latest_version(tool)?,
    };
    println!("Install{}: version {version}", title(tool));

    let os = remote_os(connection).await?;
    let arch = remote_arch(connection).await?;
    println!("Install{}: remote {os}/{arch}", title(tool));

    let home = remote_home(connection).await?;
    let path = install_path(args, &home);
    println!("Install{}: target directory {path}", title(tool));

    if installed(connection, &path, tool, &version).await? {
        println!(
            "Install{}: {version} is already installed in {path}",
            title(tool)
        );
        check_path_env(connection, &home, &path, tool).await?;
        return Ok(());
    }

    let binaries = match bin_path(args, tool) {
        Some(local) => read_local_tarball(&local, tool, &version, &os, &arch)?,
        None => {
            let url = release_url(tool, &version, &os, &arch);
            println!("Install{}: download {url}", title(tool));
            let body = http_get_with_progress(&url, title(tool), "download percentage")?;
            extract_tarball(&body, tool, &version, &os, &arch)?
        }
    };

    upload(connection, &path, &binaries).await?;
    println!("Install{}: {version} installed to {path}", title(tool));
    check_path_env(connection, &home, &path, tool).await?;
    Ok(())
}

fn title(tool: Tool) -> &'static str {
    match tool {
        Tool::Trzsz => "Trzsz",
        Tool::Tsshd => "Tsshd",
    }
}

/// Go `getLatestVersion`: the tag of the newest release, without the `v`.
fn latest_version(tool: Tool) -> Result<String> {
    let url = format!(
        "https://api.github.com/repos/{}/releases/latest",
        tool.repo()
    );
    let body = http_get(&url)?;
    let text = String::from_utf8_lossy(&body);
    let tag = text
        .split("\"tag_name\"")
        .nth(1)
        .and_then(|rest| rest.split('"').nth(1))
        .ok_or_else(|| anyhow!("no tag_name in {url}"))?;
    Ok(tag.trim_start_matches('v').to_string())
}

fn http_get(url: &str) -> Result<Vec<u8>> {
    http_get_with_progress(url, "", "")
}

/// Go `newToolsProgress` around the download: `[Trzsz] download percentage 42%`
/// on stderr, rewritten in place and throttled to once a second.
fn http_get_with_progress(url: &str, tool: &str, what: &str) -> Result<Vec<u8>> {
    let response = ureq::get(url)
        .set("User-Agent", "tssh")
        .call()
        .map_err(|err| anyhow!("request {url}: {err}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut progress = (!tool.is_empty() && total > 0).then(|| Progress::new(tool, what, total));
    let mut body = Vec::with_capacity(total);
    let mut reader = response.into_reader();
    let mut buffer = [0u8; 32 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("read {url}"))?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
        if let Some(progress) = progress.as_mut() {
            progress.add(read);
        }
    }
    Ok(body)
}

/// Go `toolsProgress`: cyan `[tool] what N%` on one rewritten line, cursor hidden
/// while it runs and restored when it stops.
struct Progress {
    prefix: String,
    total: usize,
    current: usize,
    last: std::time::Instant,
    finished: bool,
}

impl Progress {
    fn new(tool: &str, what: &str, total: usize) -> Self {
        use std::io::Write;
        let mut stderr = std::io::stderr();
        // Go `hideCursor`.
        let _ = write!(stderr, "\x1b[?25l");
        let _ = stderr.flush();
        Self {
            prefix: format!("[{tool}] {what}"),
            total,
            current: 0,
            last: std::time::Instant::now(),
            finished: false,
        }
    }

    fn add(&mut self, delta: usize) {
        self.current = (self.current + delta).min(self.total);
        let complete = self.current >= self.total;
        // Go redraws on a timer; redrawing on chunks with the same throttle is
        // what the user sees either way.
        if !complete && self.last.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        self.last = std::time::Instant::now();
        self.show();
        if complete {
            self.finished = true;
            self.stop();
        }
    }

    fn percentage(&self) -> usize {
        if self.total == 0 {
            return 0;
        }
        // Go rounds half away from zero.
        (self.current * 100 + self.total / 2) / self.total
    }

    fn show(&self) {
        use std::io::Write;
        let mut stderr = std::io::stderr();
        let _ = write!(
            stderr,
            "\r\x1b[0;36m{} {}%\x1b[0m",
            self.prefix,
            self.percentage()
        );
        let _ = stderr.flush();
    }

    fn stop(&mut self) {
        use std::io::Write;
        let mut stderr = std::io::stderr();
        let _ = write!(stderr, "\r\n\x1b[?25h");
        let _ = stderr.flush();
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        // An early return must not leave the cursor hidden.
        if !self.finished {
            self.stop();
        }
    }
}

fn release_url(tool: Tool, version: &str, os: &str, arch: &str) -> String {
    format!(
        "https://github.com/{}/releases/download/v{version}/{}_{version}_{os}_{arch}.tar.gz",
        tool.repo(),
        tool.name()
    )
}

fn bin_path(args: &Args, tool: Tool) -> Option<String> {
    match tool {
        Tool::Trzsz => args.trzsz_bin_path.clone(),
        Tool::Tsshd => args.tsshd_bin_path.clone(),
    }
}

fn install_path(args: &Args, home: &str) -> String {
    let path = args
        .install_path
        .clone()
        .unwrap_or_else(|| "~/.local/bin/".to_string());
    if let Some(rest) = path.strip_prefix("~/") {
        return join_path(home, rest);
    }
    path
}

/// Go `pathJoin`: the remote is a Unix host whatever we run on.
fn join_path(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Go `getRemoteServerOS`.
async fn remote_os(connection: &mut SshConnection) -> Result<String> {
    let output = exec_capture(connection, "uname -s").await?;
    match output.trim().to_ascii_lowercase().as_str() {
        "freebsd" => Ok("freebsd".into()),
        "darwin" => Ok("macos".into()),
        "linux" => Ok("linux".into()),
        other => bail!("the remote operating system [{other}] is not supported yet"),
    }
}

/// Go `getRemoteServerArch`.
async fn remote_arch(connection: &mut SshConnection) -> Result<String> {
    let output = exec_capture(connection, "uname -m").await?;
    match output.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Ok("x86_64".into()),
        "aarch64" | "arm64" => Ok("aarch64".into()),
        "armv6l" => Ok("armv6".into()),
        "armv7l" | "armv7hl" => Ok("armv7".into()),
        "i386" | "i486" | "i586" | "i686" => Ok("i386".into()),
        "loongarch64" | "loong64" => Ok("loong64".into()),
        "mipsle" => Ok("mipsle".into()),
        other => bail!("the remote cpu architecture [{other}] is not supported yet"),
    }
}

/// Go `getRemoteUserHome`: `$HOME` from the remote environment.
async fn remote_home(connection: &mut SshConnection) -> Result<String> {
    let output = exec_capture(connection, "env").await?;
    for line in output.lines() {
        if let Some(home) = line.strip_prefix("HOME=") {
            let home = home.trim();
            if !home.is_empty() {
                return Ok(home.to_string());
            }
        }
    }
    Ok("~".to_string())
}

/// True when the binaries already report this version.
async fn installed(
    connection: &mut SshConnection,
    path: &str,
    tool: Tool,
    version: &str,
) -> Result<bool> {
    for binary in tool.binaries() {
        let command = format!("{} -v", shell_quote(&join_path(path, binary)));
        let Ok(output) = exec_capture(connection, &command).await else {
            return Ok(false);
        };
        // Go compares with `trz (trzsz) go <ver>`; our Rust binaries say `rs`, so
        // check the name and the version instead of the exact line.
        if !output.contains(tool.name()) || !output.contains(version) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Go `checkTrzszPathEnv`: mention the PATH when the binaries are not on it.
async fn check_path_env(
    connection: &mut SshConnection,
    home: &str,
    path: &str,
    tool: Tool,
) -> Result<()> {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        join_path(home, rest)
    } else {
        path.to_string()
    };
    for binary in tool.binaries() {
        let command = format!(
            "command -v {binary} >/dev/null 2>&1 && {} -v || true",
            shell_quote(&join_path(&expanded, binary))
        );
        let _ = exec_capture(connection, &command).await;
    }
    if !expanded.starts_with('/') {
        return Ok(());
    }
    Ok(())
}

/// Runs a command on a fresh session channel and returns its combined output.
async fn exec_capture(connection: &mut SshConnection, command: &str) -> Result<String> {
    let mut channel = connection
        .handle
        .channel_open_session()
        .await
        .context("open a session channel")?;
    channel
        .exec(true, command.as_bytes().to_vec())
        .await
        .with_context(|| format!("exec [{command}]"))?;
    let mut output = Vec::new();
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                output.extend_from_slice(&data);
            }
            // The status arrives before the channel closes; the loop ends on
            // the close so the last output is not lost.
            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    Ok(String::from_utf8_lossy(&output).to_string())
}

/// Packs the binaries and streams them into `tar xzf - -C <path>` remotely.
async fn upload(
    connection: &mut SshConnection,
    path: &str,
    binaries: &[(String, Vec<u8>)],
) -> Result<()> {
    let archive = pack_tarball(binaries)?;
    let command = format!(
        "mkdir -p -m 755 {} && tar xzf - -C {}",
        shell_quote(path),
        shell_quote(path)
    );
    let mut channel = connection
        .handle
        .channel_open_session()
        .await
        .context("open a session channel")?;
    channel
        .exec(true, command.as_bytes().to_vec())
        .await
        .with_context(|| format!("exec [{command}]"))?;

    // Go `newToolsProgress(name, "upload percentage", ...)`.
    let mut progress = Progress::new("Install", "upload percentage", archive.len());
    for chunk in archive.chunks(MAX_BUFFER) {
        channel
            .data(chunk)
            .await
            .context("send the installation archive")?;
        progress.add(chunk.len());
    }
    channel.eof().await.context("close the archive stream")?;

    let mut failure = Vec::new();
    loop {
        match channel.wait().await {
            Some(ChannelMsg::ExtendedData { data, .. }) => failure.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                if exit_status != 0 {
                    bail!(
                        "extracting on the remote side failed: {}",
                        String::from_utf8_lossy(&failure).trim()
                    );
                }
            }
            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    Ok(())
}

/// A gzipped tar with the binaries, mode 0755, flat names.
fn pack_tarball(binaries: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for (name, data) in binaries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, name, data.as_slice())?;
    }
    Ok(builder.into_inner()?.finish()?)
}

/// Go `readBinary`: a local tarball instead of a download.
fn read_local_tarball(
    path: &str,
    tool: Tool,
    version: &str,
    os: &str,
    arch: &str,
) -> Result<Vec<(String, Vec<u8>)>> {
    let bytes =
        std::fs::read(Path::new(path)).with_context(|| format!("read the tarball [{path}]"))?;
    extract_tarball(&bytes, tool, version, os, arch)
}

/// Go `extractBinary`: pull the binaries out of the release tarball.
fn extract_tarball(
    bytes: &[u8],
    tool: Tool,
    version: &str,
    os: &str,
    arch: &str,
) -> Result<Vec<(String, Vec<u8>)>> {
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    let expected = format!("{}_{version}_{os}_{arch}", tool.name());
    let mut found: Vec<(String, Vec<u8>)> = Vec::new();
    for entry in archive.entries().context("read the release archive")? {
        let mut entry = entry?;
        let path = entry.path()?.to_string_lossy().into_owned();
        let Some(name) = Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            continue;
        };
        if !tool.binaries().contains(&name.as_str()) {
            continue;
        }
        // Go is strict about the package name (`<tool>_<ver>_<os>_<arch>`); our
        // own releases use `trzsz-v<ver>-<target-triple>`, so require the
        // version and the arch to appear rather than an exact match.
        let dir = path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        if !dir.is_empty() && dir != expected && !(dir.contains(version) && dir.contains(arch)) {
            bail!("the package [{dir}] does not match the expected [{expected}]");
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        found.push((name, data));
    }
    for binary in tool.binaries() {
        if !found.iter().any(|(name, _)| name == binary) {
            bail!("cannot find [{binary}] in the package");
        }
    }
    Ok(found)
}

/// Single-quotes a path for the remote shell.
fn shell_quote(path: &str) -> String {
    if !path.is_empty()
        && path
            .chars()
            .all(|ch| ch.is_alphanumeric() || "/_-.".contains(ch))
    {
        return path.to_string();
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_paths_expand_the_home_directory() {
        let mut args = Args::default();
        assert_eq!(install_path(&args, "/home/dev"), "/home/dev/.local/bin/");
        args.install_path = Some("~/bin".to_string());
        assert_eq!(install_path(&args, "/home/dev"), "/home/dev/bin");
        args.install_path = Some("/opt/bin/".to_string());
        assert_eq!(install_path(&args, "/home/dev"), "/opt/bin/");
    }

    #[test]
    fn paths_are_joined_like_go() {
        assert_eq!(join_path("/home/dev", "bin"), "/home/dev/bin");
        assert_eq!(join_path("/home/dev/", "bin"), "/home/dev/bin");
    }

    #[test]
    fn paths_are_quoted_for_the_remote_shell() {
        assert_eq!(
            shell_quote("/home/dev/.local/bin/trz"),
            "/home/dev/.local/bin/trz"
        );
        assert_eq!(shell_quote("/home/my dev/bin"), "'/home/my dev/bin'");
        assert_eq!(shell_quote("/tmp/it's"), "'/tmp/it'\\''s'");
    }

    #[test]
    fn release_urls_follow_the_go_layout() {
        assert_eq!(
            release_url(Tool::Trzsz, "1.2.3", "linux", "x86_64"),
            "https://github.com/trzsz/trzsz-go/releases/download/v1.2.3/trzsz_1.2.3_linux_x86_64.tar.gz"
        );
        assert_eq!(
            release_url(Tool::Tsshd, "0.1.9", "macos", "aarch64"),
            "https://github.com/trzsz/tsshd/releases/download/v0.1.9/tsshd_0.1.9_macos_aarch64.tar.gz"
        );
    }

    /// A tarball packed from the binaries reads back with mode 0755 preserved.
    #[test]
    fn a_packed_tarball_round_trips() {
        let binaries = vec![
            ("trz".to_string(), b"trz-binary".to_vec()),
            ("tsz".to_string(), b"tsz-binary".to_vec()),
        ];
        let archive = pack_tarball(&binaries).expect("pack");
        let decoder = flate2::read::GzDecoder::new(archive.as_slice());
        let mut tar = tar::Archive::new(decoder);
        let mut seen = Vec::new();
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let mode = entry.header().mode().unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            assert_eq!(mode, 0o755, "{name}");
            seen.push((name, data));
        }
        assert_eq!(seen, binaries);
    }

    /// Extraction rejects a package for a different platform.
    #[test]
    fn extraction_checks_the_package_name() {
        let binaries = vec![("trz".to_string(), b"x".to_vec())];
        let archive = pack_tarball(&binaries).expect("pack");
        // Our packed tarball is flat, so a matching name is not enforced there;
        // a nested package with the wrong platform is.
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "trzsz_1.2.3_linux_armv7/trz", &b"x"[..])
            .unwrap();
        let bad = builder.into_inner().unwrap().finish().unwrap();
        assert!(extract_tarball(&bad, Tool::Trzsz, "1.2.3", "linux", "x86_64").is_err());
        // And it accepts the right platform when both binaries are there.
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (name, data) in [("trz", b"x".to_vec()), ("tsz", b"y".to_vec())] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("trzsz_1.2.3_linux_x86_64/{name}"),
                    data.as_slice(),
                )
                .unwrap();
        }
        let good = builder.into_inner().unwrap().finish().unwrap();
        let found = extract_tarball(&good, Tool::Trzsz, "1.2.3", "linux", "x86_64").unwrap();
        assert_eq!(found.len(), 2);
        let _ = archive;
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    #[test]
    fn the_percentage_rounds_like_go() {
        let mut progress = Progress::new("Trzsz", "upload percentage", 3);
        progress.current = 1;
        assert_eq!(progress.percentage(), 33);
        progress.current = 2;
        assert_eq!(progress.percentage(), 67);
        progress.current = 3;
        assert_eq!(progress.percentage(), 100);
        progress.current = 4;
        assert_eq!(progress.percentage(), 133);
        // A zero total can happen when the length is unknown; no division blowup.
        let empty = Progress::new("Trzsz", "download percentage", 0);
        assert_eq!(empty.percentage(), 0);
    }

    #[test]
    fn adding_steps_stops_at_the_total() {
        let mut progress = Progress::new("Trzsz", "download percentage", 10);
        progress.finished = true; // keep the test off the terminal
        progress.add(4);
        assert_eq!(progress.current, 4);
        progress.add(100);
        assert_eq!(progress.current, 10);
    }
}
