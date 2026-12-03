//! `UseOpenSSHConfig = yes`: ask OpenSSH itself what the config means
//! (Go `effective_config.go`), by running `ssh -G <destination>` and reading the
//! dump. Our own parser then defers to it, so `Match`, `Include`,
//! `CanonicalizeHostname` and everything else OpenSSH understands work without
//! being re-implemented.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

/// The `key value` lines `ssh -G` printed.
#[derive(Debug, Default)]
pub struct EffectiveConfig {
    values: HashMap<String, Vec<String>>,
}

impl EffectiveConfig {
    /// The first value for a key, case-insensitive like OpenSSH's dump.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(&key.to_ascii_lowercase())
            .and_then(|values| values.first())
            .map(String::as_str)
            .filter(|value| !value.is_empty() && *value != "none")
    }

    /// Every value for a key (`IdentityFile` can repeat).
    pub fn get_all(&self, key: &str) -> Vec<String> {
        self.values
            .get(&key.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    /// Go `parseEffectiveConfigDump`.
    pub fn parse(dump: &str) -> Self {
        let mut values: HashMap<String, Vec<String>> = HashMap::new();
        for line in dump.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Some(split) = line.find([' ', '\t']) else {
                continue;
            };
            let key = line[..split].trim().to_ascii_lowercase();
            let value = line[split + 1..].trim();
            if key.is_empty() || value.is_empty() {
                continue;
            }
            values.entry(key).or_default().push(value.to_string());
        }
        Self { values }
    }
}

/// Runs `ssh -G` the way Go's `effectiveConfigCmdArgs` does: the same config
/// file (`-F /dev/null` when tssh has none), the user and port overrides, and
/// the destination as it was typed.
pub fn load(
    destination: &str,
    config_path: Option<&Path>,
    login: Option<&str>,
    port: Option<u16>,
) -> Result<EffectiveConfig> {
    let ssh = find_ssh().ok_or_else(|| anyhow!("no OpenSSH client on PATH"))?;
    let mut command = Command::new(ssh);
    command.arg("-G");
    if let Some(path) = config_path {
        command.arg("-F").arg(path);
    } else {
        // Keep OpenSSH from loading the system config tssh never read.
        command.arg("-F").arg(null_device());
    }
    if let Some(login) = login {
        command.arg("-l").arg(login);
    }
    if let Some(port) = port {
        command.arg("-p").arg(port.to_string());
    }
    command.arg(destination);
    command.stdin(Stdio::null()).stderr(Stdio::null());

    // Go allows 5 s; `ssh -G` only parses, it never dials.
    let mut child = command.spawn().context("run ssh -G")?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(5) {
                    let _ = child.kill();
                    return Err(anyhow!("ssh -G timed out"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(anyhow!("wait for ssh -G: {err}")),
        }
    }
    let output = child.wait_with_output().context("read ssh -G")?;
    if !output.status.success() {
        return Err(anyhow!("ssh -G failed: {}", output.status));
    }
    Ok(EffectiveConfig::parse(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// `ssh` from `PATH`, like Go's `findOpenSSH`.
fn find_ssh() -> Option<String> {
    let name = if cfg!(windows) { "ssh.exe" } else { "ssh" };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .map(|candidate| candidate.display().to_string())
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_is_parsed_into_keys() {
        let dump = "\
hostname 192.0.2.10
user dev
port 2222
identityfile ~/.ssh/id_ed25519
identityfile ~/.ssh/id_rsa
proxyjump none
";
        let config = EffectiveConfig::parse(dump);
        assert_eq!(config.get("HostName"), Some("192.0.2.10"));
        assert_eq!(config.get("port"), Some("2222"));
        assert_eq!(
            config.get_all("IdentityFile"),
            vec!["~/.ssh/id_ed25519".to_string(), "~/.ssh/id_rsa".to_string()]
        );
        // `none` means unset, as in OpenSSH's dump.
        assert_eq!(config.get("ProxyJump"), None);
        assert_eq!(config.get("missing"), None);
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let config = EffectiveConfig::parse("\n\nonlyakey\nkey \nkey value\n");
        assert_eq!(config.get("key"), Some("value"));
        assert_eq!(config.get("onlyakey"), None);
    }
}
