#!/usr/bin/env python3
"""ime_test: drives ember-player through a real input method (IBus) on a
private vdesk desktop.

The player keeps the platform input method off while the game is played
(every key would go to it first, and a game reading WASD must not open a
candidate window) and turns it on only while text is typed
(`ember_runtime::text_input`). Unit tests cover that policy with a test
double; this script checks it against a real input method:

1. A private D-Bus session, IBus daemon (on an abstract socket, with its
   own config and cache folders) and Xvfb desktop are started, so nothing
   touches the user's own desktop or input method.
2. IBus runs its XIM bridge (`ibus-x11`) with the CangJie3 table engine
   (`ibus-table`), which composes Chinese characters from letter keys:
   `d` shows the radical 木 as a composition, Space commits 木.
3. A throw-away game prints what its script sees (`input.composition()`,
   `input.text()`, key presses). The script asks for text input on F2
   (`input.begin_text_input`) and ends it on F3.
4. Keys are typed with XTEST and the printed lines are checked: while
   playing, `d` is a key press and nothing is composed; while typing it
   becomes a composition that commits as text; after F3 it is a key press
   again. A screenshot of the composing window is kept for the record.

Needs: Xvfb, xfwm4 (optional), ffmpeg, dbus-daemon, ibus, ibus-x11 and
ibus-table with the CangJie3 table (Debian/Ubuntu: `apt install ibus
ibus-table-cangjie3`). Exits 0 on success, 1 on failure and 77 (skipped)
when a requirement is missing.

usage:
  python3 tools/vdesk/ime_test.py --player target/debug/ember-player [--keep DIR]

`crates/ember-runtime/tests/ime_vdesk.rs` runs it (an ignored test:
`cargo test -p ember-runtime --test ime_vdesk -- --ignored`).
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SKIP = 77
VDESK = Path(__file__).resolve().parent / "vdesk.py"
IBUS_X11 = "/usr/libexec/ibus-x11"
ENGINE = "table:cangjie3"
MARK = "IME-TEST"

PROJECT = """(
  name: "Ember IME Test",
  version: "0.1.0",
  identifier: "ember-ime-test",
  startup_scene: "scenes/main.scene.ron",
  window: (title: "Ember IME Test", width: 800, height: 450, vsync: true, fullscreen: false, resizable: true),
)
"""

SCENE = """#![enable(implicit_some)]
(
  version: 2,
  name: "IME Test",
  entities: [
    (id: 1, name: "Probe", script: (path: "scripts/probe.spk")),
  ],
)
"""

# Prints every change the script sees; the checks below read these lines.
SCRIPT = f"""
var frames = 0
var last = ""

