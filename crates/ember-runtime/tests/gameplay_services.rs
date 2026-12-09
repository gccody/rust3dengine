//! Gameplay services under real game conditions: pausing with held keys,
//! zero-length frames, typed text in fixed steps, script-requested text
//! input, save files whose value types changed, slot metadata and
//! background commits, hot reload of the action map, contexts and
//! interactions from scripts, and the settings helper.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::input::Key;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::save::{
    MemorySaveBackend, SaveBackend, SaveData, SaveError, SaveValue, StoreKind,
};
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{EntityId, Script, World};
use ember_runtime::spark::Value;
use ember_runtime::text_input::ime_request;
use ember_runtime::{LogLevel, Simulation};

const DT: f64 = 1.0 / 60.0;

const ACTIONS: &str = r#"(
    version: 1,
    contexts: {
        "menu": (priority: 10, enabled: false),
    },
    actions: {
        "jump": (bindings: [Key(Space)]),
        "charge": (bindings: [Key(C)], interaction: Hold(time: 0.5)),
        "confirm": (bindings: [Key(Space)], context: "menu"),
    },
)"#;

fn pak(files: &[(&str, &str)]) -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    for (p, text) in files {
        w.add(p, text.as_bytes().to_vec()).unwrap();
    }
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn probe_scene() -> SceneFile {
    let mut w = World::new();
    let id = w.spawn_named("Probe");
    w.insert(id, Script::new("probe.spk")).unwrap();
    SceneFile::from_world(&w, "Test", SceneSettings::default())
}

fn game(src: &str, extra: &[(&str, &str)]) -> (Simulation, EntityId) {
    let mut files = vec![("probe.spk", src)];
    files.extend_from_slice(extra);
    game_with(pak(&files))
}

