//! Go `tmgr*.go`: after a multi-select, open each host in its own tmux pane or
//! window. Only tmux is ported — Go's iTerm2 (macOS Python API) and Windows
//! Terminal managers have no equivalent here, and Go returns `nil` for them on
//! the platforms we build for.

use std::path::PathBuf;
use std::process::Command;

/// Go `openTerm*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenType {
    Default,
    Pane,
    Tab,
    Window,
}

/// Is a terminal manager available? Go: inside tmux with the binary present.
pub fn available() -> bool {
    if std::env::var_os("TMUX").is_none_or(|value| value.is_empty()) {
        return false;
    }
    command_exists("tmux")
}

fn command_exists(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let candidate: PathBuf = dir.join(name);
        candidate.is_file()
    })
}

/// Opens `hosts` next to the current pane, each one a fresh `tssh <alias>`.
pub fn open_terminals(hosts: &[String], open_type: OpenType) {
    if hosts.len() < 2 {
        return;
    }
    let argv: Vec<String> = std::env::args().collect();
    let keywords = ""; // Go passes the picker's search keyword; `tssh` sends none.
    if open_type == OpenType::Window || open_type == OpenType::Tab {
        open_windows(hosts, &argv, keywords);
    } else {
        open_panes(hosts, &argv, keywords);
    }
}

/// Go `openWindows`: rename the current window after the first host, then one
/// window per remaining host.
fn open_windows(hosts: &[String], argv: &[String], keywords: &str) {
    let _ = Command::new("tmux").arg("renamew").arg(&hosts[0]).status();
    for host in &hosts[1..] {
        match rewrite_argv(argv, keywords, host) {
            Ok(command) => {
                let _ = Command::new("tmux")
                    .args(["neww", "-n", host])
                    .arg(command)
                    .status();
            }
            Err(err) => {
                eprintln!("tssh: {err}");
                return;
            }
        }
    }
}

/// Go `openPanes`: a near-square grid of splits, then the pane titles are set
/// to the aliases.
fn open_panes(hosts: &[String], argv: &[String], keywords: &str) {
    let matrix = panes_matrix(hosts.len());
    let Ok(output) = Command::new("tmux")
        .args(["display", "-p", "#{pane_id}|#{pane_title}|#{version}"])
        .output()
    else {
        eprintln!("tssh: failed to get the tmux pane id and title");
        return;
    };
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let tokens: Vec<&str> = text.split('|').collect();
    let Some(&current_pane) = tokens.first() else {
        eprintln!("tssh: failed to get the tmux pane id");
        return;
    };
    let version = tokens.get(2).copied().unwrap_or_default();
    let (major, minor) = parse_tmux_version(version);

    let mut panes: Vec<Vec<String>> = matrix
        .iter()
        .map(|row| vec![String::new(); row.len()])
        .collect();
    panes[0][0] = current_pane.to_string();
    let mut next_host = 0;

    // Rows below the first split vertically, then each row horizontally.
    for row in (1..matrix.len()).rev() {
        let host = &hosts[next_host];
        next_host += 1;
        let percentage = 100 / (row + 1);
        panes[row][0] = split_window(
            host,
            "-v",
            &panes[0][0],
            percentage,
            (major, minor),
            argv,
            keywords,
        );
    }
    for row in 0..matrix.len() {
        for column in (1..matrix[row].len()).rev() {
            let Some(host) = hosts.get(next_host).cloned() else {
                continue;
            };
            next_host += 1;
            let percentage = 100 / (column + 1);
            let target = panes[row][0].clone();
            panes[row][column] = split_window(
                &host,
                "-h",
                &target,
                percentage,
                (major, minor),
                argv,
                keywords,
            );
        }
    }

    for row in &panes {
        for pane in row.iter().filter(|pane| !pane.is_empty()) {
            let _ = Command::new("tmux").args(["selectp", "-t", pane]).status();
        }
    }
}

