#!/usr/bin/env python3
"""Builds a self-contained Ember editor folder for distribution.

People who download the editor must be able to export games for every
system without installing Rust. This script builds, with cargo's `dist`
profile (release + whole-program LTO, no debug info; the symbol table stays
so crash-report backtraces name functions; see the root Cargo.toml), the editor, `ember-ctl` and an `ember-player` for every target
this machine can build, and lays them out the way the editor's export code
looks for them (`ember_runtime::export_targets::player_candidates`):

    dist/ember-<version>-<os>/
        ember-editor[.exe]          the editor
        ember-ctl[.exe]             command-line RPC client
        players/linux/ember-player
        players/windows/ember-player.exe
        docs/                       Help menu pages (getting started, API)
        editors/ember-spark-<v>.vsix  VS Code extension for Spark (docs/editor-setup.md)
        README.txt
        dist-info.json              what was built, sizes, build markers

Targets: the host system always; Windows from Linux or macOS through the
`x86_64-pc-windows-gnu` Rust target and MinGW-w64.

`--os windows` on Linux or macOS cross-builds the editor package itself for
Windows (`dist/ember-<version>-windows/` with `ember-editor.exe`, `ember-ctl.exe`
and the same players: Windows, plus the build machine's own), so one Linux
machine produces the downloads for both systems. A missing Rust target is
added with rustup only when you agree: pass --install-targets, or answer
the question when running in a terminal. MinGW must be installed: `sudo apt
install gcc-mingw-w64-x86-64`. macOS players need Apple's SDK and only
build on a Mac. A target that cannot be built is skipped with the reason
(or fails the run with --require).

Builds go to `target/dist-build` (their own cargo target folder, so they
never invalidate the development build). The finished folder is assembled
next to the output as a temporary sibling, checked, and only then swapped
into place: a failed run leaves the previous dist folder untouched.

Release builds embed absolute source paths of the build machine in panic
messages; every build here runs with `--remap-path-prefix` for the
checkout, the cargo registry and the home directory, so the shipped
binaries carry none (crates/ember-runtime/src/crash.rs). The flags are
added to any RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS you set, or to the
`build.rustflags` of your cargo configuration.

Usage:

    python3 tools/build_dist.py                     # build + assemble
    python3 tools/build_dist.py --targets linux     # host player only
    python3 tools/build_dist.py --require windows   # fail if Windows can't build
    python3 tools/build_dist.py --os windows        # Windows editor package (cross-built)
    python3 tools/build_dist.py --install-targets   # rustup target add as needed
    python3 tools/build_dist.py --out /tmp/ember    # another output folder
    python3 tools/build_dist.py --layout            # print the plan as JSON
    python3 tools/build_dist.py --dry-run           # print commands only

Extra arguments after `--` go to every cargo invocation. Needs Python 3.7+.
"""

from __future__ import annotations

import importlib.util
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

PROFILE = "dist"
WINDOWS_TRIPLE = "x86_64-pc-windows-gnu"
MINGW_LINKER = "x86_64-w64-mingw32-gcc"
# Docs that are about the engine's own development, not for users.
INTERNAL_DOCS = {"backlog.md", "games-report.md"}
MARKER_PREFIX = b"EMBER-BUILD-INFO{"
DIST_INFO = "dist-info.json"
# Player targets this script knows (macOS only builds on a Mac).
KNOWN_TARGETS = ("linux", "windows", "macos")
# The cargo target folder of dist builds, below the workspace.
TARGET_DIR = ("target", "dist-build")


class DistError(Exception):
    """A problem to report in one plain line, without a traceback."""


def remaps(workspace: Path, cargo_home: Path, home: Path) -> list[str]:
    """The remapping flags, least specific first: rustc applies the last
    matching one, so the workspace (often inside the home directory) wins."""
    pairs = [(home, "~"), (cargo_home, "<cargo>"), (workspace, "<ember>")]
    return [f"--remap-path-prefix={src}={dst}" for src, dst in pairs if str(src) not in ("", "/")]


def host_os() -> str:
    """The export-target name of this machine: linux, windows or macos."""
    system = platform.system().lower()
    return {"darwin": "macos", "windows": "windows"}.get(system, "linux")


def exe_suffix(os_name: str) -> str:
    return ".exe" if os_name == "windows" else ""


