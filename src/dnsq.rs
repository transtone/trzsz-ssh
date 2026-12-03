//! Go `dns.go`: the custom DNS server (`--dns`, `~/.tssh.conf` `CustomDnsServer`).
//!
//! Only the resolver half is ported: enough of the DNS wire format to ask a
//! server for `A`/`AAAA` records so a connection can bypass the system
//! resolver, plus `SSHFP` lookups for the known_hosts hint. DNSSEC validation
//! (RSA/ECDSA chains to the IANA trust anchors) is not ported.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

/// `udp://` is the default, `tcp://` for servers that need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Udp,
    Tcp,
}

/// One DNS server, Go `dnsServer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub network: Network,
    pub host: String,
    pub port: u16,
}

impl Server {
    /// Go `resolveDnsAddress`: `[udp://|tcp://]host[:port]`, port 53 by default.
    pub fn parse(spec: &str) -> Result<Self> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err(anyhow!("empty DNS server"));
        }
        let (network, rest) = match spec.split_once("://") {
            Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
                "tcp" => (Network::Tcp, rest),
                "udp" => (Network::Udp, rest),
                other => return Err(anyhow!("unsupported DNS scheme [{other}]")),
            },
            // Go assumes udp when no scheme is given.
            None => (Network::Udp, spec),
        };
        // `[::1]:53`, `1.1.1.1:53`, `1.1.1.1`, `::1`, `dns.example`.
        let (host, port) = if let Some(rest) = rest.strip_prefix('[') {
            // A bracketed IPv6 literal; the port follows the closing bracket.
            match rest.split_once(']') {
                Some((host, tail)) => {
                    let port = tail.strip_prefix(':').unwrap_or_default();
                    let port = if port.is_empty() {
                        53
                    } else {
                        port.parse()
                            .with_context(|| format!("parse the DNS port [{port}]"))?
                    };
                    (host, port)
                }
                None => return Err(anyhow!("DNS server [{spec}] has an unclosed bracket")),
            }
        } else if rest.matches(':').count() == 1 {
            let (host, port) = rest.split_once(':').expect("one colon");
            let port = port
                .parse()
                .with_context(|| format!("parse the DNS port [{port}]"))?;
            (host, port)
        } else {
            // No port (Go's SplitHostPort fails), including bare IPv6 literals.
            (rest, 53)
        };
        let host = host.trim();
        if host.is_empty() {
            return Err(anyhow!("DNS server [{spec}] has no host"));
        }
        Ok(Self {
            network,
            host: host.to_string(),
            port,
        })
    }

    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn socket_addr(&self) -> Result<SocketAddr> {
        let address = self.address();
        address
            .to_socket_addrs()
            .with_context(|| format!("resolve the DNS server [{address}]"))?
            .next()
            .ok_or_else(|| anyhow!("DNS server [{address}] has no address"))
    }
}

impl std::fmt::Display for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = match self.network {
            Network::Udp => "udp",
            Network::Tcp => "tcp",
        };
        write!(f, "{scheme}://{}", self.address())
    }
}

pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SSHFP: u16 = 44;

/// One answer, with the raw RDATA kept so the caller parses what it asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub rtype: u16,
    pub ttl: u32,
    pub rdata: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Response {
    /// The server's answer was cut off: ask again over TCP.
    pub truncated: bool,
    /// The AD bit; only informational without DNSSEC validation.
    pub authenticated: bool,
    pub records: Vec<Record>,
}

/// Go `lookupDnsSrv`-style query: ask this server and parse the answer.
pub fn lookup(server: &Server, name: &str, rtype: u16, timeout: Duration) -> Result<Response> {
    let query = build_query(random_id(), name, rtype)?;
    let Some(response) = exchange(server, &query, timeout)? else {
        return Err(anyhow!("DNS query for [{name}] got no answer"));
    };
    let (id, parsed) = parse_response(&response).context("parse the DNS response")?;
    if id != u16::from_be_bytes([query[0], query[1]]) {
        return Err(anyhow!("DNS response id does not match the query"));
    }
    if parsed.truncated && server.network == Network::Udp {
        // The answer did not fit in a datagram: repeat over TCP, like Go's
        // resolver does when it sees the TC bit.
        let tcp = Server {
            network: Network::Tcp,
            ..server.clone()
        };
        if let Some(response) = exchange(&tcp, &query, timeout)? {
            let (_, mut parsed) = parse_response(&response)?;
            parsed.truncated = false;
            return Ok(parsed);
        }
    }
    Ok(parsed)
}

