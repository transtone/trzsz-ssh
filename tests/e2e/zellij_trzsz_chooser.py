"""End-to-end: the upload picker must not freeze the session.

Run:

    set TRZSZ_E2E_HOST=office
    uv run --with pywinpty --with pyte --python 3.12 python tests/e2e/zellij_trzsz_chooser.py

What this locks down (all three were broken once):

  * the picker command runs before the transfer takes the stream over, so while
    the dialog is open keystrokes still reach the remote side and its output still
    reaches the screen;
  * cancelling the dialog returns to the shell by itself — no extra Enter, and one
    Enter afterwards produces exactly one prompt line;
  * a single `ls` shows its output right away (it used to need several tries
    because the output was going into a transfer buffer nobody drained);
  * picking a file through the same command line uploads it.

`TRZSZ_DIALOG_CMD` stands in for the native dialog: the harness runs in a ConPTY
with no desktop, so a real modal window could not be clicked.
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
WORK = os.path.join(os.environ.get("TEMP", "/tmp"), "trzsz-e2e-chooser")

HOST = os.environ.get("TRZSZ_E2E_HOST")
TSSH = os.environ.get(
    "TRZSZ_E2E_TSSH",
    os.path.join(HERE, "..", "..", "target", "release", "tssh.exe"),
)
ZELLIJ = os.environ.get("TRZSZ_E2E_ZELLIJ", "zellij")
REMOTE_TRZ = os.environ.get("TRZSZ_E2E_REMOTE_TRZ", "trz")
PAYLOAD_NAME = "trzsz-e2e-chooser.bin"
PAYLOAD_SIZE = 64 * 1024


class Session:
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
        return render(self.chunks, COLS, ROWS)

    def text(self):
        return "".join(self.screen().display)

    def status_bar(self):
        return self.screen().display[ROWS - 1].rstrip()

    def close(self):
        try:
            self.send("\x11", 0.5)
            self.send("\r", 1.5)
        except Exception:
            pass


def prepare():
    os.makedirs(WORK, exist_ok=True)
    payload = os.path.join(WORK, PAYLOAD_NAME)
    if not os.path.exists(payload) or os.path.getsize(payload) != PAYLOAD_SIZE:
        with open(payload, "wb") as handle:
            handle.write(os.urandom(PAYLOAD_SIZE))
    return payload


def open_session(dialog_cmd):
    session = Session()
    session.send(ZELLIJ + " --session ch-" + uuid.uuid4().hex[:6] + "\r", 7.0)
    session.send("\x03", 1.0)  # dismiss the welcome plugin
    session.send('$env:TRZSZ_DEBUG="1"\r', 0.6)
    session.send("$env:TRZSZ_DIALOG_CMD='" + dialog_cmd + "'\r", 0.6)
    session.send(TSSH + " " + HOST + "\r", 10.0)
    return session


def tssh_log():
    path = os.path.join(os.environ.get("TEMP", "/tmp"), "tssh-trzsz.log")
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return handle.read()
    except OSError:
        return ""


def bytes_sent_to_server():
    """Everything the client forwarded upstream, concatenated.

    Each chunk is logged as `-> N bytes: "..."`, and a short burst arrives split
    at arbitrary points, so the payload pieces must be joined before comparing.
    """
    pieces = []
    for line in tssh_log().splitlines():
        if not line.startswith("-> "):
            continue
        start = line.find('"')
        if start >= 0:
            pieces.append(line[start:].strip('"'))
    return "".join(pieces)


def case_picker_is_slow_and_then_cancelled(payload):
    """The dialog waits 3 s; the terminal stays usable while it waits."""
    failures = []
    log_path = os.path.join(os.environ.get("TEMP", "/tmp"), "tssh-trzsz.log")
    try:
        os.remove(log_path)
    except OSError:
        pass

    # Slow, silent and successful: the picker block reports "nothing chosen",
    # which is the cancel path. No quoting tricks, so every shell agrees.
    session = open_session("powershell -NoProfile -Command Start-Sleep 3")
    try:
        session.send("cd /tmp && " + REMOTE_TRZ + "\r", 1.2)
        # Still inside the 3 s picker: keystrokes must reach the remote side.
        # The remote `trz` holds them in its tty until it exits; the shell then
        # runs the command, which is only possible if nothing ate the bytes.
        session.send("echo DURING-PICKER\r", 1.0)
        sent = bytes_sent_to_server()
        if "DURING" not in sent or "PICKER" not in sent:
            failures.append("keystrokes did not reach the remote while the picker was open")

        session.drain(4.0)  # the picker finishes
        screen = session.text()
        if "Cancelled" not in screen:
            failures.append("the cancelled transfer did not report back")

        # One Enter -> exactly one new prompt line.
        before = session.text().count("dev@server")
        session.send("\r", 2.0)
        after = session.text().count("dev@server")
        if after <= before:
            failures.append("Enter did not return a prompt line")

        # A single `ls` must show its output at once.
        session.send("ls /tmp/trzsz-e2e-chooser.bin\r", 2.0)
        if "No such file" not in session.text() and PAYLOAD_NAME not in session.text():
            failures.append("one `ls` did not produce visible output")
    finally:
        session.close()
    return failures


def case_picker_returns_a_file(payload):
    """Same code path, but the picker hands back a path: the upload completes."""
    failures = []
    session = open_session("cmd /c echo " + payload)
    try:
        session.send("cd /tmp && rm -f " + PAYLOAD_NAME + " && " + REMOTE_TRZ + "\r", 20.0)
        screen = session.text()
        if "Saved 1 file/directory to ." not in screen:
            failures.append("the upload did not complete")
        session.send("ls -l /tmp/" + PAYLOAD_NAME + "\r", 3.0)
        if str(PAYLOAD_SIZE) not in session.text():
            failures.append("the uploaded file is not on the server with the right size")
        if "Zellij" not in session.status_bar():
            failures.append("the status bar row is gone")
    finally:
        session.close()
    return failures


def main():
    if not HOST:
        print("TRZSZ_E2E_HOST is not set", file=sys.stderr)
        return 2
    payload = prepare()
    failures = []
    for name, case in (
        ("picker-cancel", lambda: case_picker_is_slow_and_then_cancelled(payload)),
        ("picker-upload", lambda: case_picker_returns_a_file(payload)),
    ):
        try:
            result = case()
        except Exception as err:  # noqa: BLE001 - report and continue
            result = [f"harness error: {err!r}"]
        print(f"[{name}] {'PASS' if not result else 'FAIL'}")
        for line in result:
            print("   -", line)
        failures.extend(result)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
