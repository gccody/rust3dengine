#!/bin/sh
# Runs the TPS demo benchmark in Godot (the demo with tools/godot/bench.gd as
# an autoload, started with --bench) and in Ember (scenes/benchmark.scene.ron)
# on the GPU inside a private headless Wayland compositor (cage), and prints
# the BENCH lines of each run. Nothing appears on your desktop.
#
#   projects/tps_demo/tools/bench.sh <godot-binary> <tps-demo dir> [runs]
#
# Needs: cage (wlroots, Vulkan renderer), a release ember-player
# (cargo build --release -p ember-runtime --bin ember-player) and Godot 4.x.
# Both engines load the level with the demo's default settings (VoxelGI,
# SSAO, bloom, volumetric fog, shadows; 1280x720 windowed, vsync off), spawn
# the player and the robots, and fly a camera through the same six views,
# one step per frame, timing 1800 frames after 180 warm-up frames. Each
# engine imports first (Godot's --import, an untimed Ember run that fills
# its geometry cache).
#
# The demo is large (its import cache takes minutes to build), so the Godot
# copy lives in $BENCH_DIR (default ~/.cache/ember-ports/tps-bench-run) and is
# reused between runs; delete it to start over.
set -eu

GODOT=$(readlink -f "$1")
UPSTREAM=$(readlink -f "$2")
RUNS=${3:-3}
HERE=$(dirname "$(readlink -f "$0")")
PROJECT=$(dirname "$HERE")
ROOT=$(dirname "$(dirname "$PROJECT")")
PLAYER="$ROOT/target/release/ember-player"
WORK=${BENCH_DIR:-$HOME/.cache/ember-ports/tps-bench-run}
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

[ -x "$PLAYER" ] || { echo "build the player first: cargo build --release -p ember-runtime --bin ember-player"; exit 1; }
[ -f "$UPSTREAM/level/level.tscn" ] || { echo "$UPSTREAM is not Godot's tps-demo"; exit 1; }

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
compositor() {
    WLR_BACKENDS=headless WLR_RENDERER=vulkan WLR_HEADLESS_OUTPUTS=1 WLR_LIBINPUT_NO_DEVICES=1 \
        timeout 1800 cage -- "$@" || true
}

# Godot: the demo plus the benchmark autoload (after the demo's Settings
# autoload, which it reads), imported once.
if [ ! -f "$WORK/bench.gd" ]; then
    mkdir -p "$(dirname "$WORK")"
    rm -rf "$WORK"
    cp -r "$UPSTREAM" "$WORK"
    sed -i 's|^\(Settings=.*\)$|\1\nBench="*res://bench.gd"|' "$WORK/project.godot"
    grep -q '^Bench=' "$WORK/project.godot" || { echo "could not add the autoload"; exit 1; }
    cp "$HERE/godot/bench.gd" "$WORK/bench.gd"
    "$GODOT" --headless --path "$WORK" --import > "$TMP/import.log" 2>&1 || true
fi
cp "$HERE/godot/bench.gd" "$WORK/bench.gd"

# Ember: a copy of this project that starts in the benchmark scene, vsync off.
cp -r "$PROJECT" "$TMP/ember"
rm -rf "$TMP/ember/.ember"
sed -i 's|startup_scene: "scenes/level.scene.ron"|startup_scene: "scenes/benchmark.scene.ron"|; s|vsync: true|vsync: false|' \
    "$TMP/ember/ember.project.ron"
# One untimed run builds the geometry cache (.ember/cache: the generated
# levels of detail of core, structure and props), as Godot's --import does;
# otherwise the timed run would simplify the meshes in the background.
compositor env -u WAYLAND_DISPLAY "$PLAYER" --project "$TMP/ember" > "$TMP/ember-import.log" 2>&1

i=1
while [ "$i" -le "$RUNS" ]; do
    echo "run $i"
    compositor "$GODOT" --display-driver x11 --path "$WORK" -- --bench > "$TMP/godot.log" 2>&1
    grep -o "BENCH.*" "$TMP/godot.log" || { echo "godot run failed:"; tail -20 "$TMP/godot.log"; }
    compositor env -u WAYLAND_DISPLAY "$PLAYER" --project "$TMP/ember" > "$TMP/ember.log" 2>&1
    grep -o "BENCH.*" "$TMP/ember.log" || { echo "ember run failed:"; tail -20 "$TMP/ember.log"; }
    i=$((i + 1))
done
