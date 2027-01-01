#!/usr/bin/env python3
"""Measure what `rma chat` writes to the terminal: bytes, erased screens, frames.

Usage: scripts/tui-bench.py <rma binary> [<another> ...] [--json FILE] [--dump DIR] [--check]

Opens each binary in a 110x40 pty with a temporary HOME and RMA_HOME and stand-ins for
`claude` and `codex`: no network, no account, no cost. Standard library only.

An "erase" is an erase-below/erase-screen sequence (CSI J). A "frame" is one synchronized
update (CSI ?2026h). `--dump` keeps the raw bytes of every phase.

`--check` exits with 1 and says what went over a limit: see `failures`. It limits what is
written, never how long it takes, so that it holds on a slow machine.
"""
import fcntl
import json
import os
import pty
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time
from concurrent.futures import ThreadPoolExecutor

COLS, ROWS = 110, 40
ERASE = re.compile(rb"\x1b\[[0-3]?J")
FRAME = re.compile(rb"\x1b\[\?2026h")
FRAME_END = b"\x1b[?2026l"
CSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
TOP = re.compile("╭[^╭╮\n]*╮")

# The limits of `--check`.
KEY_BYTES = 200
STEP_FRAMES_PER_SECOND = 30
SILENT_SECONDS = 4
SILENT_FRAMES = SILENT_SECONDS + 1
SILENT_FRAME_BYTES = 200

# Emits stream-json. What it does depends on a word in the last message.
CLAUDE = r'''#!/usr/bin/env python3
import json, sys, time
p = sys.stdin.read()
def out(v):
    sys.stdout.write(json.dumps(v) + "\n"); sys.stdout.flush()
def use(i, name, inp):
    out({"type": "assistant", "parent_tool_use_id": None, "message": {"usage": {"input_tokens": 1000 + i},
         "content": [{"type": "tool_use", "id": f"t{i}", "name": name, "input": inp}]}})
def done(i, text="ok", err=False):
    out({"type": "user", "parent_tool_use_id": None, "message": {"content": [
         {"type": "tool_result", "tool_use_id": f"t{i}", "content": text, "is_error": err}]}})
out({"type": "system", "subtype": "init", "session_id": "bench", "model": "fake"})
word = max(("STEPS", "SILENT", "STREAM"), key=p.rfind)
if word == "STEPS":
    for i in range(200):
        use(i, *(("Read", {"file_path": f"src/f{i}.rs"}) if i % 2 else ("Bash", {"command": f"cargo test t{i}"})))
        done(i)
        time.sleep(0.01)
elif word == "SILENT":
    use(0, "Bash", {"command": "sleep 99"})
    time.sleep(8)
    done(0)
else:
    text = "The panel is drawn in place. " * 40
    for i in range(0, len(text), 6):
        out({"type": "stream_event", "parent_tool_use_id": None, "event": {"type": "content_block_delta",
             "index": 0, "delta": {"type": "text_delta", "text": text[i:i + 6]}}})
        time.sleep(0.01)
out({"type": "result", "subtype": "success", "is_error": False, "session_id": "bench",
     "result": "ANSWER_" + word, "usage": {"input_tokens": 10, "output_tokens": 2}})
'''