fn game_with(assets: Arc<dyn AssetSource>) -> (Simulation, EntityId) {
    let mut s = Simulation::new(
        &probe_scene(),
        assets,
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_save_backend(Arc::new(MemorySaveBackend::new()));
    s.start();
    let id = s.state.world.find_by_name("Probe").unwrap();
    (s, id)
}

fn lines(sim: &Simulation, level: LogLevel) -> Vec<String> {
    sim.state
        .log
        .entries()
        .filter(|e| e.level == level)
        .map(|e| e.message.clone())
        .collect()
}

fn export(sim: &Simulation, id: EntityId, name: &str) -> Value {
    sim.state
        .script_export(id, name)
        .unwrap_or_else(|| panic!("no export {name}"))
}

fn int(sim: &Simulation, id: EntityId, name: &str) -> i64 {
    export(sim, id, name).as_int().unwrap()
}

fn no_errors(sim: &Simulation) {
    let errors = lines(sim, LogLevel::Error);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_key_pressed_in_the_pause_menu_and_held_is_no_gameplay_press() {
    let src = r#"
        export var fixed_jumps: int = 0
        fn on_fixed_update(dt: float) {
            if input.action_pressed("jump") { fixed_jumps += 1 }
        }
    "#;
    let (mut s, id) = game(src, &[("input.ron", ACTIONS)]);
    s.step_frames(2, DT);
    // Space closes the pause menu: pressed while paused, still held when
    // time resumes.
    s.state.time.time_scale = 0.0;
    s.frame(DT);
    s.state.input.press_key(Key::Space);
    s.frame(DT);
    s.frame(DT);
    s.state.time.time_scale = 1.0;
    s.step_frames(5, DT);
    assert_eq!(int(&s, id, "fixed_jumps"), 0, "no jump on resume");
    // Releasing and pressing again is a real press.
    s.state.input.release_key(Key::Space);
    s.step_frames(2, DT);
    s.state.input.press_key(Key::Space);
    s.step_frames(2, DT);
    assert_eq!(int(&s, id, "fixed_jumps"), 1);
    no_errors(&s);
}

#[test]
fn a_zero_length_frame_keeps_fixed_edges() {
    // Time is not stopped, the frame merely took no time (a host with a
    // coarse clock): the press must still reach the next fixed step.
    let src = r#"
        export var presses: int = 0
        fn on_fixed_update(dt: float) {
            if input.key_pressed("Space") { presses += 1 }
        }
    "#;
    let (mut s, id) = game(src, &[]);
    s.frame(DT);
    s.state.input.press_key(Key::Space);
    s.frame(0.0);
    s.step_frames(3, DT);
    assert_eq!(int(&s, id, "presses"), 1);
    no_errors(&s);
}

#[test]
fn typed_text_is_not_repeated_by_fixed_steps() {
    let src = r#"
        export var frame_text: str = ""
        export var fixed_text: str = ""
        export var edited: str = ""
        fn on_update(dt: float) { frame_text += input.text() }
        fn on_fixed_update(dt: float) {
            fixed_text += input.text()
            edited = input.edit_text(edited, 32)
        }
    "#;
    let (mut s, id) = game(src, &[]);
    s.frame(DT);
    s.state.input.push_text("hi");
    // A long frame runs several fixed steps.
    s.frame(0.06);
    assert_eq!(export(&s, id, "frame_text"), Value::str("hi"));
    assert_eq!(export(&s, id, "fixed_text"), Value::str(""));
    assert_eq!(export(&s, id, "edited"), Value::str(""));
    no_errors(&s);
}

#[test]
fn scripts_request_text_input_with_an_area() {
    let src = r#"
        export var active: bool = false
        export var composing: str = ""
        export var frame: int = 0
        fn on_update(dt: float) {
            frame += 1
            if frame == 1 { input.begin_text_input(100.0, 200.0, 300.0, 40.0) }
            if frame == 3 { input.end_text_input() }
            active = input.text_input_active()
            composing = input.composition()
        }
    "#;
    let (mut s, id) = game(src, &[]);
    assert!(!ime_request(&s.state).allowed, "off until requested");
    s.frame(DT);
    let request = ime_request(&s.state);
    assert!(request.allowed);
    let area = request.area.unwrap();
    assert_eq!(
        (area.position.x, area.size.y),
        (100.0, 40.0),
        "the candidate window goes next to the field"
    );
    assert_eq!(export(&s, id, "active"), Value::Bool(true));
    s.state.input.set_composition("にほ", Some(3));
    s.frame(DT);
    assert_eq!(export(&s, id, "composing"), Value::str("にほ"));
    s.frame(DT);
    assert!(!ime_request(&s.state).allowed);
    assert_eq!(export(&s, id, "active"), Value::Bool(false));
    assert_eq!(s.state.input.composition(), "", "ending clears composition");
    no_errors(&s);
}

#[test]
fn text_input_ends_with_its_entity_and_its_scene() {
    let src = r#"
        export var frame: int = 0
        fn on_update(dt: float) {
            frame += 1
            if frame == 1 { input.begin_text_input(0.0, 0.0, 100.0, 20.0) }
            if frame == 2 { world.destroy(self) }
        }
    "#;
    let empty = SceneFile::from_world(&World::new(), "Empty", SceneSettings::default())
        .to_ron()
        .unwrap();
    let (mut s, _) = game(src, &[("empty.scene.ron", &empty)]);
    s.frame(DT);
    assert!(ime_request(&s.state).allowed);
    s.state.input.set_composition("にほ", Some(3));
    // The text field's entity is destroyed: the input method closes.
    s.frame(DT);
    assert!(!ime_request(&s.state).allowed, "outlived its entity");
    assert_eq!(s.state.input.composition(), "");
    no_errors(&s);

    // A scene change ends text input even when no entity owns it.
    let (mut s, _) = game(src, &[("empty.scene.ron", &empty)]);
    s.frame(DT);
    assert!(ime_request(&s.state).allowed);
    s.state.requested_scene = Some("empty.scene.ron".into());
    s.frame(DT);
    assert!(!ime_request(&s.state).allowed, "outlived its scene");
    no_errors(&s);
}

#[test]
fn a_save_key_whose_type_changed_reads_as_the_default() {
    // Version 1 of a game stored the score as an int; version 2 reads a
    // float. Loading the old save must not abort the hook.
    let src = r#"
        export var loaded: bool = false
        export var score: float = -1.0
        export var again: float = -1.0
        export var after: str = ""
        export var version: int = -1
        fn on_start() {
            loaded = save.load("slot1")
            version = save.schema_version()
            score = save.get_float("score", 0.5)
            again = save.get_float("score", 0.25)
            after = "reached"
        }
    "#;
    let backend = Arc::new(MemorySaveBackend::new());
    let mut old = SaveData::new();
    old.set("score", SaveValue::Int(1200)).unwrap();
    old.set_schema_version(1).unwrap();
    SaveBackend::write(
        backend.as_ref(),
        StoreKind::Saves,
        "slot1",
        &old.encode().unwrap(),
    )
    .unwrap();
    let mut s = Simulation::new(
        &probe_scene(),
        pak(&[("probe.spk", src)]),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_save_backend(backend);
    s.start();
    s.frame(DT);
    let id = s.state.world.find_by_name("Probe").unwrap();
    no_errors(&s);
    assert_eq!(export(&s, id, "loaded"), Value::Bool(true));
    assert_eq!(int(&s, id, "version"), 1);
    assert_eq!(export(&s, id, "score"), Value::Float(0.5));
    assert_eq!(export(&s, id, "again"), Value::Float(0.25));
    assert_eq!(export(&s, id, "after"), Value::str("reached"));
    let warnings: Vec<String> = lines(&s, LogLevel::Warn)
        .into_iter()
        .filter(|w| w.contains("`score` holds a int"))
        .collect();
    assert_eq!(warnings.len(), 1, "warned once: {warnings:?}");
}

#[test]
fn saved_structs_survive_new_and_changed_fields() {
    // Version 1 saved `Hero { name, hp }` with `hp` as a str; version 2
    // reads `Hero { name, hp: int, level }`: the name is kept, `hp` falls
    // back to the default's value (with one warning) and the new `level`
    // takes the default's value silently.
    let src = r#"
        struct Hero { name: str, hp: int = 10, level: int = 1 }
        export var name: str = ""
        export var hp: int = -1
        export var level: int = -1
        export var reads: int = 0
        fn on_start() {
            save.load("slot1")
            let h = save.get_value("hero", Hero { name: "nobody", hp: 50, level: 3 })
            let again = save.get_value("hero", Hero { name: "x" })
            name = h.name
            hp = h.hp
            level = h.level
            reads = again.hp
        }
    "#;
    let backend = Arc::new(MemorySaveBackend::new());
    let mut old = SaveData::new();
    let hero = SaveValue::Map(
        [
            ("name".to_string(), SaveValue::Str("Ada".into())),
            ("hp".to_string(), SaveValue::Str("lots".into())),
        ]
        .into(),
    );
    old.set("hero", hero).unwrap();
    SaveBackend::write(
        backend.as_ref(),
        StoreKind::Saves,
        "slot1",
        &old.encode().unwrap(),
    )
    .unwrap();
    let mut s = Simulation::new(
        &probe_scene(),
        pak(&[("probe.spk", src)]),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    s.set_save_backend(backend);
    s.start();
    s.frame(DT);
    let id = s.state.world.find_by_name("Probe").unwrap();
    no_errors(&s);
    assert_eq!(export(&s, id, "name"), Value::str("Ada"));
    assert_eq!(int(&s, id, "hp"), 50);
    assert_eq!(int(&s, id, "level"), 3);
    assert_eq!(int(&s, id, "reads"), 10, "the second default's value");
    let warnings: Vec<String> = lines(&s, LogLevel::Warn)
        .into_iter()
        .filter(|w| w.contains("`hero` field .hp held the wrong type"))
        .collect();
    assert_eq!(warnings.len(), 1, "warned once: {warnings:?}");
}

#[test]
fn slot_metadata_and_background_commits() {
    let src = r#"
        export var frame: int = 0
        export var queued: bool = false
        export var title: str = ""
        export var missing: str = ""
        export var when: int = 0
        export var size: int = 0
        export var version: int = 0
        export var none_version: int = 0
        export var error: str = "x"
        fn on_update(dt: float) {
            frame += 1
            if frame == 1 {
                save.set_int("coins", 7)
                save.set_meta("title", "Forest - 2h 13m")
                save.set_schema_version(3)
                queued = save.commit_async("Slot1")
            }
            if frame == 3 {
                title = save.slot_meta("slot1", "title", "?")
                missing = save.slot_meta("slot1", "nope", "-")
                when = save.slot_time("slot1")
                size = save.slot_size("SLOT1")
                version = save.slot_version("slot1")
                none_version = save.slot_version("empty")
                error = save.last_error()
            }
        }
    "#;
    let (mut s, id) = game(src, &[]);
    s.frame(DT);
    assert_eq!(export(&s, id, "queued"), Value::Bool(true));
    s.state.saves.flush_commits();
    s.step_frames(2, DT);
    no_errors(&s);
    assert_eq!(export(&s, id, "title"), Value::str("Forest - 2h 13m"));
    assert_eq!(export(&s, id, "missing"), Value::str("-"));
    assert!(int(&s, id, "when") > 1_600_000_000, "a unix timestamp");
    assert!(int(&s, id, "size") > 0);
    assert_eq!(int(&s, id, "version"), 3);
    assert_eq!(int(&s, id, "none_version"), -1);
    assert_eq!(export(&s, id, "error"), Value::str(""));
    assert_eq!(s.state.saves.list().unwrap(), vec!["slot1".to_string()]);
}

/// A full disk: every write fails; writes of slot `bg` wait until released
/// (at most 5 s, so a regression fails instead of hanging).
#[derive(Debug, Default)]
struct FullDisk {
    released: Mutex<bool>,
    signal: Condvar,
}

impl FullDisk {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.signal.notify_all();
    }
}

impl SaveBackend for FullDisk {
    fn read(&self, _: StoreKind, _: &str) -> Result<Option<Vec<u8>>, SaveError> {
        Ok(None)
    }
    fn write(&self, _: StoreKind, slot: &str, _: &[u8]) -> Result<(), SaveError> {
        if slot == "bg" {
            let mut released = self.released.lock().unwrap();
            while !*released {
                let (guard, wait) = self
                    .signal
                    .wait_timeout(released, Duration::from_secs(5))
                    .unwrap();
                released = guard;
                if wait.timed_out() {
                    break;
                }
            }
        }
        Err(SaveError::Io("disk full".into()))
    }
    fn delete(&self, _: StoreKind, _: &str) -> Result<bool, SaveError> {
        Ok(false)
    }
    fn list(&self, _: StoreKind) -> Result<Vec<String>, SaveError> {
        Ok(Vec::new())
    }
    fn location(&self) -> String {
        "full disk".into()
    }
}

#[test]
fn save_errors_are_visible_when_saving_ends() {
    let src = r#"
        var frame: int = 0
        export var sync_ok: bool = true
        export var sync_error: str = ""
        export var done: bool = false
        export var error_when_done: str = ""
        fn on_update(dt: float) {
            frame += 1
            if frame == 1 {
                sync_ok = save.commit("fg")
                sync_error = save.last_error()
                save.commit_async("bg")
                return
            }
            if not done and not save.is_saving() {
                done = true
                error_when_done = save.last_error()
            }
        }
    "#;
    let (mut s, id) = game(src, &[]);
    let disk = Arc::new(FullDisk::default());
    s.set_save_backend(disk.clone());
    s.frame(DT);
    assert_eq!(export(&s, id, "sync_ok"), Value::Bool(false));
    let sync_error = export(&s, id, "sync_error");
    assert!(
        sync_error
            .as_str()
            .is_some_and(|e| e.contains("fg") && e.contains("disk full")),
        "a failed synchronous commit sets last_error: {sync_error:?}"
    );
    // The background write fails after the frame ended.
    disk.release();
    s.state.saves.flush_commits();
    s.step_frames(3, DT);
    assert_eq!(export(&s, id, "done"), Value::Bool(true));
    let error = export(&s, id, "error_when_done");
    assert!(
        error
            .as_str()
            .is_some_and(|e| e.contains("bg") && e.contains("disk full")),
        "is_saving() turned false before last_error() reported the failure: {error:?}"
    );
}

#[test]
fn editing_input_ron_applies_while_running() {
    let dir = tempfile::tempdir().unwrap();
    let ron = dir.path().join("input.ron");
    std::fs::write(&ron, ACTIONS).unwrap();
    std::fs::write(
        dir.path().join("probe.spk"),
        r#"
        export var jumping: bool = false
        fn on_update(dt: float) { jumping = input.action_down("jump") }
        "#,
    )
    .unwrap();
    let (mut s, id) = game_with(Arc::new(FsAssetSource::new(dir.path())));
    // The player rebinds another action at runtime; it survives the reload.
    s.state
        .actions
        .add_binding("charge", ember_runtime::core::actions::Binding::Key(Key::V))
        .unwrap();
    s.state.input.press_key(Key::J);
    s.frame(DT);
    assert_eq!(export(&s, id, "jumping"), Value::Bool(false));

    let touch = |text: &str, offset: u64| {
        std::fs::write(&ron, text).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&ron)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(offset))
            .unwrap();
    };
    touch(&ACTIONS.replace("Key(Space)]),", "Key(J)]),"), 10);
    s.poll_asset_changes();
    s.frame(DT);
    s.frame(DT);
    assert_eq!(export(&s, id, "jumping"), Value::Bool(true), "new binding");
    assert_eq!(s.state.actions.bindings("charge").unwrap().len(), 2);
    no_errors(&s);

    // A malformed edit is reported and the running map is kept.
    touch("(version: 1, actions: {", 20);
    s.poll_asset_changes();
    s.frame(DT);
    assert_eq!(export(&s, id, "jumping"), Value::Bool(true));
    let errors = lines(&s, LogLevel::Error);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("keeping the previous input actions")),
        "{errors:?}"
    );
}

