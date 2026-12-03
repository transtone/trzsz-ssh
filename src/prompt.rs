//! Go `getKeyboardInput` / `getStderrOutput`: prompts must reach a real console
//! even when stdin or stderr is a pipe.
//!
//! `scp -S tssh host:file /tmp` is the case Go has in a comment: our stdin is
//! the pipe scp gave us, but the user still has to type a passphrase at the
//! terminal. Go opens `/dev/tty` on Unix and `\\.\CONIN$` on Windows; this does
//! the same, and switches echo off around the hidden read.

use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::io::IsTerminal;
use std::io::{self, BufRead, BufReader, Write};

/// A console to ask questions on: the terminal, or the tty behind a pipe.
pub struct Console {
    input: BufReader<File>,
    /// Where the prompt is written; the terminal itself, not the pipe.
    output: File,
    echo: EchoGuard,
}

impl Console {
    /// Opens the terminal: stdin/stderr when they are terminals, otherwise the
    /// platform's console device.
    pub fn open() -> io::Result<Self> {
        let input = open_input()?;
        let output = open_output()?;
        Ok(Self {
            input: BufReader::new(input),
            output,
            echo: EchoGuard { restored: None },
        })
    }

    /// Writes the prompt to the console (not to whatever stdout is piped to).
    pub fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.write_all(text.as_bytes())?;
        self.output.flush()
    }

    /// Reads one line with echo off (Go `readSecret` + `term.ReadPassword`).
    pub fn read_secret(&mut self) -> io::Result<String> {
        self.echo.disable(&self.input.get_ref().try_clone()?)?;
        let mut line = String::new();
        let read = self.input.read_line(&mut line);
        self.echo.restore()?;
        // The newline the user typed must not leak into the value.
        self.write("\r\n")?;
        read?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }

    /// Reads one line with echo on (keyboard-interactive's `echo` prompts).
    pub fn read_line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        self.input.read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}

fn open_input() -> io::Result<File> {
    #[cfg(unix)]
    {
        if std::io::stdin().is_terminal() {
            // Re-open the terminal rather than borrowing stdin: the caller keeps
            // reading stdin for the session.
            if let Ok(file) = OpenOptions::new().read(true).open("/dev/tty") {
                return Ok(file);
            }
        }
        OpenOptions::new().read(true).write(true).open("/dev/tty")
    }
    #[cfg(windows)]
    {
        // O_RDWR is mandatory for CONIN$: a read-only handle cannot be used.
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(r"\\.\CONIN$")
    }
    #[cfg(not(any(unix, windows)))]
    {
        OpenOptions::new().read(true).open("/dev/tty")
    }
}

fn open_output() -> io::Result<File> {
    #[cfg(unix)]
    {
        OpenOptions::new().write(true).open("/dev/tty")
    }
    #[cfg(windows)]
    {
        OpenOptions::new().write(true).open(r"\\.\CONOUT$")
    }
    #[cfg(not(any(unix, windows)))]
    {
        OpenOptions::new().write(true).open("/dev/tty")
    }
}

/// Echo off while a secret is typed, restored on the way out (including on an
/// early return, so a failed read cannot leave the terminal echoing or silent).
struct EchoGuard {
    restored: Option<Box<dyn FnOnce() + Send>>,
}

impl EchoGuard {
    fn disable(&mut self, _handle: &File) -> io::Result<()> {
        #[cfg(unix)]
        {
            let fd = std::os::fd::AsRawFd::as_raw_fd(_handle);
            let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
            if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let original = unsafe { termios.assume_init() };
            let mut hidden = original;
            hidden.c_lflag &= !(libc::ECHO | libc::ECHOE | libc::ECHOK | libc::ECHONL);
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) } != 0 {
                return Err(io::Error::last_os_error());
            }
            self.restored = Some(Box::new(move || unsafe {
                libc::tcsetattr(fd, libc::TCSANOW, &original);
            }));
            Ok(())
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                ENABLE_ECHO_INPUT, GetConsoleMode, SetConsoleMode,
            };
            let raw = std::os::windows::io::AsRawHandle::as_raw_handle(_handle);
            let mut mode: u32 = 0;
            if unsafe { GetConsoleMode(raw as _, &mut mode) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let original = mode;
            if unsafe { SetConsoleMode(raw as _, mode & !ENABLE_ECHO_INPUT) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // The handle pointer is not `Send`, so the restore closure keeps it
            // as an integer and hands it back to the console API.
            let handle = raw as isize;
            self.restored = Some(Box::new(move || unsafe {
                SetConsoleMode(handle as _, original);
            }));
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = _handle;
            Ok(())
        }
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(restore) = self.restored.take() {
            restore();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `cargo test` there is usually no console at all: opening must fail
    /// cleanly instead of panicking, because callers fall back to an error.
    #[test]
    fn opening_without_a_console_is_an_error_not_a_panic() {
        match Console::open() {
            Ok(mut console) => {
                // A console exists (an interactive `cargo test`): the prompt
                // write must still work.
                assert!(console.write("").is_ok());
            }
            Err(err) => assert!(
                matches!(
                    err.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::Other
                ),
                "{err}"
            ),
        }
    }
}
