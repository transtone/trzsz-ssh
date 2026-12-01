//! `~/.ssh/config` resolution: alias lookups, `-o` overrides and the flags that
//! beat the file, in the order ssh applies them.

use std::path::PathBuf;

use tssh::args::Args;
use tssh::config::SshConfigFile;

const CONFIG: &str = r#"
Host web
  HostName 10.0.0.5
  User deploy
  Port 2222
  IdentityFile ~/.ssh/id_ed25519
  ProxyJump bastion

Host db
  HostName db.internal
  ProxyCommand ssh -W %h:%p bastion

Host *
  User default-user
  Port 22
"#;

fn write_config(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "tssh-rs-config-{tag}-{}-{}.conf",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&path, CONFIG).unwrap();
    path
}

fn args_for(destination: &str, extra: &[&str]) -> Args {
    let mut argv = vec!["tssh".to_string()];
    argv.extend(extra.iter().map(|s| s.to_string()));
    argv.push(destination.to_string());
    use clap::Parser;
    Args::parse_from(argv)
}

#[test]
fn resolves_an_alias() {
    let path = write_config("alias");
    let config = SshConfigFile::load(Some(path.to_str().unwrap())).expect("config");
    let host = config
        .resolve("web", &args_for("web", &[]))
        .expect("resolve web");
    assert_eq!(host.alias, "web");
    assert_eq!(host.host_name, "10.0.0.5");
    assert_eq!(host.user, "deploy");
    assert_eq!(host.port, 2222);
    assert_eq!(host.proxy_jump.as_deref(), Some("bastion"));
    assert_eq!(host.identity_files.len(), 1);
    assert!(
        host.identity_files[0]
            .to_string_lossy()
            .contains("id_ed25519"),
        "{:?}",
        host.identity_files
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn proxy_command_is_picked_up() {
    let path = write_config("proxycmd");
    let config = SshConfigFile::load(Some(path.to_str().unwrap())).expect("config");
    let host = config
        .resolve("db", &args_for("db", &[]))
        .expect("resolve db");
    assert_eq!(host.host_name, "db.internal");
    assert!(
        host.proxy_command
            .as_deref()
            .is_some_and(|cmd| cmd.contains("bastion")),
        "{:?}",
        host.proxy_command
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn wildcard_defaults_apply() {
    let path = write_config("wildcard");
    let config = SshConfigFile::load(Some(path.to_str().unwrap())).expect("config");
    let host = config
        .resolve("unknown-host", &args_for("unknown-host", &[]))
        .expect("resolve");
    assert_eq!(host.host_name, "unknown-host");
    assert_eq!(host.user, "default-user");
    assert_eq!(host.port, 22);
    let _ = std::fs::remove_file(path);
}

#[test]
fn command_line_beats_the_config() {
    let path = write_config("override");
    let config = SshConfigFile::load(Some(path.to_str().unwrap())).expect("config");
    let args = args_for(
        "web",
        &["-p", "2200", "-l", "root", "-o", "HostName=10.9.9.9"],
    );
    let host = config.resolve("web", &args).expect("resolve");
    assert_eq!(host.host_name, "10.9.9.9");
    assert_eq!(host.user, "root");
    assert_eq!(host.port, 2200);
    let _ = std::fs::remove_file(path);
}

#[test]
fn destination_user_and_port_beat_the_config() {
    let path = write_config("dest");
    let config = SshConfigFile::load(Some(path.to_str().unwrap())).expect("config");
    let host = config
        .resolve("me@web:2201", &args_for("me@web:2201", &[]))
        .expect("resolve");
    assert_eq!(
        host.host_name, "10.0.0.5",
        "HostName still comes from the alias"
    );
    assert_eq!(host.user, "me");
    assert_eq!(host.port, 2201);
    let _ = std::fs::remove_file(path);
}

#[test]
fn lists_hosts_without_wildcards() {
    let path = write_config("list");
    let config = SshConfigFile::load(Some(path.to_str().unwrap())).expect("config");
    assert_eq!(
        config.host_names(),
        vec!["web".to_string(), "db".to_string()]
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn missing_explicit_config_is_an_error() {
    let err = SshConfigFile::load(Some("/definitely/not/here.conf"));
    assert!(err.is_err());
}
