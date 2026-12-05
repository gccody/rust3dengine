#!/bin/sh
# Runs the same camera flythrough in Godot 4.3 (the original tutorial project)
# and in Ember (this port) on the GPU, inside a private headless Wayland
# compositor (cage), and prints one BENCH line per run. Nothing appears on
# your desktop.
#
#   projects/brackeys3d/tools/bench.sh <godot-binary> <upstream 3d_game dir> [runs]
#
# Needs: cage (wlroots, Vulkan renderer), a release ember-player
# (cargo build --release -p ember-runtime --bin ember-player), and a Godot 4.3
# binary. The Godot project gets tools/godot/bench.gd as an autoload in a
# temporary copy; the Ember project runs scenes/benchmark.scene.ron with vsync
# off from a temporary copy. Both engines present through Xwayland (X11),
# where both can disable vsync; Godot cannot on wlroots' Wayland.
set -eu

GODOT=$(readlink -f "$1")
UPSTREAM=$(readlink -f "$2")
RUNS=${3:-3}
HERE=$(dirname "$(readlink -f "$0")")
PROJECT=$(dirname "$HERE")
ROOT=$(dirname "$(dirname "$PROJECT")")
PLAYER="$ROOT/target/release/ember-player"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

[ -x "$PLAYER" ] || { echo "build the player first: cargo build --release -p ember-runtime --bin ember-player"; exit 1; }
[ -f "$UPSTREAM/project.godot" ] || { echo "$UPSTREAM has no project.godot"; exit 1; }

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
compositor() {
    WLR_BACKENDS=headless WLR_RENDERER=vulkan WLR_HEADLESS_OUTPUTS=1 WLR_LIBINPUT_NO_DEVICES=1 \
        timeout 300 cage -- "$@" || true
}

# Godot: a copy of the tutorial project with the benchmark autoload.
cp -r "$UPSTREAM" "$TMP/godot"
cp "$HERE/godot/bench.gd" "$TMP/godot/bench.gd"
printf '\n[autoload]\n\nBench="*res://bench.gd"\n' >> "$TMP/godot/project.godot"
"$GODOT" --headless --path "$TMP/godot" --editor --quit-after 2 > "$TMP/import.log" 2>&1 || true

# Ember: a copy of this project that starts in the benchmark scene, vsync off.
cp -r "$PROJECT" "$TMP/ember"
rm -rf "$TMP/ember/.ember"
sed -i 's|startup_scene: "scenes/main.scene.ron"|startup_scene: "scenes/benchmark.scene.ron"|; s|vsync: true|vsync: false|' \
    "$TMP/ember/ember.project.ron"

i=1
while [ "$i" -le "$RUNS" ]; do
    compositor "$GODOT" --display-driver x11 --path "$TMP/godot" -- --bench=1200 > "$TMP/godot.log" 2>&1
    grep -o "BENCH.*" "$TMP/godot.log" || { echo "godot run failed:"; tail -20 "$TMP/godot.log"; }
    compositor env -u WAYLAND_DISPLAY "$PLAYER" --project "$TMP/ember" > "$TMP/ember.log" 2>&1
    grep -o "BENCH.*" "$TMP/ember.log" || { echo "ember run failed:"; tail -20 "$TMP/ember.log"; }
    i=$((i + 1))
done
