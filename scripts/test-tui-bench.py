#!/usr/bin/env python3
"""Does `tui-bench.py --check` catch what it is there for?

Usage: scripts/test-tui-bench.py

Runs the check on a stand-in for `rma` that draws a panel well, and on one copy of it per
regression. Needs no build. Standard library only.
"""
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from unittest import mock

BENCH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "tui-bench.py")
spec = importlib.util.spec_from_file_location("tui_bench", BENCH)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

CHAT = r'''#!/usr/bin/env python3
import os, select, signal, sys, time, tty
MODE = "@MODE@"
draft, resized, was_resized = "", False, False
def on_resize(*_):
    global resized
    resized = True
signal.signal(signal.SIGWINCH, on_resize)
tty.setraw(0)
def frame(body, erase=False):
    if MODE == "erases" or (MODE == "erases_after_resize" and was_resized):
        erase = True
    body = ("\x1b[J" if erase else "") + body
    if MODE != "unsynchronized":
        body = "\x1b[?2026h" + body + "\x1b[?2026l"
    os.write(1, body.encode())
def panel(erase=False):
    w = os.get_terminal_size().columns - 1
    if MODE == "old_width" and was_resized:
        w = 109 if w < 109 else 79
    text = "" if MODE == "loses_draft" and was_resized else draft
    frame("\r╭" + "─" * (w - 2) + "╮\r\n│ " + text + "\r\n╰" + "─" * (w - 2) + "╯", erase)
def turn(word):
    if word == "STEPS":
        for i in range(200 if MODE == "every_step" else 50):
            frame(f"\rstep {i}")
            time.sleep(0.01 if MODE == "every_step" else 0.04)
        if MODE == "dies":
            sys.exit(3)
    elif word == "SILENT":
        frame("\rsleep 99")
        if MODE == "frozen":
            time.sleep(8)
        for i in range(32 if MODE == "busy_clock" else 8):
            frame(f"\r{i} s" + " " * (300 if MODE == "big_clock" else 0))
            time.sleep(0.25 if MODE == "busy_clock" else 1)
    frame("\r\nANSWER_" + word)
panel()
while True:
    try:
        ready = select.select([0], [], [], 0.2)[0]
    except InterruptedError:
        ready = []
    if resized:
        resized, was_resized = False, True
        if MODE != "ignores_resize":
            panel(True)
    if not ready:
        if MODE == "never_idle":
            frame("\r ")
        continue
    for c in os.read(0, 1024).decode():
        if c == "\r":
            word, draft = draft.split()[0], ""
            turn(word)
        else:
            draft += c
            if MODE != "deaf":
                frame(c + " " * (300 if MODE == "big_keys" else 0))
'''

# Regression -> what the check has to say about it.
REGRESSIONS = {
    "erases": "erased screens, limit 0",
    "erases_after_resize": "typing_after_resize: 5 erased screens, limit 0",
    "never_idle": "bytes with nothing to show, limit 0",
    "deaf": "typing_18_keys: no synchronized frame (0 bytes)",
    "big_keys": "bytes for one key, limit 200",
    "every_step": "200_steps: 20",
    "frozen": "silent_agent_4s: no synchronized frame (0 bytes)",
    "busy_clock": "frames, limit 5",
    "big_clock": "bytes in one frame, limit 200",
    "unsynchronized": "200_steps: no synchronized frame",
    "ignores_resize": "resize_to_80: the panel and its draft did not come back",
    "old_width": "resize_to_80: the panel and its draft did not come back",
    "loses_draft": "resize_to_80: the panel and its draft did not come back",
    "dies": "steps: 'ANSWER_STEPS' never showed up",
}


def check(home, mode):
    chat = os.path.join(home, mode)
    with open(chat, "w") as f:
        f.write(CHAT.replace("@MODE@", mode))
    os.chmod(chat, 0o755)
    return subprocess.run([sys.executable, BENCH, chat, "--check"], capture_output=True, text=True)


class Check(unittest.TestCase):
    def test_the_check_passes_a_good_chat_and_names_each_regression(self):
        modes = ["good", *REGRESSIONS]
        with tempfile.TemporaryDirectory(prefix="rma-tui-test-") as home:
            with ThreadPoolExecutor(8) as pool:
                runs = dict(zip(modes, pool.map(lambda m: check(home, m), modes)))
        good = runs.pop("good")
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
        for mode, run in runs.items():
            with self.subTest(mode):
                self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
                self.assertIn(REGRESSIONS[mode], run.stderr)


class Limits(unittest.TestCase):
    """Exactly at a limit passes, one more fails."""

    def bad(self, name, **m):
        return bench.failures({name: {"bytes": 1, "erases": 0, "frames": 1, "max_bytes": 1, **m}})

    def both(self, name, key, limit, **m):
        self.assertEqual(self.bad(name, **{key: limit}, **m), [])
        self.assertEqual(len(self.bad(name, **{key: limit + 1}, **m)), 1)

    def test_each_limit(self):
        self.both("idle_3s", "bytes", 0, frames=0)
        self.both("streamed_answer", "erases", 0)
        self.both("typing_18_keys", "max_bytes", 200)
        self.both("silent_agent_4s", "frames", 5)
        self.both("silent_agent_4s", "max_bytes", 200)
        self.both("200_steps", "frames", 60, seconds=1.5)

    def test_a_slow_machine_may_draw_for_longer(self):
        self.both("200_steps", "frames", 120, seconds=4)

    def test_only_a_resize_may_erase(self):
        self.assertEqual(self.bad("resize_to_80", erases=1, panel_back=True), [])
        self.assertEqual(len(self.bad("resize_to_80", erases=1, panel_back=False)), 1)

    def test_a_sandbox_that_hides_resizes_still_fails_but_is_named(self):
        for allowed in (True, False):
            with mock.patch.object(bench, "can_send", return_value=allowed):
                [line] = self.bad("resize_to_80", panel_back=False)
                self.assertEqual("sandbox" in line, not allowed)


if __name__ == "__main__":
    unittest.main()
