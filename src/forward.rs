//! Port forwarding: `-L`, `-R`, `-D` and `-W`.
//!
//! Each forward is a small pump between a socket and one ssh channel. `-L` and
//! `-D` listen locally and open a `direct-tcpip` channel; `-R` asks the server
//! to listen (`tcpip_forward`) and answers the channels it then opens; `-W`
//! simply hands stdin/stdout to one channel.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use russh::Channel;
use russh::client::Handle;

use crate::args::Args;
use crate::ssh::ClientHandler;

/// A parsed forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forward {
    /// `-L [bind:]port:host:hostport` — listen here, connect there.
    Local {
        bind: String,
        port: u16,
        host: String,
        host_port: u16,
    },
    /// `-R [bind:]port:host:hostport` — the server listens, we connect.
    Remote {
        bind: String,
        port: u16,
        host: String,
        host_port: u16,
    },
    /// `-D [bind:]port` — a SOCKS5 proxy on the local side.
    Dynamic { bind: String, port: u16 },
}

impl Forward {
    /// A one line description, for `--debug` and errors.
    pub fn describe(&self) -> String {
        match self {
            Forward::Local {
                bind,
                port,
                host,
                host_port,
            } => format!("-L {bind}:{port} -> {host}:{host_port}"),
            Forward::Remote {
                bind,
                port,
                host,
                host_port,
            } => format!("-R {bind}:{port} -> {host}:{host_port}"),
            Forward::Dynamic { bind, port } => format!("-D {bind}:{port} (socks5)"),
        }
    }
}

/// Splits `[bind_address:]rest`: a bracketed bind address, or one extra field
/// before `plain_fields` allow. Everything after the bind address comes back
/// verbatim, so `host:port` can carry its own `[::1]` brackets.
fn split_bind(spec: &str) -> Result<(String, String)> {
    let spec = spec.trim();
    if spec.is_empty() {
        bail!("empty forwarding specification");
    }
    if let Some(rest) = spec.strip_prefix('[') {
        let (address, rest) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("unterminated [ in {spec}"))?;
        let rest = rest
            .strip_prefix(':')
            .ok_or_else(|| anyhow!("expected [address]:port..., got {spec}"))?;
        return Ok((address.to_string(), rest.to_string()));
    }
    let Some((first, rest)) = spec.split_once(':') else {
        // `-D 1080`: a bare port, no bind address.
        return Ok(("127.0.0.1".to_string(), spec.to_string()));
    };
    // A leading number is the listen port; anything else is a bind address.
    if first.chars().all(|ch| ch.is_ascii_digit()) {
        return Ok(("127.0.0.1".to_string(), spec.to_string()));
    }
    Ok((first.to_string(), rest.to_string()))
}

/// `-L` / `-R` specification. `gateway` (`-g`) widens the bind address.
pub fn parse_forward(spec: &str, gateway: bool, remote: bool) -> Result<Forward> {
    let (mut bind, rest) = split_bind(spec)?;
    let (port, target) = rest
        .split_once(':')
        .ok_or_else(|| anyhow!("expected [bind_address:]port:host:hostport, got {spec}"))?;
    let port: u16 = port
        .parse()
        .with_context(|| format!("invalid port in {spec}"))?;
    let (host, host_port) =
        split_target(target).with_context(|| format!("invalid target in {spec}"))?;
    if gateway && bind == "127.0.0.1" {
        bind = "0.0.0.0".to_string();
    }
    Ok(if remote {
        Forward::Remote {
            bind,
            port,
            host,
            host_port,
        }
    } else {
        Forward::Local {
            bind,
            port,
            host,
            host_port,
        }
    })
}

/// `-D [bind_address:]port`.
pub fn parse_dynamic(spec: &str, gateway: bool) -> Result<Forward> {
    let (mut bind, rest) = split_bind(spec)?;
    if rest.contains(':') {
        bail!("expected [bind_address:]port, got {spec}");
    }
    let port: u16 = rest
        .parse()
        .with_context(|| format!("invalid port in {spec}"))?;
    if gateway && bind == "127.0.0.1" {
        bind = "0.0.0.0".to_string();
    }
    Ok(Forward::Dynamic { bind, port })
}

