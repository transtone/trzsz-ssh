//! Command line, mirroring `tssh/args.go` (`sshArgs`) plus the `ssh` compatible
//! flags. Everything the CLI accepts is parsed here; the flags that are not
//! implemented yet are reported when they are used instead of being silently
//! ignored.

use clap::{ArgAction, Parser};

/// `tssh [options] destination [command [arguments...]]`
#[derive(Debug, Clone, Default, Parser)]
#[command(
    name = "tssh",
    about = "an SSH client with trzsz ( trz / tsz ) support",
    disable_version_flag = true,
    disable_help_flag = false,
    trailing_var_arg = true
)]
pub struct Args {
    /// show short version number and exit
    #[arg(short = 'v', action = ArgAction::SetTrue)]
    pub ver_short: bool,

    /// show detailed version info and exit
    #[arg(short = 'V', long = "version", action = ArgAction::SetTrue)]
    pub ver_detailed: bool,

    /// alias in ~/.ssh/config, or [user@]hostname[:port]
    #[arg(value_name = "destination")]
    pub destination: Option<String>,

    /// command to execute instead of a login shell
    #[arg(value_name = "command")]
    pub command: Option<String>,

    /// command arguments separated by spaces
    #[arg(value_name = "arguments")]
    pub arguments: Vec<String>,

    /// enable forwarding the ssh agent connection
    #[arg(short = 'A', action = ArgAction::SetTrue, conflicts_with = "no_forward_agent")]
    pub forward_agent: bool,

    /// disable forwarding the ssh agent connection
    #[arg(short = 'a', action = ArgAction::SetTrue)]
    pub no_forward_agent: bool,

    /// disable pseudo-terminal allocation
    #[arg(short = 'T', action = ArgAction::SetTrue, conflicts_with = "force_tty")]
    pub disable_tty: bool,

    /// force pseudo-terminal allocation
    #[arg(short = 't', action = ArgAction::SetTrue)]
    pub force_tty: bool,

    /// forces ssh to use IPv4 addresses only
    #[arg(short = '4', action = ArgAction::SetTrue, conflicts_with = "ipv6_only")]
    pub ipv4_only: bool,

    /// forces ssh to use IPv6 addresses only
    #[arg(short = '6', action = ArgAction::SetTrue)]
    pub ipv6_only: bool,

    /// forwarding allows remote hosts to connect to local forwarded ports
    #[arg(short = 'g', action = ArgAction::SetTrue)]
    pub gateway: bool,

    /// run as a background process, implies -n
    #[arg(short = 'f', action = ArgAction::SetTrue)]
    pub background: bool,

    /// request invocation of a subsystem
    #[arg(short = 's', action = ArgAction::SetTrue)]
    pub subsystem: bool,

    /// do not execute a remote command
    #[arg(short = 'N', action = ArgAction::SetTrue)]
    pub no_command: bool,

    /// prevents reading from stdin
    #[arg(short = 'n', action = ArgAction::SetTrue)]
    pub no_stdin: bool,

    /// port to connect to on the remote host
    #[arg(short = 'p', value_name = "port")]
    pub port: Option<u16>,

    /// the user to log in as on the remote machine
    #[arg(short = 'l', value_name = "login_name")]
    pub login_name: Option<String>,

    /// identity (private key) for public key auth
    #[arg(short = 'i', value_name = "identity_file", action = ArgAction::Append)]
    pub identity: Vec<String>,

    /// cipher specification for encrypting the session
    #[arg(short = 'c', value_name = "cipher_spec")]
    pub cipher_spec: Option<String>,

    /// an alternative per-user configuration file
    #[arg(short = 'F', value_name = "configfile")]
    pub config_file: Option<String>,

    /// jump hosts separated by comma characters
    #[arg(short = 'J', value_name = "destination")]
    pub proxy_jump: Option<String>,

    /// options in the format used in ~/.ssh/config, e.g. -o ProxyCommand="..."
    #[arg(short = 'o', value_name = "key=value", action = ArgAction::Append)]
    pub option: Vec<String>,

    /// forward stdin and stdout to host on port
    #[arg(short = 'W', value_name = "host:port")]
    pub stdio_forward: Option<String>,

    /// dynamic port forwarding ( socks5 proxy )
    #[arg(short = 'D', value_name = "[bind_addr:]port", action = ArgAction::Append)]
    pub dynamic_forward: Vec<String>,