/// Go `splitWindow`: `-l <pct>%` on tmux 3.1+, `-p <pct>` before that.
fn split_window(
    host: &str,
    axes: &str,
    target: &str,
    percentage: usize,
    version: (u32, u32),
    argv: &[String],
    keywords: &str,
) -> String {
    if target.is_empty() {
        return String::new();
    }
    let Ok(command) = rewrite_argv(argv, keywords, host) else {
        return String::new();
    };
    let mut args = vec!["splitw".to_string(), axes.to_string()];
    args.extend(["-t".to_string(), target.to_string()]);
    if version.0 > 3 || (version.0 == 3 && version.1 >= 1) {
        args.extend(["-l".to_string(), format!("{percentage}%")]);
    } else {
        args.extend(["-p".to_string(), percentage.to_string()]);
    }
    args.extend([
        "-P".to_string(),
        "-F".to_string(),
        "#{pane_id}".to_string(),
        command,
    ]);
    let Ok(output) = Command::new("tmux").args(&args).output() else {
        eprintln!("tssh: failed to split the tmux window for {host}");
        return String::new();
    };
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Go `getPanesMatrix` (as row lengths): a near-square grid.
pub fn panes_matrix(count: usize) -> Vec<Vec<usize>> {
    if count == 0 {
        return Vec::new();
    }
    let rows = (count as f64).sqrt().floor() as usize;
    let rows = rows.max(1);
    let mut matrix: Vec<Vec<usize>> = (0..rows).map(|_| Vec::new()).collect();
    for index in 0..count {
        matrix[index % rows].push(index);
    }
    matrix
}

/// Go `appendArgs`: our own command line with the destination replaced by the
/// alias, shell-quoted for tmux (which hands it to a shell).
pub fn rewrite_argv(argv: &[String], keywords: &str, alias: &str) -> Result<String, String> {
    if keywords.is_empty() {
        let mut command: Vec<String> = argv.to_vec();
        command.push(alias.to_string());
        return Ok(quote(&command));
    }
    let mut replaced = false;
    let mut command = Vec::with_capacity(argv.len());
    for arg in argv {
        if arg == keywords {
            if replaced {
                return Err(format!("unable to handle duplicate keywords '{keywords}'"));
            }
            replaced = true;
            command.push(alias.to_string());
            continue;
        }
        command.push(arg.clone());
    }
    if !replaced {
        return Err(format!("unable to handle replace keywords '{keywords}'"));
    }
    Ok(quote(&command))
}

/// `sh` quoting for one command line: single quotes, with `\'` inside.
fn quote(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "-_./:@%+=,".contains(ch))
            {
                return arg.clone();
            }
            format!("'{}'", arg.replace('\'', r"'\''"))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Go `parseTmuxVersion`: `3.3a` -> (3, 3).
fn parse_tmux_version(version: &str) -> (u32, u32) {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    let minor = parts
        .next()
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(0)
        })
        .unwrap_or(0);
    (major, minor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pane_grid_is_near_square() {
        assert_eq!(panes_matrix(0), Vec::<Vec<usize>>::new());
        assert_eq!(panes_matrix(1), vec![vec![0]]);
        // 2 hosts share one row (Go: rows = floor(sqrt(2)) = 1).
        assert_eq!(panes_matrix(2), vec![vec![0, 1]]);
        // 4 hosts: 2 rows of 2.
        assert_eq!(panes_matrix(4), vec![vec![0, 2], vec![1, 3]]);
        // 9 hosts: 3 rows of 3.
        assert_eq!(
            panes_matrix(9),
            vec![vec![0, 3, 6], vec![1, 4, 7], vec![2, 5, 8]]
        );
    }

    #[test]
    fn the_alias_replaces_the_keyword_or_is_appended() {
        let argv = vec!["tssh".to_string(), "rock".to_string()];
        assert_eq!(rewrite_argv(&argv, "rock", "web01").unwrap(), "tssh web01");
        assert_eq!(rewrite_argv(&argv[..1], "", "web01").unwrap(), "tssh web01");
        // Two keywords cannot both be replaced.
        assert!(rewrite_argv(&argv, "rock", "web01").is_ok());
        let twice = vec!["rock".to_string(), "rock".to_string()];
        assert!(rewrite_argv(&twice, "rock", "web01").is_err());
        // A keyword that is not in argv at all is an error, like Go.
        assert!(rewrite_argv(&argv[..1], "rock", "web01").is_err());
    }

    #[test]
    fn arguments_are_shell_quoted() {
        let argv = vec![
            "/usr/bin/tssh".to_string(),
            "-o".to_string(),
            "ProxyCommand=nc %h 1080".to_string(),
            "web01".to_string(),
        ];
        assert_eq!(
            rewrite_argv(&argv, "", "db01").unwrap(),
            "/usr/bin/tssh -o 'ProxyCommand=nc %h 1080' web01 db01"
        );
        // Single quotes inside an argument survive.
        assert_eq!(quote(&["a'b".to_string()]), r"'a'\''b'");
    }

    #[test]
    fn tmux_versions_are_parsed() {
        assert_eq!(parse_tmux_version("3.3a"), (3, 3));
        assert_eq!(parse_tmux_version("3.1"), (3, 1));
        assert_eq!(parse_tmux_version("2.9"), (2, 9));
        assert_eq!(parse_tmux_version(""), (0, 0));
    }
}