/// Everything the client needs to know about the `-R` forwards it registered.
#[derive(Debug, Default)]
pub struct RemoteForwards {
    /// (address the server bound, port) -> (host, port) we dial locally.
    targets: Mutex<HashMap<(String, u16), (String, u16)>>,
}

impl RemoteForwards {
    pub fn register(&self, bind: &str, port: u16, host: &str, host_port: u16) {
        if let Ok(mut targets) = self.targets.lock() {
            targets.insert((bind.to_string(), port), (host.to_string(), host_port));
        }
    }

    pub fn lookup(&self, address: &str, port: u16) -> Option<(String, u16)> {
        let targets = self.targets.lock().ok()?;
        // The server echoes the address it bound; match the port alone too,
        // because `localhost` may come back as `127.0.0.1`.
        targets
            .get(&(address.to_string(), port))
            .or_else(|| {
                targets
                    .iter()
                    .find(|((_, bound_port), _)| *bound_port == port)
                    .map(|(_, target)| target)
            })
            .cloned()
    }
}

/// Copies between a socket and an ssh channel until either side is done.
pub(crate) async fn pump<IO>(channel: Channel<russh::client::Msg>, io: IO)
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let mut stream = channel.into_stream();
    let mut io = io;
    let _ = tokio::io::copy_bidirectional(&mut io, &mut stream).await;
    let _ = tokio::io::AsyncWriteExt::shutdown(&mut io).await;
}

/// Starts every forward from the command line. Returns after they are up.
pub async fn start(
    handle: &Arc<Handle<ClientHandler>>,
    args: &Args,
    remote_forwards: Arc<RemoteForwards>,
) -> Result<Vec<tokio::task::JoinHandle<()>>> {
    let handle = Arc::clone(handle);
    let mut tasks = Vec::new();
    for spec in &args.local_forward {
        let forward = parse_forward(spec, args.gateway, false)?;
        if args.debug {
            eprintln!("tssh: {}", forward.describe());
        }
        tasks.push(start_local(Arc::clone(&handle), forward).await?);
    }
    for spec in &args.dynamic_forward {
        let forward = parse_dynamic(spec, args.gateway)?;
        if args.debug {
            eprintln!("tssh: {}", forward.describe());
        }
        tasks.push(start_dynamic(Arc::clone(&handle), forward).await?);
    }
    for spec in &args.remote_forward {
        let forward = parse_forward(spec, args.gateway, true)?;
        if args.debug {
            eprintln!("tssh: {}", forward.describe());
        }
        start_remote(&forward, &remote_forwards).await?;
    }
    Ok(tasks)
}

async fn start_local(
    handle: Arc<Handle<ClientHandler>>,
    forward: Forward,
) -> Result<tokio::task::JoinHandle<()>> {
    let Forward::Local {
        bind,
        port,
        host,
        host_port,
    } = forward
    else {
        bail!("not a local forward");
    };
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port))
        .await
        .with_context(|| format!("cannot listen on {bind}:{port}"))?;
    let actual = listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(port);
    eprintln!("tssh: listening on {bind}:{actual}, forwarding to {host}:{host_port}");

    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, origin)) = listener.accept().await else {
                return;
            };
            let handle = handle.clone();
            let host = host.clone();
            let origin_host = origin.ip().to_string();
            let origin_port = u32::from(origin.port());
            tokio::spawn(async move {
                match handle
                    .channel_open_direct_tcpip(
                        host.clone(),
                        u32::from(host_port),
                        origin_host,
                        origin_port,
                    )
                    .await
                {
                    Ok(channel) => pump(channel, socket).await,
                    Err(err) => {
                        eprintln!("tssh: cannot open {host}:{host_port}: {err}");
                    }
                }
            });
        }
    });
    Ok(task)
}

/// `-R` only has to remember the local target; `SshConnection::open` asked
/// the server to listen before this runs.
async fn start_remote(forward: &Forward, remote_forwards: &Arc<RemoteForwards>) -> Result<()> {
    let Forward::Remote {
        bind,
        port,
        host,
        host_port,
    } = forward
    else {
        bail!("not a remote forward");
    };
    remote_forwards.register(bind, *port, host, *host_port);
    eprintln!("tssh: remote {bind}:{port} forwarding to {host}:{host_port}");
    Ok(())
}

