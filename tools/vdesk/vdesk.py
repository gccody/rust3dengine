#!/usr/bin/env python3
"""vdesk: a private virtual desktop for driving GUI applications.

Starts an Xvfb X server on a free display, launches programs on it, and
drives them with real X11 input events (XTEST) and screenshots (ffmpeg
x11grab). Nothing touches the user's own desktop (programs get no session
bus, so portal dialogs cannot open there either), so automated testers can
click around freely and several sessions can run in parallel.

usage:
  vdesk start [--size WxH] [--no-wm] -- COMMAND [ARGS...]
  vdesk run   [--name NAME] -- COMMAND [ARGS...]   start another program on the desktop
  vdesk shot  [--name NAME] [--out FILE] [--crop X,Y,W,H]
  vdesk move  X Y
  vdesk click X Y [--button left|middle|right] [--double] [--mods ctrl+shift]
  vdesk down  X Y [--button B]        press and hold a mouse button
  vdesk up    X Y [--button B]        release it
  vdesk drag  X1 Y1 X2 Y2 [--button B] [--steps N] [--mods ctrl]
  vdesk scroll X Y AMOUNT              positive scrolls up/away, negative down
  vdesk key   COMBO [COMBO...]         e.g. ctrl+s  Delete  F2  shift+Tab
  vdesk hold  KEY SECONDS              hold a key down (e.g. W while flying)
  vdesk type  TEXT                     type literal text
  vdesk log   [--lines N]              tail the output of the launched programs
  vdesk status
  vdesk stop
  vdesk selftest                       check that clicks and keys reach a window

`selftest` starts private desktops (with the window manager when xfwm4 is
installed, and without one), opens a probe window that prints the events it
receives, clicks it, presses ctrl+k and types text, and fails unless the
window got keyboard focus and all of them arrived. It exits 0 on success, 1 on failure and 77 (skipped) without
Xvfb.

Sessions are named (default "default"); every command accepts --name or
the VDESK_NAME environment variable. State lives in $VDESK_HOME
(default: $XDG_RUNTIME_DIR/vdesk or /tmp/vdesk-$UID).
"""

import argparse
import ctypes
import ctypes.util
import json
import os
import signal
import subprocess
import sys
import time

STATE_ROOT = os.environ.get("VDESK_HOME") or os.path.join(
    os.environ.get("XDG_RUNTIME_DIR") or f"/tmp/vdesk-{os.getuid()}", "vdesk"
)


def die(msg):
    print(f"vdesk: {msg}", file=sys.stderr)
    sys.exit(1)


def state_dir(name):
    return os.path.join(STATE_ROOT, name)


def load_state(name):
    path = os.path.join(state_dir(name), "state.json")
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        die(f"no session `{name}` (run `vdesk start` first)")


def save_state(name, st):
    os.makedirs(state_dir(name), exist_ok=True)
    with open(os.path.join(state_dir(name), "state.json"), "w") as f:
        json.dump(st, f)


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def free_display():
    for n in range(90, 200):
        if not os.path.exists(f"/tmp/.X11-unix/X{n}") and not os.path.exists(f"/tmp/.X{n}-lock"):
            return n
    die("no free X display number")


def child_env(display):
    env = dict(os.environ)
    env["DISPLAY"] = f":{display}"
    for k in ("WAYLAND_DISPLAY", "XAUTHORITY", "WAYLAND_SOCKET"):
        env.pop(k, None)
    # The user's session bus would put portal dialogs (the system file chooser) and
    # notifications on the user's own desktop. A bus address that leads nowhere makes
    # such requests fail; programs fall back to dialogs on this display (zenity).
    env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent/vdesk-no-session-bus"
    # Without WAYLAND_DISPLAY, GTK and Qt still try the default "wayland-0" socket, which
    # is the user's desktop: pin them (and SDL) to this X display.
    env["GDK_BACKEND"] = "x11"
    env["QT_QPA_PLATFORM"] = "xcb"
    env["SDL_VIDEODRIVER"] = "x11"
    return env