#[test]
fn contexts_interactions_and_rebinding_from_scripts() {
    let src = r#"
        export var frame: int = 0
        export var jumps: int = 0
        export var confirms: int = 0
        export var charged: int = 0
        export var held: float = 0.0
        export var conflicts: int = 0
        export var label: str = ""
        export var saved: str = ""
        export var restored: bool = false
        fn on_update(dt: float) {
            frame += 1
            if input.action_pressed("jump") { jumps += 1 }
            if input.action_pressed("confirm") { confirms += 1 }
            if input.action_triggered("charge") { charged += 1 }
            held = input.action_hold_time("charge")
            if frame == 1 {
                conflicts = input.binding_conflicts("key:Space").len()
                label = input.binding_label("chord:Control+S", "generic")
            }
            if frame == 10 { input.set_context_enabled("menu", true) }
            if frame == 20 {
                input.clear_bindings("jump")
                input.add_binding("jump", "key:J")
                saved = input.export_bindings()
                input.reset_bindings()
                restored = input.import_bindings(saved)
            }
        }
    "#;
    let (mut s, id) = game(src, &[("input.ron", ACTIONS)]);
    // Gameplay: Space jumps; the disabled menu context does not confirm.
    s.state.input.press_key(Key::Space);
    s.frame(DT);
    assert_eq!(int(&s, id, "conflicts"), 2, "jump and confirm use Space");
    assert_eq!(export(&s, id, "label"), Value::str("Ctrl+S"));
    s.state.input.release_key(Key::Space);
    // Hold C for 0.6 s: the charge triggers once.
    s.state.input.press_key(Key::C);
    s.step_frames(8, 0.075);
    assert_eq!(int(&s, id, "charged"), 1);
    assert!(export(&s, id, "held").as_float().unwrap() > 0.5);
    s.state.input.release_key(Key::C);
    s.frame(DT);
    // The menu opens (frame 10): Space, pressed on the very next frame,
    // confirms, and the higher priority menu context consumes it, so it
    // does not also jump.
    s.state.input.press_key(Key::Space);
    s.frame(DT);
    assert_eq!(int(&s, id, "confirms"), 1);
    assert_eq!(int(&s, id, "jumps"), 1);
    s.state.input.release_key(Key::Space);
    s.step_frames(10, DT);
    assert_eq!(export(&s, id, "restored"), Value::Bool(true));
    assert!(export(&s, id, "saved").as_str().unwrap().contains("key:J"));
    assert_eq!(
        s.state.actions.bindings("jump").unwrap(),
        &[ember_runtime::core::actions::Binding::Key(Key::J)]
    );
    no_errors(&s);
}

