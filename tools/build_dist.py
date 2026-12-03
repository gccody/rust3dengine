#!/usr/bin/env python3
"""Builds a self-contained Ember editor folder for distribution.

People who download the editor must be able to export games for every
system without installing Rust. This script builds, with cargo's `dist`
profile (release + whole-program LTO, no debug info, stripped; see the root
Cargo.toml), the editor, `ember-ctl` and an `ember-player` for every target
this machine can build, and lays them out the way the editor's export code
looks for them (`ember_runtime::export_targets::player_candidates`):

    dist/ember-<version>-<os>/
        ember-editor[.exe]          the editor
        ember-ctl[.exe]             command-line RPC client
        players/linux/ember-player
        players/windows/ember-player.exe
        docs/                       Help menu pages (getting started, API)
        README.txt
        dist-info.json              what was built, sizes, build markers

Targets: the host system always; Windows from Linux or macOS through the
`x86_64-pc-windows-gnu` Rust target and MinGW-w64 (the Rust target is
added with rustup when missing; MinGW must be installed: `sudo apt install
gcc-mingw-w64-x86-64`). macOS players need Apple's SDK and only build on a
Mac. A target that cannot be built is skipped with the reason (or fails the
run with --require).

Release builds embed absolute source paths of the build machine in panic
messages; every build here runs with `--remap-path-prefix` for the
checkout, the cargo registry and the home directory, so the shipped
binaries carry none (crates/ember-runtime/src/crash.rs).

Usage:

    python3 tools/build_dist.py                     # build + assemble
    python3 tools/build_dist.py --targets linux     # host player only
    python3 tools/build_dist.py --require windows   # fail if Windows can't build
    python3 tools/build_dist.py --out /tmp/ember    # another output folder
    python3 tools/build_dist.py --layout            # print the plan as JSON
    python3 tools/build_dist.py --dry-run           # print commands only

Extra arguments after `--` go to every cargo invocation.
"""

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


def planned_targets(host: str, wanted: list[str] | None) -> list[str]:
    """Player targets to build, host first: the host and, away from Windows,
    Windows by cross-compiling."""
    candidates = [host] + (["windows"] if host != "windows" else [])
    if wanted is None:
        return candidates
    return [t for t in candidates if t in wanted]


def layout(out: Path, host: str, targets: list[str]) -> dict:
    """The folder this script produces, as a JSON-able plan."""
    sfx = exe_suffix(host)
    return {
        "out": str(out),
        "host": host,
        "editor": str(out / f"ember-editor{sfx}"),
        "ctl": str(out / f"ember-ctl{sfx}"),
        "players": {t: str(player_path(out, t)) for t in targets},
        "docs": str(out / "docs"),
    }


def run(cmd: list[str], cwd: Path, env: dict, dry_run: bool) -> None:
    print("+ " + " ".join(shlex.quote(c) for c in cmd), flush=True)
    if not dry_run:
        subprocess.run(cmd, cwd=cwd, env=env, check=True)


def installed_rust_targets() -> list[str] | None:
    rustup = shutil.which("rustup")
    if not rustup:
        return None
    out = subprocess.run([rustup, "target", "list", "--installed"], capture_output=True, text=True, check=False)
    return out.stdout.split() if out.returncode == 0 else None


def windows_blocker(install: bool, dry_run: bool) -> str | None:
    """Why Windows players cannot be built here (None when they can);
    adds the Rust target with rustup when `install` is set."""
    targets = installed_rust_targets()
    if targets is None:
        return "rustup is not available to add the x86_64-pc-windows-gnu target"
    if WINDOWS_TRIPLE not in targets:
        if not install:
            return f"the Rust target is missing: run `rustup target add {WINDOWS_TRIPLE}`"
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
        "uses Escape itself; see 'Save and share' in docs/getting-started.md.",
        "",
    ]
    return "\n".join(lines)


