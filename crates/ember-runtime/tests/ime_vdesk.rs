//! The player's input-method policy against a real input method: runs
//! `tools/vdesk/ime_test.py`, which starts IBus (CangJie3 through its XIM
//! bridge) on a private vdesk desktop, plays a probe game with
//! `ember-player` and checks that keys reach the game while it is played,
//! compose (and commit) text while a script asked for text input, and reach
//! the game again afterwards.
//!
//! Ignored by default: it needs Xvfb, ffmpeg, D-Bus, IBus with
//! `ibus-table-cangjie3` and a GPU (or a software Vulkan driver), and takes
//! about ten seconds. Run it with
//! `cargo test -p ember-runtime --test ime_vdesk -- --ignored`; it passes
//! with a message when a requirement is missing.

use std::path::PathBuf;
use std::process::Command;

#[test]
#[ignore = "drives a real input method on a private X desktop (see the module docs)"]
fn a_real_input_method_composes_only_while_text_is_typed() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/vdesk/ime_test.py");
    let out = Command::new("python3")
        .arg(&script)
        .arg("--player")
        .arg(env!("CARGO_BIN_EXE_ember-player"))
        .output()
        .expect("python3 runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    match out.status.code() {
        Some(0) => {}
        Some(77) => eprintln!("skipping the IME test: {stderr}"),
        _ => panic!("ime_test.py failed:\n{stdout}\n{stderr}"),
    }
}