fn exchange(server: &Server, query: &[u8], timeout: Duration) -> Result<Option<Vec<u8>>> {
    let address = server.socket_addr()?;
    match server.network {
        Network::Udp => {
            let socket = UdpSocket::bind(("0.0.0.0", 0)).context("bind a UDP socket")?;
            socket.set_read_timeout(Some(timeout))?;
            socket.set_write_timeout(Some(timeout))?;
            socket
                .connect(address)
                .with_context(|| format!("connect to the DNS server {address}"))?;
            socket.send(query).context("send the DNS query")?;
            let mut buffer = [0u8; 4096];
            match socket.recv(&mut buffer) {
                Ok(read) => Ok(Some(buffer[..read].to_vec())),
                Err(err) => Err(anyhow!("read the DNS answer: {err}")),
            }
        }
        Network::Tcp => {
            let mut stream = TcpStream::connect_timeout(&address, timeout)
                .with_context(|| format!("connect to the DNS server {address}"))?;
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            // DNS over TCP prefixes the message with its length.
            let mut framed = Vec::with_capacity(2 + query.len());
            framed.extend_from_slice(&(query.len() as u16).to_be_bytes());
            framed.extend_from_slice(query);
            stream.write_all(&framed).context("send the DNS query")?;
            let mut head = [0u8; 2];
            stream
                .read_exact(&mut head)
                .context("read the DNS length")?;
            let length = usize::from(u16::from_be_bytes(head));
            let mut body = vec![0u8; length];
            stream
                .read_exact(&mut body)
                .context("read the DNS answer")?;
            Ok(Some(body))
        }
    }
}

/// Go `setDNS` + the resolver: ask this server instead of the system one.
pub fn lookup_addresses(server: &Server, name: &str, timeout: Duration) -> Result<Vec<IpAddr>> {
    let mut addresses = Vec::new();
    let a = lookup(server, name, TYPE_A, timeout)?;
    for record in a.records {
        if record.rtype == TYPE_A && record.rdata.len() == 4 {
            addresses.push(IpAddr::V4(Ipv4Addr::new(
                record.rdata[0],
                record.rdata[1],
                record.rdata[2],
                record.rdata[3],
            )));
        }
    }
    let aaaa = lookup(server, name, TYPE_AAAA, timeout)?;
    for record in aaaa.records {
        if record.rtype == TYPE_AAAA && record.rdata.len() == 16 {
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&record.rdata);
            addresses.push(IpAddr::V6(Ipv6Addr::from(bytes)));
        }
    }
    Ok(addresses)
}

/// One `SSHFP` answer (RFC 4255): algorithm, fingerprint type, fingerprint.
pub fn lookup_sshfp(
    server: &Server,
    name: &str,
    timeout: Duration,
) -> Result<Vec<(u8, u8, Vec<u8>)>> {
    let response = lookup(server, name, TYPE_SSHFP, timeout)?;
    let mut records = Vec::new();
    for record in response.records {
        // algorithm(1) fp type(1) length(1) fingerprint(length)
        if record.rtype != TYPE_SSHFP || record.rdata.len() < 3 {
            continue;
        }
        let length = usize::from(record.rdata[2]);
        if record.rdata.len() < 3 + length {
            continue;
        }
        records.push((
            record.rdata[0],
            record.rdata[1],
            record.rdata[3..3 + length].to_vec(),
        ));
    }
    Ok(records)
}

/// The RR type an SSH key maps to in `SSHFP` (RFC 4255 / 6594 / 7479).
pub fn sshfp_algorithm(key_algorithm: &str) -> u8 {
    // russh reports the SSH algorithm names, e.g. `ssh-ed25519`.
    if key_algorithm.contains("ed25519") {
        4
    } else if key_algorithm.contains("ecdsa") {
        3
    } else if key_algorithm.contains("rsa") {
        1
    } else {
        0
    }
}

/// `DNS` message id, from the process's own random state (no dependency).
fn random_id() -> u16 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0),
    );
    hasher.finish() as u16
}

/// Encodes a query: one question, recursion desired.
pub fn build_query(id: u16, name: &str, rtype: u16) -> Result<Vec<u8>> {
    let mut message = Vec::with_capacity(32);
    message.extend_from_slice(&id.to_be_bytes());
    // RD (recursion desired) is the only flag we set.
    message.extend_from_slice(&0x0100u16.to_be_bytes());
    message.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    message.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    message.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    message.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    encode_name(&mut message, name)?;
    message.extend_from_slice(&rtype.to_be_bytes());
    message.extend_from_slice(&1u16.to_be_bytes()); // IN
    Ok(message)
}

