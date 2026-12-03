//! X11 forwarding (Go `forward_x11.go` + `xauth.go`).
//!
//! The remote X client is told only a *fake* cookie; the first connection on
//! each X11 channel is rewritten in place to carry the local *real* cookie
//! before it is piped to the local X server. That is what makes forwarding work
//! without handing the real credential to the server.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

const X11_PROTO: &str = "MIT-MAGIC-COOKIE-1";
/// Go `kSshX11TimeoutSlack`: `xauth generate`'s own timeout is widened a bit so
/// the local cookie does not die before the server-side timer.
const TIMEOUT_SLACK: u32 = 60;

/// What `DISPLAY` says, split the way OpenSSH splits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    pub hostname: String,
    pub display_number: u32,
    pub screen_number: u32,
}

/// One X11 forwarding session.
#[derive(Debug)]
pub struct X11Session {
    pub display: String,
    pub info: DisplayInfo,
    pub proto: String,
    pub real_cookie: Vec<u8>,
    pub fake_cookie: Vec<u8>,
    trusted: bool,
    timeout: u32,
    started: Instant,
    forwarded: Mutex<u16>,
}

/// The process-wide session, filled in after the `x11-req` succeeded.
static CURRENT: OnceLock<Arc<X11Session>> = OnceLock::new();

/// The X11 session, once `setup` succeeded.
pub fn current() -> Option<&'static Arc<X11Session>> {
    CURRENT.get()
}

/// Go `resolveDisplayEnv`: `host:display[.screen]`, with OpenSSH's charset rule.
pub fn resolve_display(display: &str) -> Result<DisplayInfo> {
    if let Some(bad) = display
        .chars()
        .find(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, ':' | '/' | '.' | '-' | '_')))
    {
        bail!("invalid character {bad:?} in DISPLAY {display:?}");
    }
    let Some(colon) = display.rfind(':') else {
        bail!("no ':' in DISPLAY {display:?}");
    };
    let hostname = &display[..colon];
    let tokens: Vec<&str> = display[colon + 1..].split('.').collect();
    let (number, screen) = match tokens.len() {
        1 => (tokens[0], ""),
        2 => (tokens[0], tokens[1]),
        _ => bail!("too many '.' in DISPLAY {display:?}"),
    };
    let display_number = number
        .parse::<u32>()
        .map_err(|e| anyhow!("invalid display number in DISPLAY {display:?}: {e}"))?;
    let screen_number = if screen.is_empty() {
        0
    } else {
        screen
            .parse::<u32>()
            .map_err(|e| anyhow!("invalid screen number in DISPLAY {display:?}: {e}"))?
    };
    Ok(DisplayInfo {
        hostname: hostname.to_string(),
        display_number,
        screen_number,
    })
}

/// Why X11 forwarding is wanted, if it is.
pub struct Request<'a> {
    /// `-X`
    pub x11_forward: bool,
    /// `-Y`
    pub x11_trusted: bool,
    /// `ForwardX11Trusted` when `-Y` was not given.
    pub forward_x11_trusted: Option<&'a str>,
    /// `ForwardX11Timeout` (`20m`, `none`, …).
    pub forward_x11_timeout: Option<&'a str>,
    /// `XAuthLocation`.
    pub xauth_location: Option<&'a str>,
}

fn yes(value: Option<&str>) -> bool {
    value
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "yes" | "true" | "on" | "1"
            )
        })
        .unwrap_or(false)
}

/// `ForwardX11 yes` in the config enables forwarding just like `-X`.
pub fn config_wants_forward(value: Option<&str>) -> bool {
    yes(value)
}