#[test]
fn settings_persist_through_the_preferences() {
    let src = r#"
        export var frame: int = 0
        export var ok: bool = false
        export var applied: int = 0
        fn on_update(dt: float) {
            frame += 1
            if frame == 1 {
                display.set_max_fps(120)
                display.set_vsync(false)
                audio.set_bus_volume("music", 0.5)
                ok = prefs.save_settings()
            }
            if frame == 2 {
                display.set_max_fps(0)
                display.set_vsync(true)
                audio.set_bus_volume("music", 1.0)
                applied = prefs.apply_settings()
            }
        }
    "#;
    let (mut s, id) = game(src, &[]);
    s.step_frames(2, DT);
    no_errors(&s);
    assert_eq!(export(&s, id, "ok"), Value::Bool(true));
    assert!(int(&s, id, "applied") >= 4);
    assert_eq!(s.state.window.pacing.max_fps, 120);
    assert!(!s.state.window.vsync);
    assert_eq!(s.state.audio.bus_volume("music").unwrap(), 0.5);
}

#[test]
fn local_players_join_with_their_pads_and_play_apart() {
    use ember_runtime::core::input::GamepadButton;
    let src = r#"
        export var joined: int = 0
        export var fixed_joined: int = 0
        export var jumps0: int = 0
        export var jumps1: int = 0
        export var merged: int = 0
        fn on_start() { input.set_joining(2, "") }
        fn on_update(dt: float) {
            let ps = input.players()
            for i in 0..ps.len() {
                if input.player_joined(ps[i]) { joined += 1 }
            }
        }
        fn on_fixed_update(dt: float) {
            let ps = input.players()
            for i in 0..ps.len() {
                if input.player_joined(ps[i]) { fixed_joined += 1 }
            }
            if input.action_pressed("jump") { merged += 1 }
            if ps.contains(0) and input.player_action_pressed(0, "jump") { jumps0 += 1 }
            if ps.contains(1) and input.player_action_pressed(1, "jump") { jumps1 += 1 }
        }
    "#;
    let actions = r#"(actions: {"jump": (bindings: [Key(Space), Button(South)])})"#;
    let (mut s, id) = game(src, &[("input.ron", actions)]);
    let pad_a = s.state.input.connect_gamepad("A").unwrap();
    let pad_b = s.state.input.connect_gamepad("B").unwrap();
    s.step_frames(2, DT);
    // Pad B joins with South: player 0, which does not jump from it (the
    // merged action, which knows nothing of players, does).
    s.state
        .input
        .press_gamepad_button(pad_b, GamepadButton::South)
        .unwrap();
    s.step_frames(2, DT);
    assert_eq!(int(&s, id, "joined"), 1);
    assert_eq!(int(&s, id, "fixed_joined"), 1);
    assert_eq!(int(&s, id, "jumps0"), 0);
    assert_eq!(int(&s, id, "merged"), 1);
    // The keyboard joins as player 1.
    s.state.input.press_key(Key::Space);
    s.step_frames(2, DT);
    assert_eq!(int(&s, id, "joined"), 2);
    assert_eq!(int(&s, id, "jumps1"), 0);
    // Now each jumps only with its own device.
    s.state.input.release_key(Key::Space);
    s.state
        .input
        .release_gamepad_button(pad_b, GamepadButton::South)
        .unwrap();
    s.step_frames(2, DT);
    s.state
        .input
        .press_gamepad_button(pad_b, GamepadButton::South)
        .unwrap();
    s.step_frames(2, DT);
    assert_eq!((int(&s, id, "jumps0"), int(&s, id, "jumps1")), (1, 0));
    s.state.input.press_key(Key::Space);
    s.step_frames(2, DT);
    assert_eq!((int(&s, id, "jumps0"), int(&s, id, "jumps1")), (1, 1));
    // The limit is 2: pad A does not join.
    s.state
        .input
        .press_gamepad_button(pad_a, GamepadButton::South)
        .unwrap();
    s.step_frames(2, DT);
    assert_eq!(s.state.actions.players(), vec![0, 1]);
    no_errors(&s);
}

