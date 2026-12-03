//! `--new-host`: append a `Host` block to the ssh config (Go `tools_new_host.go`).
//!
//! Prompts for the config path, the alias, the host, the port, the user and an
//! optional password; the password is stored as `#!! encPassword …` (a comment
//! to OpenSSH, a tssh key to us), exactly like Go.

use std::io::{BufRead, IsTerminal, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

/// What the tool collected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHost {
    pub config_path: PathBuf,
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
}

/// Runs the interactive prompts. Returns the host, and whether to log in now.
pub fn run(default_config: Option<&Path>) -> Result<(NewHost, bool)> {
    if !std::io::stdin().is_terminal() {
        bail!("--new-host needs a terminal");
    }
    println!("================================= Add New Host =================================");
    println!("-- Press Enter to accept the default options in brackets. Ctrl+C to exit.\n");

    let config_path = prompt_config_path(default_config)?;
    let alias = prompt_alias(&config_path)?;
    let host = prompt_host()?;
    let port = prompt_port(&host)?;
    let user = prompt_text("UserName", "", "-- Enter your login username.")?;
    let password = prompt_password()?;

    let new_host = NewHost {
        config_path,
        alias,
        host,
        port,
        user,
        password,
    };
    write_host(&new_host)?;
    println!(
        "\n-- Added successfully: {} -> {}@{}:{}",
        new_host.alias, new_host.user, new_host.host, new_host.port
    );

    let login = prompt_yes_no(
        "New host added successfully. Would you like to log in now?",
        "-- Added successfully, enter Y or Yes to log in immediately.",
    )?;
    Ok((new_host, login))
}

/// Go `promptConfigPath`: an existing or creatable file, no directories.
fn prompt_config_path(default_config: Option<&Path>) -> Result<PathBuf> {
    let default = default_config
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| {
            dirs::home_dir()
                .map(|home| home.join(".ssh").join("config").display().to_string())
                .unwrap_or_else(|| "~/.ssh/config".to_string())
        });
    loop {
        let answer = prompt_text(
            "ConfigPath",
            &default,
            "-- SSH config file path, press Enter for the default in brackets.",
        )?;
        let path = crate::config::expand_home(Path::new(&answer));
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
            && !dir.exists()
            && let Err(err) = std::fs::create_dir_all(dir)
        {
            eprintln!("tssh: create directory [{}] failed: {err}", dir.display());
            continue;
        }
        if path.is_dir() {
            eprintln!("tssh: [{}] is a directory", path.display());
            continue;
        }
        match std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(err) => eprintln!("tssh: open [{}] failed: {err}", path.display()),
        }
    }
}

/// Go `promptHostAlias`: no spaces, printable, and not already there.
fn prompt_alias(config_path: &Path) -> Result<String> {
    loop {
        let alias = prompt_text("HostAlias", "", "-- Give the server an alias as you like.")?;
        if alias.is_empty() {
            eprintln!("tssh: empty host alias");
            continue;
        }
        if let Some(bad) = alias
            .chars()
            .find(|ch| ch.is_whitespace() || !ch.is_ascii_graphic())
        {
            eprintln!("tssh: the host alias contains '{bad}'");
            continue;
        }
        if existing_host_name(config_path, &alias)? {
            eprintln!("tssh: the host alias [{alias}] already exists");
            continue;
        }
        return Ok(alias);
    }
}

fn existing_host_name(config_path: &Path, alias: &str) -> Result<bool> {
    let file = match std::fs::File::open(config_path) {
        Ok(file) => file,
        Err(_) => return Ok(false),
    };
    let config = ssh2_config::SshConfig::default()
        .parse(
            &mut std::io::BufReader::new(file),
            ssh2_config::ParseRule::ALLOW_UNKNOWN_FIELDS
                | ssh2_config::ParseRule::ALLOW_UNSUPPORTED_FIELDS,
        )
        .map_err(|e| anyhow!("parse [{}]: {e}", config_path.display()))?;
    Ok(!config.query(alias).host_name.unwrap_or_default().is_empty())
}

/// Go `promptHostName`: must resolve.
fn prompt_host() -> Result<String> {
    loop {
        let host = prompt_text("HostName/IP", "", "-- Enter the IP address or domain name.")?;
        if host.is_empty() {
            eprintln!("tssh: empty host name");
            continue;
        }
        // Go resolves with a 5 s timeout; the standard resolver has none, so
        // this may take a moment on a dead name server.
        let addrs: Vec<_> = match (host.as_str(), 22).to_socket_addrs() {
            Ok(addrs) => addrs.collect(),
            Err(err) => {
                eprintln!("tssh: lookup [{host}] failed: {err}");
                continue;
            }
        };
        if addrs.is_empty() {
            eprintln!("tssh: [{host}] did not resolve to an address");
            continue;
        }
        return Ok(host);
    }
}