def workspace_version(workspace: Path) -> str:
    """`version` of `[workspace.package]` in the root Cargo.toml."""
    text = (workspace / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"^\[workspace\.package\](.*?)(?=^\[)", text, re.S | re.M)
    match = re.search(r'^version\s*=\s*"([^"]+)"', section.group(1) if section else "", re.M)
    return match.group(1) if match else "0.0.0"


def player_path(out: Path, os_name: str) -> Path:
    """Where the editor looks for the player of `os_name` (see
    `export_targets::shipped_player_dir`)."""
    return out / "players" / os_name / f"ember-player{exe_suffix(os_name)}"


def parse_targets(text: str | None) -> list[str] | None:
    """The names of a --targets/--require list; unknown names are errors."""
    if text is None:
        return None
    names = [t.strip().lower() for t in text.split(",") if t.strip()]
    unknown = [t for t in names if t not in KNOWN_TARGETS]
    if unknown:
        raise DistError(f"unknown target {', '.join(unknown)}: choose from {', '.join(KNOWN_TARGETS)}")
    return names


def planned_targets(host: str, wanted: list[str] | None) -> list[str]:
    """Player targets to build, host first: the host and, away from Windows,
    Windows by cross-compiling."""
    candidates = [host] + (["windows"] if host != "windows" else [])
    if wanted is None:
        return candidates
    return [t for t in candidates if t in wanted]


def package_os(machine: str, wanted: str | None) -> str:
    """The system the editor package is for: this machine's, or Windows
    cross-built from Linux or macOS."""
    if wanted is None:
        return machine
    wanted = wanted.strip().lower()
    if wanted == machine or (wanted == "windows" and machine != "windows"):
        return wanted
    if wanted not in KNOWN_TARGETS:
        raise DistError(f"unknown --os {wanted}: choose from {', '.join(KNOWN_TARGETS)}")
    raise DistError(f"a {wanted} editor package cannot be built on {machine} "
                    f"(this machine builds {machine}" + (" and windows" if machine != "windows" else "") + ")")


def bin_dir(target_dir: Path, os_name: str, machine: str) -> Path:
    """Where cargo puts the `dist` binaries for `os_name` built on `machine`."""
    if os_name == machine:
        return target_dir / PROFILE
    return target_dir / WINDOWS_TRIPLE / PROFILE


def layout(out: Path, host: str, targets: list[str]) -> dict:
    """The folder this script produces, as a JSON-able plan. `host` is the
    system the package runs on."""
    sfx = exe_suffix(host)
    return {
        "out": str(out),
        "host": host,
        "editor": str(out / f"ember-editor{sfx}"),
        "ctl": str(out / f"ember-ctl{sfx}"),
        "players": {t: str(player_path(out, t)) for t in targets},
        "docs": str(out / "docs"),
        "editors": str(out / "editors"),
    }


def run(cmd: list[str], cwd: Path, env: dict, dry_run: bool) -> None:
    print("+ " + " ".join(shlex.quote(c) for c in cmd), flush=True)
    if dry_run:
        return
    try:
        subprocess.run(cmd, cwd=cwd, env=env, check=True)
    except FileNotFoundError:
        hint = " Install Rust from https://rustup.rs and open a new terminal." if cmd[0] in ("cargo", "rustup") else ""
        raise DistError(f"`{cmd[0]}` was not found.{hint}") from None
    except subprocess.CalledProcessError as e:
        raise DistError(f"`{' '.join(cmd[:3])} ...` failed (exit code {e.returncode}); see its messages above") from None