class Term:
    def __init__(self, binary, home):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            self.resize(COLS, ROWS, 0)
            env = {"HOME": home, "RMA_HOME": home, "TERM": "xterm-256color", "LANG": "C.UTF-8",
                   "PATH": f"{home}/bin:/usr/bin:/bin"}
            os.chdir(f"{home}/project")
            os.execve(binary, [binary, "chat", "--agents", "claude", "--mode", "independent"], env)

    def resize(self, cols, rows, fd=None):
        fd = self.fd if fd is None else fd
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def settle(self, quiet=0.8, limit=4):
        """Output until nothing came for `quiet` seconds, or `limit` passed."""
        out, end = b"", time.time() + limit
        while time.time() < end:
            more = self.read(quiet)
            if not more:
                break
            out += more
        return out

    def expect(self, what, seconds=30):
        """Output until `what` shows up, which it has to."""
        out = self.read(seconds, what)
        if what not in out:
            raise RuntimeError(f"{what.decode()!r} never showed up")
        return out

    def type(self, text):
        """The output of each key. It may come late; a space may draw nothing."""
        typed = []
        for c in text:
            self.write(c)
            typed.append(self.read(1, FRAME_END) + self.read(0.05))
        return typed

    def read(self, seconds, until=None):
        """Output for `seconds`, or until `until` shows up."""
        out, end = b"", time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([self.fd], [], [], 0.02)
            if r:
                try:
                    out += os.read(self.fd, 1 << 16)
                except OSError:
                    break
            if until and until in out:
                break
        return out

    def write(self, text):
        os.write(self.fd, text.encode())

    def send(self, text):
        """Type a line and wait until it was taken, so that typing is not counted."""
        self.write(text)
        self.read(0.5)
        self.write("\r")

    def close(self):
        for sig in (signal.SIGTERM, signal.SIGKILL):
            try:
                os.kill(self.pid, sig)
                time.sleep(0.3)
                if os.waitpid(self.pid, os.WNOHANG)[0]:
                    break
            except (ProcessLookupError, ChildProcessError):
                break
        os.close(self.fd)


def measure(data, n=1):
    return {"bytes": len(data), "erases": len(ERASE.findall(data)),
            "frames": len(FRAME.findall(data)), "bytes_each": round(len(data) / n)}


def idle(t, keep, start):
    keep("startup", start)
    keep("idle_3s", t.read(3))


def keys(t, keep, name, text):
    typed = t.type(text)
    keep(name, b"".join(typed), len(typed))["max_bytes"] = max(map(len, typed))


def typing(t, keep, _):
    keys(t, keep, "typing_18_keys", "hello brave worlds")


def turn(word, name):
    def go(t, keep, _):
        t.send(word + " please")
        began = time.time()
        data = t.expect(b"ANSWER_" + word.encode())
        keep(name, data)["seconds"] = round(time.time() - began, 2)
        if word == "STEPS":
            t.settle()
            keep("idle_after_2s", t.read(2))
    return go


def silent(t, keep, _):
    t.send("SILENT please")
    t.expect(b"sleep 99")
    t.read(1)
    data = t.read(SILENT_SECONDS)
    frames = FRAME.split(data)[1:]
    keep("silent_agent_4s", data, SILENT_SECONDS)["max_bytes"] = max((len(f) + 8 for f in frames), default=0)


def resize(t, keep, _):
    """Narrower and back, with a draft in the box."""
    t.type("draft")
    for cols, rows in ((80, 30), (COLS, ROWS)):
        t.resize(cols, rows)
        data = t.read(5, "╯".encode()) + t.settle()
        text = CSI.sub("", data.decode(errors="replace"))
        tops = TOP.findall(text)
        back = bool(tops) and len(tops[-1]) == cols - 1 and "draft" in text[text.rindex(tops[-1]):]
        keep(f"resize_to_{cols}", data)["panel_back"] = back
    keys(t, keep, "typing_after_resize", "again")
    t.settle()
    keep("idle_after_resize", t.read(2))


PHASES = {
    "idle": idle,
    "typing": typing,
    "steps": turn("STEPS", "200_steps"),
    "silent": silent,
    "stream": turn("STREAM", "streamed_answer"),
    "resize": resize,
}


def can_send():
    """Whether this process may write to a socket pair of its own. crossterm learns of a
    SIGWINCH that way: in a sandbox that refuses it, a chat only sees a resize at the next key."""
    a, b = socket.socketpair()
    with a, b:
        try:
            return a.send(b"x") == 1
        except OSError:
            return False