#[test]
fn buffered_jumps_land_once() {
    let src = r#"
        export var grounded: bool = false
        export var jumps: int = 0
        fn on_fixed_update(dt: float) {
            if grounded and input.buffered("jump", 0.15) {
                input.consume("jump")
                jumps += 1
            }
        }
    "#;
    let (mut s, id) = game(src, &[("input.ron", ACTIONS)]);
    s.step_frames(2, DT);
    // Jump pressed in the air, a few frames before landing.
    s.state.input.press_key(Key::Space);
    s.step_frames(1, DT);
    s.state.input.release_key(Key::Space);
    s.step_frames(4, DT);
    assert_eq!(int(&s, id, "jumps"), 0);
    s.state
        .set_script_export(id, "grounded", Value::Bool(true))
        .unwrap();
    s.step_frames(3, DT);
    assert_eq!(int(&s, id, "jumps"), 1, "buffered press used once");
    // Pressed too long before landing: no jump.
    s.state
        .set_script_export(id, "grounded", Value::Bool(false))
        .unwrap();
    s.state.input.press_key(Key::Space);
    s.step_frames(1, DT);
    s.state.input.release_key(Key::Space);
    s.step_frames(20, DT);
    s.state
        .set_script_export(id, "grounded", Value::Bool(true))
        .unwrap();
    s.step_frames(3, DT);
    assert_eq!(int(&s, id, "jumps"), 1);
    no_errors(&s);
}