def rustflags_setup(env: dict, flags: list[str]) -> list[str]:
    """Adds `flags` to the rustflags cargo would use anyway and returns the
    extra cargo arguments needed. Flags from CARGO_ENCODED_RUSTFLAGS or
    RUSTFLAGS are kept and extended (as CARGO_ENCODED_RUSTFLAGS, which
    allows spaces in paths); without either, the flags go in through
    `--config build.rustflags`, which cargo merges with the rustflags of its
    configuration files instead of replacing them. (A `target.<triple>.
    rustflags` setting still takes precedence over `build.rustflags`, as it
    always does in cargo.)"""
    if env.get("CARGO_ENCODED_RUSTFLAGS"):
        existing = [f for f in env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f") if f]
    elif env.get("RUSTFLAGS", "").strip():
        existing = env["RUSTFLAGS"].split()
    else:
        return ["--config", "build.rustflags=" + json.dumps(flags)]
    env.pop("RUSTFLAGS", None)
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(existing + flags)
    return []


def ask(question: str) -> bool:
    """Asks a yes/no question when a person is at the terminal."""
    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        return False
    try:
        return input(f"{question} [y/N] ").strip().lower() in ("y", "yes")
    except EOFError:
        return False


def installed_rust_targets() -> list[str] | None:
    rustup = shutil.which("rustup")
    if not rustup:
        return None
    out = subprocess.run([rustup, "target", "list", "--installed"], capture_output=True, text=True, check=False)
    return out.stdout.split() if out.returncode == 0 else None


def windows_blocker(install: bool, dry_run: bool) -> str | None:
    """Why Windows players cannot be built here (None when they can).
    A missing Rust target is added with rustup when `install` is set or the
    person at the terminal agrees; never silently."""
    targets = installed_rust_targets()
    if targets is None:
        return "rustup is not available to add the x86_64-pc-windows-gnu target"
    if WINDOWS_TRIPLE not in targets:
        question = (f"Windows players need the Rust target {WINDOWS_TRIPLE}. "
                    f"Run `rustup target add {WINDOWS_TRIPLE}` now?")
        if not (install or ask(question)):
            return (f"the Rust target is missing: run `rustup target add {WINDOWS_TRIPLE}` "
                    "or pass --install-targets")
        run(["rustup", "target", "add", WINDOWS_TRIPLE], Path.cwd(), dict(os.environ), dry_run)
    if not shutil.which(MINGW_LINKER):
        return ("MinGW-w64 is not installed: `sudo apt install gcc-mingw-w64-x86-64` (Debian, Ubuntu), "
                "`sudo dnf install mingw64-gcc` (Fedora), `sudo pacman -S mingw-w64-gcc` (Arch) "
                "or `brew install mingw-w64` (macOS)")
    return None


def build_marker(path: Path) -> dict | None:
    """The build marker `ember_runtime::build_info` embeds, as a dict."""
    data = path.read_bytes()
    at = data.find(MARKER_PREFIX)
    while at >= 0:
        end = data.find(b"}", at, at + 512)
        if end > 0:
            body = data[at + len(MARKER_PREFIX):end]
            try:
                fields = dict(p.split("=", 1) for p in body.decode("ascii").split(";"))
            except (UnicodeDecodeError, ValueError):
                fields = {}
            if "version" in fields and "profile" in fields:
                return fields
        at = data.find(MARKER_PREFIX, at + 1)
    return None


def executable_format(path: Path) -> str:
    head = path.read_bytes()[:4]
    if head == b"\x7fELF":
        return "linux"
    if head[:2] == b"MZ":
        return "windows"
    if head in (b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe"):
        return "macos"
    return "unknown"


def mib(n: int) -> str:
    return f"{n / 1048576:.1f} MB"


def readme(version: str, host: str, targets: list[str], skipped: dict[str, str]) -> str:
    sfx = exe_suffix(host)
    lines = [
        f"Ember {version} editor ({host})",
        "",
        f"Start the editor: ./ember-editor{sfx}" if host != "windows" else "Start the editor: ember-editor.exe",
        "Help > Getting Started opens docs/getting-started.md.",
        "",
        "Writing scripts in VS Code: install editors/ember-spark-*.vsix (or use",
        "Preferences > External script editor > Install the Spark extension). Other",
        "code editors: docs/editor-setup.md.",
        "",
        "File > Export Game makes a standalone game. Players for these systems come with",
        "this editor (in players/) and are found automatically:",
    ]
    lines += [f"  - {t}" for t in targets]
    for t, why in skipped.items():
        lines.append(f"  (no {t} player in this build: {why})")
    lines += [
        "",
        "From the command line:",
        f"  ember-editor{sfx} export --project <game folder> --out <folder> --target windows",
        "",
        "Exported games pause on Escape with a small Resume / Quit menu unless the game",
        "uses Escape itself (File > Project Settings changes that); see 'Exporting in",
        "detail' in docs/editor-reference.md.",
        "",
    ]
    return "\n".join(lines)


def package_vscode_extension(workspace: Path, out: Path) -> str:
    """Writes the Spark VS Code extension (`editors/vscode`, packaged by its
    own `package.py`, no network) into `out`; returns the .vsix path. Done
    in Python rather than by the built editor, which may be a Windows
    program on a Linux build machine."""
    script = workspace / "editors" / "vscode" / "package.py"
    spec = importlib.util.spec_from_file_location("ember_vscode_package", script)
    if spec is None or spec.loader is None:
        raise DistError(f"cannot load {script}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.build(str(out))


def is_dist_folder(path: Path) -> bool:
    """`path` holds an Ember dist folder (finished, or one left half-written
    by an older version of this script) that may be replaced."""
    editor = any((path / name).is_file() for name in ("ember-editor", "ember-editor.exe"))
    return (path / DIST_INFO).is_file() or (editor and (path / "players").is_dir())


def check_out(out: Path) -> None:
    """Refuses, before anything is built, an --out that exists and is not
    an Ember dist folder (it would be replaced)."""
    if out.is_file():
        raise DistError(f"{out} is a file; choose another --out")
    if out.exists() and any(out.iterdir()) and not is_dist_folder(out):
        raise DistError(f"{out} exists and is not an Ember dist folder; choose another --out")


def fill(stage: Path, workspace: Path, target_dir: Path, host: str, targets: list[str],
         skipped: dict[str, str], version: str, machine: str | None = None) -> dict:
    """Copies the built binaries and docs into the empty folder `stage` and
    checks the editor and every player; writes dist-info.json last and
    returns it. `host` is the system the package is for, `machine` the one
    that built it (the same by default)."""
    machine = machine or host
    plan = layout(stage, host, targets)
    sfx = exe_suffix(host)
    for name in ("ember-editor", "ember-ctl"):
        dst = stage / f"{name}{sfx}"
        shutil.copy2(bin_dir(target_dir, host, machine) / dst.name, dst)
        found = executable_format(dst)
        if found != host:
            raise DistError(f"{dst.name} is a {found} executable, not a {host} one")
    info = {"version": version, "host": host, "built_on": machine, "profile": PROFILE, "players": {},
            "skipped": skipped}
    for t in targets:
        src = bin_dir(target_dir, t, machine) / f"ember-player{exe_suffix(t)}"
        dst = Path(plan["players"][t])
        dst.parent.mkdir(parents=True)
        shutil.copy2(src, dst)
        found = executable_format(dst)
        if found != t:
            raise DistError(f"{src} is a {found} executable, not a {t} one")
        marker = build_marker(dst)
        if not marker or marker.get("assertions") != "false":
            raise DistError(f"{src} is not a release build (build marker: {marker})")
        info["players"][t] = {"path": dst.relative_to(stage).as_posix(), "bytes": dst.stat().st_size,
                              "build": marker}
    shutil.copytree(workspace / "docs", stage / "docs",
                    ignore=lambda d, names: [n for n in names if n in INTERNAL_DOCS])
    info["editors"] = [Path(package_vscode_extension(workspace, stage / "editors")).relative_to(stage).as_posix()]
    (stage / "README.txt").write_text(readme(version, host, targets, skipped), encoding="utf-8")
    info["editor_bytes"] = (stage / f"ember-editor{sfx}").stat().st_size
    # Last: a folder with dist-info.json is complete.
    (stage / DIST_INFO).write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    return info


def assemble(workspace: Path, target_dir: Path, out: Path, host: str, targets: list[str],
             skipped: dict[str, str], version: str, machine: str | None = None) -> dict:
    """Builds the dist folder as a temporary sibling of `out` and swaps it
    into place only when it is complete; until then (and if anything
    fails) the previous `out` stays as it was."""
    check_out(out)
    out.parent.mkdir(parents=True, exist_ok=True)
    stage = out.parent / f".{out.name}.partial"
    old = out.parent / f".{out.name}.old"
    for leftover in (stage, old):
        if leftover.exists():
            shutil.rmtree(leftover)
    stage.mkdir()
    try:
        info = fill(stage, workspace, target_dir, host, targets, skipped, version, machine)
    except BaseException:
        shutil.rmtree(stage, ignore_errors=True)
        raise
    if out.exists():
        out.rename(old)
    try:
        stage.rename(out)
    except OSError:
        if old.exists() and not out.exists():
            old.rename(out)
        raise
    if old.exists():
        shutil.rmtree(old, ignore_errors=True)
    return info


def main(argv: list[str]) -> int:
    extra = argv[argv.index("--") + 1:] if "--" in argv else []
    args = argv[:argv.index("--")] if "--" in argv else argv
    flags = {"--dry-run", "--layout", "--install-targets"}
    valued = {"--out", "--targets", "--require", "--os"}
    i = 0
    while i < len(args):
        if args[i] in valued:
            i += 2
            continue
        if args[i] in ("-h", "--help"):
            print(__doc__)
            return 0
        if args[i] not in flags:
            raise DistError(f"unknown option {args[i]} (see --help)")
        i += 1

    def option(name: str) -> str | None:
        if name in args:
            i = args.index(name)
            if i + 1 >= len(args):
                raise DistError(f"{name} needs a value")
            return args[i + 1]
        return None

    dry_run = "--dry-run" in args
    workspace = Path(__file__).resolve().parent.parent
    machine = host_os()
    # The system the editor package is for; players are built for the
    # machine and, cross-compiled, for Windows either way.
    host = package_os(machine, option("--os"))
    version = workspace_version(workspace)
    out = Path(option("--out") or workspace / "dist" / f"ember-{version}-{host}").resolve()
    wanted_list = parse_targets(option("--targets"))
    required = parse_targets(option("--require")) or []
    targets = planned_targets(machine, wanted_list)
    if "--layout" in args:
        print(json.dumps(layout(out, host, targets), indent=2))
        return 0
    if host not in targets:
        raise DistError(f"the package's own target ({host}) is always built; it cannot be left out")
    check_out(out)

    skipped: dict[str, str] = {}
    if "windows" in targets and machine != "windows":
        why = windows_blocker("--install-targets" in args, dry_run)
        if why and host == "windows":
            raise DistError(f"a Windows editor package cannot be built here: {why}")
        if why:
            skipped["windows"] = why
            targets.remove("windows")
    if machine != "macos":
        skipped["macos"] = "macOS players can only be built on a Mac (Apple's SDK)"
    for t in required:
        if t not in targets:
            raise DistError(f"required target {t} cannot be built here: "
                            f"{skipped.get(t, 'not a target of this machine')}")

    home = Path.home()
    cargo_home = Path(os.environ.get("CARGO_HOME") or home / ".cargo").resolve()
    env = dict(os.environ)
    config = rustflags_setup(env, remaps(workspace, cargo_home, home))
    # Tells crash.rs not to embed the checkout path it would otherwise use
    # to scrub reports (nothing is left to scrub in this build).
    env["EMBER_REMAPPED_BUILD"] = "1"
    target_dir = workspace.joinpath(*TARGET_DIR)
    base = ["cargo", "build", "--profile", PROFILE, "--target-dir", str(target_dir)] + config
    editor = ["-p", "ember-editor", "--bin", "ember-editor", "--bin", "ember-ctl"]
    player = ["-p", "ember-runtime", "--bin", "ember-player"]
    cross = ["--target", WINDOWS_TRIPLE]
    if host == machine:
        run(base + editor + player + extra, workspace, env, dry_run)
        if "windows" in targets and machine != "windows":
            run(base + player + cross + extra, workspace, env, dry_run)
    else:
        # A Windows package from Linux or macOS: everything for Windows in
        # one build, plus this machine's own player.
        run(base + editor + player + cross + extra, workspace, env, dry_run)
        if machine in targets:
            run(base + player + extra, workspace, env, dry_run)
    if dry_run:
        print(json.dumps(layout(out, host, targets), indent=2))
        return 0
    info = assemble(workspace, target_dir, out, host, targets, skipped, version, machine)
    built_on = "" if host == machine else f" (built on {machine})"
    print(f"\nEmber {version} editor for {host}{built_on}: {out}")
    print(f"  editor            {mib(info['editor_bytes'])}")
    for t, p in info["players"].items():
        print(f"  players/{t:<9} {mib(p['bytes'])}  ({p['build'].get('profile')} profile, {p['build'].get('target')})")
    for t, why in skipped.items():
        print(f"  skipped {t}: {why}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except DistError as e:
        print(f"build_dist: {e}", file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        print("build_dist: interrupted", file=sys.stderr)
        sys.exit(130)