def failures(found):
    """What is over its limit in the phases of one binary, one line each."""
    bad = []
    for name, m in found.items():
        resized = name.startswith("resize_to_")
        if m["erases"] and not resized:
            bad.append(f"{name}: {m['erases']} erased screens, limit 0")
        if name.startswith("idle"):
            if m["bytes"]:
                bad.append(f"{name}: {m['bytes']} bytes with nothing to show, limit 0")
        elif not m["frames"]:
            bad.append(f"{name}: no synchronized frame ({m['bytes']} bytes): frozen, or drawn without one")
        if name.startswith("typing") and m["max_bytes"] > KEY_BYTES:
            bad.append(f"{name}: {m['max_bytes']} bytes for one key, limit {KEY_BYTES}")
        if name == "200_steps":
            # 60 frames in the 2 s it takes; a slow machine takes longer and draws more.
            limit = int(STEP_FRAMES_PER_SECOND * max(2, m["seconds"]))
            if m["frames"] > limit:
                bad.append(f"{name}: {m['frames']} frames in {m['seconds']} s, limit {limit}")
        if name == "silent_agent_4s":
            if m["frames"] > SILENT_FRAMES:
                bad.append(f"{name}: {m['frames']} frames, limit {SILENT_FRAMES}")
            if m["max_bytes"] > SILENT_FRAME_BYTES:
                bad.append(f"{name}: {m['max_bytes']} bytes in one frame, limit {SILENT_FRAME_BYTES}")
        if resized and not m["panel_back"]:
            why = "" if can_send() else (
                " (this sandbox refuses send() on a socket, which the chat needs to hear of a"
                " resize: run the check outside it)")
            bad.append(f"{name}: the panel and its draft did not come back at the new width{why}")
    return bad


def phase(binary, title, dump):
    """One phase in a terminal and a HOME of its own, so that phases run side by side.

    Returns what was measured and, if the chat didn't get through it, why."""
    home = tempfile.mkdtemp(prefix="rma-tui-")
    found, error = {}, None

    def keep(name, data, n=1):
        found[name] = measure(data, n)
        if dump:
            os.makedirs(dump, exist_ok=True)
            with open(os.path.join(dump, name + ".bin"), "wb") as f:
                f.write(data)
        return found[name]

    try:
        os.makedirs(f"{home}/bin")
        os.makedirs(f"{home}/project")
        subprocess.run(["git", "init", "-q"], cwd=f"{home}/project", check=True)
        with open(f"{home}/bin/claude", "w") as f:
            f.write(CLAUDE)
        os.chmod(f"{home}/bin/claude", 0o755)
        t = Term(binary, home)
        try:
            start = t.expect("╯".encode()) + t.settle()
            PHASES[title](t, keep, start)
        except (RuntimeError, OSError) as e:
            error = f"{title}: {e}"
        finally:
            t.close()
    finally:
        shutil.rmtree(home, ignore_errors=True)
    return found, error


def main(args):
    def option(name):
        if name not in args:
            return None
        i = args.index(name)
        v = args[i + 1]
        del args[i:i + 2]
        return v

    check = "--check" in args
    if check:
        args.remove("--check")
    out, dump = option("--json"), option("--dump")
    if not args:
        sys.exit(__doc__)
    results, bad = {}, []
    for binary in args:
        if not os.access(binary, os.X_OK):
            sys.exit(f"Not executable: {binary}")
    for i, b in enumerate(args):
        # Mostly waiting: side by side, they don't disturb each other.
        with ThreadPoolExecutor() as pool:
            where = dump and os.path.join(dump, str(i))
            parts = list(pool.map(lambda title: phase(os.path.abspath(b), title, where), PHASES))
        results[b] = {k: v for found, _ in parts for k, v in found.items()}
        bad += [f"{b}: {error}" for _, error in parts if error]
        if check:
            bad += [f"{b}: {f}" for f in failures(results[b])]
    for b, phases in results.items():
        print(f"\n{b}\n| phase | bytes | erases | frames | bytes per key/second |\n|---|---|---|---|---|")
        for name, m in phases.items():
            print(f"| {name} | {m['bytes']} | {m['erases']} | {m['frames']} | {m['bytes_each']} |")
    if out:
        with open(out, "w") as f:
            json.dump(results, f, indent=1)
    if bad:
        sys.exit("\nFAILED\n" + "\n".join(bad))
    if check:
        print("\nAll within the limits.")


if __name__ == "__main__":
    main(sys.argv[1:])
