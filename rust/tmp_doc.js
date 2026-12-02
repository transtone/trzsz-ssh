const fs = require('fs');
const p = 'C:/Users/dev/Documents/code/trzsz-ssh/rust/PORT_STATUS.md';
let s = fs.readFileSync(p, 'utf8');

const updates = [
  [
    '| `onTerminalResize` | win: `WINDOW_BUFFER_SIZE_EVENT`；unix: SIGWINCH | 🟡 200ms 轮询（能用，非事件驱动） |',
    '| `onTerminalResize` | win: `WINDOW_BUFFER_SIZE_EVENT`；unix: SIGWINCH | 🟡 unix 用 SIGWINCH（tokio signal）；win 仍 200ms 轮询（控制台事件要独占输入句柄） |',
  ],
  [
    '| `splitCommandLine` (win) | Windows 命令行拆分的转义规则 | 🟡 用空格拼接，未按 win32 规则转义 |',
    '| `splitCommandLine` (win) | Windows 命令行拆分的转义规则 | ✅ `src/winargs.rs`（MSVCRT 规则；ProxyCommand 已改用它） |',
  ],
  [
    '| `forwardInput` / `forwardOutput` / `wrapStdIO` | 交互转发 + `~.` 断开、`~^Z` 挂起、`~?` 帮助 | ⬜ |',
    '| `forwardInput` + `console.go` `runConsole` | Enter 后按转义字符开控制台：`~` 原样发送、`.` 断开、`q` 返回；`-o EscapeChar=` / `-o ConsoleEscapeTime=` | ✅ `src/escape.rs`（`~^Z` 挂起未做） |',
  ],
];
for (const [from, to] of updates) {
  if (!s.includes(from)) throw new Error(`missing: ${from.slice(0, 40)}`);
  s = s.replace(from, to);
}
// The console menu row is covered by the escape row now.
s = s.replace('| `console.go` `runConsole` | `~` 转义菜单（发送转义字符/挂起/终止/分离） | ⬜ |\n', '');
fs.writeFileSync(p, s);
console.log('checklist updated');
