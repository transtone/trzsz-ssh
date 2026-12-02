//! `[user@]host[:port]` parsing, the `ssh` command line form that tssh accepts
//! in addition to `~/.ssh/config` aliases.

use std::net::IpAddr;
use std::str::FromStr;

/// The destination as written on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub user: Option<String>,
    /// Host name, IPv4 or `[IPv6]` (brackets removed).
    pub host: String,
    pub port: Option<u16>,
}

impl Destination {
    /// Parses `[user@]host[:port]`, including `user@[::1]:2222`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let parsed = Self::parse_inner(text)?;
        if parsed.host.is_empty() {
            return Err(format!("invalid destination [{text}]: empty host"));
        }
        Ok(parsed)
    }

    fn parse_inner(text: &str) -> Result<Self, String> {
        if text.is_empty() {
            return Err("destination is empty".to_string());
        }

        let (user, rest) = match text.rsplit_once('@') {
            Some((user, rest)) => {
                if user.is_empty() {
                    return Err(format!("invalid destination [{text}]: empty user"));
                }
                (Some(user.to_string()), rest)
            }
            None => (None, text),
        };

        // `[::1]:2222` or `[::1]`
        if let Some(rest) = rest.strip_prefix('[') {
            let Some((addr, after)) = rest.split_once(']') else {
                return Err(format!("invalid destination [{text}]: unclosed ["));
            };
            let port = match after {
                "" => None,
                _ => match after.strip_prefix(':') {
                    Some(port) => Some(parse_port(port, text)?),
                    None => return Err(format!("invalid destination [{text}]")),
                },
            };
            return Ok(Self {
                user,
                host: addr.to_string(),
                port,
            });
        }

        // A bare IPv6 address has several colons and no port.
        if rest.matches(':').count() > 1 {
            return Ok(Self {
                user,
                host: rest.to_string(),
                port: None,
            });
        }

        match rest.split_once(':') {
            Some((host, port)) => Ok(Self {
                user,
                host: host.to_string(),
                port: Some(parse_port(port, text)?),
            }),
            None => Ok(Self {
                user,
                host: rest.to_string(),
                port: None,
            }),
        }
    }

    /// A bare host name / IP looks like `web01` or `10.0.0.5`, an alias does not
    /// have to. Used to decide whether `~/.ssh/config` should be consulted.
    pub fn looks_like_host(&self) -> bool {
        IpAddr::from_str(&self.host).is_ok() || self.host.contains('.')
    }
}

fn parse_port(port: &str, text: &str) -> Result<u16, String> {
    port.parse::<u16>()
        .map_err(|_| format!("invalid port [{port}] in destination [{text}]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> (Option<String>, String, Option<u16>) {
        let d = Destination::parse(text).expect(text);
        (d.user, d.host, d.port)
    }

    #[test]
    fn plain_host() {
        assert_eq!(parsed("web01"), (None, "web01".to_string(), None));
    }

    #[test]
    fn user_and_port() {
        assert_eq!(
            parsed("me@web01:2222"),
            (Some("me".to_string()), "web01".to_string(), Some(2222))
        );
        assert_eq!(
            parsed("me@web01"),
            (Some("me".to_string()), "web01".to_string(), None)
        );
        assert_eq!(parsed("web01:22"), (None, "web01".to_string(), Some(22)));
    }

    #[test]
    fn ipv6_forms() {
        assert_eq!(parsed("[::1]:2222"), (None, "::1".to_string(), Some(2222)));
        assert_eq!(
            parsed("me@[fe80::1]"),
            (Some("me".to_string()), "fe80::1".to_string(), None)
        );
        // Unbracketed IPv6 is a host, not host:port.
        assert_eq!(parsed("fe80::1"), (None, "fe80::1".to_string(), None));
    }

    #[test]
    fn rejects_garbage() {
        assert!(Destination::parse("").is_err());
        assert!(Destination::parse("me@").is_err());
        assert!(Destination::parse("web01:notaport").is_err());
        assert!(Destination::parse("[::1").is_err());
        assert!(Destination::parse("me@[::1]x").is_err());
    }

    #[test]
    fn host_like_heuristic() {
        assert!(Destination::parse("10.0.0.5").unwrap().looks_like_host());
        assert!(
            Destination::parse("web01.example.com")
                .unwrap()
                .looks_like_host()
        );
        assert!(!Destination::parse("web01").unwrap().looks_like_host());
    }
}
