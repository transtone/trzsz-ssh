const fs = require('fs');

const readmePath = 'C:/Users/dev/Documents/code/trzsz-ssh/rust/README.md';
let readme = fs.readFileSync(readmePath, 'utf8').split('\n');
readme = readme.map((line) =>
  line.startsWith('| host picker when no destination is given')
    ? '| host picker when no destination is given — Go `tiny` theme layout: help tips, `? SSH Alias:` search line, `alias (host)` rows with the cursor icon, `SSH Details` panel with the host\'s own options, `/` search, `?` help, `Esc` quits | English / Chinese by system language (`TSSH_LANG=en\\|zh` overrides) |'
    : line,
);
fs.writeFileSync(readmePath, readme.join('\n'));

const statusPath = 'C:/Users/dev/Documents/code/trzsz-ssh/rust/PORT_STATUS.md';
let status = fs.readFileSync(statusPath, 'utf8');
status = status.replace(
  'i18n（`TSSH_LANG=zh`）',
  'i18n（按系统语言自动判断：`TSSH_LANG` → `LC_ALL/LC_MESSAGES/LANG` → Windows 区域/UI 语言；可用 `TSSH_LANG=en|zh` 覆盖）',
);
fs.writeFileSync(statusPath, status);
console.log('docs updated');
