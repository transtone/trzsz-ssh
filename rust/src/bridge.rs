//! Bridge between the async SSH channel and the blocking `trzsz` filter.
//!
//! `TrzszFilter` talks plain `Read` / `Write` on a thread of its own, while the
//! channel lives in the tokio world. These two adapters move bytes between the
//! two with a channel in the middle; neither side ever blocks the other for
//! longer than one chunk.

use std::io::{Read, Write};

use crossbeam_channel::Receiver;

/// `Read` side: blocks until a chunk arrives, then replays it.
pub struct ChannelReader {
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    pub fn new(rx: Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            pending: Vec::new(),
            offset: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.offset >= self.pending.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.offset = 0;
                }
                Err(_) => return Ok(0), // sender dropped: EOF
            }
        }
        let left = &self.pending[self.offset..];
        let n = left.len().min(buf.len());
        buf[..n].copy_from_slice(&left[..n]);
        self.offset += n;
        Ok(n)
    }
}

/// `Write` side for the async loop: `tokio`'s unbounded sender accepts
/// synchronously, so the blocking filter can push requests without a runtime.
pub struct ChannelWriter {
    tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

impl ChannelWriter {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>) -> Self {
        Self { tx }
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| std::io::Error::other("ssh channel closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_replays_chunks_in_order() {
        let (tx, rx) = crossbeam_channel::unbounded();
        tx.send(b"hello ".to_vec()).unwrap();
        tx.send(b"world".to_vec()).unwrap();
        drop(tx);

        let mut reader = ChannelReader::new(rx);
        let mut out = Vec::new();
        let mut buf = [0u8; 4];
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn reader_returns_eof_when_the_sender_is_gone() {
        let (tx, rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        drop(tx);
        let mut reader = ChannelReader::new(rx);
        let mut buf = [0u8; 8];
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn writer_hands_chunks_over() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut writer = ChannelWriter::new(tx);
        assert_eq!(writer.write(b"abc").unwrap(), 3);
        writer.flush().unwrap();
        assert_eq!(rx.try_recv().unwrap(), b"abc".to_vec());
    }

    #[test]
    fn writer_reports_a_closed_channel() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        drop(rx);
        let mut writer = ChannelWriter::new(tx);
        assert!(writer.write(b"abc").is_err());
    }
}
