//! Console details crossterm does not manage for us.
//!
//! Go `tssh` calls `setupVirtualTerminal` once at startup (`term_windows.go`):
//!
//! * input handle: `ENABLE_VIRTUAL_TERMINAL_INPUT`,
//! * output handle: `ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN`,
//! * console input and output code pages set to UTF-8,
//!
//! each with a restore hook on exit. `term.MakeRaw` (which clears
//! `LINE_INPUT` / `ECHO_INPUT` / `PROCESSED_INPUT`) only comes after that — the
//! VT bits are what make a key a key: with them off the console reports the
//! legacy bytes, so `VK_BACK` arrives as `0x08` (a multiplexer reads that as
//! `Ctrl-h`) and the arrows arrive as scan codes.
//!
//! Two deviations from Go:
//!
//! * `DISABLE_NEWLINE_AUTO_RETURN` is **cleared**, not set. Go sets it and then
//!   writes `\r\n` by hand everywhere; this port writes plain `\n` through
//!   `println!`/`writeln!`, and with the bit set every such line fell one column
//!   short of a carriage return — the login output arrived as a staircase.
//!   Clearing it makes `\n` behave like `\r\n`, and the server's own `\r\n`
//!   only adds a harmless extra CR.
//! * the VT *input* bit is switched per mode rather than left on for the whole
//!   process. Go's picker (`promptui` over `readline`) consumes VT bytes, this
//!   one reads console events through crossterm, and those two want the bit set
//!   differently.

/// Applies the process-wide console setup and restores it when dropped.
pub struct ConsoleSetup {
    #[cfg(windows)]
    saved: WindowsSaved,
}

#[cfg(windows)]
#[derive(Default)]
struct WindowsSaved {
    input_mode: Option<u32>,
    output_mode: Option<u32>,
    in_cp: Option<u32>,
    out_cp: Option<u32>,
}

impl ConsoleSetup {
    /// Best effort: a non-console (a pipe, a CI runner) simply gets nothing.
    pub fn apply() -> Self {
        #[cfg(windows)]
        {
            let saved = unsafe { apply_windows() };
            Self { saved }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

#[cfg(windows)]
impl Drop for ConsoleSetup {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::SetConsoleMode;
        unsafe {
            if let (Some(mode), handle) = (self.saved.input_mode, std_in()) {
                SetConsoleMode(handle, mode);
            }
            if let (Some(mode), handle) = (self.saved.output_mode, std_out()) {
                SetConsoleMode(handle, mode);
            }
            if let Some(cp) = self.saved.in_cp {
                windows_sys::Win32::System::Console::SetConsoleCP(cp);
            }
            if let Some(cp) = self.saved.out_cp {
                windows_sys::Win32::System::Console::SetConsoleOutputCP(cp);
            }
        }
    }
}

#[cfg(not(windows))]
impl Drop for ConsoleSetup {
    fn drop(&mut self) {}
}

#[cfg(windows)]
fn std_in() -> *mut core::ffi::c_void {
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
    // SAFETY: argument-free console call.
    unsafe { GetStdHandle(STD_INPUT_HANDLE) }
}

#[cfg(windows)]
fn std_out() -> *mut core::ffi::c_void {
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
    // SAFETY: argument-free console call.
    unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
}

#[cfg(windows)]
unsafe fn apply_windows() -> WindowsSaved {
    use windows_sys::Win32::System::Console::{
        DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleCP,
        GetConsoleMode, GetConsoleOutputCP, SetConsoleCP, SetConsoleMode, SetConsoleOutputCP,
    };

    let mut saved = WindowsSaved::default();

    let out = std_out();
    let mut mode = 0u32;
    // SAFETY: console calls on the process's own handles.
    unsafe {
        if GetConsoleMode(out, &mut mode) != 0 {
            saved.output_mode = Some(mode);
            // Auto return **on** (the bit cleared): our own writes use plain
            // `\n`, and Go's habit of writing `\r\n` everywhere is what made
            // setting the bit work there.
            SetConsoleMode(
                out,
                (mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) & !DISABLE_NEWLINE_AUTO_RETURN,
            );
        }
        saved.in_cp = Some(GetConsoleCP());
        saved.out_cp = Some(GetConsoleOutputCP());
        // 65001 is CP_UTF8.
        SetConsoleCP(65001);
        SetConsoleOutputCP(65001);
    }
    saved
}

/// Turns VT input reporting on (or off) for the console we read from.
///
/// Returns false when stdin is not a console, which is fine: a pipe already
/// carries whatever bytes the sender chose.
#[cfg(windows)]
pub fn set_vt_input(enabled: bool) -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
    };

    // SAFETY: plain console calls on the process's own stdin handle.
    unsafe {
        let handle = std_in();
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

    #[test]
    fn setup_and_restore_are_safe_without_a_console() {
        let setup = ConsoleSetup::apply();
        drop(setup);
    }
}
