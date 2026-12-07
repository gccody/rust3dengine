#!/bin/sh
# Runs Bevy's many_foxes stress test (tools/bevy/many_foxes_bench.rs, the
# upstream example plus a frame-time recorder) and this port
# (scenes/benchmark.scene.ron) on the GPU inside a private headless Wayland
# compositor (cage) at 1920x1080, vsync off, and prints the BENCH line of
# each run. Nothing appears on your desktop. Both engines present through
# Xwayland (X11).
#
#   projects/many_foxes/tools/bench.sh <bevy checkout (v0.20.1)> [runs] [fox counts...]
#
# Needs: cage and wlr-randr (wlroots, Vulkan renderer), a release
# ember-player (cargo build --release -p ember-runtime --bin ember-player).
# The Bevy example is copied into the checkout, registered in its
# Cargo.toml and built with Bevy's `stress-test` profile (release, fat LTO).
set -eu

BEVY=$(readlink -f "$1")
shift
RUNS=${1:-3}
[ $# -gt 0 ] && shift
COUNTS=${*:-1000}
HERE=$(dirname "$(readlink -f "$0")")
PROJECT=$(dirname "$HERE")
ROOT=$(dirname "$(dirname "$PROJECT")")
PLAYER="$ROOT/target/release/ember-player"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

[ -x "$PLAYER" ] || { echo "build the player first: cargo build --release -p ember-runtime --bin ember-player"; exit 1; }
[ -f "$BEVY/examples/stress_tests/many_foxes.rs" ] || { echo "$BEVY is not a Bevy checkout"; exit 1; }

# Bevy: the benchmark example next to the original.
# Copied only when it differs: a new timestamp alone relinks the example.
cmp -s "$HERE/bevy/many_foxes_bench.rs" "$BEVY/examples/stress_tests/many_foxes_bench.rs" ||
    cp "$HERE/bevy/many_foxes_bench.rs" "$BEVY/examples/stress_tests/"
grep -q 'name = "many_foxes_bench"' "$BEVY/Cargo.toml" || cat >> "$BEVY/Cargo.toml" <<'TOML'

[[example]]
name = "many_foxes_bench"
path = "examples/stress_tests/many_foxes_bench.rs"
doc-scrape-examples = false

[package.metadata.example.many_foxes_bench]
hidden = true
TOML
(cd "$BEVY" && cargo build --profile stress-test --example many_foxes_bench)
BEVY_BIN="$BEVY/target/stress-test/examples/many_foxes_bench"
# The binary finds Fox.glb under the checkout's assets/.
export BEVY_ASSET_ROOT="$BEVY"

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
# cage's headless output starts at 1280x720; switch it to 1920x1080 (the
# size Bevy's example asks for) before the game starts.
compositor() {
    WLR_BACKENDS=headless WLR_RENDERER=vulkan WLR_HEADLESS_OUTPUTS=1 WLR_LIBINPUT_NO_DEVICES=1 \
        timeout 600 cage -- sh -c 'wlr-randr --output HEADLESS-1 --custom-mode 1920x1080 >/dev/null 2>&1; exec env -u WAYLAND_DISPLAY "$@"' sh "$@" || true
}

for count in $COUNTS; do
    # Ember: a copy of this project that starts in the benchmark scene with
    # `count` foxes, vsync off.
    rm -rf "$TMP/ember"
    cp -r "$PROJECT" "$TMP/ember"
    rm -rf "$TMP/ember/.ember"
    sed -i 's|startup_scene: "scenes/main.scene.ron"|startup_scene: "scenes/benchmark.scene.ron"|; s|vsync: true|vsync: false|' \
        "$TMP/ember/ember.project.ron"
    sed -i "s|\"bench_frames\": Int(1000)|\"bench_frames\": Int(1000), \"count\": Int($count)|" \
        "$TMP/ember/scenes/benchmark.scene.ron"
    i=1
    while [ "$i" -le "$RUNS" ]; do
        echo "run $i ($count foxes)"
        compositor "$BEVY_BIN" --count "$count" --bench-frames 1000 > "$TMP/bevy.log" 2>&1
        grep -o "BENCH.*" "$TMP/bevy.log" || { echo "bevy run failed:"; tail -20 "$TMP/bevy.log"; }
        compositor "$PLAYER" --project "$TMP/ember" > "$TMP/ember.log" 2>&1
        grep -o "BENCH.*" "$TMP/ember.log" || { echo "ember run failed:"; tail -20 "$TMP/ember.log"; }
        i=$((i + 1))
    done
done