def launch(st, name, command):
    log = open(os.path.join(state_dir(name), "programs.log"), "ab")
    p = subprocess.Popen(
        command,
        env=child_env(st["display"]),
        stdout=log,
        stderr=subprocess.STDOUT,
        stdin=subprocess.DEVNULL,
        start_new_session=True,
    )
    st.setdefault("programs", []).append(p.pid)
    save_state(name, st)
    return p.pid


def start_wm(st, name):
    """Starts xfwm4 (when installed) and records it in the session state.

    xfwm4 reads its settings through Xfconf, which needs a D-Bus session bus,
    and exits without one ("Xfconf could not be initialized"). Programs on the
    desktop get no bus (see `child_env`), so the window manager gets a private
    one of its own (`dbus-run-session`, which starts xfconfd on it). Without a
    running window manager nobody gives a window keyboard focus: clicks still
    arrive, key presses do not. If it does not come up anyway, vdesk focuses
    windows itself (`X.focus_under_pointer`)."""
    import shutil
    wm = shutil.which("xfwm4")
    if not wm:
        return
    command = [wm, "--compositor=off", "--sm-client-disable"]
    bus = shutil.which("dbus-run-session")
    if bus:
        command = [bus, "--", *command]
    pid = launch(st, name, command)
    # Wait until it manages the screen (or gave up).
    for _ in range(40):
        time.sleep(0.05)
        if not alive(pid) or wm_running(st["display"]):
            break
    time.sleep(0.2)
    if alive(pid) and wm_running(st["display"]):
        st["wm"] = pid
    else:
        print("vdesk: the window manager did not start; vdesk focuses windows itself",
              file=sys.stderr)
        st["wm"] = None
    save_state(name, st)


def wm_running(display):
    """Whether a window manager manages the screen: it owns the WM_S0 selection
    (ICCCM), which only a running window manager holds."""
    x = X(display)
    try:
        atom = x.xlib.XInternAtom(x.d, b"WM_S0", 0)
        return x.xlib.XGetSelectionOwner(x.d, atom) != 0
    finally:
        x.close()


def has_wm(st):
    """A running window manager handles focus on this session's desktop."""
    wm = st.get("wm")
    # Sessions started by older versions stored `True`.
    return isinstance(wm, int) and not isinstance(wm, bool) and alive(wm)


