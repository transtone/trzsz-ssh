# tssh (Rust)

Rust implementation of tssh, in progress. The crate lives at the repository
root; the Go sources stay under `golang/` as the reference for behaviour and
option names until the port replaces them.

## Status

| Area | State |
|---|---|
| CLI (`ssh`-compatible flags + tssh extensions) | parsed; flags that are not implemented yet are reported instead of ignored |
| `~/.ssh/config` resolution (`Host`, wildcards, `-F`, `-o`, `-p`, `-l`, `-i`, `ProxyJump`, `ProxyCommand`) | done |
| `-v` / `-V` / `--list-hosts` | done |
| SSH transport: connect, known_hosts (`yes` / `accept-new` / `no`), key + agent + password auth, exec and shell, pty, resize | done (verified by `tssh -T git@github.com`) |
| trzsz: pty sessions run through a `TrzszFilter` (the `trzsz` crate), including the **tunnel** (`direct-tcpip`, so transfers work inside zellij / tmux); `--upload-file`, `--download-path`, `--zmodem / --dragfile / --tracelog / --osc52` wired | verified against trzsz 1.2.x on Linux, plain and tunneled |
| host picker when no destination is given — Go `tiny` theme layout: help tips, `? SSH Alias:` search line, `alias (host)` rows with the cursor icon, `SSH Details` panel with the host's own options, `/` search, `?` help, `Esc` quits | English / Chinese by system language (`TSSH_LANG=en\|zh` overrides) |
| port forwarding: `-L`, `-R`, `-D` (SOCKS5), `-W`, `-N`, `-n`, `-g` — verified end to end against a real server | works alongside a shell session |
| agent forwarding, X11 (`-X`/`-Y`), drag key hookup, UDP mode, tools | later |

`tssh <destination>` connects and runs a shell (or the given command), with
agent / key / password authentication. Passphrase and password prompts are
skipped when stdin is not a tty.

Implemented so far: jump hosts and `ProxyCommand`, the trzsz filter (the `trzsz`
crate of the sibling project), the host picker, and port forwarding. What is left
is tracked in `PORT_STATUS.md`, including an item-by-item comparison of the
terminal layer with the Go code.

## Build

```bash
cargo build --release      # target/release/tssh
cargo test                 # unit tests (CLI, destination parsing, config resolution)
```

## Layout

```
Cargo.toml
src/
  args.rs         # clap definition mirroring golang/tssh/args.go
  config.rs       # ~/.ssh/config + -o/-p/-l/-i resolution
  destination.rs  # [user@]host[:port], IPv6 forms
  ssh.rs          # connect, known_hosts, auth, session channel
  session.rs      # pty, raw mode, stdin/stdout pumps, resize
  version.rs      # -v / -V strings
  bin/tssh.rs     # entry point
tests/
  config.rs       # alias / wildcard / override precedence
```

## Dependency choices

| Go | Rust |
|---|---|
| `golang.org/x/crypto/ssh` | [`russh`](https://crates.io/crates/russh) (pure Rust, async) |
| `github.com/trzsz/ssh_config` | `ssh2-config` for the standard keys; `ProxyJump` / `ProxyCommand` are read from its `unsupported_fields` |
| `github.com/trzsz/go-arg` | `clap` |
| `charm.land/bubbletea` | `ratatui` (host picker) |
| `github.com/trzsz/trzsz-go` | the `trzsz` crate of the sibling project |
