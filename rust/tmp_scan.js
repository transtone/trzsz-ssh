const fs = require('fs');
for (const name of ['zm_out.txt', 'tui_probe_capture.txt']) {
  const p = `C:/Users/dev/AppData/Local/Temp/${name}`;
  try {
    const s = fs.readFileSync(p, 'latin1');
    const count = (re) => (s.match(re) || []).length;
    console.log(name, {
      '?67h': count(/\x1b\[\?67h/g),
      '?67l': count(/\x1b\[\?67l/g),
      '?66/65': count(/\x1b\[\?6[56][hl]/g),
      '?1h': count(/\x1b\[\?1h/g),
      '>1u': count(/\x1b\[>1u/g),
      '<u': count(/\x1b\[<u/g),
      '2004h': count(/\x1b\[\?2004h/g),
    });
  } catch (e) {
    console.log(name, 'missing');
  }
}
