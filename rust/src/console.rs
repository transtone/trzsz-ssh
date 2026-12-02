//! Console details crossterm does not manage for us.
//!
//! `enable_raw_mode` clears `LINE_INPUT` / `ECHO_INPUT` / `PROCESSED_INPUT`, but
//! it leaves the console in "legacy byte" mode: `VK_BACK` arrives as `0x08`
//! instead of the VT `0x7f` (DEL), and the arrow keys arrive as scan codes.
//! Inside a multiplexer `0x08` is `Ctrl-h` — zellij reads that as its MOVE key —
//! so the session turns `ENABLE_VIRTUAL_TERMINAL_INPUT` on and restores it after.

/// Turns VT input reporting on (or off) for the console we read from.
///
/// Returns false when stdin is not a console, which is fine: a pipe already
/// carries whatever bytes the sender chose.
#[cfg(windows)]
pub fn set_vt_input(enabled: bool) -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
        SetConsoleMode,
    };

    // SAFETY: plain console calls on the process's own stdin handle.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut mode = 0u32;
        if GetConsoleMode(handle, &mut mode) == 0 {
            return false;
        }
        let wanted = if enabled {
            mode | ENABLE_VIRTUAL_TERMINAL_INPUT
        } else {
            mode & !ENABLE_VIRTUAL_TERMINAL_INPUT
        };
        if wanted == mode {
            return true;
        }
        SetConsoleMode(handle, wanted) != 0
    }
}

#[cfg(not(windows))]
pub fn set_vt_input(_enabled: bool) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outside a console (a test runner) this must fail quietly, not panic.
    #[test]
    fn toggling_is_safe_without_a_console() {
        let _ = set_vt_input(true);
        let _ = set_vt_input(false);
    }
}
