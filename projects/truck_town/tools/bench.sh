#!/bin/sh
# Runs the Truck Town benchmark in Godot (the demo with tools/godot/bench.gd
# as an autoload) and in Ember (scenes/benchmark.scene.ron) on the GPU
# inside a private headless Wayland compositor (cage), and prints the BENCH
# lines of each run. Nothing appears on your desktop.
#
#   projects/truck_town/tools/bench.sh <godot-binary> <upstream 3d/truck_town dir> [runs]
#
# Needs: cage (wlroots, Vulkan renderer), a release ember-player
# (cargo build --release -p ember-runtime --bin ember-player) and Godot 4.7.
# Both runners play the same four stages (van, trailer, tow, traffic) for
# 3600 physics ticks each at 120 Hz with 64 vans in traffic. Extra
# arguments for Godot's runner can be passed in BENCH_ARGS (--ticks=N
# --traffic=N --stages=a,b).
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
[ -f "$UPSTREAM/vehicles/vehicle.gd" ] || { echo "$UPSTREAM is not the demo's 3d/truck_town"; exit 1; }

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
compositor() {
    WLR_BACKENDS=headless WLR_RENDERER=vulkan WLR_HEADLESS_OUTPUTS=1 WLR_LIBINPUT_NO_DEVICES=1 \
        timeout 1800 cage -- "$@" || true
}

# Godot: the demo plus the benchmark autoload, vsync off, imported once.
cp -r "$UPSTREAM" "$TMP/godot"
rm -rf "$TMP/godot/.godot"
cp "$HERE/godot/bench.gd" "$HERE/godot/bench_vehicle.gd" "$TMP/godot/"
printf '\n[autoload]\n\nBench="*res://bench.gd"\n' >> "$TMP/godot/project.godot"
sed -i 's|^\[display\]$|[display]\n\nwindow/vsync/vsync_mode=0|' "$TMP/godot/project.godot"
"$GODOT" --headless --path "$TMP/godot" --import > "$TMP/import.log" 2>&1 || true

# Ember: a copy of this project that starts in the benchmark scene, vsync off.
cp -r "$PROJECT" "$TMP/ember"
rm -rf "$TMP/ember/.ember"
sed -i 's|startup_scene: "scenes/main.scene.ron"|startup_scene: "scenes/benchmark.scene.ron"|; s|vsync: true|vsync: false|' \
    "$TMP/ember/ember.project.ron"

i=1
while [ "$i" -le "$RUNS" ]; do
    echo "run $i"
    compositor "$GODOT" --display-driver x11 --path "$TMP/godot" -- --bench ${BENCH_ARGS:-} > "$TMP/godot.log" 2>&1
    grep -o "BENCH.*" "$TMP/godot.log" || { echo "godot run failed:"; tail -20 "$TMP/godot.log"; }
    compositor env -u WAYLAND_DISPLAY "$PLAYER" --project "$TMP/ember" > "$TMP/ember.log" 2>&1
    grep -o "BENCH.*" "$TMP/ember.log" || { echo "ember run failed:"; tail -20 "$TMP/ember.log"; }
    i=$((i + 1))
done
