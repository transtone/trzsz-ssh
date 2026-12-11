//! Bridge between the blocking trzsz filter and russh's async channels.

use std::io::{Read, Write};

/// Replays chunks pushed into a channel; EOF only when the sender is gone.
///
/// A chunk can be larger than the caller's buffer, so the remainder is kept for
/// the next read — dropping it (as the first version did) truncates frames.
pub struct ChannelReader {
    receiver: crossbeam_channel::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    pub fn new(receiver: crossbeam_channel::Receiver<Vec<u8>>) -> Self {
        Self {
            receiver,
            pending: Vec::new(),
            offset: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.offset >= self.pending.len() {
            match self.receiver.recv() {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.offset = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let available = &self.pending[self.offset..];
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.offset += n;
        Ok(n)
    }
}

/// Hands chunks to the writer side; `send` is synchronous, so the blocking
/// filter never needs a runtime.
pub struct ChannelWriter(tokio::sync::mpsc::UnboundedSender<Vec<u8>>);

impl ChannelWriter {
    pub fn new(sender: tokio::sync::mpsc::UnboundedSender<Vec<u8>>) -> Self {
        Self(sender)
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Everything the client sends to the server passes through here — keys
        // and protocol frames alike, so a rewritten keystroke is visible. It goes
        // to the log file, never to the terminal (see `session::trzsz_log`).
        crate::session::trzsz_log(&format!(
            "-> {} bytes: {:?}",
            buf.len(),
            String::from_utf8_lossy(buf)
        ));
        self.0.send(buf.to_vec()).map(|()| buf.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the channel is closed")
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One end of a tunnel: the bytes the server sent, and the bytes to send back.
pub struct Bridge {
    pub incoming: crossbeam_channel::Receiver<Vec<u8>>,
    pub outgoing: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

/// A request from the filter for a tunnel to `port` on the ssh server; the
/// answer is the bridge over the `direct-tcpip` channel, `None` on failure.
pub type TunnelRequest = (u16, std::sync::mpsc::Sender<Option<Bridge>>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_replays_chunks_in_order() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut reader = ChannelReader::new(rx);
        tx.send(b"hello ".to_vec()).unwrap();
        tx.send(b"world".to_vec()).unwrap();

        let mut buf = [0u8; 32];
        let n = reader.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello ");
        let n = reader.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"world");
    }

    #[test]
    fn reader_reports_eof_when_the_sender_is_dropped() {
        let (tx, rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let mut reader = ChannelReader::new(rx);
        drop(tx);
        assert_eq!(reader.read(&mut [0u8; 8]).unwrap(), 0);
    }

    #[test]
    fn writer_hands_the_chunk_over() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut writer = ChannelWriter::new(tx);
        writer.write_all(b"payload").unwrap();
        assert_eq!(rx.try_recv().unwrap(), b"payload".to_vec());
    }

    #[test]
    fn writer_reports_a_closed_channel() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut writer = ChannelWriter::new(tx);
        drop(rx);
        let err = writer.write_all(b"payload").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }
}