/// Builds the session and asks the server to forward X11.
///
/// Returns `None` when X11 was not requested or could not be set up; the caller
/// carries on either way (Go only warns).
pub async fn setup(
    channel: &russh::Channel<russh::client::Msg>,
    request: &Request<'_>,
) -> Option<Arc<X11Session>> {
    let wanted = request.x11_forward || request.x11_trusted;
    if !wanted {
        return None;
    }

    let display = std::env::var("DISPLAY").unwrap_or_default();
    if display.is_empty() {
        eprintln!("tssh: X11 forwarding is not working: DISPLAY is not set");
        return None;
    }
    let info = match resolve_display(&display) {
        Ok(info) => info,
        Err(err) => {
            eprintln!("tssh: X11 forwarding is not working: {err}");
            return None;
        }
    };

    // Go's rules: `-Y` forces trusted; otherwise `ForwardX11Trusted`, else
    // trusted only when we are ourselves inside a remote SSH session.
    let trusted = if request.x11_trusted {
        true
    } else {
        match request
            .forward_x11_trusted
            .map(|v| v.trim().to_ascii_lowercase())
        {
            Some(value) if value == "yes" || value == "true" => true,
            Some(value) if value == "no" || value == "false" => false,
            _ => in_remote_ssh(),
        }
    };

    let timeout = request
        .forward_x11_timeout
        .filter(|value| !value.eq_ignore_ascii_case("none"))
        .and_then(|value| crate::config::parse_ssh_time(value).ok())
        .unwrap_or(1200);

    let (proto, real_cookie) = match xauth_info(&display, trusted, timeout, request.xauth_location)
    {
        Ok(found) => found,
        Err(err) => {
            if trusted || cfg!(windows) || cfg!(target_os = "macos") {
                eprintln!("tssh: using a fake X11 cookie because: {err}");
                (X11_PROTO.to_string(), Vec::new())
            } else {
                eprintln!("tssh: X11 forwarding is not working: xauth failed: {err}");
                return None;
            }
        }
    };

    let real_cookie = if real_cookie.is_empty() {
        // Trusted forwarding without xauth: any cookie will do, the local X
        // server ignores authentication for the local machine.
        random_bytes(16)
    } else {
        real_cookie
    };
    let fake_cookie = random_bytes(real_cookie.len());

    let session = Arc::new(X11Session {
        display,
        info,
        proto,
        real_cookie,
        fake_cookie,
        trusted,
        timeout,
        started: Instant::now(),
        forwarded: Mutex::new(0),
    });

    let cookie = hex(&session.fake_cookie);
    if let Err(err) = channel
        .request_x11(
            true,
            false,
            session.proto.clone(),
            cookie,
            session.info.screen_number,
        )
        .await
    {
        eprintln!("tssh: the X11 forwarding request failed: {err}");
        eprintln!(
            "tssh: check [X11Forwarding, X11DisplayOffset, DisableForwarding] in [/etc/ssh/sshd_config]"
        );
        return None;
    }

    let _ = CURRENT.set(Arc::clone(&session));
    Some(session)
}