def assemble(workspace: Path, target_dir: Path, out: Path, host: str, targets: list[str],
             skipped: dict[str, str], version: str) -> dict:
    """Copies the built binaries and docs into `out`; returns dist-info."""
    if out.exists():
        if not (out / DIST_INFO).is_file() and any(out.iterdir()):
            raise SystemExit(f"{out} exists and is not an Ember dist folder; choose another --out")
        shutil.rmtree(out)
    out.mkdir(parents=True)
    plan = layout(out, host, targets)
    host_bins = target_dir / PROFILE
    sfx = exe_suffix(host)
    for name in ("ember-editor", "ember-ctl"):
        shutil.copy2(host_bins / f"{name}{sfx}", out / f"{name}{sfx}")
    info = {"version": version, "host": host, "profile": PROFILE, "players": {}, "skipped": skipped}
    for t in targets:
        src = host_bins if t == host else target_dir / WINDOWS_TRIPLE / PROFILE
        src = src / f"ember-player{exe_suffix(t)}"
        dst = Path(plan["players"][t])
        dst.parent.mkdir(parents=True)
        shutil.copy2(src, dst)
        found = executable_format(dst)
        if found != t:
            raise SystemExit(f"{dst} is a {found} executable, not a {t} one")
        marker = build_marker(dst)
        if not marker or marker.get("assertions") != "false":
            raise SystemExit(f"{dst} is not a release build (build marker: {marker})")
        info["players"][t] = {"path": str(dst.relative_to(out)), "bytes": dst.stat().st_size, "build": marker}
    docs = out / "docs"
    shutil.copytree(workspace / "docs", docs, ignore=lambda d, names: [n for n in names if n in INTERNAL_DOCS])
    (out / "README.txt").write_text(readme(version, host, targets, skipped), encoding="utf-8")
    info["editor_bytes"] = (out / f"ember-editor{sfx}").stat().st_size
    (out / DIST_INFO).write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    return info


def main(argv: list[str]) -> int:
    extra = argv[argv.index("--") + 1:] if "--" in argv else []
    args = argv[:argv.index("--")] if "--" in argv else argv

    def option(name: str) -> str | None:
        if name in args:
            i = args.index(name)
            if i + 1 >= len(args):
                raise SystemExit(f"{name} needs a value")
            return args[i + 1]
        return None

    dry_run = "--dry-run" in args
    workspace = Path(__file__).resolve().parent.parent
    host = host_os()
    version = workspace_version(workspace)
    out = Path(option("--out") or workspace / "dist" / f"ember-{version}-{host}").resolve()
    wanted = option("--targets")
    wanted_list = [t.strip() for t in wanted.split(",")] if wanted else None
    required = [t.strip() for t in (option("--require") or "").split(",") if t.strip()]
    targets = planned_targets(host, wanted_list)
    if "--layout" in args:
        print(json.dumps(layout(out, host, targets), indent=2))
        return 0
    if host not in targets:
        raise SystemExit(f"the host target ({host}) is always built; it cannot be left out")

    skipped: dict[str, str] = {}
    if "windows" in targets and host != "windows":
        why = windows_blocker("--no-install" not in args, dry_run)
        if why:
            skipped["windows"] = why
            targets.remove("windows")
    if host != "macos":
        skipped["macos"] = "macOS players can only be built on a Mac (Apple's SDK)"
    for t in required:
        if t not in targets:
            raise SystemExit(f"required target {t} cannot be built here: {skipped.get(t, 'not a target of this machine')}")

    home = Path.home()
    cargo_home = Path(os.environ.get("CARGO_HOME") or home / ".cargo").resolve()
    env = dict(os.environ)
    existing = env.get("RUSTFLAGS", "").strip()
    # Paths with spaces cannot go through RUSTFLAGS (split on whitespace);
    # CARGO_ENCODED_RUSTFLAGS separates flags with 0x1f instead.
    encoded = [f for f in existing.split() if f] + remaps(workspace, cargo_home, home)
    env.pop("RUSTFLAGS", None)
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(encoded)
    # Tells crash.rs not to embed the checkout path it would otherwise use
    # to scrub reports (nothing is left to scrub in this build).
    env["EMBER_REMAPPED_BUILD"] = "1"
    target_dir = workspace / "target" / "dist"
    base = ["cargo", "build", "--profile", PROFILE, "--target-dir", str(target_dir)]
    run(base + ["-p", "ember-editor", "-p", "ember-runtime"] + extra, workspace, env, dry_run)
    if "windows" in targets and host != "windows":
        run(base + ["-p", "ember-runtime", "--bin", "ember-player", "--target", WINDOWS_TRIPLE] + extra,
            workspace, env, dry_run)
    if dry_run:
        print(json.dumps(layout(out, host, targets), indent=2))
        return 0
    info = assemble(workspace, target_dir, out, host, targets, skipped, version)
    print(f"\nEmber {version} editor for {host}: {out}")
    print(f"  editor            {mib(info['editor_bytes'])}")
    for t, p in info["players"].items():
        print(f"  players/{t:<9} {mib(p['bytes'])}  ({p['build'].get('profile')} profile, {p['build'].get('target')})")
    for t, why in skipped.items():
        print(f"  skipped {t}: {why}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
