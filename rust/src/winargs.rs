//! Splitting a command line the way the platform does it.
//!
//! Go's `tssh` calls `windows.DecomposeCommandLine` on Windows and `shlex.Split`
//! everywhere else (`term_windows.go:349` / `term_unix.go:143`) — used for
//! `ProxyCommand` and the other exec-style options. `shlex` is close but not
//! equal to the MSVCRT rules (backslashes before quotes), which is why a
//! Windows path with spaces can split differently here.

/// Splits `command` into argv using the rules the platform's shells use.
pub fn split_command_line(command: &str) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        Ok(split_windows(command))
    }
    #[cfg(not(windows))]
    {
        shlex::split(command).ok_or_else(|| format!("cannot parse command line: {command}"))
    }
}

/// The MSVCRT / CommandLineToArgvW rules:
///
/// * whitespace separates arguments unless quoted,
/// * `"` toggles quoting, `""` inside a quoted run is a literal quote,
/// * `2n` backslashes followed by `"` produce `n` backslashes and a literal `"`,
///   `2n+1` backslashes followed by `"` produce `n` backslashes and toggle quoting,
/// * a trailing partial argument is kept.
#[cfg(windows)]
pub fn split_windows(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut quoted = false;
    let mut chars = command.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let mut count = 1;
            while chars.peek() == Some(&'\\') {
                chars.next();
                count += 1;
            }
            if chars.peek() == Some(&'"') {
                // Pairs become one backslash; an odd one escapes the quote.
                current.extend(std::iter::repeat_n('\\', count / 2));
                if count % 2 == 1 {
                    chars.next();
                    current.push('"');
                }
                // Even: the quote is a delimiter, handled on the next turn.
            } else {
                // Not before a quote: backslashes are literal.
                current.extend(std::iter::repeat_n('\\', count));
            }
            in_arg = true;
            continue;
        }
        if ch == '"' {
            if quoted && chars.peek() == Some(&'"') {
                // `""` inside a quoted run is one literal quote.
                chars.next();
                current.push('"');
            } else {
                quoted = !quoted;
            }
            in_arg = true;
            continue;
        }
        if !quoted && ch.is_whitespace() {
            if in_arg {
                args.push(std::mem::take(&mut current));
                in_arg = false;
            }
            continue;
        }
        current.push(ch);
        in_arg = true;
    }
    if in_arg {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shlex_rules_are_used_off_windows() {
        #[cfg(not(windows))]
        assert_eq!(
            split_command_line("ncat --proxy 127.0.0.1:1080 %h %p").unwrap(),
            vec!["ncat", "--proxy", "127.0.0.1:1080", "%h", "%p"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_quoting_rules() {
        assert_eq!(
            split_windows("ncat.exe %h %p"),
            vec!["ncat.exe", "%h", "%p"]
        );
        assert_eq!(
            split_windows(r#""C:\Program Files\ncat.exe" %h %p"#),
            vec![r"C:\Program Files\ncat.exe", "%h", "%p"]
        );
        // A backslash before a quote escapes it, two keep it.
        assert_eq!(split_windows(r#""a\"b" c"#), vec![r#"a"b"#, "c"]);
        assert_eq!(split_windows(r#"a\\b c"#), vec![r"a\\b", "c"]);
        // Doubled quotes inside a quoted run keep one literal quote.
        assert_eq!(split_windows(r#"a"b""c" d"#), vec![r#"ab"c"#, "d"]);
        // Trailing partial argument.
        assert_eq!(
            split_windows(r#"x "unterminated"#),
            vec!["x", "unterminated"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_path_with_spaces_survives() {
        let argv = split_command_line(r#""C:\Program Files\OpenSSH\ssh.exe" -W %h:%p jump"#)
            .expect("split");
        assert_eq!(argv[0], r"C:\Program Files\OpenSSH\ssh.exe");
        assert_eq!(argv[1], "-W");
        assert_eq!(argv[3], "jump");
    }
}
