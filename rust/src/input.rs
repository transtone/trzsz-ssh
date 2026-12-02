//! One owner for the process's stdin.
//!
//! Both the host picker and the ssh session need to read keys, and they take
//! turns. Handing `std::io::stdin()` to each of them in turn leaves a reader
//! blocked inside the old consumer, which then eats the first keystroke of the
//! next one — that is why the first `Esc` after a session did nothing.
//!
//! So there is exactly one reader thread for the whole process; consumers take
//! bytes from its channel.

use std::io::Read;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Raw bytes as they arrive; keeps everything, so a key is never dropped.
static KEYS: OnceLock<crossbeam_channel::Receiver<Vec<u8>>> = OnceLock::new();

fn channel() -> &'static crossbeam_channel::Receiver<Vec<u8>> {
    KEYS.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::unbounded::<Vec<u8>>();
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
        rx
    })
}

/// Tells a consumer to stop reading, so a finished session does not leave a
/// thread blocked on the channel and steal the next consumer's first key.
pub type Stop = Arc<AtomicBool>;

/// A fresh stop handle (cleared).
pub fn stop_handle() -> Stop {
    Arc::new(AtomicBool::new(false))
}

/// A consumer of stdin bytes.
pub fn receiver() -> crossbeam_channel::Receiver<Vec<u8>> {
    channel().clone()
}

/// Throw away whatever is pending, so a new consumer starts clean.
pub fn drain() {
    let rx = channel();
    while rx.try_recv().is_ok() {}
}

/// A `std::io::Read` view of the same stream, for the trzsz filter.
pub struct InputReader {
    rx: crossbeam_channel::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    offset: usize,
    stop: Stop,
}

impl InputReader {
    pub fn new(stop: Stop) -> Self {
        Self {
            rx: receiver(),
            pending: Vec::new(),
            offset: 0,
            stop,
        }
    }
}

impl Read for InputReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.offset >= self.pending.len() {
            loop {
                if self.stop.load(Ordering::SeqCst) {
                    return Ok(0);
                }
                match self.rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(chunk) => {
                        self.pending = chunk;
                        self.offset = 0;
                        break;
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return Ok(0),
                }
            }
        }
        let available = &self.pending[self.offset..];
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.offset += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reader_replays_a_chunk_that_is_larger_than_the_buffer() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut reader = InputReader {
            rx,
            pending: Vec::new(),
            offset: 0,
            stop: stop_handle(),
        };
        tx.send(b"abcdef".to_vec()).unwrap();

        let mut small = [0u8; 4];
        assert_eq!(reader.read(&mut small).unwrap(), 4);
        assert_eq!(&small, b"abcd");
        assert_eq!(reader.read(&mut small).unwrap(), 2);
        assert_eq!(&small[..2], b"ef");
    }

    /// A stopped consumer must release the channel, or it eats the next
    /// consumer's first key.
    #[test]
    fn the_reader_stops_when_asked() {
        let (_tx, rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let stop = stop_handle();
        let mut reader = InputReader {
            rx,
            pending: Vec::new(),
            offset: 0,
            stop: Arc::clone(&stop),
        };
        stop.store(true, Ordering::SeqCst);
        assert_eq!(reader.read(&mut [0u8; 4]).unwrap(), 0);
    }
}
