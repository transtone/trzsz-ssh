# tssh 移植进度（Go → Rust）

> **当前状态（2026-12）：阶段性收尾。** 剩余项已冻结为“下一阶段”，见文末「下一阶段」表格（N1–N12）；其中 UDP 本体依赖 `tsshd/RUST_PORT_PLAN.md`。不再继续开发，本文档用于后续接手。

基线（2026-12 按 `golang/` 实测，去掉空行）：**64 个非测试文件 / 19,104 行**。
分布：`tssh/` 18,046、`internal/` 1,019、`cmd/` 39。

Rust 侧（仓库根，`src/` 含模块与单元测试）：**32 个文件 / 13,823 行**（含中英文案、注释与单元测试）。

仓库现在是纯 Rust 分支：crate 在根目录，Go 源码作为参考保留在本地 `golang/`（已被 git 忽略）。

图例：✅ 已实现　🟡 部分实现　⬜ 未开始

## 总览

| 口径 | 数值 |
|---|---|
| ✅ 已对齐 / 可用 | 约 **9,000 行**（47%）：CLI、ssh_config 主流程、连接与 pty、trzsz 集成、端口转发 TCP、主机列表 |
| 🟡 部分实现 | 约 **10,900 行**（57%）：终端细节、认证方式、known_hosts、登录编排、选择列表的历史/分组 |
| ⬜ 完全未动 | 约 **8,200 行**（43%）：UDP/attach/mux、tools、expect、tmux/iTerm2/WT 集成、X11、Kerberos/OTP |

> 🟡 与 ✅ 有重叠：下表按功能域给出，行数只是体量参考，不等于完成度。

## 按功能域