fn encode_name(out: &mut Vec<u8>, name: &str) -> Result<()> {
    let name = name.trim_end_matches('.');
    if name.is_empty() {
        out.push(0);
        return Ok(());
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(anyhow!("invalid DNS label in [{name}]"));
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    Ok(())
}

/// Parses a response: header flags, then the answer records.
pub fn parse_response(message: &[u8]) -> Result<(u16, Response)> {
    if message.len() < 12 {
        return Err(anyhow!("DNS response shorter than a header"));
    }
    let id = u16::from_be_bytes([message[0], message[1]]);
    let flags = u16::from_be_bytes([message[2], message[3]]);
    let questions = u16::from_be_bytes([message[4], message[5]]);
    let answers = u16::from_be_bytes([message[6], message[7]]);

    let mut pos = 12;
    for _ in 0..questions {
        skip_name(message, &mut pos)?;
        pos += 4; // type + class
        if pos > message.len() {
            return Err(anyhow!("DNS question runs past the message"));
        }
    }

    let mut response = Response {
        // TC is bit 9, AD is bit 5.
        truncated: flags & 0x0200 != 0,
        authenticated: flags & 0x0020 != 0,
        records: Vec::new(),
    };
    for _ in 0..answers {
        skip_name(message, &mut pos)?;
        if pos + 10 > message.len() {
            return Err(anyhow!("DNS answer runs past the message"));
        }
        let rtype = u16::from_be_bytes([message[pos], message[pos + 1]]);
        let ttl = u32::from_be_bytes([
            message[pos + 4],
            message[pos + 5],
            message[pos + 6],
            message[pos + 7],
        ]);
        let length = usize::from(u16::from_be_bytes([message[pos + 8], message[pos + 9]]));
        pos += 10;
        if pos + length > message.len() {
            return Err(anyhow!("DNS RDATA runs past the message"));
        }
        response.records.push(Record {
            rtype,
            ttl,
            rdata: message[pos..pos + length].to_vec(),
        });
        pos += length;
    }
    Ok((id, response))
}

/// Skips a name, following compression pointers without looping forever.
fn skip_name(message: &[u8], pos: &mut usize) -> Result<()> {
    let mut jumps = 0;
    loop {
        let Some(&length) = message.get(*pos) else {
            return Err(anyhow!("DNS name runs past the message"));
        };
        if length & 0xc0 == 0xc0 {
            // A pointer consumes one byte and ends the name.
            *pos += 2;
            jumps += 1;
            if jumps > 32 {
                return Err(anyhow!("DNS name has too many compression pointers"));
            }
            return Ok(());
        }
        if length == 0 {
            *pos += 1;
            return Ok(());
        }
        *pos += 1 + usize::from(length);
        if *pos > message.len() {
            return Err(anyhow!("DNS label runs past the message"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_parsed_like_go() {
        assert_eq!(
            Server::parse("1.1.1.1").unwrap(),
            Server {
                network: Network::Udp,
                host: "1.1.1.1".to_string(),
                port: 53
            }
        );
        assert_eq!(
            Server::parse("tcp://8.8.8.8:5353").unwrap(),
            Server {
                network: Network::Tcp,
                host: "8.8.8.8".to_string(),
                port: 5353
            }
        );
        // `[::1]:53` and the bare `::1` both work.
        assert_eq!(Server::parse("[::1]:53").unwrap().host, "::1");
        assert_eq!(Server::parse("::1").unwrap().port, 53);
        assert!(Server::parse("http://1.1.1.1").is_err());
        assert!(Server::parse("").is_err());
        assert_eq!(
            Server::parse("udp://[::1]:53").unwrap().to_string(),
            "udp://[::1]:53"
        );
    }

    #[test]
    fn a_query_has_one_question_and_recursion_desired() {
        let query = build_query(0x1234, "web01.example.com", TYPE_A).unwrap();
        assert_eq!(&query[..2], &[0x12, 0x34]);
        assert_eq!(u16::from_be_bytes([query[2], query[3]]), 0x0100);
        assert_eq!(u16::from_be_bytes([query[4], query[5]]), 1);
        // Labels then the root, then QTYPE and QCLASS.
        assert_eq!(query[12], 5);
        assert_eq!(&query[13..18], b"web01");
        assert_eq!(&query[query.len() - 4..], &[0, 1, 0, 1]);
        assert!(build_query(1, "a..b", TYPE_A).is_err());
        assert!(build_query(1, &"x".repeat(64), TYPE_A).is_err());
    }

    /// A hand-built answer: A record, with the name compressed to a pointer.
    #[test]
    fn answers_are_parsed_with_compression_pointers() {
        let mut message = Vec::new();
        message.extend_from_slice(&0x1234u16.to_be_bytes());
        message.extend_from_slice(&0x8180u16.to_be_bytes()); // QR + RD + RA
        message.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        message.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT
        message.extend_from_slice(&0u16.to_be_bytes());
        message.extend_from_slice(&0u16.to_be_bytes());
        encode_name(&mut message, "web01.example.com").unwrap();
        message.extend_from_slice(&TYPE_A.to_be_bytes());
        message.extend_from_slice(&1u16.to_be_bytes());
        // Answer: pointer to the question's name, type A, class IN, ttl 60.
        message.extend_from_slice(&[0xc0, 0x0c]);
        message.extend_from_slice(&TYPE_A.to_be_bytes());
        message.extend_from_slice(&1u16.to_be_bytes());
        message.extend_from_slice(&60u32.to_be_bytes());
        message.extend_from_slice(&4u16.to_be_bytes());
        message.extend_from_slice(&[192, 0, 2, 7]);

        let (id, response) = parse_response(&message).unwrap();
        assert_eq!(id, 0x1234);
        assert!(!response.truncated);
        assert_eq!(response.records.len(), 1);
        assert_eq!(response.records[0].rdata, vec![192, 0, 2, 7]);
        assert_eq!(response.records[0].ttl, 60);
    }

    #[test]
    fn the_truncated_flag_is_read() {
        let mut message = Vec::new();
        message.extend_from_slice(&1u16.to_be_bytes());
        message.extend_from_slice(&0x8380u16.to_be_bytes()); // TC set
        message.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
        let (_, response) = parse_response(&message).unwrap();
        assert!(response.truncated);
    }

    #[test]
    fn a_short_or_corrupt_message_is_an_error() {
        assert!(parse_response(&[0, 1, 2]).is_err());
        // A question that claims to have a 63 byte label but ends early.
        let mut message = vec![0, 1, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, 63, b'a'];
        message.extend_from_slice(&[0, 1, 0, 1]);
        assert!(parse_response(&message).is_err());
    }

    #[test]
    fn sshfp_algorithm_matches_the_key_type() {
        assert_eq!(sshfp_algorithm("ssh-ed25519"), 4);
        assert_eq!(sshfp_algorithm("ecdsa-sha2-nistp256"), 3);
        assert_eq!(sshfp_algorithm("rsa-sha2-512"), 1);
        assert_eq!(sshfp_algorithm("ssh-dss"), 0);
    }
}

#[cfg(test)]
mod exchange_tests {
    use super::*;

    /// A tiny DNS server on 127.0.0.1: answers `A` with 192.0.2.9, and `AAAA`
    /// with nothing, so the client's parsing is exercised end to end.
    fn serve_once(socket: UdpSocket) {
        let mut buffer = [0u8; 512];
        let Ok((read, peer)) = socket.recv_from(&mut buffer) else {
            return;
        };
        let query = &buffer[..read];
        // Copy id and the question verbatim, then add an answer.
        let mut response = Vec::new();
        response.extend_from_slice(&query[..2]);
        response.extend_from_slice(&0x8180u16.to_be_bytes());
        response.extend_from_slice(&1u16.to_be_bytes());
        let (qtype, answer_count, rdata) =
            match u16::from_be_bytes([query[read - 4], query[read - 3]]) {
                TYPE_A => (TYPE_A, 1u16, vec![192, 0, 2, 9]),
                _ => (TYPE_AAAA, 0u16, Vec::new()),
            };
        response.extend_from_slice(&answer_count.to_be_bytes());
        response.extend_from_slice(&0u16.to_be_bytes());
        response.extend_from_slice(&0u16.to_be_bytes());
        let question = &query[12..];
        response.extend_from_slice(question);
        if answer_count == 1 {
            response.extend_from_slice(&[0xc0, 0x0c]);
            response.extend_from_slice(&qtype.to_be_bytes());
            response.extend_from_slice(&1u16.to_be_bytes());
            response.extend_from_slice(&30u32.to_be_bytes());
            response.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            response.extend_from_slice(&rdata);
        }
        let _ = socket.send_to(&response, peer);
    }

    #[test]
    fn a_custom_server_answers_the_address_lookup() {
        let socket = UdpSocket::bind(("127.0.0.1", 0)).expect("bind");
        let port = socket.local_addr().unwrap().port();
        let server = Server {
            network: Network::Udp,
            host: "127.0.0.1".to_string(),
            port,
        };
        // Two queries arrive (A then AAAA), so answer both.
        let handle = std::thread::spawn(move || {
            // `lookup_addresses` asks A then AAAA, so answer both.
            for _ in 0..2 {
                serve_once(socket.try_clone().expect("clone"));
            }
        });
        let addresses = lookup_addresses(&server, "web01.example.com", Duration::from_secs(2))
            .unwrap_or_else(|err| panic!("lookup failed: {err}"));
        handle.join().unwrap();
        assert_eq!(addresses, vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9))]);
    }
}
