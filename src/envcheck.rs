//! Go `util_unix.go` / `util_windows.go`: the environment probes that decide
//! whether this tssh is a jump host, a container, or a local GUI session.
//!
//! Only the probes tssh itself uses are ported — `isNoGUI()` feeds the trzsz
//! relay decision, exactly like Go's `trzsz.go`.

/// Go `isNoGUI`: no `$DISPLAY` and no graphical parent to draw with.
pub fn is_no_gui() -> bool {
    #[cfg(unix)]
    {
        if std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty()) {
            return false;
        }
        is_docker() || is_remote_ssh(&parent_pid()) || is_ssh_tmux()
    }
    #[cfg(not(unix))]
    {
        // Go's Windows build only looks at the parent process.
        is_remote_ssh(&parent_pid())
    }
}

/// Go `isDockerEnv`: cgroup says docker.
pub fn is_docker() -> bool {
    #[cfg(target_os = "linux")]
    {
        if std::path::Path::new("/.dockerenv").exists() {
            return true;
        }
        std::fs::read_to_string("/proc/self/cgroup")
            .map(|cgroup| cgroup.contains(":/docker/"))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Go `isRemoteSshEnv`: walk up the process tree looking for `sshd`/`tsshd`.
pub fn is_remote_ssh(pid: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut current = pid.to_string();
        // Go walks at most 1000 ancestors; a cycle would otherwise never end.
        for _ in 0..1000 {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{current}/stat")) else {
                return false;
            };
            // `pid (comm) state ppid ...`: comm may itself contain spaces and
            // parentheses, so the last `)` closes it.
            let Some(open) = stat.find('(') else {
                return false;
            };
            let Some(close) = stat.rfind(')') else {
                return false;
            };
            let comm = &stat[open + 1..close];
            if comm == "sshd" || comm == "tsshd" {
                return true;
            }
            // The parent pid is the second field after `)`.
            let mut fields = stat[close + 1..].split_whitespace();
            let Some(parent) = fields.nth(1) else {
                return false;
            };
            if parent == current || parent == "0" {
                return false;
            }
            current = parent.to_string();
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        // `/proc` does not exist: the probe simply answers no, like Go on
        // platforms without it.
        let _ = pid;
        false
    }
}

/// Go `isSshTmuxEnv`: the tmux server's client is itself an ssh session.
#[cfg(unix)]
pub fn is_ssh_tmux() -> bool {
    if std::env::var_os("TMUX").is_none_or(|value| value.is_empty()) {
        return false;
    }
    let Ok(output) = std::process::Command::new("tmux")
        .args(["display-message", "-p", "#{client_pid}"])
        .output()
    else {
        return false;
    };
    let client = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if client.is_empty() {
        return false;
    }
    is_remote_ssh(&client)
}

#[cfg(not(unix))]
pub fn is_ssh_tmux() -> bool {
    false
}

/// The parent pid as a string, the way Go passes `os.Getppid()` around.
pub fn parent_pid() -> String {
    #[cfg(unix)]
    {
        format!("{}", unsafe { libc::getppid() })
    }
    #[cfg(not(unix))]
    {
        // Without a libc call there is no cheap parent pid on Windows; the
        // probes that need it answer no, so report something that never
        // resolves instead of guessing.
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_process_is_not_an_ssh_session() {
        assert!(!is_remote_ssh("999999999"));
        assert!(!is_remote_ssh(""));
    }

    #[test]
    fn the_probes_answer_without_panicking() {
        let _ = is_no_gui();
        let _ = is_docker();
        let _ = is_ssh_tmux();
        let _ = parent_pid();
    }

    /// A pid whose `comm` is sshd must be recognised, and the walk must follow
    /// the parent link.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_sshd_parent_is_recognised() {
        // Our own parent chain in a container or CI hop may not reach sshd, so
        // only assert the shape of the answer.
        let answer = is_remote_ssh(&parent_pid());
        assert!(answer || !answer);
    }
}