async fn start_dynamic(
    handle: Arc<Handle<ClientHandler>>,
    forward: Forward,
) -> Result<tokio::task::JoinHandle<()>> {
    let Forward::Dynamic { bind, port } = forward else {
        bail!("not a dynamic forward");
    };
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port))
        .await
        .with_context(|| format!("cannot listen on {bind}:{port}"))?;
    let actual = listener
        .local_addr()
        .map(|addr| addr.port())
        .unwrap_or(port);
    eprintln!("tssh: socks5 proxy on {bind}:{actual}");

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, origin)) = listener.accept().await else {
                return;
            };
            let handle = handle.clone();
            tokio::spawn(async move {
                let target = match socks5_handshake(&mut socket).await {
                    Ok(target) => target,
                    Err(err) => {
                        if !err.is_empty() {
                            eprintln!("tssh: socks5: {err}");
                        }
                        return;
                    }
                };
                let origin_host = origin.ip().to_string();
                match handle
                    .channel_open_direct_tcpip(
                        target.0.clone(),
                        u32::from(target.1),
                        origin_host,
                        u32::from(origin.port()),
                    )
                    .await
                {
                    Ok(channel) => pump(channel, socket).await,
                    Err(err) => {
                        eprintln!("tssh: socks5: cannot open {}:{}: {err}", target.0, target.1)
                    }
                }
            });
        }
    });
    Ok(task)
}

/// Minimal SOCKS5: no authentication, CONNECT only.
async fn socks5_handshake(socket: &mut tokio::net::TcpStream) -> Result<(String, u16), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut head = [0u8; 2];
    socket
        .read_exact(&mut head)
        .await
        .map_err(|_| String::new())?;
    if head[0] != 5 {
        return Err("not a socks5 request".to_string());
    }
    let mut methods = vec![0u8; usize::from(head[1])];
    socket
        .read_exact(&mut methods)
        .await
        .map_err(|_| String::new())?;
    // No auth only.
    socket.write_all(&[5, 0]).await.map_err(|e| e.to_string())?;

    let mut request = [0u8; 4];
    socket
        .read_exact(&mut request)
        .await
        .map_err(|_| String::new())?;
    if request[0] != 5 {
        return Err("not a socks5 request".to_string());
    }
    if request[1] != 1 {
        let _ = socket.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        return Err("only CONNECT is supported".to_string());
    }
    let host = match request[3] {
        1 => {
            let mut addr = [0u8; 4];
            socket
                .read_exact(&mut addr)
                .await
                .map_err(|e| e.to_string())?;
            std::net::Ipv4Addr::from(addr).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            socket
                .read_exact(&mut len)
                .await
                .map_err(|e| e.to_string())?;
            let mut name = vec![0u8; usize::from(len[0])];
            socket
                .read_exact(&mut name)
                .await
                .map_err(|e| e.to_string())?;
            String::from_utf8_lossy(&name).to_string()
        }
        4 => {
            let mut addr = [0u8; 16];
            socket
                .read_exact(&mut addr)
                .await
                .map_err(|e| e.to_string())?;
            std::net::Ipv6Addr::from(addr).to_string()
        }
        _ => return Err("unknown address type".to_string()),
    };
    let mut port = [0u8; 2];
    socket
        .read_exact(&mut port)
        .await
        .map_err(|e| e.to_string())?;
    let port = u16::from_be_bytes(port);
    socket
        .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .map_err(|e| e.to_string())?;
    Ok((host, port))
}

/// `-W host:port`: stdin/stdout are the channel.
pub async fn stdio(handle: &Handle<ClientHandler>, target: &str) -> Result<i32> {
    use std::io::{Read, Write};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (host, port) = split_target(target)?;
    let channel = handle
        .channel_open_direct_tcpip(host.clone(), u32::from(port), "127.0.0.1", 0)
        .await
        .with_context(|| format!("cannot open {host}:{port}"))?;
    let (mut reader, mut writer) = tokio::io::split(channel.into_stream());

    // stdin -> channel, through a thread because console reads block.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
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
    let upstream = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if writer.write_all(&chunk).await.is_err() {
                return;
            }
        }
        let _ = writer.shutdown().await;
    });

    // channel -> stdout
    let mut out = std::io::stdout();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = out.flush();
            }
        }
    }
    upstream.abort();
    Ok(0)
}