    /// local port forwarding
    #[arg(short = 'L', value_name = "[bind_addr:]port:host:hostport", action = ArgAction::Append)]
    pub local_forward: Vec<String>,

    /// remote port forwarding
    #[arg(short = 'R', value_name = "[bind_addr:]port:host:hostport", action = ArgAction::Append)]
    pub remote_forward: Vec<String>,

    /// enables X11 forwarding
    #[arg(short = 'X', action = ArgAction::SetTrue, conflicts_with = "no_x11_forward")]
    pub x11_forward: bool,

    /// disables X11 forwarding
    #[arg(short = 'x', action = ArgAction::SetTrue)]
    pub no_x11_forward: bool,

    /// enables trusted X11 forwarding
    #[arg(short = 'Y', action = ArgAction::SetTrue)]
    pub x11_trusted: bool,

    /// enables master mode for multiplexing
    #[arg(short = 'M', action = ArgAction::SetTrue)]
    pub control_master: bool,

    /// specify the control socket path
    #[arg(short = 'S', value_name = "ctl_path")]
    pub control_path: Option<String>,

    /// send command to a multiplex master
    #[arg(short = 'O', value_name = "ctl_cmd")]
    pub control_cmd: Option<String>,

    /// reconnect or restart after process exits
    #[arg(long = "reconnect", action = ArgAction::SetTrue)]
    pub reconnect: bool,

    /// enable drag files and directories to upload
    #[arg(long = "dragfile", action = ArgAction::SetTrue)]
    pub drag_file: bool,

    /// enable trzsz detect trace logs for debugging
    #[arg(long = "tracelog", action = ArgAction::SetTrue)]
    pub trace_log: bool,

    /// force trzsz run as a relay on the jump server
    #[arg(long = "relay", action = ArgAction::SetTrue)]
    pub relay: bool,

    /// force trzsz run as a client on the jump server
    #[arg(long = "client", action = ArgAction::SetTrue)]
    pub client: bool,

    /// verbose mode for debugging
    #[arg(long = "debug", action = ArgAction::SetTrue)]
    pub debug: bool,

    /// enable zmodem lrzsz ( rz / sz ) feature
    #[arg(long = "zmodem", action = ArgAction::SetTrue)]
    pub zmodem: bool,

    /// remove the known_hosts entry before connecting
    #[arg(long = "remove-host-key", action = ArgAction::SetTrue)]
    pub remove_host_key: bool,

    /// custom DNS server, [udp://|tcp://]host[:port]
    #[arg(long = "dns", value_name = "[udp://|tcp://]host[:port]")]
    pub dns: Option<String>,

    /// force standard TCP SSH (overrides UdpMode)
    #[arg(long = "tcp", action = ArgAction::SetTrue)]
    pub tcp: bool,

    /// ssh over UDP like mosh (default: QUIC)
    #[arg(long = "udp", action = ArgAction::SetTrue)]
    pub udp: bool,

    /// [udp] use KCP protocol for ssh over UDP
    #[arg(long = "kcp", action = ArgAction::SetTrue)]
    pub kcp: bool,

    /// [udp] use QUIC protocol for ssh over UDP
    #[arg(long = "quic", action = ArgAction::SetTrue)]
    pub quic: bool,

    /// [udp] attach to session (implies --udp)
    #[arg(long = "attach", action = ArgAction::SetTrue)]
    pub attach: bool,

    /// [udp] tsshd absolute path on the server
    #[arg(long = "tsshd-path", value_name = "path")]
    pub tsshd_path: Option<String>,

    /// [udp] port range that tsshd listens on
    #[arg(long = "tsshd-port", value_name = "low-high")]
    pub tsshd_port: Option<String>,

    /// [tools] add new host to configuration
    #[arg(long = "new-host", action = ArgAction::SetTrue)]
    pub new_host: bool,

    /// [tools] encode secret for configuration
    #[arg(long = "enc-secret", action = ArgAction::SetTrue)]
    pub enc_secret: bool,

    /// [tools] list all hosts in configuration
    #[arg(long = "list-hosts", action = ArgAction::SetTrue)]
    pub list_hosts: bool,

    /// [tools] install trzsz to the remote server
    #[arg(long = "install-trzsz", action = ArgAction::SetTrue)]
    pub install_trzsz: bool,

