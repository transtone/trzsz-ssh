# tssh 移植进度（Go → Rust）

基线：Go 侧 **64 个非测试文件 / 21,875 行**（`golang/tssh/` + `golang/internal/` + `golang/cmd/`）。
下表按功能域列出 Go 文件与 Rust 现状，用来回答"还剩多少"。

仓库现在是纯 Rust 分支：crate 在根目录，Go 源码作为参考保留在本地 `golang/`（已被 git 忽略）。

图例：✅ 已实现　🟡 部分实现　⬜ 未开始

| 功能域 | Go 文件（行数） | 现状 | Rust 落点 |
|---|---|---|---|
| CLI 参数 | `args.go` (185) | 🟡 全部参数可解析；未实现的参数会明确报错 | `src/args.rs` |
| 版本 | `version.go` (100) | ✅ | `src/version.rs` |
| ssh_config | `config.go` (982)、`effective_config.go` (155) | 🟡 `Host`/通配/`HostName`/`User`/`Port`/`IdentityFile`/`ProxyJump`/`ProxyCommand`、`-F/-o/-p/-l/-i` 优先级；**缺 `Include`、`Match`、`CanonicalizeHostname`、`HostKeyAlias` 等** | `src/config.rs` |
| tssh 自有配置 | `config.go`、`tokens.go` (274)、`env.go` (170) | ⬜ `~/.tssh.conf`（别名、分组、主题、ExOption：`DefaultUploadPath`/`EnableZmodem`/`EnableDragFile`/`EnableOSC52`…）、密钥加密（`--enc-secret`） | — |
| 连接 / 登录 | `ssh.go` (501)、`login.go` (980)、`main.go` (617)、`comm.go` (712) | 🟡 TCP 连接、exec / shell、pty、resize、退出码、**`ProxyJump` 链与 `ProxyCommand`**；**缺 `--reconnect`、`-f` 后台、`-N`/`-n`、`-s` 子系统** | `src/ssh.rs`、`src/session.rs`、`src/proxy.rs` |
| 认证 | `auth_method.go` (529)、`keys.go` (586)、`agent*.go` (252)、`krb5*.go` (394)、`otp.go` (76)、`algos.go` (176) | 🟡 `-i` / `~/.ssh/id_*`（含 `%d/%h/%p/%r/%u` 与多条目）/ agent（Unix 走 `SSH_AUTH_SOCK`，Windows 走 `\\.\pipe\openssh-ssh-agent`）/ 密码；只在 key 真被加密时才问 passphrase，只在服务器还提供 password 时才问密码；**缺 keyboard-interactive（2FA）、OTP、证书认证、Kerberos（GSSAPI）、Windows Pageant、passphrase 缓存、`-A/-a` agent 转发** | `src/ssh.rs` |
| 主机密钥 | `known_hosts.go` (426) | 🟡 校验 + `accept-new` 记录 + 变更拒绝；**缺 `--remove-host-key`、`UpdateHostKeys`、hashed known_hosts、`HostKeyAlias`** | `src/ssh.rs` |
| 终端控制 | `term_unix.go` (818)、`term_windows.go` (406)、`console.go` (254)、`ctrl_unix.go` (467)、`ctrl_windows.go` (72)、`stdio.go` (264) | 🟡 见下方「终端层逐项对照」，仍缺前后台 job control、`~` 转义序列、信号语义等 | `src/session.rs`、`src/console.rs` |
| 主机选择 TUI | `prompt.go` (703)、`internal/table` (838)、`theme.go` (309)、`lang.go` (123) | 🟡 内联列表，按 Go `tiny` 主题对齐：顶部提示行、`? SSH Alias:` 搜索行、`alias (host)` 行（光标图标 🧨 / ✔）、`SSH Details` 详情面板、`/` 搜索、`?` 帮助、每页 10 行；i18n（按系统语言自动判断：`TSSH_LANG` → `LC_ALL/LC_MESSAGES/LANG` → Windows 区域/UI 语言；可用 `TSSH_LANG=en|zh` 覆盖）。**缺历史记录、分组、`table` 主题、`PromptThemeColors` 等配置项（依赖 `~/.tssh.conf` 解析）、多选与开新窗口** | `src/picker.rs`、`src/i18n.rs` |
| 终端复用集成 | `tmgr.go` (84)、`tmgr_tmux.go` (214)、`tmgr_iterm2.go` (171)、`tmgr_wt.go` (180)、`tmuxcc.go` (251)、`notif.go` (520) | ⬜ tmux/iTerm2/Windows Terminal 标题与标签、`tmux -CC`、桌面通知 | — |
| 端口转发 | `forward.go` (488)、`forward_tcp.go` (383)、`forward_udp.go` (583)、`forward_x11.go` (296)、`xauth.go` (192) | 🟡 `-L`/`-R`/`-D`(SOCKS5)/`-W`、`-N`、`-n`、`-g` 已实现并在真实服务器上端到端验证；**缺 `-X/-Y` X11 与 xauth、UDP 转发** | `src/forward.rs` |
| UDP 加速 | `udp.go` (683)、`mux_proxy.go` (1126)、`mux_proto.go` (389)、`mux_master.go` (323)、`mux_ctrl.go` (157)、`attach.go` (441)、`waypipe.go` (248)、`dns.go` (709) | ⬜ tsshd/QUIC/KCP/smux、`--udp/--kcp/--quic/--attach/--tsshd-*`、自定义 DNS | — |
| trzsz 集成 | `trzsz.go` (190)、`tools_upload.go` (112) | 🟡 `TrzszFilter` 接入 pty 会话（`src/bridge.rs` 桥接）、**隧道已接通**（`direct-tcpip` → 服务器 `127.0.0.1:<port>`，zellij / tmux 里也能传）、`--upload-file`/`--download-path`/`--zmodem`/`--dragfile`/`--tracelog`/`--osc52` 已通；传输后不卡死（trzsz 1.2.7），过滤器异常退出时降级为直通；**缺 `--relay/--client`（跨机中转）、拖拽按键钩子的显式接线** | `src/session.rs`、`src/bridge.rs` |
| 工具命令 | `tools.go` (560)、`tools_install.go` (671)、`tools_new_host.go` (230)、`tools_enc_secret.go` (57)、`tools_list_hosts.go` (54) | 🟡 只有基础 `--list-hosts` | `src/bin/tssh.rs` |
| 自动化 | `expect.go` (624) | ⬜ `--expect` 交互脚本 | — |
| 平台工具 | `util_unix.go` (107)、`util_windows.go` (159)、`util_darwin.go` (160)、`internal/ssh/bcrypt_pbkdf.go` (94) | 🟡 `expand_home`、`current_user`；其余未开始 | `src/config.rs` |