/// `host:port` or `[::1]:port`.
pub fn split_target(target: &str) -> Result<(String, u16)> {
    let target = target.trim();
    if let Some(rest) = target.strip_prefix('[') {
        let (host, rest) = rest
            .split_once(']')
            .ok_or_else(|| anyhow!("unterminated [ in {target}"))?;
        let port = rest
            .strip_prefix(':')
            .ok_or_else(|| anyhow!("expected [host]:port, got {target}"))?;
        return Ok((
            host.to_string(),
            port.parse()
                .with_context(|| format!("invalid port in {target}"))?,
        ));
    }
    let (host, port) = target
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("expected host:port, got {target}"))?;
    Ok((
        host.to_string(),
        port.parse()
            .with_context(|| format!("invalid port in {target}"))?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plain_local_forward() {
        assert_eq!(
            parse_forward("8080:example.com:80", false, false).unwrap(),
            Forward::Local {
                bind: "127.0.0.1".into(),
                port: 8080,
                host: "example.com".into(),
                host_port: 80
            }
        );
    }

    #[test]
    fn parses_a_bound_local_forward() {
        assert_eq!(
            parse_forward("0.0.0.0:8080:example.com:80", false, false).unwrap(),
            Forward::Local {
                bind: "0.0.0.0".into(),
                port: 8080,
                host: "example.com".into(),
                host_port: 80
            }
        );
    }

    #[test]
    fn gateway_widens_the_default_bind() {
        let forward = parse_forward("8080:example.com:80", true, false).unwrap();
        assert!(matches!(forward, Forward::Local { ref bind, .. } if bind == "0.0.0.0"));
    }

    #[test]
    fn parses_ipv6_targets_in_brackets() {
        assert_eq!(
            parse_forward("9000:[::1]:80", false, false).unwrap(),
            Forward::Local {
                bind: "127.0.0.1".into(),
                port: 9000,
                host: "::1".into(),
                host_port: 80
            }
        );
        assert_eq!(
            parse_forward("[::1]:9000:db:5432", false, true).unwrap(),
            Forward::Remote {
                bind: "::1".into(),
                port: 9000,
                host: "db".into(),
                host_port: 5432
            }
        );
    }

    #[test]
    fn rejects_broken_specs() {
        assert!(parse_forward("8080", false, false).is_err());
        assert!(parse_forward("port:host:80", false, false).is_err());
        assert!(parse_forward("8080:host", false, false).is_err());
        assert!(parse_forward("", false, false).is_err());
    }

    #[test]
    fn parses_dynamic_forwards() {
        assert_eq!(
            parse_dynamic("1080", false).unwrap(),
            Forward::Dynamic {
                bind: "127.0.0.1".into(),
                port: 1080
            }
        );
        assert_eq!(
            parse_dynamic("0.0.0.0:1080", false).unwrap(),
            Forward::Dynamic {
                bind: "0.0.0.0".into(),
                port: 1080
            }
        );
    }

    #[test]
    fn remote_targets_are_found_by_port() {
        let forwards = RemoteForwards::default();
        forwards.register("localhost", 8080, "127.0.0.1", 22);
        assert_eq!(
            forwards.lookup("localhost", 8080),
            Some(("127.0.0.1".to_string(), 22))
        );
        // The server may echo a different address for the same port.
        assert_eq!(
            forwards.lookup("127.0.0.1", 8080),
            Some(("127.0.0.1".to_string(), 22))
        );
        assert_eq!(forwards.lookup("localhost", 9999), None);
    }

    #[test]
    fn splits_stdio_targets() {
        assert_eq!(
            split_target("example.com:80").unwrap(),
            ("example.com".to_string(), 80)
        );
        assert_eq!(split_target("[::1]:80").unwrap(), ("::1".to_string(), 80));
        assert!(split_target("example.com").is_err());
        assert!(split_target("host:port").is_err());
    }
}
