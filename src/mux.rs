//! Go `mux_proto.go` / `mux_ctrl.go`: the OpenSSH multiplexing protocol, as far
//! as `-O check`, `-O exit` and `-O stop` need it.
//!
//! Both tssh's own master and OpenSSH's `ssh -M` speak this on the control
//! socket, so one implementation serves either. Starting a master (the `-M`
//! half) is not ported: that needs the full channel protocol.

use std::io::{self, Read, Write};

/// `PROTOCOL.mux` version this code speaks.
pub const PROTOCOL_VERSION: u32 = 4;

pub const MSG_HELLO: u32 = 0x0000_0001;
pub const C_ALIVE_CHECK: u32 = 0x1000_0004;
pub const C_TERMINATE: u32 = 0x1000_0005;
pub const C_STOP_LISTENING: u32 = 0x1000_0009;

pub const S_OK: u32 = 0x8000_0001;
pub const S_PERMISSION_DENIED: u32 = 0x8000_0002;
pub const S_FAILURE: u32 = 0x8000_0003;
pub const S_ALIVE: u32 = 0x8000_0005;

/// Go `kMuxMaxPacket`: same ceiling as x/crypto's max packet.
const MAX_PACKET: u32 = 256 * 1024;

/// Go `-O <cmd>`, restricted to what does not need a master to be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlCommand {
    /// Is the master alive? Prints its pid.
    Check,
    /// Ask the master to exit.
    Exit,
    /// Ask the master to stop accepting new sessions.
    Stop,
}

impl ControlCommand {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "check" => Some(Self::Check),
            "exit" => Some(Self::Exit),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    fn message(self) -> u32 {
        match self {
            Self::Check => C_ALIVE_CHECK,
            Self::Exit => C_TERMINATE,
            Self::Stop => C_STOP_LISTENING,
        }
    }

    fn expected(self) -> u32 {
        match self {
            Self::Check => S_ALIVE,
            Self::Exit | Self::Stop => S_OK,
        }
    }
}

/// A mux message: `type` plus the body, both big endian like OpenSSH.
pub fn write_packet(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    if body.len() as u64 > u64::from(MAX_PACKET) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mux packet too large",
        ));
    }
    // One write, like Go: the peer must see the header and body together.
    let mut buffer = Vec::with_capacity(4 + body.len());
    buffer.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buffer.extend_from_slice(body);
    w.write_all(&buffer)?;
    w.flush()
}

pub fn read_packet(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut head = [0u8; 4];
    r.read_exact(&mut head)?;
    let length = u32::from_be_bytes(head);
    if length > MAX_PACKET {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("mux packet length {length} exceeds maximum {MAX_PACKET}"),
        ));
    }
    let mut body = vec![0u8; length as usize];
    r.read_exact(&mut body)?;
    Ok(body)
}

pub fn write_message(w: &mut impl Write, kind: u32, request_id: u32) -> io::Result<()> {
    let mut body = Vec::with_capacity(8);
    body.extend_from_slice(&kind.to_be_bytes());
    body.extend_from_slice(&request_id.to_be_bytes());
    write_packet(w, &body)
}

/// Reads a message and splits off its type; the returned body starts after it.
pub fn read_message(r: &mut impl Read) -> io::Result<(u32, Body)> {
    let body = read_packet(r)?;
    if body.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "mux message too short",
        ));
    }
    let kind = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
    Ok((
        kind,
        Body {
            rest: body[4..].to_vec(),
            pos: 0,
        },
    ))
}

/// Cursor over a message body, for the fields that follow the type.
pub struct Body {
    rest: Vec<u8>,
    pos: usize,
}

impl Body {
    pub fn u32(&mut self) -> Option<u32> {
        let end = self.pos + 4;
        if end > self.rest.len() {
            return None;
        }
        let value = u32::from_be_bytes([
            self.rest[self.pos],
            self.rest[self.pos + 1],
            self.rest[self.pos + 2],
            self.rest[self.pos + 3],
        ]);
        self.pos = end;
        Some(value)
    }

    pub fn string(&mut self) -> Option<String> {
        let length = self.u32()? as usize;
        let end = self.pos + length;
        if end > self.rest.len() {
            return None;
        }
        let value = String::from_utf8_lossy(&self.rest[self.pos..end]).into_owned();
        self.pos = end;
        Some(value)
    }
}

/// Go `muxClientHello`: exchange the protocol version with the master.
pub fn client_hello(rw: &mut impl ReadWrite) -> io::Result<()> {
    let mut hello = Vec::new();
    hello.extend_from_slice(&MSG_HELLO.to_be_bytes());
    hello.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    write_packet(rw, &hello)?;

    let (kind, mut body) = read_message(rw)?;
    if kind != MSG_HELLO {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected mux hello, got 0x{kind:08x}"),
        ));
    }
    let version = body.u32().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "mux hello missing protocol version",
        )
    })?;
    if version != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported mux protocol version {version}"),
        ));
    }
    Ok(())
}