def cmd_start(a):
    name = a.name
    sd = state_dir(name)
    if os.path.exists(os.path.join(sd, "state.json")):
        old = load_state(name)
        if alive(old.get("xvfb", -1)):
            die(f"session `{name}` is already running on :{old['display']} (vdesk stop first)")
    os.makedirs(sd, exist_ok=True)
    w, h = (int(v) for v in a.size.lower().split("x"))
    display = free_display()
    xvfb = subprocess.Popen(
        ["Xvfb", f":{display}", "-screen", "0", f"{w}x{h}x24", "-nolisten", "tcp", "-dpi", "96"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    for _ in range(100):
        if os.path.exists(f"/tmp/.X11-unix/X{display}"):
            break
        time.sleep(0.05)
    else:
        die("Xvfb did not start")
    st = {"display": display, "xvfb": xvfb.pid, "width": w, "height": h, "programs": []}
    save_state(name, st)
    # A window manager makes the desktop behave like a real one (focus,
    # decorations, maximise). xfwm4 is used when available.
    if not a.no_wm:
        start_wm(st, name)
    if a.command:
        launch(st, name, a.command)
    print(json.dumps({"name": name, "display": f":{display}", "size": [w, h]}))


def cmd_run(a):
    st = load_state(a.name)
    if not a.command:
        die("nothing to run")
    pid = launch(st, a.name, a.command)
    print(json.dumps({"pid": pid}))


def cmd_stop(a):
    st = load_state(a.name)
    for pid in st.get("programs", []) + [st.get("xvfb")]:
        if pid and alive(pid):
            try:
                os.killpg(pid, signal.SIGTERM)
            except OSError:
                pass
    time.sleep(0.5)
    for pid in st.get("programs", []) + [st.get("xvfb")]:
        if pid and alive(pid):
            try:
                os.killpg(pid, signal.SIGKILL)
            except OSError:
                pass
    os.remove(os.path.join(state_dir(a.name), "state.json"))
    print("stopped")


def cmd_status(a):
    st = load_state(a.name)
    st["xvfb_alive"] = alive(st["xvfb"])
    st["programs_alive"] = [p for p in st.get("programs", []) if alive(p)]
    st["wm_alive"] = has_wm(st)
    print(json.dumps(st))


def cmd_log(a):
    path = os.path.join(state_dir(a.name), "programs.log")
    try:
        with open(path, "rb") as f:
            lines = f.read().decode(errors="replace").splitlines()
    except FileNotFoundError:
        lines = []
    print("\n".join(lines[-a.lines :]))


def cmd_shot(a):
    st = load_state(a.name)
    out = a.out or os.path.join(state_dir(a.name), f"shot-{int(time.time() * 1000)}.png")
    out = os.path.abspath(out)
    vf = []
    if a.crop:
        x, y, w, h = (int(v) for v in a.crop.split(","))
        vf = ["-vf", f"crop={w}:{h}:{x}:{y}"]
    r = subprocess.run(
        ["ffmpeg", "-loglevel", "error", "-y", "-f", "x11grab",
         "-video_size", f"{st['width']}x{st['height']}", "-i", f":{st['display']}",
         "-frames:v", "1", *vf, out],
        capture_output=True,
    )
    if r.returncode != 0:
        die("screenshot failed: " + r.stderr.decode(errors="replace"))
    print(out)


# ---------------------------------------------------------------- X input


class X:
    def __init__(self, display):
        self.xlib = ctypes.cdll.LoadLibrary(ctypes.util.find_library("X11") or "libX11.so.6")
        self.xtst = ctypes.cdll.LoadLibrary(ctypes.util.find_library("Xtst") or "libXtst.so.6")
        self.xlib.XOpenDisplay.restype = ctypes.c_void_p
        self.xlib.XOpenDisplay.argtypes = [ctypes.c_char_p]
        self.xlib.XStringToKeysym.restype = ctypes.c_ulong
        self.xlib.XStringToKeysym.argtypes = [ctypes.c_char_p]
        self.xlib.XKeysymToKeycode.restype = ctypes.c_ubyte
        self.xlib.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        self.xlib.XFlush.argtypes = [ctypes.c_void_p]
        self.xlib.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
        self.xlib.XGetKeyboardMapping.restype = ctypes.POINTER(ctypes.c_ulong)
        self.xlib.XGetKeyboardMapping.argtypes = [
            ctypes.c_void_p, ctypes.c_ubyte, ctypes.c_int, ctypes.POINTER(ctypes.c_int)]
        self.xlib.XFree.argtypes = [ctypes.c_void_p]
        self.xlib.XCloseDisplay.argtypes = [ctypes.c_void_p]
        self.xlib.XDefaultRootWindow.restype = ctypes.c_ulong
        self.xlib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        self.xlib.XQueryPointer.argtypes = [
            ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong),
            ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_int),
            ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_uint)]
        self.xlib.XSetInputFocus.argtypes = [
            ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
        self.xlib.XRaiseWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        self.xlib.XInternAtom.restype = ctypes.c_ulong
        self.xlib.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
        self.xlib.XGetSelectionOwner.restype = ctypes.c_ulong
        self.xlib.XGetSelectionOwner.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        self.xtst.XTestFakeMotionEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
        self.xtst.XTestFakeButtonEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.xtst.XTestFakeKeyEvent.argtypes = [
            ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.d = self.xlib.XOpenDisplay(f":{display}".encode())
        if not self.d:
            die(f"cannot open display :{display}")

    def flush(self):
        self.xlib.XSync(self.d, 0)

    def focus_under_pointer(self):
        """Click-to-focus, as a window manager would do: give keyboard focus
        to the top-level window under the pointer when there is no window
        manager on the virtual desktop."""
        if getattr(self, "has_wm", False):
            return
        root = self.xlib.XDefaultRootWindow(self.d)
        r, child = ctypes.c_ulong(), ctypes.c_ulong()
        rx, ry, wx, wy = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
        mask = ctypes.c_uint()
        self.xlib.XQueryPointer(self.d, root, ctypes.byref(r), ctypes.byref(child),
                                ctypes.byref(rx), ctypes.byref(ry), ctypes.byref(wx),
                                ctypes.byref(wy), ctypes.byref(mask))
        if child.value:
            self.xlib.XRaiseWindow(self.d, child.value)
            # RevertToParent = 2, CurrentTime = 0
            self.xlib.XSetInputFocus(self.d, child.value, 2, 0)
            self.flush()

    def move(self, x, y):
        self.xtst.XTestFakeMotionEvent(self.d, -1, int(x), int(y), 0)
        self.flush()

    def button(self, b, down):
        self.xtst.XTestFakeButtonEvent(self.d, b, 1 if down else 0, 0)
        self.flush()

    def keysym(self, name):
        alias = {
            "ctrl": "Control_L", "control": "Control_L", "shift": "Shift_L", "alt": "Alt_L",
            "super": "Super_L", "meta": "Super_L", "enter": "Return", "return": "Return",
            "esc": "Escape", "escape": "Escape", "del": "Delete", "delete": "Delete",
            "backspace": "BackSpace", "tab": "Tab", "space": "space", "up": "Up",
            "down": "Down", "left": "Left", "right": "Right", "pageup": "Prior",
            "pagedown": "Next", "home": "Home", "end": "End", "insert": "Insert",
            "plus": "plus", "minus": "minus", "equal": "equal",
        }
        n = alias.get(name.lower(), name)
        if len(n) == 1 and n.isalpha():
            n = n.lower()
        ks = self.xlib.XStringToKeysym(n.encode())
        if ks == 0:
            die(f"unknown key `{name}`")
        return ks

    def keycode(self, ks):
        kc = self.xlib.XKeysymToKeycode(self.d, ks)
        if kc == 0:
            die(f"key not on the keyboard (keysym {ks:#x})")
        return kc

    def needs_shift(self, kc, ks):
        n = ctypes.c_int(0)
        syms = self.xlib.XGetKeyboardMapping(self.d, kc, 1, ctypes.byref(n))
        try:
            return n.value > 1 and syms[0] != ks and syms[1] == ks
        finally:
            self.xlib.XFree(syms)

    def key(self, kc, down):
        self.xtst.XTestFakeKeyEvent(self.d, kc, 1 if down else 0, 0)
        self.flush()

    def combo(self, combo):
        parts = [p for p in combo.split("+") if p] if combo != "+" else ["plus"]
        codes = [self.keycode(self.keysym(p)) for p in parts]
        for c in codes:
            self.key(c, True)
            time.sleep(0.02)
        time.sleep(0.03)
        for c in reversed(codes):
            self.key(c, False)
            time.sleep(0.02)

    def type_char(self, ch):
        special = {" ": "space", "\n": "Return", "\t": "Tab"}
        if ch in special:
            ks = self.keysym(special[ch])
        else:
            ks = self.xlib.XStringToKeysym(f"U{ord(ch):04X}".encode()) if ord(ch) > 127 else 0
            if ord(ch) <= 127:
                ks = ord(ch)
        kc = self.keycode(ks)
        shift = self.needs_shift(kc, ks)
        sk = self.keycode(self.keysym("Shift_L"))
        if shift:
            self.key(sk, True)
        self.key(kc, True)
        self.key(kc, False)
        if shift:
            self.key(sk, False)
        time.sleep(0.012)

    def close(self):
        self.xlib.XCloseDisplay(self.d)


BUTTONS = {"left": 1, "middle": 2, "right": 3}


def with_x(a, fn):
    st = load_state(a.name)
    x = X(st["display"])
    # With a window manager running, it handles click-to-focus (and the
    # window under the pointer is its frame, not the client): never steal
    # focus ourselves.
    x.has_wm = has_wm(st)
    try:
        fn(x)
    finally:
        x.close()
    # Give the application a moment to process and redraw before the next
    # command (typically a screenshot).
    time.sleep(a.settle)


def mods_down(x, mods, down):
    if not mods:
        return
    for m in mods.split("+"):
        x.key(x.keycode(x.keysym(m)), down)


def cmd_move(a):
    with_x(a, lambda x: x.move(a.x, a.y))


def cmd_click(a):
    def f(x):
        x.move(a.x, a.y)
        x.focus_under_pointer()
        time.sleep(0.05)
        mods_down(x, a.mods, True)
        for _ in range(2 if a.double else 1):
            x.button(BUTTONS[a.button], True)
            time.sleep(0.04)
            x.button(BUTTONS[a.button], False)
            time.sleep(0.06)
        mods_down(x, a.mods, False)

    with_x(a, f)


def cmd_down(a):
    def f(x):
        x.move(a.x, a.y)
        x.focus_under_pointer()
        time.sleep(0.05)
        x.button(BUTTONS[a.button], True)

    with_x(a, f)


def cmd_up(a):
    def f(x):
        x.move(a.x, a.y)
        time.sleep(0.05)
        x.button(BUTTONS[a.button], False)

    with_x(a, f)


def cmd_drag(a):
    def f(x):
        x.move(a.x1, a.y1)
        x.focus_under_pointer()
        time.sleep(0.05)
        mods_down(x, a.mods, True)
        x.button(BUTTONS[a.button], True)
        time.sleep(0.08)
        for i in range(1, a.steps + 1):
            t = i / a.steps
            x.move(a.x1 + (a.x2 - a.x1) * t, a.y1 + (a.y2 - a.y1) * t)
            time.sleep(0.016)
        time.sleep(0.08)
        x.button(BUTTONS[a.button], False)
        mods_down(x, a.mods, False)

    with_x(a, f)


def cmd_scroll(a):
    def f(x):
        x.move(a.x, a.y)
        time.sleep(0.05)
        b = 4 if a.amount > 0 else 5
        for _ in range(abs(int(a.amount))):
            x.button(b, True)
            x.button(b, False)
            time.sleep(0.03)

    with_x(a, f)


def cmd_key(a):
    def f(x):
        x.focus_under_pointer()
        for c in a.combos:
            x.combo(c)
            time.sleep(0.05)

    with_x(a, f)


def cmd_hold(a):
    def f(x):
        x.focus_under_pointer()
        kc = x.keycode(x.keysym(a.key))
        x.key(kc, True)
        time.sleep(a.seconds)
        x.key(kc, False)

    with_x(a, f)


def cmd_type(a):
    def f(x):
        x.focus_under_pointer()
        for c in a.text:
            x.type_char(c)

    with_x(a, f)


# ---------------------------------------------------------------- self test

PROBE_READY = "probe: ready"


def cmd_probe(a):
    """A bare X11 window that prints the input it receives (`button N`,
    `key NAME STATE`, `focus`), one line per event, for `selftest`."""
    xlib = ctypes.cdll.LoadLibrary(ctypes.util.find_library("X11"))
    xlib.XOpenDisplay.restype = ctypes.c_void_p
    xlib.XOpenDisplay.argtypes = [ctypes.c_char_p]
    xlib.XDefaultRootWindow.restype = ctypes.c_ulong
    xlib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    xlib.XCreateSimpleWindow.restype = ctypes.c_ulong
    xlib.XCreateSimpleWindow.argtypes = [
        ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint,
        ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_ulong]
    xlib.XSelectInput.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_long]
    xlib.XStoreName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_char_p]
    xlib.XMapWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    xlib.XPending.argtypes = [ctypes.c_void_p]
    xlib.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    xlib.XLookupKeysym.restype = ctypes.c_ulong
    xlib.XLookupKeysym.argtypes = [ctypes.c_void_p, ctypes.c_int]
    xlib.XKeysymToString.restype = ctypes.c_char_p
    xlib.XKeysymToString.argtypes = [ctypes.c_ulong]
    xlib.XFlush.argtypes = [ctypes.c_void_p]
    d = xlib.XOpenDisplay(None)
    if not d:
        die("probe: cannot open the display")
    root = xlib.XDefaultRootWindow(d)
    w = xlib.XCreateSimpleWindow(d, root, 0, 0, a.width, a.height, 0, 0, 0x336699)
    # KeyPress | ButtonPress | StructureNotify | FocusChange
    xlib.XSelectInput(d, w, (1 << 0) | (1 << 2) | (1 << 17) | (1 << 21))
    xlib.XStoreName(d, w, b"vdesk probe")
    xlib.XMapWindow(d, w)
    xlib.XFlush(d)
    # XEvent is a union of 24 longs. XKeyEvent/XButtonEvent (LP64): type at 0,
    # state at 80, keycode/button at 84.
    ev = (ctypes.c_long * 24)()
    raw = ctypes.cast(ev, ctypes.POINTER(ctypes.c_uint8))

    def u32(off):
        return int.from_bytes(bytes(raw[off:off + 4]), "little")

    def say(line):
        print(line, flush=True)

    while True:
        if not xlib.XPending(d):
            time.sleep(0.01)
            continue
        xlib.XNextEvent(d, ev)
        kind = u32(0)
        if kind == 19:  # MapNotify
            say(PROBE_READY)
        elif kind == 4:  # ButtonPress
            say(f"button {u32(84)}")
        elif kind == 9:  # FocusIn
            say("focus")
        elif kind == 2:  # KeyPress
            name = xlib.XKeysymToString(xlib.XLookupKeysym(ev, 0)) or b"?"
            say(f"key {name.decode()} {u32(80)}")