    /// [tools] install tsshd to the remote server
    #[arg(long = "install-tsshd", action = ArgAction::SetTrue)]
    pub install_tsshd: bool,

    /// [tools] install path, default: '~/.local/bin/'
    #[arg(long = "install-path", value_name = "path")]
    pub install_path: Option<String>,

    /// [tools] install the specified version of trzsz
    #[arg(long = "trzsz-version", value_name = "x.x.x")]
    pub trzsz_version: Option<String>,

    /// [tools] trzsz binary installation package path
    #[arg(long = "trzsz-bin-path", value_name = "path")]
    pub trzsz_bin_path: Option<String>,

    /// [tools] install the specified version of tsshd
    #[arg(long = "tsshd-version", value_name = "x.x.x")]
    pub tsshd_version: Option<String>,

    /// [tools] tsshd binary installation package path
    #[arg(long = "tsshd-bin-path", value_name = "path")]
    pub tsshd_bin_path: Option<String>,

    /// [tools] upload the local file to remote server
    #[arg(long = "upload-file", value_name = "path", action = ArgAction::Append)]
    pub upload_file: Vec<String>,

    /// [tools] the local saving path for downloading
    #[arg(long = "download-path", value_name = "path")]
    pub download_path: Option<String>,
}

impl Args {
    /// Flags that are parsed but not implemented yet; the CLI refuses to run
    /// with one of them instead of silently ignoring it.
    pub fn unimplemented_flags(&self) -> Vec<&'static str> {
        let mut flags = Vec::new();
        let mut check = |used: bool, name: &'static str| {
            if used {
                flags.push(name);
            }
        };
        check(self.control_master, "-M");
        check(self.dns.is_some(), "--dns");
        check(
            self.udp || self.kcp || self.quic || self.attach,
            "--udp/--kcp/--quic/--attach",
        );
        check(self.tsshd_path.is_some(), "--tsshd-path");
        check(self.tsshd_port.is_some(), "--tsshd-port");
        flags
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_destination_command_and_arguments() {
        let args = Args::parse_from(["tssh", "web01", "echo", "hello", "world"]);
        assert_eq!(args.destination.as_deref(), Some("web01"));
        assert_eq!(args.command.as_deref(), Some("echo"));
        assert_eq!(args.arguments, vec!["hello", "world"]);
    }

    #[test]
    fn parses_ssh_compatible_flags() {
        let args = Args::parse_from([
            "tssh",
            "-p",
            "2222",
            "-l",
            "me",
            "-i",
            "id_a",
            "-i",
            "id_b",
            "-o",
            "StrictHostKeyChecking=no",
            "web01",
        ]);
        assert_eq!(args.port, Some(2222));
        assert_eq!(args.login_name.as_deref(), Some("me"));
        assert_eq!(args.identity, vec!["id_a", "id_b"]);
        assert_eq!(args.option, vec!["StrictHostKeyChecking=no"]);
    }

    #[test]
    fn version_flags_are_ours() {
        let args = Args::parse_from(["tssh", "-v"]);
        assert!(args.ver_short);
        let args = Args::parse_from(["tssh", "-V"]);
        assert!(args.ver_detailed);
    }

    #[test]
    fn reports_unimplemented_flags() {
        // -L/-R/-D/-W/-N/-X are implemented now; -M still is not.
        let args = Args::parse_from(["tssh", "-X", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "-L", "8080:localhost:80", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "-N", "-D", "1080", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        // -g/-J/--zmodem/--new-host are wired up too; only really unfinished
        // flags may refuse to run.
        let args = Args::parse_from(["tssh", "-g", "-L", "8080:localhost:80", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "-J", "jump1,jump2", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--zmodem", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--new-host"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--tracelog", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--remove-host-key", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "-f", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--reconnect", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "-c", "+aes128-ctr", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--relay", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "--client", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
        let args = Args::parse_from(["tssh", "-M", "web01"]);
        assert_eq!(args.unimplemented_flags(), vec!["-M"]);
        // `-S` and `-O` talk to an existing master, which is implemented.
        let args = Args::parse_from(["tssh", "-S", "/tmp/ctl", "-O", "check", "web01"]);
        assert!(args.unimplemented_flags().is_empty());
    }
}
