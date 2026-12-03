#!/usr/bin/env python3
"""Builds the editor and player for distributing games.

A release build embeds absolute source paths of the build machine in panic
messages and backtraces: the engine checkout, the cargo registry under
CARGO_HOME and the developer's home directory. Crash reports scrub known
layouts at run time (crates/ember-runtime/src/crash.rs), but the binary
itself should not carry them either. This script runs `cargo build
--release` with `--remap-path-prefix` for each of those directories, in a
separate target directory (target/dist) so the remapped build does not
invalidate the normal release build's cache.

Export games from the editor this builds (target/dist/release/ember-editor),
which ships the player binary next to it:

    python3 tools/build_dist.py
    target/dist/release/ember-editor export --project <game> --out dist/<game>

Options: --dry-run prints the command and environment instead of running it;
extra arguments after `--` go to cargo.
"""

import os
import shlex
import subprocess
import sys
from pathlib import Path


def remaps(workspace: Path, cargo_home: Path, home: Path) -> list[str]:
    """The remapping flags, least specific first: rustc applies the last
    matching one, so the workspace (often inside the home directory) wins."""
    pairs = [(home, "~"), (cargo_home, "<cargo>"), (workspace, "<ember>")]
    return [f"--remap-path-prefix={src}={dst}" for src, dst in pairs if str(src) not in ("", "/")]


def main(argv: list[str]) -> int:
    dry_run = "--dry-run" in argv
    extra = argv[argv.index("--") + 1:] if "--" in argv else []
    workspace = Path(__file__).resolve().parent.parent
    home = Path.home()
    cargo_home = Path(os.environ.get("CARGO_HOME") or home / ".cargo").resolve()
    flags = remaps(workspace, cargo_home, home)
    env = dict(os.environ)
    existing = env.get("RUSTFLAGS", "").strip()
    # Paths with spaces cannot go through RUSTFLAGS (split on whitespace);
    # CARGO_ENCODED_RUSTFLAGS separates flags with 0x1f instead.
    encoded = [f for f in existing.split() if f] + flags
    env.pop("RUSTFLAGS", None)
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(encoded)
    # Tells crash.rs not to embed the checkout path it would otherwise use
    # to scrub reports (nothing is left to scrub in this build).
    env["EMBER_REMAPPED_BUILD"] = "1"
    cmd = [
        "cargo", "build", "--release",
        "-p", "ember-editor", "-p", "ember-runtime",
        "--target-dir", str(workspace / "target" / "dist"),
    ] + extra
    if dry_run:
        print("CARGO_ENCODED_RUSTFLAGS (one per line):")
        for f in encoded:
            print(f"  {f}")
        print(" ".join(shlex.quote(c) for c in cmd))
        return 0
    result = subprocess.run(cmd, cwd=workspace, env=env, check=False)
    if result.returncode == 0:
        print(f"built {workspace / 'target' / 'dist' / 'release'}; export games with its ember-editor")
    return result.returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