| 功能域 | Go 文件（行数） | 现状 | Rust 落点 |
|---|---|---|---|
| CLI 参数 | `args.go` (166)、`cmd/tssh/main.go` (39) | ✅ ssh 兼容参数 + tssh 扩展都能解析；未实现的参数明确报错 | `src/args.rs`、`src/bin/tssh.rs` |
| 版本 | `version.go` (83) | ✅ | `src/version.rs` |
| ssh_config | `config.go` (857)、`effective_config.go` (132) | 🟡 `Host`/通配/`HostName`/`User`/`Port`/`IdentityFile`/`ProxyJump`/`ProxyCommand`、`-F/-o/-p/-l/-i`；**`Include`**（按 OpenSSH 语义原地拼接：`~`、相对 `~/.ssh`、通配、嵌套深度上限，`#!!` 扩展行一并生效）；详情面板展示该主机实际声明的选项。**缺 `Match`、`CanonicalizeHostname`、证书文件**（`UseOpenSSHConfig` 打开时 `ssh -G` 已覆盖前三项） | `src/config.rs` |
| `~/.tssh.conf` | `config.go` 的一部分、`tokens.go` (256)、`env.go` (148) | 🟡 已解析并接线：`Language`、`ConfigPath`、`PromptPageSize`、`PromptCursorIcon`、`PromptSelectedIcon`、`PromptDetailItems`、`PromptThemeColors`、`DefaultUploadPath`、`DefaultDownloadPath`、`AllowedAutoUploadDirs`、`DragFileUploadCommand`、`ProgressColorPair`、`ZmodemAutoRename`、`SetTerminalTitle`（`yes`/`true` 设目的地、`rtt` 设往返毫秒）、`FuzzyHostSelection`（目的地不像主机但能模糊命中时带着关键词打开选择器）、`PromptDefaultMode=search`、`PromptSearchPointer=pipe`。**`UseOpenSSHConfig`**（跑 `ssh -G -F <config> [-l user] [-p port] <dest>`，用 OpenSSH 自己的解析结果覆盖我方解析：`HostName`/`User`/`Port`/`IdentityFile`/`ProxyJump`/`ProxyCommand`/`ForwardAgent`/`ServerAlive*`/X11 项，`-o` 与专用参数仍优先）。**`CustomDnsServer`** 已接线（`--dns` 优先；解析走 `src/dnsq.rs`） | `src/userconf.rs` |
| `~/.ssh/password`（`ExConfigPath`） | `config.go` 的 `getExConfig` / `getSecretConfig` 部分 | 🟡 作为 ssh_config 格式的第二个文件加载，取值优先于主配置：`HostName`/`User`/`Port`/`IdentityFile`/`ProxyJump`/`ProxyCommand`/`ForwardAgent`，以及 `Password`、`PasswordCommand`（命令输出当密码）。**缺 `enc*` 加密密文解码、`--enc-secret` 工具** | `src/config.rs` |
| 连接 / 登录 | `ssh.go` (408)、`login.go` (853)、`comm.go` (612)、`main.go` (531)、`env.go` (148) | 🟡 TCP、exec/shell/**`-s` 子系统**、pty、resize（unix SIGWINCH / win 轮询）、**`ServerAliveInterval`/`ServerAliveCountMax` 心跳**（`-o` 优先于配置、`ServerAliveAlways`、超时以 205 退出）、退出码、`ProxyJump` 链、`ProxyCommand`、`~` 转义控制台、请求被拒即退出。**`RemoteCommand`**（`none` 关闭；与命令行命令同时给出报错，同 Go `parseRemoteCommand`；printf 式 token 展开）。**`RequestTTY`**（`auto`/`no`/`force`/`yes`，`-t`+`-T` 报错）。**`SendEnv`/`SetEnv`**（`SendEnv` 是 glob 规则、`-NAME` 排除、先匹配先得；`SetEnv` 按第一个 `=` 拆；`TERM` 取自 `SetEnv` 否则环境否则 `xterm-256color`，pty 请求用它）。**缺 `-f` 后台以外的 UDP 编排** | `src/ssh.rs`、`src/session.rs`、`src/proxy.rs`、`src/escape.rs` |
| 认证 | `auth_method.go` (470)、`keys.go` (514)、`agent*.go` (211)、`algos.go` (146)、`otp.go` (66)、`krb5.go` (115)、`internal/krb5` (224) | 🟡 `-i`/`~/.ssh/id_*`（多条目 + `%d/%h/%p/%r/%u/%n/%k`）、agent（Unix socket / Windows 命名管道）、**keyboard-interactive（2FA/OTP 提示）**、密码、**`-A`/`ForwardAgent` agent 转发**；**`-c`/`Ciphers`、`KexAlgorithms`**（`+`/`^`/`-`/`=` + 通配删除，在 russh 默认列表上应用，未知算法直接报错）；**证书认证**（`CertificateFile` + OpenSSH 隐含的 `<key>-cert.pub`，先试私钥再试证书，证书与私钥不匹配就跳过）；**密钥口令**（先试 `Passphrase`/`encPassphrase`/`PassphraseCommand`，不行才提示）；token 已齐（`src/tokens.rs`：`%d %h %p %r %u %n %k %j %l %L %C %{name}`）。**缺 Kerberos(GSSAPI)、Pageant** | `src/ssh.rs` |
| 主机密钥 | `known_hosts.go` (371) | 🟡 校验 + accept-new 记录 + 变更拒绝（提示会指出是哪个文件和行号）；**校验与记录都按 `UserKnownHostsFile` > `GlobalKnownHostsFile` > 默认路径**（`none` 关闭，多个文件任一处变更即拒绝）；`StrictHostKeyChecking` 现在 **`-o` 优先，其次配置文件**；**`--remove-host-key`**（明文/通配/`@marker`/`|1|` 哈希条目，另存 `.old`、权限保持）。**缺 `UpdateHostKeys`**（Go 也没做） | `src/ssh.rs`、`src/knownhosts.rs` |
| 终端控制 | `term_unix.go` (671)、`term_windows.go` (339)、`stdio.go` (237)、`console.go` (227)、`ctrl_unix.go` (415)、`ctrl_windows.go` (56) | 🟡 见下方「终端层逐项对照」 | `src/session.rs`、`src/console.rs`、`src/escape.rs` |
| 主机选择 TUI | `prompt.go` (644)、`internal/table` (713)、`theme.go` (288)、`lang.go` (105) | 🟡 `PromptThemeLayout` 三种都做了：`tiny`（默认，`alias (host)` + `🧨`/`✔`）、`simple`（alias/host/组标签分列 + 空行）、`table`（`│ Alias │ Host Name │ Group Labels │` 表头 + 每行边框，选中行用 `selected_*` 配色）；详情面板、`/` 搜索、`?` 帮助、i18n、`PromptPageSize`/图标/颜色/`PromptDefaultMode`/`PromptSearchPointer` 都在。**多选（空格/`x`/`Ctrl+A` 等）依赖 tmux/iTerm2/WT 的多窗口，`termMgr == nil` 时 Go 自己也是关掉的**，所以没做；Go 没有“历史记录”，旧文档这句是错的 | `src/picker.rs`、`src/i18n.rs` |
| 端口转发 | `forward.go` (417)、`forward_tcp.go` (339) | ✅ `-L`/`-R`/`-D`(SOCKS5)/`-W`、`-N`、`-n`、`-g`，真实服务器端到端验证 | `src/forward.rs` |
| X11 转发 | `forward_x11.go` (257)、`xauth.go` (167) | ✅ `-X`/`-Y`/`ForwardX11`/`ForwardX11Trusted`/`ForwardX11Timeout`/`XAuthLocation`：`xauth generate\|list` 取真实 cookie、发给服务器的是假 cookie、首个 X11 通道上原地改写并转发到本地 X 服务器；无 xauth 时按 Go 规则降级为假 cookie（trusted 或 Windows/macOS） | `src/x11.rs` |
| UDP 加速 / 断线重连 | `udp.go` (600)、`forward_udp.go` (508)、`mux_proxy.go` (1043)、`mux_proto.go` (332)、`mux_master.go` (288)、`mux_ctrl.go` (142)、`attach.go` (369)、`waypipe.go` (208)、`dns.go` (632) | ⬜ **协议本体不在这仓库里**：`udp.go` 只是胶水（起远端 `tsshd` → 解析它的 `ServerInfo` JSON → 交给外部模块 `github.com/trzsz/tsshd` 的 `NewSshUdpClient`，KCP/QUIC/smux/重连都在那个模块）。**移植计划已写好**：`C:\Users\dev\Documents\code\tsshd\RUST_PORT_PLAN.md`（只做客户端半边、先用 TCP 后端、KCP 与输出重绘风险最高，约 55–75 人日）。**已做的相邻部分**：`--dns`/`CustomDnsServer`（`src/dnsq.rs`）、`-O check/exit/stop`（`src/mux.rs`） | `src/dnsq.rs`、`src/mux.rs` |
| trzsz 集成 | `trzsz.go` (165)、`tools_upload.go` (96) | ✅ pty 会话经 `TrzszFilter`（含隧道，zellij/tmux 可用）、`--upload-file`/`--download-path`/`--zmodem`/`--osc52`；**中继模式**：`--relay`，或 `!args.client && is_no_gui()`（`DISPLAY` 空且是 docker / sshd 子孙 / ssh 里的 tmux）时改用 `TrzszRelay`，与 Go `trzsz.go` 的判定一致；`~/.tssh.conf` 的上传/下载/进度条选项已接线 | `src/session.rs`、`src/bridge.rs`、`src/envcheck.rs` |
| 终端复用集成 | `tmgr.go` (71)、`tmgr_tmux.go` (195)、`tmgr_iterm2.go` (154)、`tmgr_wt.go` (161)、`tmuxcc.go` (210)、`notif.go` (465) | 🟡 `src/tmgr.rs`：tmux 多选已通（`TMUX` 环境 + `tmux` 可执行才启用；`tmgr::available()` 决定选择器能否标记）；`Space`/`x` 标记、`o` 反选、`Ctrl+Space` 全选；确认后 `Default` 打开——≤36 个用近方形 pane 网格（`splitw -l/-p` 按 tmux 3.1 分版本、回写 `#{pane_id}`、逐格 `selectp`），否则/显式指定用窗口（`renamew` + `neww -n`），命令行按 sh 规则重新引用并把关键字换成别名。**缺** iTerm2（macOS Python API）、Windows Terminal、`tmux -CC`、`notif.go`（连接丢失倒计时，依赖 UDP 模块）；标题/`SetTerminalTitle` 早已有 | `src/tmgr.rs`、`src/picker.rs` |
| 工具命令 | `tools.go` (496)、`tools_install.go` (600)、`tools_new_host.go` (200)、`tools_enc_secret.go` (47)、`tools_list_hosts.go` (43) | 🟡 **`--list-hosts` 输出 JSON**（与 Go `execListHosts` 同字段名与顺序：`Alias`/`Host`/`Port`（字符串）/`User`/`IdentityFile`/`ProxyCommand`/`ProxyJump`/`RemoteCommand`/`GroupLabels`；Go 每个主机还带一整个 `Args` 对象，那部分故意不输出）、**`--enc-secret`**（AES-256-GCM，密钥与 Go 相同、互相可解）、`enc<Key>`/`<Key>Command`/`<Key>` 三级密钥查找。**`--install-trzsz`/`--install-tsshd`**（探测远端 `uname`、取最新版本或 `--trzsz-version`、下载或 `--trzsz-bin-path` 本地包、解包、tar 流式上传到 `--install-path`、验证 `-v`、幂等；**下载/上传都带 Go 风格的 `[Trzsz] download percentage N%` 进度行**，青色原地重绘、1 秒节流、隐藏/恢复光标，异常退出也不留隐藏光标）；**`--new-host`**（逐步提示 + 追加 Host 块，密码写成 `#!! encPassword`）；（**有意不移植** Go 那几个 bubbletea input 框：它有实时校验、光标内联编辑、掩码；我们是“帮助行 + `[默认值]` + 回车接受 + y/n + 隐藏回显”，功能等价，少了行内编辑的花活） | `src/bin/tssh.rs`、`src/secret.rs`、`src/config.rs`、`src/install.rs`、`src/newhost.rs` |
| 自动化 | `expect.go` (572) | 🟡 `ExpectCount`/`ExpectTimeout`、`ExpectPattern*`（glob，对转义后的输出）、`ExpectRegex*`（正则，对原始字节）、`ExpectSendPass*`/`ExpectSendText*`（`\r\n\t\\`、`\|` 分段）、**`ExpectSendTotp*`/`ExpectSendOtp*`**（RFC 6238 六位码；命令的 stdout，`%q` 换成匹配到的输出）、**`ExpectSendEncTotp*`/`ExpectSendEncOtp*`**、**`ExpectCaseSendPass*`/`ExpectCaseSendText*`**（每步可重复，`pattern send`，对转义输出流实时匹配、发完清缓冲）、`ExpectSleepMS`、`ExpectPassSleep`（each/enter）；发送优先级同 Go：Pass → Text → EncTotp → EncOtp → Totp → Otp。**捕获组已对齐**（`ExpectRegex*` 的 `%{1}`/`%{name}` 可供后续 `ExpectSendText*`/`ExpectCaseSendText*` 与 `ExpectRegex*` 自身使用；编号跨步骤累加、命名可被覆盖，同 Go 的 `saveCaptures`） | `src/expect.rs` |
| 平台工具 | `util_unix.go` (87)、`util_windows.go` (129)、`util_darwin.go` (132)、`internal/ssh/bcrypt_pbkdf.go` (82) | 🟡 `expand_home`、`current_user`、`src/envcheck.rs` 的 `is_docker`/`is_remote_ssh`/`is_ssh_tmux`/`is_no_gui`（Linux 读 `/proc/<pid>/stat` 逐级找 sshd/tsshd，最多 1000 层）。**缺** `isNoGUI` 的 darwin 分支（`ioreg` 查 GUI 能力）、`TcpKeepAlive` 落到 socket（要 socket2） | `src/config.rs`、`src/envcheck.rs` |

## 终端层逐项对照（Go → Rust）

以 `golang/tssh/term_windows.go`、`term_unix.go`、`stdio.go`、`console.go` 为准逐项核对（下表文件名省略 `golang/tssh/` 前缀）。
**终端/平台行为出问题时，先查这张表对应的 Go 函数，再动 Rust。**

| Go | 作用 | Rust |
|---|---|---|
| `setupVirtualTerminal` (win) | VT 输入/**输出**位、`DISABLE_NEWLINE_AUTO_RETURN`、UTF-8 代码页，退出还原 | ✅ `src/console.rs` `ConsoleSetup`（VT 输入位按模式切换，见注释） |
| `makeStdinRaw` / `resetStdin` | raw mode + 还原 | ✅ crossterm + `RawGuard` |
| `getTerminalSize` | 终端尺寸 | ✅ `terminal_size` |
| `onTerminalResize` | win: `WINDOW_BUFFER_SIZE_EVENT`；unix: SIGWINCH | 🟡 unix 用 SIGWINCH；win 仍 200ms 轮询 |
| `forwardInput` + `console.go` `runConsole` | Enter 后按转义字符开控制台：`~` 原样发送、`.` 断开、`q` 返回；`-o EscapeChar=` / `-o ConsoleEscapeTime=` | ✅ `src/escape.rs`（`Ctrl+Z` 菜单项 → `termctl::suspend`） |
| `splitCommandLine` (win) | Windows 命令行拆分的转义规则 | ✅ `src/winargs.rs`（MSVCRT 规则；ProxyCommand 已用） |
| `getKeyboardInput` / `getStderrOutput` | 管道场景下也要能读键、把提示写到真终端：unix `/dev/tty`，win `CONIN$`/`CONOUT$` | ✅ `src/prompt.rs`（回显用 termios `ECHO*` / Win32 `ENABLE_ECHO_INPUT` 临时关掉，出错也会还原；密码、passphrase、keyboard-interactive、`--enc-secret`、`--new-host` 都走它） |
| `sttyMakeRaw` / `sttyReset` / `sttySize` | 老 Windows 无 VT 时退回 `stty` | ⬜ |
| `injectConsoleSpace` / `makeSpaceKeyEvent` | 唤醒卡在 `ReadConsoleInput` 的读线程 | ⬜ |
| `sttyExecutable` + `>>`/`++` 图标降级 | 老控制台降级 | ⬜ |
| `isSshTmuxEnv` | 判断处于 ssh/tmux 以调整行为 | ✅ `src/envcheck.rs::is_ssh_tmux`（`tmux display-message -p '#{client_pid}'` 再沿着 `/proc` 找 sshd） |
| `forwardOutput` / `wrapStdIO` | stdout/stderr 分流与转发 | ✅ `src/session.rs`：服务端 stdout 经 trzsz 滤器到我们的 stdout，`ExtendedData`（stderr）直写我们的 stderr，所以 `tssh -T host cmd 2>/dev/null` 与 ssh 一致 |
| `terminalController` (unix 467 行) | 前后台 job control、SIGCONT、raw 恢复 | 🟡 `src/termctl.rs`：`is_foreground()`（`tcgetpgrp` vs `getpgrp`）+ 挂起前交还终端、恢复后重新 raw；**缺** Go 那个 100ms 后台监视循环与 `onForeground` 重绘回调 |
| `suspendProcess` | Ctrl-Z 挂起 | ✅ `src/termctl.rs`（`SIGSTOP`，Windows 同 Go 一样是空实现） |
| `ctrl_*.go` | 信号转发与中断语义 | 🟡 仅 Ctrl-C 停止传输；`SIGTERM`/`SIGHUP` 走 Go `handleExitSignals`（先还 raw 再以 206 退出）；**缺** ControlMaster 的 `NewSession`/转发那半（`-O check/exit/stop` 已通，见下） |

## 终端流纪律（2026-12，zellij 破损问题之后补的硬规矩）

进程的 stdout 就是远端终端 —— 在 zellij / tmux 里那是别人正在渲染的 pane。因此：

1. **诊断一律写文件**（`%TEMP%\tssh-trzsz.log`，`TRZSZ_DEBUG=1` 打开；trzsz 侧的调试在 `%TEMP%\trzsz-debug.log`）。`eprintln!` 只在会话建立前/结束后可以出现。
2. **不取消传输**：隧道连不上就按 Go `handleTrzsz` 的语义继续走终端流，不打印教程式告警。
3. **不为复用而重发**：服务器字节恰好转发一次（Go `detectTrzsz` 就地截断，没有回看缓冲）。
4. **阻塞式交互（文件/目录选择器）在握手之前**（Go `downloadFiles` / `uploadFiles` 顺序）。

回归：`tests/e2e/zellij_trzsz.py`（ConPTY + zellij + pyte，断言无重复 banner、无诊断泄漏、状态栏在位、双向传输完成）；trzsz 侧对应 `filter::tests::a_trigger_never_re_echoes_history`。

## 建议顺序

1. ✅ ProxyJump 跳板链 / ProxyCommand
2. ✅ trzsz 集成（filter + 隧道 + relay 模式、`--upload-file`/`--download-path`）
3. ✅ 主机选择列表（Go `tiny` 主题、i18n、`~/.tssh.conf` 外观）
4. ✅ 端口转发 TCP（`-L/-R/-D/-W`）
5. ✅ `~/.tssh.conf`（`CustomDnsServer` 也接了，DNS 走自实现的 `src/dnsq.rs`）
6. ✅ `--expect`（匹配、发送、TOTP/OTP、CaseSend、捕获组都已对齐）
7. ✅ tools 子命令（`--list-hosts`（JSON）/`--enc-secret`/`--install-*`（含进度条）/`--new-host`；bubbletea 输入框有意不移植）
8. ✅ X11（424 行）
9. 🟡 终端复用与通知（tmux 多选/多 pane 已通；缺 iTerm2、Windows Terminal、`tmux -CC`、桌面通知）
10. ⬜ Kerberos / OTP / 证书 / agent 转发（约 1,100 行）
11. ⬜ UDP 加速、attach、mux（约 4,100 行）：DNS 已自实现、mux 的 `-O` 已通；`--udp` 本体依赖 tsshd 的 Rust 移植，计划见 `tsshd/RUST_PORT_PLAN.md`（暂不开发）

## 仍未实现的参数（`src/args.rs` 的 `unimplemented_flags`，带了就报错退出）

- `-M`、`--udp/--kcp/--quic/--attach`、`--tsshd-path`、`--tsshd-port`。
其余参数都已接线：`-f`（重新执行自身并带 `TRZSZ-SSH-BACKGROUND=TRUE`，等于 `-n`）、`--reconnect`（监督进程：去掉 `--reconnect` 重跑自己，退出后按回车重连、Ctrl+C 退出）、`-c`（cipher/kex 规格）、`-g`、`-J`、`-S`/`-O`（`check`/`exit`/`stop` 走 mux 协议，见 `src/mux.rs`）、`--relay`/`--client`、`--zmodem`、`--tracelog`、`--remove-host-key`、`--new-host`（曾经被误拦，已放行）。

## ControlMaster（`mux_proto.go` 332、`mux_ctrl.go` 142、`ctrl_unix.go` 466）

🟡 `src/mux.rs` 只做了“跟已存在的 master 说话”那半：`PROTOCOL.mux` 的 4 字节长度前缀封包（256KB 上限）、`MSG_HELLO` 版本交换（version 4）、`alive-check`/`terminate`/`stop-listening` 与 `S_ALIVE`/`S_OK`/`S_FAILURE` 回复解析；`-O check|exit|stop` ＋`-S`/`-o ControlPath`（`%C` 等 token 展开 + `~`）已接线，退出码 101 对齐 Go `kExitCodeToolsError`；Windows 上直接报不支持（无 unix socket）。
**缺** `-M`（起 master）、`C_NEW_SESSION`/`C_PROXY`/转发那一堆、`connectViaControl` 的 OpenSSH `NewControlClientConn`，以及 `-O` 其它子命令交给本机 `ssh` 的路径。

## 下一阶段（2026-12 决定：**暂不做**，先记录）

以下都是“能做但当前不做”的项。每项写清：现状、为什么现在不做、开工前提、粗估工作量。
**判定标准**：没有可验证的环境、或者收益低于维护成本，就先不碰。

| # | 项目 | Go 侧 | 现状 | 为什么现在不做 | 开工前提 | 粗估 |
|---|---|---|---|---|---|---|
| N1 | **UDP 加速 / 断线重连 / attach** | `udp.go`、`forward_udp.go`、`mux_*`、`attach.go`、`waypipe.go` | ⬜ 只做了相邻部分：`--dns`（`src/dnsq.rs`）、`-O check/exit/stop`（`src/mux.rs`） | 协议本体在外部 `trzsz/tsshd` 模块，Rust 侧尚无实现 | 先完成 `tsshd/RUST_PORT_PLAN.md` 的 M0–M8；需要能跑 Go `tsshd` 的服务器 + `tc netem` 弱网环境 | 55–75 人日（TCP 后端 15、KCP 10–15、QUIC 6–8、输出重绘 6–8，其余为会话/转发/rekey） |
| N2 | **`-M` 起 ControlMaster + 走 socket 登录** | `ctrl_unix.go`、`mux_proto.go` | 🟡 `-S`/`-O` 的 `check`/`exit`/`stop` 已通；`-M` 仍拦 | 需要 `C_NEW_SESSION`/`C_PROXY`/转发整套 + OpenSSH `NewControlClientConn`，且必须有真实 master 才能验 | 一台装了 OpenSSH 客户端的机器 + 一台服务器；`-O` 的其它子命令要转交本机 `ssh` 也在此项 | 8–12 人日 |
| N3 | **`Match` / `CanonicalizeHostname` 自实现** | `config.go`（走 Go 的 config fork） | 🟡 打开 `UseOpenSSHConfig` 时由 `ssh -G` 覆盖，未打开时忽略 `Match` | 需要两趟解析（先取 host/user，再据此决定 `Match` 块），影响面在 `resolve()` 主路径上 | 无环境门槛，纯逻辑；可单测 | 3–5 人日 |
| N4 | **DNSSEC 校验（SSHFP 才可信）** | `dns.go` 的 `validateSSHFPDNSSEC` 等 | 🟡 DNS 查询/SSHFP 解析已做，缺 DNSSEC 链验证 | 需要 RSA/ECDSA 验签 + IANA 根信任锚 + NSEC 否定证明；没有它 SSHFP 只能提示、不能自动信任 | 允许拉取 crypto 相关 crate；最好有能出 DNSSEC 的 DNS 环境 | 6–8 人日 |
| N5 | **Kerberos (GSSAPI) 认证** | `krb5.go`、`internal/krb5`（约 340 行） | ⬜ | 需要 GSSAPI 库与 KDC 环境，跨平台差异大 | 一台有 KDC 的测试环境；Rust 侧 GSSAPI 绑定选型（`libgssapi` / 手写 SPNEGO） | 5–7 人日 |
| N6 | **Pageant（Windows  PuTTY agent）** | `agent_windows.go` 的一部分 | 🟡 已支持 Windows 命名管道 agent；Pageant 的窗口消息协议未做 | 只在用 PuTTY 套件的 Windows 上才有意义，验证需要装 Pageant | Windows 机器 + Pageant | 2–3 人日 |
| N7 | **iTerm2 / Windows Terminal 终端管理器（多选开窗口）** | `tmgr_iterm2.go`、`tmgr_wt.go` | 🟡 tmux 已通（`src/tmgr.rs`）；这两个返回 nil | iTerm2 走它的 Python API、WT 走 `wt.exe` 命令行，只能在对应平台验证 | macOS 上装 iTerm2；Windows 11 + Windows Terminal | iTerm2 3–4、WT 2–3 人日 |
| N8 | **`tmux -CC` 控制模式** | `tmuxcc.go` 210 行 | ⬜ | 属于 tsshd 侧能力（Go 版在 tsshd 里），且要在真 tmux 控制模式下验 | 与 N1 一起做才完整 | 3–5 人日 |
| N9 | **老 Windows（无 VT）控制台降级** | `sttyMakeRaw`/`sttyReset`/`sttySize`、`sttyExecutable`、`injectConsoleSpace`/`makeSpaceKeyEvent` | ⬜ | Win10 1809+ 默认有 VT，这条链只为 Windows 7/8 存在；本机无法验证 | 一台 Windows 7/8 或关掉 VT 的虚拟机 | 4–6 人日 |
| N10 | **`terminalController` 的后台监视循环** | `term_unix.go` 的 `run()`、`onForeground` 回调 | 🟡 已有 `is_foreground()`、挂起/恢复时交还与重设 raw | 需要真实 tty 反复 `Ctrl+Z`/`fg`/切前后台才能验证；缺失时最坏情况是切回前台后 raw 状态不对 | 手动在 tmux/终端切前后台验证 | 2–3 人日 |
| N11 | **Windows 终端尺寸用事件而非轮询** | `term_windows.go` 的 `WINDOW_BUFFER_SIZE_EVENT` | 🟡 现在 200ms 轮询 | 轮询能用；改成事件要和会话读线程共享 `CONIN$` 句柄，风险大于收益 | 能稳定复现尺寸变化的 Windows 环境 | 2–3 人日 |
| N12 | **`isNoGUI` 的 darwin 分支** | `util_darwin.go`（`ioreg` 查 GUI 能力） | 🟡 Linux/Windows 已做 | 只能在 macOS 上验 | macOS 机器 | 0.5–1 人日 |

**已在别处立项**：N1 的依赖 `tsshd` 的 Rust 移植 —— 见 `C:\Users\dev\Documents\code\tsshd\RUST_PORT_PLAN.md`（M0–M8，约 55–75 人日，先做客户端半边）。

**明确不做**（不是“以后做”，是刻意不做）：

- `UpdateHostKeys`：Go 版 tssh 自己也没实现，不构成对齐缺口；
- `tools` 里 Go 用 bubbletea 写的输入框（`textInputModel`/`passwordModel`）：功能已由行式提示等价实现，不值得引入 UI 框架；
- tsshd 的 gomobile 绑定、goreleaser/debian 打包、本地 echo 与行编辑（上游写明 Not Planned）。

**恢复开发时的入口**：先看 N3（纯逻辑、无环境门槛），再做 N10/N12（小、但要有对应平台），最后才是 N2 与 N1（环境依赖最重）。