## 粗略覆盖率

| 口径 | 数值 |
|---|---|
| 按代码行（已完成或等价实现的部分） | **≈ 8%** |
| 按用户可见功能 | **≈ 10–15%**（能连、能执行命令/开 shell，但选主机、转发、UDP、trzsz、工具都没有） |


## 终端层逐项对照（Go → Rust）

以 Go `tssh/term_windows.go`、`term_unix.go`、`stdio.go`、`console.go` 为准逐项核对。
**终端/平台行为出问题时，先查这张表对应的 Go 函数，再动 Rust。**

| Go | 作用 | Rust |
|---|---|---|
| `setupVirtualTerminal` (win) | VT 输入/**输出**位、`DISABLE_NEWLINE_AUTO_RETURN`、UTF-8 代码页，退出还原 | ✅ `src/console.rs` `ConsoleSetup`（VT 输入位按模式切换，见注释） |
| `makeStdinRaw` / `resetStdin` | raw mode + 还原 | ✅ crossterm + `RawGuard` |
| `getTerminalSize` | 终端尺寸 | ✅ `terminal_size` |
| `onTerminalResize` | win: `WINDOW_BUFFER_SIZE_EVENT`；unix: SIGWINCH | 🟡 unix 用 SIGWINCH（tokio signal）；win 仍 200ms 轮询（控制台事件要独占输入句柄） |
| `getKeyboardInput` / `getStderrOutput` | win: 重新打开 `CONIN$`/`CONOUT$`（管道场景下也要能读键） | ⬜ |
| `sttyMakeRaw` / `sttyReset` / `sttySize` | 老 Windows 无 VT 时退回 `stty` | ⬜ |
| `injectConsoleSpace` / `makeSpaceKeyEvent` | 唤醒卡在 `ReadConsoleInput` 的读线程 | ⬜ |
| `sttyExecutable` + `>>`/`++` 图标降级 | 老控制台降级 | ⬜ |
| `splitCommandLine` (win) | Windows 命令行拆分的转义规则 | ✅ `src/winargs.rs`（MSVCRT 规则；ProxyCommand 已改用它） |
| `isSshTmuxEnv` | 判断处于 ssh/tmux 以调整行为 | ⬜ |
| `forwardInput` + `console.go` `runConsole` | Enter 后按转义字符开控制台：`~` 原样发送、`.` 断开、`q` 返回；`-o EscapeChar=` / `-o ConsoleEscapeTime=` | ✅ `src/escape.rs`（`~^Z` 挂起未做） |
| `terminalController` (unix 467 行) | 前后台 job control、SIGCONT、raw 恢复 | ⬜ |
| `suspendProcess` | Ctrl-Z 挂起 | ⬜ |
| `ctrl_*.go` | 信号转发与中断语义 | 🟡 仅 Ctrl-C 停止传输 |

## 建议顺序

1. ✅ ProxyJump 跳板链 / ProxyCommand
2. ✅ trzsz 集成（filter 接入、`--upload-file`/`--download-path`）
3. **主机选择 TUI** —— 🟡 按 Go tiny 主题对齐完成（提示行 / 搜索行 / 光标图标 / 详情面板 / `/` 搜索 / `?` 帮助 / i18n）；缺历史、分组、table 主题、配置项。
4. ✅ 端口转发（`-L/-R/-D/-W`，实测通过；X11 未做）。
5. `~/.tssh.conf` 与 ExOption、`--expect`、tools。
6. UDP 加速（工作量最大，占 Go 侧 ~4,100 行）。