/// Go `getXauthInfo`: `untrusted` cookies are generated into a throwaway file,
/// trusted ones are read straight from the user's xauth database.
fn xauth_info(
    display: &str,
    trusted: bool,
    timeout: u32,
    xauth_location: Option<&str>,
) -> Result<(String, Vec<u8>)> {
    let xauth = xauth_path(xauth_location)?;

    let target = if display.starts_with('/') {
        match display.rfind(':') {
            Some(pos) if pos > 0 => format!("unix{}", &display[pos..]),
            _ => display.to_string(),
        }
    } else if let Some(rest) = display.strip_prefix("localhost:") {
        format!("unix:{rest}")
    } else {
        display.to_string()
    };

    let mut gen_path: Option<PathBuf> = None;
    if !trusted {
        let file = std::env::temp_dir().join(format!(
            "xauthfile_{}_{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        std::fs::File::create(&file).context("create the xauth temp file")?;
        let mut args = vec![
            "-f".to_string(),
            file.display().to_string(),
            "generate".to_string(),
            target.clone(),
            X11_PROTO.to_string(),
            "untrusted".to_string(),
        ];
        if timeout > 0 {
            args.push("timeout".to_string());
            args.push((timeout.saturating_add(TIMEOUT_SLACK)).to_string());
        }
        let output =
            run_xauth(&xauth, &args).map_err(|err| anyhow!("xauth generate failed: {err}"))?;
        if !output.trim().is_empty() {
            eprintln!("tssh: xauth generate: {}", output.trim());
        }
        gen_path = Some(file);
    }

    let mut args = vec!["-q".to_string(), "-n".to_string()];
    if let Some(path) = &gen_path {
        args.push("-f".to_string());
        args.push(path.display().to_string());
    }
    args.push("list".to_string());
    args.push(target.clone());
    let output = run_xauth(&xauth, &args).map_err(|err| anyhow!("xauth list failed: {err}"))?;
    if let Some(path) = &gen_path {
        let _ = std::fs::remove_file(path);
    }

    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let cookie =
            unhex(fields[2]).ok_or_else(|| anyhow!("decode cookie [{}] failed", fields[2]))?;
        return Ok((fields[1].to_string(), cookie));
    }
    bail!("no matching xauth entry for {target}")
}

/// Go `getXauthPath`.
fn xauth_path(configured: Option<&str>) -> Result<String> {
    if let Some(path) = configured.filter(|path| !path.is_empty()) {
        if std::path::Path::new(path).is_file() {
            return Ok(path.to_string());
        }
        eprintln!("tssh: XAuthLocation [{path}] not found, using xauth from PATH");
    }
    // `xauth` on PATH: spawn it and see.
    match std::process::Command::new("xauth")
        .arg("-V")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(_) => Ok("xauth".to_string()),
        Err(_) => Err(anyhow!("no xauth program")),
    }
}