def selftest_round(use_wm):
    """One private desktop: returns a list of problems (empty when keys and
    clicks reached the probe window)."""
    import argparse as ap
    name = f"selftest-{os.getpid()}-{'wm' if use_wm else 'nowm'}"
    me = [sys.executable, os.path.abspath(__file__)]
    w, h = 640, 480
    subprocess.run([*me, "--name", name, "start", "--size", f"{w}x{h}",
                    *([] if use_wm else ["--no-wm"]), "--", *me, "probe",
                    "--width", str(w - 40), "--height", str(h - 60)],
                   check=True, stdout=subprocess.DEVNULL)
    log = os.path.join(state_dir(name), "programs.log")

    def lines():
        try:
            with open(log, "rb") as f:
                return f.read().decode(errors="replace").splitlines()
        except FileNotFoundError:
            return []

    def drive(*args):
        subprocess.run([*me, "--name", name, *args], check=True, stdout=subprocess.DEVNULL)

    problems = []
    try:
        st = load_state(name)
        if use_wm and not has_wm(st):
            problems.append("the window manager did not start")
        for _ in range(100):
            if PROBE_READY in lines():
                break
            time.sleep(0.05)
        else:
            return problems + ["the probe window did not appear"]
        drive("click", str(w // 2), str(h // 2))
        drive("key", "ctrl+k")
        drive("type", "Ok")
        got = lines()
        # Without a window manager or vdesk's own click-to-focus, the X server
        # leaves focus at PointerRoot: a bare window still sees key presses,
        # but winit ignores keys until its window got FocusIn (the editor
        # bug this check guards against).
        if "focus" not in got:
            problems.append("the window never got keyboard focus (FocusIn)")
        if "button 1" not in got:
            problems.append("the click did not reach the window")
        keys = [ln.split()[1:] for ln in got if ln.startswith("key ")]
        # ControlMask = 4, ShiftMask = 1
        if not any(k[0] == "k" and int(k[1]) & 4 for k in keys):
            problems.append("ctrl+k did not reach the window")
        typed = [k[0] for k in keys if k[0] != "Shift_L" and not int(k[1]) & 4]
        if typed[-2:] != ["o", "k"] or not any(k[0] == "o" and int(k[1]) & 1 for k in keys):
            problems.append(f"typing `Ok` reached the window as {typed}")
        if problems:
            problems.append("probe saw: " + " | ".join(got))
        return problems
    finally:
        cmd_stop(ap.Namespace(name=name))


def cmd_selftest(a):
    import shutil
    if not shutil.which("Xvfb"):
        print("vdesk selftest: skipped (Xvfb is not installed)")
        sys.exit(77)
    rounds = [False]
    if shutil.which("xfwm4"):
        rounds.insert(0, True)
    failed = False
    for use_wm in rounds:
        label = "with xfwm4" if use_wm else "without a window manager"
        problems = selftest_round(use_wm)
        print(f"vdesk selftest {label}: {'ok' if not problems else 'FAILED'}")
        for p in problems:
            print(f"  {p}")
        failed |= bool(problems)
    sys.exit(1 if failed else 0)


def main():
    p = argparse.ArgumentParser(prog="vdesk", description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--name", default=os.environ.get("VDESK_NAME", "default"))
    p.add_argument("--settle", type=float, default=0.35,
                   help="seconds to wait after input (default 0.35)")
    sub = p.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("start")
    s.add_argument("--size", default="1600x900")
    s.add_argument("--no-wm", action="store_true", help="do not start a window manager")
    s.add_argument("command", nargs=argparse.REMAINDER)
    s.set_defaults(fn=cmd_start)

    s = sub.add_parser("run")
    s.add_argument("command", nargs=argparse.REMAINDER)
    s.set_defaults(fn=cmd_run)

    s = sub.add_parser("stop")
    s.set_defaults(fn=cmd_stop)
    s = sub.add_parser("status")
    s.set_defaults(fn=cmd_status)
    s = sub.add_parser("log")
    s.add_argument("--lines", type=int, default=40)
    s.set_defaults(fn=cmd_log)

    s = sub.add_parser("shot")
    s.add_argument("--out")
    s.add_argument("--crop")
    s.set_defaults(fn=cmd_shot)

    s = sub.add_parser("move")
    s.add_argument("x", type=float)
    s.add_argument("y", type=float)
    s.set_defaults(fn=cmd_move)

    for nm, fn in (("click", cmd_click), ("down", cmd_down), ("up", cmd_up)):
        s = sub.add_parser(nm)
        s.add_argument("x", type=float)
        s.add_argument("y", type=float)
        s.add_argument("--button", default="left", choices=BUTTONS)
        if nm == "click":
            s.add_argument("--double", action="store_true")
            s.add_argument("--mods")
        s.set_defaults(fn=fn)

    s = sub.add_parser("drag")
    for c in ("x1", "y1", "x2", "y2"):
        s.add_argument(c, type=float)
    s.add_argument("--button", default="left", choices=BUTTONS)
    s.add_argument("--steps", type=int, default=12)
    s.add_argument("--mods")
    s.set_defaults(fn=cmd_drag)

    s = sub.add_parser("scroll")
    s.add_argument("x", type=float)
    s.add_argument("y", type=float)
    s.add_argument("amount", type=int)
    s.set_defaults(fn=cmd_scroll)

    s = sub.add_parser("key")
    s.add_argument("combos", nargs="+")
    s.set_defaults(fn=cmd_key)

    s = sub.add_parser("hold")
    s.add_argument("key")
    s.add_argument("seconds", type=float)
    s.set_defaults(fn=cmd_hold)

    s = sub.add_parser("type")
    s.add_argument("text")
    s.set_defaults(fn=cmd_type)

    s = sub.add_parser("selftest")
    s.set_defaults(fn=cmd_selftest)

    s = sub.add_parser("probe")
    s.add_argument("--width", type=int, default=600)
    s.add_argument("--height", type=int, default=420)
    s.set_defaults(fn=cmd_probe)

    a = p.parse_args()
    if getattr(a, "command", None) and a.command[:1] == ["--"]:
        a.command = a.command[1:]
    a.fn(a)


if __name__ == "__main__":
    main()
