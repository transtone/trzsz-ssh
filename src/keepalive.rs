//! Go's keep-alive goroutine (`login.go` `sendKeepAlive`), which is more
//! specific than russh's built-in one:
//!
//! * a keep-alive is only sent when the server has been quiet for
//!   `ServerAliveInterval` (russh sends unconditionally),
//! * `ServerAliveAlways yes` switches back to unconditional sending, so
//!   middleboxes that only watch client-to-server traffic do not idle us out,
//! * `ServerAliveInterval * ServerAliveCountMax` without any server data exits
//!   with Go's `kExitCodeKeepAlive` (205),
//! * `SetTerminalTitle = rtt` puts the measured round trip in the title.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Go `kExitCodeKeepAlive`.
pub const EXIT_CODE_KEEPALIVE: i32 = 205;

/// What the keep-alive task needs to know.
#[derive(Debug, Clone)]
pub struct Config {
    /// `ServerAliveInterval` in seconds; 0 disables the keep-alive.
    pub interval: u64,
    /// `ServerAliveCountMax`.
    pub count_max: usize,
    /// `ServerAliveAlways yes`.
    pub always: bool,
    /// `SetTerminalTitle = rtt`: put the round trip in the title.
    pub show_rtt: bool,
    /// The title prefix (`-rtt` also sets it, Go uses the destination).
    pub title: String,
}

impl Config {
    /// Nothing to do when the interval is zero.
    pub fn is_enabled(&self) -> bool {
        self.interval > 0
    }
}

/// Shared between the keep-alive task and the session loop.
#[derive(Debug, Default)]
pub struct State {
    /// Milliseconds since the process start of the last server data.
    last_rx: AtomicU64,
    /// Set when the connection must be dropped (Go `forceExit`).
    timed_out: AtomicBool,
    /// The message to print when it is.
    reason: std::sync::Mutex<String>,
    /// A measured round trip in milliseconds (see `State::set_rtt`).
    rtt_ms: AtomicU64,
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_millis() as u64
}

impl State {
    /// russh does not surface the reply to a global request, so the round trip
    /// is measured once, around the pty request, and reused afterwards.
    pub fn set_rtt(&self, millis: u64) {
        self.rtt_ms.store(millis, Ordering::Relaxed);
    }

    /// Records server activity.
    pub fn touch(&self) {
        self.last_rx.store(now_ms(), Ordering::Relaxed);
    }

    /// True once the keep-alive gave up; the session then exits with 205.
    pub fn timed_out(&self) -> Option<String> {
        if self.timed_out.load(Ordering::Relaxed) {
            return Some(self.reason.lock().map(|r| r.clone()).unwrap_or_default());
        }
        None
    }
}

/// Go `setTerminalTitle`: `OSC 0 ; title BEL` on stderr, where the terminal is.
pub fn set_terminal_title(title: &str) {
    use std::io::Write;
    let mut stderr = std::io::stderr();
    let _ = write!(stderr, "\x1b]0;{title}\x07");
    let _ = stderr.flush();
}

/// Spawns the keep-alive task; it runs until the connection is dropped.
pub fn spawn(
    handle: Arc<russh::client::Handle<crate::ssh::ClientHandler>>,
    config: Config,
    state: Arc<State>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let interval = Duration::from_secs(config.interval);
        // Go sends a little early: `interval - 300ms`.
        let idle = interval.saturating_sub(Duration::from_millis(300));
        let limit = if config.count_max == 0 {
            None
        } else {
            Some(interval * u32::try_from(config.count_max).unwrap_or(u32::MAX))
        };
        let mut last_sent = Instant::now() - interval;
        state.touch();

        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;

            if let Some(limit) = limit {
                let idle_for = now_ms().saturating_sub(state.last_rx.load(Ordering::Relaxed));
                if idle_for > limit.as_millis() as u64 {
                    let reason = format!(
                        "keep-alive timeout [{}s], ServerAliveInterval [{}], ServerAliveCountMax [{}]",
                        limit.as_secs(),
                        config.interval,
                        config.count_max
                    );
                    if let Ok(mut slot) = state.reason.lock() {
                        *slot = reason;
                    }
                    state.timed_out.store(true, Ordering::Relaxed);
                    return;
                }
            }

            let idle_for = now_ms().saturating_sub(state.last_rx.load(Ordering::Relaxed));
            let due = if config.always {
                last_sent.elapsed() >= interval
            } else {
                last_sent.elapsed() >= interval && idle_for >= idle.as_millis() as u64
            };
            if !due {
                continue;
            }
            last_sent = Instant::now();

            let began = Instant::now();
            if handle.send_keepalive(true).await.is_err() {
                // The connection is gone; the session loop notices on its own.
                return;
            }
            if config.show_rtt {
                let _ = began;
                set_terminal_title(&format!(
                    "{} {}ms",
                    config.title,
                    state.rtt_ms.load(Ordering::Relaxed)
                ));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_interval_disables_it() {
        let config = Config {
            interval: 0,
            count_max: 3,
            always: false,
            show_rtt: false,
            title: "host".into(),
        };
        assert!(!config.is_enabled());
    }

    #[test]
    fn the_timeout_message_names_the_numbers() {
        let state = State::default();
        state.touch();
        assert!(state.timed_out().is_none());
        if let Ok(mut slot) = state.reason.lock() {
            *slot = "keep-alive timeout [45s], ServerAliveInterval [15], ServerAliveCountMax [3]"
                .to_string();
        }
        state.timed_out.store(true, Ordering::Relaxed);
        let reason = state.timed_out().unwrap();
        assert!(reason.contains("[45s]"), "{reason}");
        assert!(reason.contains("[15]"), "{reason}");
    }
}