/// Go `promptHostPort`: a number, and the port must accept a connection.
fn prompt_port(host: &str) -> Result<u16> {
    loop {
        let answer = prompt_text(
            "HostPort",
            "22",
            "-- Enter the server port, the default is 22.",
        )?;
        let Ok(port) = answer.parse::<u16>() else {
            eprintln!("tssh: invalid port [{answer}]");
            continue;
        };
        match (host, port).to_socket_addrs() {
            Ok(mut addrs) => {
                let Some(addr) = addrs.next() else {
                    eprintln!("tssh: [{host}] has no address");
                    continue;
                };
                match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                    Ok(_) => return Ok(port),
                    Err(err) => eprintln!("tssh: connect to {host}:{port} failed: {err}"),
                }
            }
            Err(err) => eprintln!("tssh: lookup [{host}] failed: {err}"),
        }
    }
}

/// Go `promptPassword`: optional, read without echo.
fn prompt_password() -> Result<Option<String>> {
    let mut console = crate::prompt::Console::open()
        .context("cannot prompt for a password: no console available")?;
    console.write("Password (press Enter to skip): ")?;
    let password = console.read_secret().context("read the password")?;
    if password.is_empty() {
        return Ok(None);
    }
    Ok(Some(password))
}

/// Appends the `Host` block, plus the encoded password when there is one.
fn write_host(host: &NewHost) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&host.config_path)
        .with_context(|| format!("open [{}]", host.config_path.display()))?;
    write!(
        file,
        "\nHost {}\n    HostName {}\n    Port {}\n    User {}\n",
        host.alias, host.host, host.port, host.user
    )?;
    if let Some(password) = &host.password {
        let secret = crate::secret::encode(password.as_bytes())?;
        // Go stores it as two extension keys so the same value answers both the
        // password prompt and a statement prompt.
        write!(
            file,
            "    #!! encPassword {secret}\n    #!! encQuestionAnswer1 {secret}\n"
        )?;
    }
    file.flush()?;
    Ok(())
}

/// A prompt with a default in brackets.
fn prompt_text(label: &str, default: &str, help: &str) -> Result<String> {
    let mut stderr = std::io::stderr();
    writeln!(stderr, "{help}")?;
    if default.is_empty() {
        write!(stderr, "{label}: ")?;
    } else {
        write!(stderr, "{label} [{default}]: ")?;
    }
    stderr.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    let answer = answer.trim().to_string();
    Ok(if answer.is_empty() {
        default.to_string()
    } else {
        answer
    })
}

fn prompt_yes_no(label: &str, help: &str) -> Result<bool> {
    let answer = prompt_text(label, "No", help)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tssh-newhost-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn an_existing_alias_is_detected() {
        let path = temp_config("config", "Host web\n    HostName 192.0.2.1\n");
        assert!(existing_host_name(&path, "web").unwrap());
        assert!(!existing_host_name(&path, "other").unwrap());
    }

    #[test]
    fn the_block_and_the_encoded_password_are_appended() {
        let path = temp_config("config2", "Host first\n    HostName 192.0.2.2\n");
        let host = NewHost {
            config_path: path.clone(),
            alias: "second".into(),
            host: "192.0.2.3".into(),
            port: 2222,
            user: "dev".into(),
            password: Some("hunter2".into()),
        };
        write_host(&host).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("Host second\n    HostName 192.0.2.3\n    Port 2222\n    User dev\n")
        );
        assert!(text.contains("#!! encPassword "));
        assert!(text.contains("#!! encQuestionAnswer1 "));
        // The encoded value decodes back to the password.
        let encoded = text
            .split("#!! encPassword ")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .unwrap()
            .trim();
        assert_eq!(crate::secret::decode(encoded).unwrap(), "hunter2");
    }

    #[test]
    fn a_host_without_a_password_writes_only_the_block() {
        let path = temp_config("config3", "");
        let host = NewHost {
            config_path: path.clone(),
            alias: "plain".into(),
            host: "192.0.2.4".into(),
            port: 22,
            user: "dev".into(),
            password: None,
        };
        write_host(&host).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("Host plain"));
        assert!(!text.contains("encPassword"));
    }
}
