const fs = require('fs');

// 1) tssh: keep the byte counts, drop the payload dump.
const sessionPath =
  'C:/Users/dev/Documents/code/trzsz-ssh/rust/src/session.rs';
let session = fs.readFileSync(sessionPath, 'utf8');
session = session.replace(
  /eprintln!\(\n                                "\[tssh\] tunnel <- \{\} bytes: \{:\?\}",\n                                data\.len\(\),\n                                String::from_utf8_lossy\(&data\)\n                            \);/,
  'eprintln!("tssh: tunnel <- {} bytes", data.len());',
);
session = session.replace(
  /eprintln!\(\n                            "\[tssh\] tunnel -> \{\} bytes: \{:\?\}",\n                            chunk\.len\(\),\n                            String::from_utf8_lossy\(&chunk\)\n                        \);/,
  'eprintln!("tssh: tunnel -> {} bytes", chunk.len());',
);
fs.writeFileSync(sessionPath, session);

// 2) trzsz: drop the noisy next_buffer trace, keep the recv_line one.
const bufferPath =
  'C:/Users/dev/Documents/code/trzsz-go/src/proto/buffer.rs';
let buffer = fs.readFileSync(bufferPath, 'utf8');
buffer = buffer.replace(
  /                                if std::env::var\("TRZSZ_DEBUG"\)\.is_ok\(\) \{\n                                    eprintln!\("\[trzsz\] next_buffer: \{\} bytes", buf\.len\(\)\);\n                                \}\n/,
  '',
);
fs.writeFileSync(bufferPath, buffer);
console.log('cleaned');