fn run_xauth(xauth: &str, args: &[String]) -> Result<String> {
    let output = std::process::Command::new(xauth)
        .args(args)
        .output()
        .with_context(|| format!("run {xauth}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        bail!("{}", err.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Go `isRunningInRemoteSsh`: are we inside someone else's SSH session?
fn in_remote_ssh() -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn random_bytes(len: usize) -> Vec<u8> {
    use aes_gcm::aead::rand_core::RngCore;
    let mut bytes = vec![0u8; len];
    aes_gcm::aead::OsRng.fill_bytes(&mut bytes);
    bytes
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

impl X11Session {
    /// Go `serveX11`: rewrite the cookie, dial the local X server, then pump.
    pub async fn serve(self: Arc<Self>, channel: russh::Channel<russh::client::Msg>) {
        if !self.trusted
            && self.timeout > 0
            && self.started.elapsed() > Duration::from_secs(self.timeout as u64)
        {
            eprintln!(
                "tssh: rejected an X11 connection: ForwardX11Timeout ({} s) expired",
                self.timeout
            );
            let _ = channel.close().await;
            return;
        }

        let mut stream = channel.into_stream();
        let packet = match self.substitute(&mut stream).await {
            Ok(packet) => packet,
            Err(err) => {
                eprintln!("tssh: rejected an X11 connection: {err}");
                return;
            }
        };

        match dial_local(&self.display, &self.info).await {
            Ok(mut socket) => {
                use tokio::io::AsyncWriteExt;
                if let Err(err) = socket.write_all(&packet).await {
                    eprintln!(
                        "tssh: X11 forwarding write to [{}] failed: {err}",
                        self.display
                    );
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut socket).await;
            }
            Err(err) => eprintln!("tssh: X11 forwarding dial [{}] failed: {err}", self.display),
        }
    }

    /// Go `substituteX11Packet`: read the setup packet, check the fake cookie,
    /// and overwrite it with the real one.
    async fn substitute<S>(&self, stream: &mut S) -> Result<Vec<u8>>
    where
        S: tokio::io::AsyncRead + Unpin,
    {
        use tokio::io::AsyncReadExt;

        let mut buffer = vec![0u8; 4096];
        let mut filled = 0;
        while filled < 12 {
            let read = stream.read(&mut buffer[filled..]).await?;
            if read == 0 {
                bail!("connection closed while reading the header");
            }
            filled += read;
        }

        let big_endian = match buffer[0] {
            0x42 => true,
            0x6c => false,
            other => bail!("bad byte order byte: {other:#x}"),
        };
        let word = |offset: usize| {
            let (first, second) = (buffer[offset] as usize, buffer[offset + 1] as usize);
            if big_endian {
                (first << 8) | second
            } else {
                (second << 8) | first
            }
        };
        let proto_len = word(6);
        let cookie_len = word(8);

        if proto_len != self.proto.len() {
            bail!(
                "proto length mismatch: packet={proto_len} local={}",
                self.proto.len()
            );
        }
        if cookie_len != self.fake_cookie.len() || cookie_len != self.real_cookie.len() {
            bail!(
                "cookie length mismatch: packet={cookie_len} fake={} real={}",
                self.fake_cookie.len(),
                self.real_cookie.len()
            );
        }

        let padded_proto = (proto_len + 3) & !3;
        let padded_cookie = (cookie_len + 3) & !3;
        let header_len = 12 + padded_proto + padded_cookie;
        if header_len > buffer.len() {
            bail!("packet too large: {header_len} bytes");
        }
        while filled < header_len {
            let read = stream.read(&mut buffer[filled..header_len]).await?;
            if read == 0 {
                bail!("connection closed while reading the packet");
            }
            filled += read;
        }
        buffer.truncate(header_len);

        if buffer[12..12 + proto_len] != *self.proto.as_bytes() {
            bail!(
                "auth proto mismatch: packet={} local={}",
                String::from_utf8_lossy(&buffer[12..12 + proto_len]),
                self.proto
            );
        }

        let offset = 12 + padded_proto;
        if buffer[offset..offset + cookie_len] != self.fake_cookie[..] {
            bail!("authentication cookie mismatch");
        }
        buffer[offset..offset + cookie_len].copy_from_slice(&self.real_cookie);

        if let Ok(mut count) = self.forwarded.lock() {
            *count = count.saturating_add(1);
            if *count == 1 && std::env::var_os("TRZSZ_DEBUG").is_some() {
                eprintln!("tssh: X11 forwarding is serving [{}]", self.display);
            }
        }
        Ok(buffer)
    }
}

/// Dials the local X server the way Go does: an absolute path or
/// `localhost:…` is a unix socket, otherwise TCP from port 6000.
#[cfg_attr(not(unix), allow(unused_variables))]
async fn dial_local(display: &str, info: &DisplayInfo) -> Result<LocalX> {
    #[cfg(unix)]
    {
        use tokio::net::UnixStream;
        let path = if display.starts_with('/') {
            Some(display.to_string())
        } else if info.hostname.is_empty() || info.hostname == "localhost" {
            Some(format!("/tmp/.X11-unix/X{}", info.display_number))
        } else {
            None
        };
        if let Some(path) = path {
            return Ok(LocalX::Unix(UnixStream::connect(path).await?));
        }
    }
    let host = if info.hostname.is_empty() {
        "127.0.0.1"
    } else {
        info.hostname.as_str()
    };
    let port = 6000u16.saturating_add(u16::try_from(info.display_number).unwrap_or(0));
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("resolve {host}:{port}"))?
        .collect();
    let addr = *addrs
        .first()
        .ok_or_else(|| anyhow!("{host}:{port} did not resolve"))?;
    let stream = tokio::time::timeout(Duration::from_secs(1), tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("connect to {addr} timed out"))??;
    Ok(LocalX::Tcp(stream))
}

enum LocalX {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    Tcp(tokio::net::TcpStream),
}

impl tokio::io::AsyncRead for LocalX {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            LocalX::Unix(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
            LocalX::Tcp(stream) => std::pin::Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for LocalX {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            #[cfg(unix)]
            LocalX::Unix(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
            LocalX::Tcp(stream) => std::pin::Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            LocalX::Unix(stream) => std::pin::Pin::new(stream).poll_flush(cx),
            LocalX::Tcp(stream) => std::pin::Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            LocalX::Unix(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
            LocalX::Tcp(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_split_like_openssh() {
        assert_eq!(
            resolve_display(":0").unwrap(),
            DisplayInfo {
                hostname: String::new(),
                display_number: 0,
                screen_number: 0
            }
        );
        assert_eq!(
            resolve_display("localhost:10.1").unwrap(),
            DisplayInfo {
                hostname: "localhost".into(),
                display_number: 10,
                screen_number: 1
            }
        );
        assert!(resolve_display("nohost").is_err());
        assert!(resolve_display(":0.1.2").is_err());
        assert!(resolve_display(":x").is_err());
        assert!(resolve_display(":0;rm").is_err());
    }

    #[test]
    fn hex_round_trips() {
        let bytes = vec![0x00, 0x0f, 0xff, 0xa5];
        let text = hex(&bytes);
        assert_eq!(text, "000fffa5");
        assert_eq!(unhex(&text).unwrap(), bytes);
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }

    #[test]
    fn the_fake_cookie_is_replaced_in_place() {
        let session = X11Session {
            display: ":0".into(),
            info: DisplayInfo {
                hostname: String::new(),
                display_number: 0,
                screen_number: 0,
            },
            proto: X11_PROTO.into(),
            real_cookie: vec![0xaa; 16],
            fake_cookie: vec![0xbb; 16],
            trusted: false,
            timeout: 0,
            started: Instant::now(),
            forwarded: Mutex::new(0),
        };

        // A big-endian X11 setup packet: byte order, protocol, cookie.
        let mut packet = vec![0x42, 0, 11, 0, 0, 0];
        packet.extend_from_slice(&(X11_PROTO.len() as u16).to_be_bytes());
        packet.extend_from_slice(&16u16.to_be_bytes());
        packet.extend_from_slice(&[0, 0]);
        packet.extend_from_slice(X11_PROTO.as_bytes());
        packet.extend_from_slice(&[0, 0]); // pad the 18-byte name to 4
        packet.extend_from_slice(&[0xbb; 16]);

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let rewritten = runtime.block_on(async {
            let mut cursor = std::io::Cursor::new(packet.clone());
            session.substitute(&mut cursor).await.unwrap()
        });
        assert_eq!(&rewritten[rewritten.len() - 16..], &[0xaa; 16][..]);
        assert_eq!(*session.forwarded.lock().unwrap(), 1);
    }

    #[test]
    fn a_wrong_cookie_is_rejected() {
        let session = X11Session {
            display: ":0".into(),
            info: DisplayInfo {
                hostname: String::new(),
                display_number: 0,
                screen_number: 0,
            },
            proto: X11_PROTO.into(),
            real_cookie: vec![0xaa; 16],
            fake_cookie: vec![0xbb; 16],
            trusted: false,
            timeout: 0,
            started: Instant::now(),
            forwarded: Mutex::new(0),
        };
        let mut packet = vec![0x6c, 0, 11, 0, 0, 0]; // little-endian
        packet.extend_from_slice(&(X11_PROTO.len() as u16).to_le_bytes());
        packet.extend_from_slice(&16u16.to_le_bytes());
        packet.extend_from_slice(&[0, 0]);
        packet.extend_from_slice(X11_PROTO.as_bytes());
        packet.extend_from_slice(&[0, 0]);
        packet.extend_from_slice(&[0xcc; 16]);

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let err = runtime.block_on(async {
            let mut cursor = std::io::Cursor::new(packet.clone());
            session.substitute(&mut cursor).await.unwrap_err()
        });
        assert!(err.to_string().contains("cookie mismatch"), "{err}");
    }
}