/// Go `muxControlCommand` without the socket: returns what to print on success.
pub fn control_command(rw: &mut impl ReadWrite, command: ControlCommand) -> io::Result<String> {
    client_hello(rw)?;

    const REQUEST_ID: u32 = 1;
    write_message(rw, command.message(), REQUEST_ID)?;

    let (kind, mut body) = read_message(rw)?;
    if body.u32() != Some(REQUEST_ID) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected request id in reply",
        ));
    }
    if kind == command.expected() {
        return Ok(match command {
            ControlCommand::Check => format!("Master running (pid={})", body.u32().unwrap_or(0)),
            ControlCommand::Exit => "Exit request sent.".to_string(),
            ControlCommand::Stop => "Stop listening request sent.".to_string(),
        });
    }
    if kind == S_PERMISSION_DENIED || kind == S_FAILURE {
        let reason = body.string().unwrap_or_default();
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("Control request failed: {reason}"),
        ));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unexpected reply 0x{kind:08x}"),
    ))
}

/// A socket that both reads and writes, which is what the mux handshake needs.
pub trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A master that has already written its reply, and records what we send.
    struct MockMaster {
        replies: Vec<u8>,
        offset: usize,
        received: Vec<u8>,
    }

    impl MockMaster {
        fn new(replies: Vec<(u32, Vec<u8>)>) -> Self {
            let mut buffer = Vec::new();
            for (kind, body) in replies {
                let mut packet = Vec::new();
                packet.extend_from_slice(&kind.to_be_bytes());
                packet.extend_from_slice(&body);
                write_packet(&mut buffer, &packet).expect("packet");
            }
            Self {
                replies: buffer,
                offset: 0,
                received: Vec::new(),
            }
        }
    }

    impl Read for MockMaster {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let remaining = &self.replies[self.offset..];
            let take = remaining.len().min(buf.len());
            buf[..take].copy_from_slice(&remaining[..take]);
            self.offset += take;
            Ok(take)
        }
    }

    impl Write for MockMaster {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.received.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn packets_round_trip_and_stop_at_the_limit() {
        let mut buffer = Vec::new();
        write_packet(&mut buffer, b"hello").unwrap();
        assert_eq!(&buffer[..4], &5u32.to_be_bytes());
        let mut reader = io::Cursor::new(buffer);
        assert_eq!(read_packet(&mut reader).unwrap(), b"hello".to_vec());

        let mut too_big = Vec::new();
        too_big.extend_from_slice(&(MAX_PACKET + 1).to_be_bytes());
        let mut reader = io::Cursor::new(too_big);
        assert!(read_packet(&mut reader).is_err());
    }

    #[test]
    fn hello_is_exchanged_before_the_command() {
        let mut master = MockMaster::new(vec![
            (MSG_HELLO, PROTOCOL_VERSION.to_be_bytes().to_vec()),
            (S_ALIVE, {
                let mut body = 1u32.to_be_bytes().to_vec();
                body.extend_from_slice(&4242u32.to_be_bytes());
                body
            }),
        ]);
        let message = control_command(&mut master, ControlCommand::Check).expect("check");
        assert_eq!(message, "Master running (pid=4242)");

        // The master saw: hello (type+version), then alive-check with rid 1.
        let mut reader = io::Cursor::new(master.received);
        let hello = read_packet(&mut reader).unwrap();
        assert_eq!(
            u32::from_be_bytes(hello[..4].try_into().unwrap()),
            MSG_HELLO
        );
        assert_eq!(
            u32::from_be_bytes(hello[4..8].try_into().unwrap()),
            PROTOCOL_VERSION
        );
        let (kind, mut body) = read_message(&mut reader).unwrap();
        assert_eq!(kind, C_ALIVE_CHECK);
        assert_eq!(body.u32(), Some(1));
    }

    #[test]
    fn exit_and_stop_report_what_go_prints() {
        for (command, expected) in [
            (ControlCommand::Exit, "Exit request sent."),
            (ControlCommand::Stop, "Stop listening request sent."),
        ] {
            let mut master = MockMaster::new(vec![
                (MSG_HELLO, PROTOCOL_VERSION.to_be_bytes().to_vec()),
                (S_OK, 1u32.to_be_bytes().to_vec()),
            ]);
            assert_eq!(control_command(&mut master, command).unwrap(), expected);
        }
    }

    #[test]
    fn a_failure_reply_carries_its_reason() {
        let mut reason = Vec::new();
        reason.extend_from_slice(&1u32.to_be_bytes()); // request id
        let text = b"not permitted";
        reason.extend_from_slice(&(text.len() as u32).to_be_bytes());
        reason.extend_from_slice(text);
        let mut master = MockMaster::new(vec![
            (MSG_HELLO, PROTOCOL_VERSION.to_be_bytes().to_vec()),
            (S_FAILURE, reason),
        ]);
        let err = control_command(&mut master, ControlCommand::Exit).unwrap_err();
        assert!(err.to_string().contains("not permitted"), "{err}");
    }

    #[test]
    fn a_wrong_protocol_version_is_refused() {
        let mut master = MockMaster::new(vec![(MSG_HELLO, 3u32.to_be_bytes().to_vec())]);
        let err = control_command(&mut master, ControlCommand::Check).unwrap_err();
        assert!(
            err.to_string().contains("unsupported mux protocol"),
            "{err}"
        );
    }

    #[test]
    fn the_command_names_match_go() {
        assert_eq!(ControlCommand::parse("CHECK"), Some(ControlCommand::Check));
        assert_eq!(ControlCommand::parse("exit"), Some(ControlCommand::Exit));
        assert_eq!(ControlCommand::parse("stop"), Some(ControlCommand::Stop));
        assert_eq!(ControlCommand::parse("forward"), None);
    }
}
