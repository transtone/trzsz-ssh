//! Go `--remove-host-key`: drop this host's `known_hosts` lines before the
//! connect, so a re-keyed server does not have to be cleaned up by hand.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha1::Sha1;

use crate::args::Args;
use crate::config::SshConfigFile;

/// Go `knownhosts.Normalize`: bare host on port 22, `[host]:port` otherwise.
pub fn normalize(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

/// The user known_hosts files to clean: `-o UserKnownHostsFile` wins over the
/// config file, which wins over Go's default pair of paths.
pub fn user_known_hosts_files(config: &SshConfigFile, alias: &str, args: &Args) -> Vec<PathBuf> {
    let mut value = None;
    for option in &args.option {
        if let Some((key, option_value)) = option.split_once('=')
            && key.trim().eq_ignore_ascii_case("UserKnownHostsFile")
        {
            value = Some(option_value.trim().to_string());
        }
    }
    if value.is_none() {
        value = config
            .extra_options(alias)
            .into_iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("UserKnownHostsFile"))
            .map(|(_, value)| value);
    }
    let Some(value) = value else {
        return default_files();
    };
    value
        .split_whitespace()
        .filter(|path| !path.eq_ignore_ascii_case("none"))
        .map(|path| crate::config::expand_home(Path::new(path)))
        .collect()
}

fn default_files() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let ssh = home.join(".ssh");
    [ssh.join("known_hosts"), ssh.join("known_hosts2")]
        .into_iter()
        .filter(|path| path.is_file())
        .collect()
}

/// Removes the target's entries from every file, like Go's
/// `removeHostKey` loop: a failure is a warning, the connect goes on.
pub fn remove_host_key(target: &str, files: &[PathBuf]) -> usize {
    let mut removed = 0;
    for path in files {
        match remove_from_file(target, path) {
            Ok(count) => removed += count,
            Err(err) => eprintln!("tssh: remove host key failed: {err}"),
        }
    }
    removed
}

fn remove_from_file(target: &str, path: &Path) -> Result<usize> {
    let input = std::fs::read_to_string(path)
        .with_context(|| format!("read known_hosts [{}]", path.display()))?;
    let permissions = std::fs::metadata(path)
        .with_context(|| format!("stat known_hosts [{}]", path.display()))?
        .permissions();

    let mut kept = String::with_capacity(input.len());
    let mut removed = 0;
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || !line_matches(trimmed, target) {
            kept.push_str(line);
            kept.push('\n');
            continue;
        }
        removed += 1;
    }

    if removed == 0 {
        eprintln!(
            "tssh: no host keys found for {target} in {}",
            path.display()
        );
        return Ok(0);
    }

    let backup = PathBuf::from(format!("{}.old", path.display()));
    std::fs::write(&backup, &input)
        .with_context(|| format!("create backup [{}]", backup.display()))?;
    std::fs::write(path, kept)
        .with_context(|| format!("update known_hosts [{}]", path.display()))?;
    let _ = std::fs::set_permissions(path, permissions);

    eprintln!(
        "tssh: removed {removed} outdated key(s) for {target} from {} (backup saved to {})",
        path.display(),
        backup.display()
    );
    Ok(removed)
}

/// One known_hosts line: `[marker] host[,host2] keytype key`.
fn line_matches(line: &str, target: &str) -> bool {
    let mut fields = line.split_whitespace();
    let mut hosts = fields.next().unwrap_or_default();
    if hosts.starts_with('@') {
        hosts = fields.next().unwrap_or_default();
    }
    hosts.split(',').any(|host| host_matches(host, target))
}

fn host_matches(host: &str, target: &str) -> bool {
    if let Some(hashed) = host.strip_prefix("|1|") {
        return match_hashed(hashed, target);
    }
    host.eq_ignore_ascii_case(target)
}

/// Hashed entries are `|1|<salt b64>|<hmac-sha1 b64>` over the target.
fn match_hashed(hashed: &str, target: &str) -> bool {
    let mut parts = hashed.split('|');
    let (Some(salt), Some(expected)) = (parts.next(), parts.next()) else {
        return false;
    };
    let engine = base64::engine::general_purpose::STANDARD;
    let (Ok(salt), Ok(expected)) = (engine.decode(salt), engine.decode(expected)) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(&salt) else {
        return false;
    };
    mac.update(target.as_bytes());
    mac.verify_slice(&expected).is_ok()
}

/// The whole tool: what `--remove-host-key` runs before connecting.
pub fn remove_requested(
    args: &Args,
    config: &SshConfigFile,
    alias: &str,
    target: &str,
) -> Result<()> {
    if !args.remove_host_key {
        return Ok(());
    }
    if target.is_empty() {
        return Err(anyhow!("no host to remove from known_hosts"));
    }
    remove_host_key(target, &user_known_hosts_files(config, alias, args));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tssh-knownhosts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalizes_like_go() {
        assert_eq!(normalize("web01", 22), "web01");
        assert_eq!(normalize("web01", 2222), "[web01]:2222");
    }

    #[test]
    fn matches_plain_hashed_and_marked_lines() {
        assert!(line_matches("web01 ssh-ed25519 AAAA", "web01"));
        assert!(line_matches(
            "web01,[1.2.3.4]:2222 ssh-ed25519 AAAA",
            "[1.2.3.4]:2222"
        ));
        assert!(line_matches(
            "@cert-authority web01 ssh-ed25519 AAAA",
            "web01"
        ));
        assert!(!line_matches("web02 ssh-ed25519 AAAA", "web01"));

        let salt = b"0123456789abcdefghij";
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(b"web01");
        let hash = mac.finalize().into_bytes();
        let engine = base64::engine::general_purpose::STANDARD;
        let line = format!(
            "|1|{}|{} ssh-ed25519 AAAA",
            engine.encode(salt),
            engine.encode(hash)
        );
        assert!(line_matches(&line, "web01"));
        assert!(!line_matches(&line, "web02"));
    }

    #[test]
    fn removes_only_the_target_and_keeps_a_backup() {
        let dir = temp_dir();
        let path = dir.join("known_hosts");
        let original = "# comment\n\nweb01 ssh-ed25519 AAAA\nweb02 ssh-ed25519 BBBB\nweb01,10.0.0.1 ssh-rsa CCCC\n";
        std::fs::write(&path, original).unwrap();

        assert_eq!(remove_host_key("web01", std::slice::from_ref(&path)), 2);
        let kept = std::fs::read_to_string(&path).unwrap();
        assert_eq!(kept, "# comment\n\nweb02 ssh-ed25519 BBBB\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("known_hosts.old")).unwrap(),
            original
        );
        // Nothing left to remove: no rewrite, no second backup.
        assert_eq!(remove_host_key("web01", std::slice::from_ref(&path)), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), kept);
    }

    #[test]
    fn only_runs_when_the_flag_is_set() {
        let dir = temp_dir();
        let path = dir.join("known_hosts");
        std::fs::write(&path, "web01 ssh-ed25519 AAAA\n").unwrap();
        let config = SshConfigFile::empty();
        let mut args = Args::parse_from(["tssh", "web01"]);
        remove_requested(&args, &config, "web01", "web01").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "web01 ssh-ed25519 AAAA\n"
        );

        args = Args::parse_from([
            "tssh",
            "--remove-host-key",
            "-o",
            "UserKnownHostsFile=none",
            "web01",
        ]);
        assert!(user_known_hosts_files(&config, "web01", &args).is_empty());
    }
}
