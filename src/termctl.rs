//! Job control for the terminal layer: `Ctrl+Z` suspend and foreground checks
//! (Go `term_unix.go`'s `suspendProcess` and `terminalController`).
//!
//! Only the part tssh actually needs is ported: hand the terminal back, stop
//! ourselves, and take the terminal over again on resume. Go's extra machinery
//! exists for `-f` background sessions and for redrawing after a hand-over; the
//! raw mode is re-applied here, which is what the user notices.

#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether raw mode was on when we suspended, so resume restores it.
#[cfg(unix)]
static RAW_WAS_ON: AtomicBool = AtomicBool::new(false);

/// Go `suspendProcess`: give the terminal back, then stop this process until
/// the shell resumes it (`fg`/`bg`), then take the terminal over again.
pub fn suspend() {
    #[cfg(unix)]
    {
        let raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
        RAW_WAS_ON.store(raw, Ordering::SeqCst);
        if raw {
            // The shell that resumes us expects a normal terminal.
            let _ = crossterm::terminal::disable_raw_mode();
        }
        restore_own_process_group();
        // Go uses SIGSTOP: nothing else may intercept the stop.
        unsafe {
            if libc::kill(libc::getpid(), libc::SIGSTOP) != 0 {
                eprintln!("tssh: suspend current process failed");
            }
        }
        // Resumed: the tty settings may have been reset while we were stopped.
        if RAW_WAS_ON.swap(false, Ordering::SeqCst) {
            let _ = crossterm::terminal::enable_raw_mode();
        }
    }
    #[cfg(not(unix))]
    {
        // Go's Windows build has an empty `suspendProcess`.
        eprintln!("tssh: suspending is not supported on this platform");
    }
}

/// We are not a job-control shell, so our own pid is also the process group the
/// terminal should talk to; make that explicit before stopping.
#[cfg(unix)]
fn restore_own_process_group() {
    let pgrp = unsafe { libc::getpgrp() };
    if unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) } != pgrp {
        // Ignore the failure: the shell may already own the terminal, which is
        // exactly what we want before stopping.
        unsafe {
            let _ = libc::tcsetpgrp(libc::STDIN_FILENO, pgrp);
        }
    }
}

/// Go `isForegroundLocked`: is our process group the terminal's foreground one?
/// `None` when stdin is not a terminal or the query fails.
pub fn is_foreground() -> Option<bool> {
    #[cfg(unix)]
    {
        if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            return None;
        }
        let foreground = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) };
        if foreground < 0 {
            return None;
        }
        Some(foreground == unsafe { libc::getpgrp() })
    }
    #[cfg(not(unix))]
    {
        std::io::IsTerminal::is_terminal(&std::io::stdout()).then_some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_detection_is_safe_without_a_tty() {
        // Under `cargo test` stdin is usually a pipe: either "unknown" or a
        // boolean, never a panic.
        let _ = is_foreground();
    }
}
