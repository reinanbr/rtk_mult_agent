#!/usr/bin/env python3
"""Measure what `rma chat` writes to the terminal: bytes, erased screens, frames.

Usage: scripts/tui-bench.py <rma binary> [<another> ...] [--json FILE] [--dump DIR]

Opens each binary in a 110x40 pty with a temporary HOME and RMA_HOME and stand-ins for
`claude` and `codex`: no network, no account, no cost. Standard library only.

An "erase" is an erase-below/erase-screen sequence (CSI J). A "frame" is one synchronized
update (CSI ?2026h). `--dump` keeps the raw bytes of every phase.
"""
import fcntl
import json
import os
import pty
import re
import select
import shutil
import signal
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
    time.sleep(6.5)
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
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
            env = {"HOME": home, "RMA_HOME": home, "TERM": "xterm-256color", "LANG": "C.UTF-8",
                   "PATH": f"{home}/bin:/usr/bin:/bin"}
            os.chdir(f"{home}/project")
            os.execve(binary, [binary, "chat", "--agents", "claude", "--mode", "independent"], env)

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


def idle(t, keep):
    keep("idle_3s", t.read(3))


def typing(t, keep):
    typed = []
    for c in "hello brave worlds":
        t.write(c)
        typed.append(t.read(0.1))
    keep("typing_18_keys", b"".join(typed), len(typed))["max_bytes"] = max(map(len, typed))


def turn(word, name):
    def go(t, keep):
        t.send(word + " please")
        answer = b"ANSWER_" + word.encode()
        data = t.read(12, answer)
        if answer not in data:
            raise RuntimeError(f"{word}: no answer from chat")
        keep(name, data)
        t.read(1)
        if word == "STEPS":
            keep("idle_after_2s", t.read(2))
    return go


def silent(t, keep):
    t.send("SILENT please")
    t.read(1.5)
    data = t.read(4)
    frames = FRAME.split(data)[1:]
    keep("silent_agent_4s", data, 4)["max_bytes"] = max((len(f) + 8 for f in frames), default=0)


PHASES = [idle, typing, turn("STEPS", "200_steps"), silent, turn("STREAM", "streamed_answer")]


def phase(binary, go, dump):
    """One phase in a terminal and a HOME of its own, so that phases run side by side."""
    home = tempfile.mkdtemp(prefix="rma-tui-")
    found = {}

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
            t.read(2)
            go(t, keep)
        finally:
            t.close()
    finally:
        shutil.rmtree(home, ignore_errors=True)
    return found


def main(args):
    def option(name):
        if name not in args:
            return None
        i = args.index(name)
        v = args[i + 1]
        del args[i:i + 2]
        return v

    out, dump = option("--json"), option("--dump")
    if not args:
        sys.exit(__doc__)
    results = {}
    for binary in args:
        if not os.access(binary, os.X_OK):
            sys.exit(f"Not executable: {binary}")
    for i, b in enumerate(args):
        # Mostly waiting: side by side, they don't disturb each other.
        with ThreadPoolExecutor() as pool:
            where = dump and os.path.join(dump, str(i))
            parts = pool.map(lambda go: phase(os.path.abspath(b), go, where), PHASES)
            results[b] = {k: v for part in parts for k, v in part.items()}
    for b, phases in results.items():
        print(f"\n{b}\n| phase | bytes | erases | frames | bytes per key/second |\n|---|---|---|---|---|")
        for name, m in phases.items():
            print(f"| {name} | {m['bytes']} | {m['erases']} | {m['frames']} | {m['bytes_each']} |")
    if out:
        with open(out, "w") as f:
            json.dump(results, f, indent=1)


if __name__ == "__main__":
    main(sys.argv[1:])
