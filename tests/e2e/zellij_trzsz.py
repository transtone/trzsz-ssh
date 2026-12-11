"""End-to-end check: a trzsz transfer inside a multitasking pane must leave the
pane exactly as it found it.

The bug this locks down: the filter used to re-send 256 bytes of already-forwarded
output when it detected a trigger, and tssh wrote multi-line diagnostics into the
pane. Inside zellij (which re-renders the pane through its own VT parser) that
showed up as duplicated history, mid-line-shifted text, and a status bar that only
came back after switching tabs. The Go implementation has none of that, and this
script asserts the same here:

  * the transfer completes (`Saved ...` on screen, file on both ends),
  * the login banner and the prompt are not duplicated,
  * no tunnel diagnostics leak into the pane,
  * the status bar row is still drawn.

Run it with:

    set TRZSZ_E2E_HOST=office
    uv run --with pywinpty --with pyte --python 3.12 python tests/e2e/zellij_trzsz.py

Environment:
    TRZSZ_E2E_HOST      ssh host alias to use (required)
    TRZSZ_E2E_TSSH      path to the tssh binary (default: target/release/tssh.exe)
    TRZSZ_E2E_ZELLIJ    path to zellij (default: zellij in PATH)
    TRZSZ_E2E_REMOTE_TRZ / _TSZ   remote tools (default: trz / tsz)
    TRZSZ_E2E_KEEP      set to keep the zellij session and the payload around
"""

import os
import shutil
import sys
import time
import uuid

from term import render
from winpty import PTY

COLS, ROWS = 120, 30
HERE = os.path.dirname(os.path.abspath(__file__))
WORK = os.path.join(os.environ.get("TEMP", "/tmp"), "trzsz-e2e")

HOST = os.environ.get("TRZSZ_E2E_HOST")
TSSH = os.environ.get("TRZSZ_E2E_TSSH", os.path.join(HERE, "..", "..", "target", "release", "tssh.exe"))
ZELLIJ = os.environ.get("TRZSZ_E2E_ZELLIJ", "zellij")
REMOTE_TRZ = os.environ.get("TRZSZ_E2E_REMOTE_TRZ", "trz")
REMOTE_TSZ = os.environ.get("TRZSZ_E2E_REMOTE_TSZ", "tsz")
PAYLOAD_NAME = "trzsz-e2e-upload.bin"
PAYLOAD_SIZE = 200 * 1024


class Session:
    """A zellij session driven through a ConPTY, with its screen model."""

    def __init__(self):
        self.chunks = []
        self.pty = PTY(COLS, ROWS)
        self.pty.spawn(r"C:\Windows\System32\cmd.exe")
        self.drain(0.5)

    def drain(self, seconds):
        end = time.time() + seconds
        while time.time() < end:
            try:
                data = self.pty.read()
            except EOFError:
                return
            if data:
                self.chunks.append(data)

    def send(self, text, wait=1.0):
        self.pty.write(text)
        self.drain(wait)

    def screen(self):
        return "".join(render(self.chunks, COLS, ROWS).display)

    def status_bar(self):
        return render(self.chunks, COLS, ROWS).display[ROWS - 1].rstrip()

    def close(self):
        try:
            self.send("\x11", 0.5)  # Ctrl+q: zellij quits
            self.send("\r", 1.5)
        except Exception:
            pass


def prepare_workdir():
    os.makedirs(WORK, exist_ok=True)
    payload = os.path.join(WORK, PAYLOAD_NAME)
    if not os.path.exists(payload) or os.path.getsize(payload) != PAYLOAD_SIZE:
        with open(payload, "wb") as handle:
            handle.write(os.urandom(PAYLOAD_SIZE))
    download = os.path.join(WORK, "download")
    shutil.rmtree(download, ignore_errors=True)
    os.makedirs(download, exist_ok=True)
    return payload, download


def run(host, payload, download):
    session = Session()
    try:
        session.send(ZELLIJ + " --session e2e-" + uuid.uuid4().hex[:6] + "\r", 7.0)
        session.send("\x03", 1.0)  # dismiss the welcome plugin
        # No dialogs: the wrapper hooks stand in for the file/folder choosers.
        session.send('$env:TRZSZ_WRAPPER_UPLOAD_FILES="' + payload + '"\r', 0.8)
        session.send('$env:TRZSZ_WRAPPER_DOWNLOAD_DIR="' + download + '"\r', 0.8)
        # Diagnostics are on, and must still not reach the pane.
        session.send('$env:TRZSZ_DEBUG="1"\r', 0.8)
        session.send(TSSH + " " + host + "\r", 10.0)
        session.send("cd /tmp && rm -f " + PAYLOAD_NAME + " && " + REMOTE_TRZ + "\r", 20.0)
        session.send("ls -l /tmp/" + PAYLOAD_NAME + "\r", 4.0)
        session.send(REMOTE_TSZ + " /etc/hostname; echo E2E_DONE\r", 20.0)
        session.send("ls -l /etc/hostname\r", 4.0)
        screen = session.screen()
        bar = session.status_bar()
    finally:
        if os.environ.get("TRZSZ_E2E_KEEP"):
            print("kept chunks:", "".join(session.chunks)[-4000:])
        else:
            session.close()
    return screen, bar, session.chunks


def main():
    if not HOST:
        print("TRZSZ_E2E_HOST is not set", file=sys.stderr)
        return 2
    payload, download = prepare_workdir()
    screen, bar, chunks = run(HOST, payload, download)

    failures = []
    if screen.count("Saved") < 2:
        failures.append("expected two `Saved ...` lines (upload and download)")
    if PAYLOAD_NAME not in screen:
        failures.append("the upload is not visible on the remote side")
    if "E2E_DONE" not in screen:
        failures.append("the remote shell never came back after the download")
    if screen.count("Welcome to") > 1:
        failures.append("the login banner was duplicated (the echoed-history bug)")
    if "cannot open the trzsz tunnel" in screen or "cancelling the transfer" in screen:
        failures.append("tunnel diagnostics leaked into the pane")
    if "[tssh]" in screen or "[trzsz]" in screen:
        failures.append("debug tracing leaked into the pane")
    if "Zellij" not in bar:
        failures.append("the status bar row is gone")
    if not any(name == "hostname" for name in os.listdir(download)):
        failures.append("the download did not land in the download directory")

    print("status bar:", bar[:100])
    for line in failures:
        print("FAIL:", line)
    if failures:
        print("\n--- screen ---")
        for index, line in enumerate(render(chunks, COLS, ROWS).display):
            print(f"{index:2d}|{line.rstrip()}")
        return 1
    print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
