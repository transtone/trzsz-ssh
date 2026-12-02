const fs = require('fs');
const p = 'C:/Users/dev/Documents/code/trzsz-ssh/rust/PORT_STATUS.md';
let s = fs.readFileSync(p, 'utf8').split('\n');

const row = s.findIndex((line) => line.startsWith('| 终端控制 |'));
if (row < 0) throw new Error('terminal row not found');
s[row] =
  '| 终端控制 | `term_unix.go` (818)、`term_windows.go` (406)、`console.go` (254)、`ctrl_unix.go` (467)、`ctrl_windows.go` (72)、`stdio.go` (264) | 🟡 见下方「终端层逐项对照」，仍缺前后台 job control、`~` 转义序列、信号语义等 | `src/session.rs`、`src/console.rs` |';

const checklist = [
  '',
  '## 终端层逐项对照（Go → Rust）',
  '',
  '以 Go `tssh/term_windows.go`、`term_unix.go`、`stdio.go`、`console.go` 为准逐项核对。',
  '**终端/平台行为出问题时，先查这张表对应的 Go 函数，再动 Rust。**',
  '',
  '| Go | 作用 | Rust |',
  '|---|---|---|',
  '| `setupVirtualTerminal` (win) | VT 输入/**输出**位、`DISABLE_NEWLINE_AUTO_RETURN`、UTF-8 代码页，退出还原 | ✅ `src/console.rs` `ConsoleSetup`（VT 输入位按模式切换，见注释） |',
  '| `makeStdinRaw` / `resetStdin` | raw mode + 还原 | ✅ crossterm + `RawGuard` |',
  '| `getTerminalSize` | 终端尺寸 | ✅ `terminal_size` |',
  '| `onTerminalResize` | win: `WINDOW_BUFFER_SIZE_EVENT`；unix: SIGWINCH | 🟡 200ms 轮询（能用，非事件驱动） |',
  '| `getKeyboardInput` / `getStderrOutput` | win: 重新打开 `CONIN$`/`CONOUT$`（管道场景下也要能读键） | ⬜ |',
  '| `sttyMakeRaw` / `sttyReset` / `sttySize` | 老 Windows 无 VT 时退回 `stty` | ⬜ |',
  '| `injectConsoleSpace` / `makeSpaceKeyEvent` | 唤醒卡在 `ReadConsoleInput` 的读线程 | ⬜ |',
  '| `sttyExecutable` + `>>`/`++` 图标降级 | 老控制台降级 | ⬜ |',
  '| `splitCommandLine` (win) | Windows 命令行拆分的转义规则 | 🟡 用空格拼接，未按 win32 规则转义 |',
  '| `isSshTmuxEnv` | 判断处于 ssh/tmux 以调整行为 | ⬜ |',
  '| `forwardInput` / `forwardOutput` / `wrapStdIO` | 交互转发 + `~.` 断开、`~^Z` 挂起、`~?` 帮助 | ⬜ |',
  '| `terminalController` (unix 467 行) | 前后台 job control、SIGCONT、raw 恢复 | ⬜ |',
  '| `suspendProcess` | Ctrl-Z 挂起 | ⬜ |',
  '| `console.go` `runConsole` | `~` 转义菜单（发送转义字符/挂起/终止/分离） | ⬜ |',
  '| `ctrl_*.go` | 信号转发与中断语义 | 🟡 仅 Ctrl-C 停止传输 |',
  '',
];

// Insert the checklist right after the coverage section (before "## 建议顺序").
const at = s.findIndex((line) => line.startsWith('## 建议顺序'));
if (at < 0) throw new Error('ordering section not found');
s = [...s.slice(0, at), ...checklist, ...s.slice(at)];
fs.writeFileSync(p, s.join('\n'));
console.log('checklist added');
