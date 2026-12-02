//! `ProxyCommand`: run an external transport program and use its stdin/stdout as
//! the SSH byte stream, the way `ssh` does (`%h`, `%p`, `%r` are substituted).

use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};

use anyhow::{Context as _, Result, anyhow};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Expands a `ProxyCommand` line: `%h` host, `%p` port, `%r` user, `%%` a
/// literal `%`.
pub fn expand(command: &str, host: &str, port: u16, user: &str) -> Result<(String, Vec<String>)> {
    let mut expanded = String::with_capacity(command.len() + 16);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            expanded.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => expanded.push_str(host),
            Some('p') => expanded.push_str(&port.to_string()),
            Some('r') => expanded.push_str(user),
            Some('%') => expanded.push('%'),
            Some(other) => {
                // Anything else is passed through untouched, like ssh.
                expanded.push('%');
                expanded.push(other);
            }
            None => return Err(anyhow!("ProxyCommand ends with a lone '%'")),
        }
    }

    let mut words = crate::winargs::split_command_line(&expanded)
        .map_err(|err| anyhow!("cannot parse ProxyCommand [{expanded}]: {err}"))?;
    if words.is_empty() {
        return Err(anyhow!("ProxyCommand is empty"));
    }
    let program = words.remove(0);
    Ok((program, words))
}

/// The child process doubles as the transport: writes go to its stdin, reads
/// come from its stdout.
pub struct ProxyStream {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl ProxyStream {
    /// Spawns the proxy command for `host:port`.
    pub async fn spawn(command: &str, host: &str, port: u16, user: &str) -> Result<Self> {
        let (program, args) = expand(command, host, port, user)?;
        let mut child = Command::new(&program)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawn ProxyCommand [{program}]"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("ProxyCommand stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("ProxyCommand stdout unavailable"))?;
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The command that was started, for messages.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }
}

impl AsyncRead for ProxyStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ProxyStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_the_ssh_placeholders() {
        let (program, args) = expand("nc %h %p", "10.0.0.5", 2222, "deploy").unwrap();
        assert_eq!(program, "nc");
        assert_eq!(args, vec!["10.0.0.5", "2222"]);

        let (program, args) = expand("ssh -W %h:%p %r@bastion", "db.internal", 22, "root").unwrap();
        assert_eq!(program, "ssh");
        assert_eq!(args, vec!["-W", "db.internal:22", "root@bastion"]);
    }

    #[test]
    fn double_percent_is_literal() {
        let (_, args) = expand("echo 100%%", "h", 22, "u").unwrap();
        assert_eq!(args, vec!["100%"]);
    }

    #[test]
    fn unknown_placeholders_are_passed_through() {
        let (_, args) = expand("echo %z", "h", 22, "u").unwrap();
        assert_eq!(args, vec!["%z"]);
    }

    #[test]
    fn rejects_broken_commands() {
        assert!(expand("", "h", 22, "u").is_err());
        assert!(expand("echo %", "h", 22, "u").is_err());
        // An unclosed quote is an error for `shlex`, but Windows' rules simply
        // keep reading to the end of the line, like `CreateProcess` does.
        #[cfg(not(windows))]
        assert!(expand("echo 'unclosed", "h", 22, "u").is_err());
        #[cfg(windows)]
        assert!(expand("echo 'unclosed", "h", 22, "u").is_ok());
    }

    /// The child process is the transport: its stdout is our input.
    #[test]
    fn the_proxy_process_stdio_is_the_stream() {
        let command = if cfg!(windows) {
            "cmd /c echo proxy-alive"
        } else {
            "sh -c 'echo proxy-alive'"
        };
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let mut stream = ProxyStream::spawn(command, "host", 22, "user")
                .await
                .expect("spawn proxy");
            let mut text = Vec::new();
            tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut text)
                .await
                .expect("read proxy output");
            let text = String::from_utf8_lossy(&text);
            assert!(text.contains("proxy-alive"), "{text:?}");
        });
    }

    #[test]
    fn a_missing_proxy_program_fails_loudly() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let result = ProxyStream::spawn("definitely-not-a-real-program", "h", 22, "u").await;
            assert!(result.is_err());
        });
    }
}