fn on_update(dt: float) {{
    frames += 1
    if frames == 20 {{ print("{MARK} ready") }}
    if input.key_pressed("F2") {{
        input.begin_text_input(100.0, 100.0, 300.0, 40.0)
        print("{MARK} typing")
    }}
    if input.key_pressed("F3") {{
        input.end_text_input()
        print("{MARK} playing")
    }}
    if input.key_pressed("D") {{ print("{MARK} key D") }}
    let c = input.composition()
    if c != last {{
        print("{MARK} composition [" + c + "]")
        last = c
    }}
    let t = input.text()
    if t != "" {{ print("{MARK} text [" + t + "]") }}
}}
"""


class Failure(Exception):
    pass


def missing_requirements() -> list[str]:
    need = ["Xvfb", "ffmpeg", "dbus-daemon", "ibus-daemon", "ibus"]
    missing = [n for n in need if not shutil.which(n)]
    if not os.path.exists(IBUS_X11):
        missing.append(IBUS_X11)
    tables = Path("/usr/share/ibus-table/tables/cangjie3.db")
    if not tables.exists():
        missing.append(str(tables))
    return missing


class Session:
    """The private desktop, bus and input method, and the player on it."""

    def __init__(self, root: Path, player: Path):
        self.root = root
        self.player = player
        self.env = dict(os.environ)
        for d in ("config", "cache", "data", "run"):
            (root / d).mkdir(mode=0o700, parents=True, exist_ok=True)
        self.env.update(
            XDG_CONFIG_HOME=str(root / "config"),
            XDG_CACHE_HOME=str(root / "cache"),
            XDG_DATA_HOME=str(root / "data"),
            XDG_RUNTIME_DIR=str(root / "run"),
            VDESK_HOME=str(root / "vdesk"),
            VDESK_NAME="ime-test",
            # An abstract socket: no path-length limit, nothing on disk.
            IBUS_ADDRESS=f"unix:abstract=ember-ime-test-{os.getpid()}",
            XMODIFIERS="@im=ibus",
            RUST_LOG="info",
        )
        for k in ("WAYLAND_DISPLAY", "GTK_IM_MODULE", "QT_IM_MODULE"):
            self.env.pop(k, None)
        self.dbus_pid = None
        self.started = False

    def vdesk(self, *args: str) -> str:
        out = subprocess.run([sys.executable, str(VDESK), *args], env=self.env,
                             capture_output=True, text=True, check=False)
        if out.returncode != 0:
            raise Failure(f"vdesk {' '.join(args)}: {out.stderr.strip()}")
        return out.stdout

    def start(self) -> None:
        out = subprocess.run(["dbus-daemon", "--session", "--fork", "--print-address=1", "--print-pid=1"],
                             env=self.env, capture_output=True, text=True, check=True)
        address, pid = out.stdout.split()[:2]
        self.env["DBUS_SESSION_BUS_ADDRESS"] = address
        self.dbus_pid = int(pid)
        self.vdesk("start", "--size", "1024x600")
        self.started = True
        status = self.vdesk("status")
        import json
        self.env["DISPLAY"] = f":{json.loads(status)['display']}"
        self.vdesk("run", "--", "ibus-daemon", "--xim", "--panel=disable", "--emoji-extension=disable",
                   "--config=/usr/libexec/ibus-memconf", f"--address={self.env['IBUS_ADDRESS']}")
        # The daemon lists its engines first (a few seconds on a cold cache).
        for _ in range(60):
            r = subprocess.run(["ibus", "engine", ENGINE], env=self.env, capture_output=True, text=True)
            if r.returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise Failure(f"IBus did not accept the {ENGINE} engine: {r.stderr.strip()}")

    def stop(self) -> None:
        if self.started:
            try:
                self.vdesk("stop")
            except Failure:
                pass
        if self.dbus_pid:
            try:
                os.kill(self.dbus_pid, 15)
            except OSError:
                pass

    def lines(self) -> list[str]:
        log = self.vdesk("log", "--lines", "2000")
        return [l.split(MARK, 1)[1].strip() for l in log.splitlines() if MARK in l]

    def wait_for(self, line: str, timeout: float = 20.0) -> None:
        end = time.time() + timeout
        while time.time() < end:
            if line in self.lines():
                return
            time.sleep(0.2)
        raise Failure(f"never saw `{line}`; the script printed: {self.lines()}")

    def key(self, *keys: str) -> None:
        for k in keys:
            self.vdesk("key", k)
            time.sleep(0.4)


def write_project(dir: Path) -> None:
    (dir / "scenes").mkdir(parents=True)
    (dir / "scripts").mkdir()
    (dir / "ember.project.ron").write_text(PROJECT, encoding="utf-8")
    (dir / "scenes" / "main.scene.ron").write_text(SCENE, encoding="utf-8")
    (dir / "scripts" / "probe.spk").write_text(SCRIPT, encoding="utf-8")


def run(player: Path, keep: Path | None) -> None:
    root = Path(tempfile.mkdtemp(prefix="ember-ime-"))
    if keep:
        keep.mkdir(parents=True, exist_ok=True)
    session = Session(root, player)
    try:
        project = root / "game"
        write_project(project)
        session.start()
        session.vdesk("run", "--", str(player), "--project", str(project))
        session.wait_for("ready", timeout=60.0)
        # The window manager gives the new window the focus; click it to be sure.
        session.vdesk("click", "512", "300")

        # Playing: the input method is off, keys reach the game.
        session.key("d")
        session.wait_for("key D")
        if any(l.startswith("composition [") and l != "composition []" for l in session.lines()):
            raise Failure(f"composed while playing: {session.lines()}")

        # Typing: the input method composes, Space commits.
        session.key("F2")
        session.wait_for("typing")
        before = session.lines().count("key D")
        session.key("d")
        session.wait_for("composition [木]")
        if keep:
            session.vdesk("shot", "--out", str(keep / "ime-composing.png"))
        session.key("space")
        session.wait_for("text [木]")
        session.wait_for("composition []")
        if session.lines().count("key D") != before:
            raise Failure("a key the input method consumed also reached the game")

        # Playing again: keys go to the game, not to the input method.
        session.key("F3")
        session.wait_for("playing")
        session.key("d")
        deadline = time.time() + 10
        while session.lines().count("key D") <= before and time.time() < deadline:
            time.sleep(0.2)
        if session.lines().count("key D") <= before:
            raise Failure(f"keys did not reach the game after text input ended: {session.lines()}")
        last = [l for l in session.lines() if l.startswith("composition [")][-1]
        if last != "composition []":
            raise Failure(f"composed after text input ended: {session.lines()}")
        print("ime_test: ok — " + " | ".join(session.lines()))
    finally:
        if keep:
            try:
                (keep / "player.log").write_text(session.vdesk("log", "--lines", "2000"), encoding="utf-8")
            except Failure:
                pass
        session.stop()
        shutil.rmtree(root, ignore_errors=True)


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--player", required=True, type=Path, help="the ember-player binary to test")
    p.add_argument("--keep", type=Path, help="folder for the screenshot and the player's log")
    a = p.parse_args()
    missing = missing_requirements()
    if missing:
        print(f"ime_test: skipped, missing {', '.join(missing)}", file=sys.stderr)
        return SKIP
    if not a.player.is_file():
        print(f"ime_test: no player at {a.player}", file=sys.stderr)
        return 1
    try:
        run(a.player.resolve(), a.keep.resolve() if a.keep else None)
    except Failure as e:
        print(f"ime_test: FAILED: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
