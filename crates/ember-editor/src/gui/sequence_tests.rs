//! GUI harness tests of the timeline panel: the whole editor runs with real egui pointer
//! and key events (see [`super::harness`]), so what Key, a click on the ruler, K, Delete
//! and the inspector's key buttons do to the `.sequence` file, and what the viewport
//! preview shows, is what an animator gets.

use egui::{Key, Modifiers, Pos2, Rect, pos2};
use ember_runtime::core::components::{PointLight, Transform};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::sequence::{Sequence, TrackKind, TransformTrack};
use ember_runtime::core::{EntityId, World};

use super::harness::Harness;
use super::icons;
use super::state::{Dialog, Tab};
use crate::core::EditorError;

const SEQ: &str = "assets/sequences/intro.sequence";

/// A project with an entity "Hero" (selected) and an empty five-second sequence open in
/// the timeline.
fn open() -> (Harness, EntityId) {
    let mut h = Harness::new();
    let id = h.core.create_entity("Hero", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.core.create_sequence(SEQ, None).unwrap();
    super::assets::refresh(&h.core, &mut h.ui, true);
    super::sequence_ui::open(&mut h.ui, SEQ);
    for _ in 0..4 {
        h.idle();
    }
    (h, id)
}

fn sequence(h: &Harness) -> Sequence {
    h.core.read_sequence(SEQ).unwrap()
}

/// The first track's transform curves.
fn transform(seq: &Sequence) -> TransformTrack {
    match &seq.tracks[0].kind {
        TrackKind::Transform(t) => t.clone(),
        k => panic!("a transform track: {k:?}"),
    }
}

fn panel(h: &Harness) -> Rect {
    h.panel(&Tab::Sequence(SEQ.into()))
}

fn move_hero(h: &mut Harness, id: EntityId, to: Vec3) {
    h.core
        .edit("Move", |w, _| {
            w.get_mut::<Transform>(id)
                .map(|mut t| t.translation = to)
                .ok_or_else(|| EditorError::Invalid("no transform".into()))
        })
        .unwrap();
}

fn position(w: &World, id: EntityId) -> Vec3 {
    w.get::<Transform>(id).unwrap().translation
}

/// Screen x of the ruler tick at `t` seconds (its label sits 3 points right of it; the
/// topmost text reading `t` below the toolbar, whose time field paints "0.00", and above
/// the curve editor's value labels).
fn ruler_x(h: &Harness, t: f32) -> Pos2 {
    let mut area = panel(h);
    let key = h
        .find(&format!("{}  Key", icons::DIAMOND))
        .expect("the timeline's toolbar");
    area.min.y = key.bottom() + 4.0;
    let r = h
        .texts()
        .iter()
        .filter(|(s, r)| area.contains(r.center()) && s.parse::<f32>().ok() == Some(t))
        .map(|(_, r)| *r)
        .min_by(|a, b| a.top().total_cmp(&b.top()))
        .unwrap_or_else(|| panic!("no ruler label {t}: {:?}", h.texts()));
    pos2(r.left() - 3.0, r.center().y)
}

fn playhead(h: &Harness) -> f32 {
    h.ui.sequences[SEQ].time
}

/// Lets the timeline commit its edits (it writes the file when the pointer rests).
fn settle(h: &mut Harness) {
    for _ in 0..3 {
        h.idle();
    }
}

#[test]
fn an_entity_is_keyed_scrubbed_previewed_and_its_key_deleted() {
    let (mut h, id) = open();
    assert!(h.find_containing("0 tracks").is_some(), "{:?}", h.texts());

    // Key in the toolbar records the selected entity's transform at the playhead.
    let key = h
        .find(&format!("{}  Key", icons::DIAMOND))
        .expect("the Key button");
    h.click(key.center());
    settle(&mut h);
    let seq = sequence(&h);
    assert_eq!(seq.tracks.len(), 1, "{:?}", seq.tracks);
    assert_eq!(seq.tracks[0].target, "Hero");
    let tr = transform(&seq);
    assert_eq!(tr.position[0].keys.len(), 1);
    assert_eq!(h.core.history.undo_label(), Some("Key transform"));

    // A click on the ruler moves the playhead there.
    let at2 = ruler_x(&h, 2.0);
    h.click(at2);
    h.idle();
    assert!((playhead(&h) - 2.0).abs() < 0.05, "{}", playhead(&h));

    // Move the entity and press K: a second key at the playhead.
    move_hero(&mut h, id, Vec3::new(4.0, 0.0, 0.0));
    h.idle();
    h.key(Key::K, Modifiers::NONE);
    settle(&mut h);
    let seq = sequence(&h);
    let tr = transform(&seq);
    let xs: Vec<(f32, f32)> = tr.position[0]
        .keys
        .iter()
        .map(|k| (k.time, k.value))
        .collect();
    assert_eq!(xs.len(), 2, "{xs:?}");
    assert!(
        (xs[1].0 - 2.0).abs() < 0.05 && (xs[1].1 - 4.0).abs() < 1e-4,
        "{xs:?}"
    );

    // Scrubbing to 1 s shows the entity between its keys in the viewport's preview
    // world; the scene keeps the position it was given.
    let at1 = ruler_x(&h, 1.0);
    h.click(at1);
    settle(&mut h);
    let preview = h
        .core
        .sequence_preview()
        .expect("a preview while the timeline is open");
    let x = position(preview.world(), id).x;
    assert!(x > 0.1 && x < 3.9, "previewed between the keys: {x}");
    assert_eq!(position(h.core.active_world(), id).x, 4.0);

    // Click the second key on the track's row, Delete removes it, undo brings it back.
    let row = h
        .find_in("Hero", panel(&h))
        .expect("the track row in the timeline");
    h.click(pos2(at2.x, row.center().y));
    h.idle();
    // The track row's diamond stands for every channel keyed at that time.
    let picked = &h.ui.sequences[SEQ].selection;
    assert_eq!(picked.len(), 9, "the row's keys are selected: {picked:?}");
    h.key(Key::Delete, Modifiers::NONE);
    settle(&mut h);
    let tr = transform(&sequence(&h));
    assert_eq!(tr.position[0].keys.len(), 1);
    h.core.undo().unwrap();
    h.idle();
    let tr = transform(&sequence(&h));
    assert_eq!(tr.position[0].keys.len(), 2, "undo restores the key");

    // Closing the timeline ends the preview: the viewport shows the scene again.
    h.ui.close_tab_now(&Tab::Sequence(SEQ.into()));
    settle(&mut h);
    assert!(h.core.sequence_preview().is_none());
}

#[test]
fn the_inspector_keys_transforms_and_component_values() {
    let (mut h, id) = open();
    h.core
        .edit("Add light", |w, _| {
            w.insert(id, PointLight::default())
                .map_err(|e| EditorError::Invalid(e.to_string()))
        })
        .unwrap();
    settle(&mut h);
    // A ◆ sits in the header of each keyable card while a timeline is open: the
    // transform's first, then the light's.
    let mut diamonds: Vec<Rect> = h
        .texts()
        .iter()
        .filter(|(t, _)| t == icons::DIAMOND)
        .map(|(_, r)| *r)
        .collect();
    diamonds.sort_by(|a, b| a.top().total_cmp(&b.top()));
    assert!(diamonds.len() >= 2, "{:?}", h.texts());

    h.click(diamonds[0].center());
    settle(&mut h);
    let seq = sequence(&h);
    assert!(
        seq.tracks.len() == 1
            && seq.tracks[0].target == "Hero"
            && transform(&seq).position[0].keys.len() == 1,
        "{:?}",
        seq.tracks
    );

    // The light's ◆ offers its numeric fields; picking one makes a property track.
    h.click(diamonds[1].center());
    h.idle();
    let intensity = h.find("intensity").expect("the field menu");
    h.click(intensity.center());
    settle(&mut h);
    let seq = sequence(&h);
    assert!(
        seq.tracks.iter().any(
            |t| matches!(&t.kind, TrackKind::Property(p) if p.component == "point_light" && p.field == "intensity")
        ),
        "{:?}",
        seq.tracks
    );

    // Closing the timeline takes the key buttons away.
    h.ui.close_tab_now(&Tab::Sequence(SEQ.into()));
    settle(&mut h);
    assert!(h.find(icons::DIAMOND).is_none());
}

#[test]
fn the_render_dialog_opens_for_the_timeline_and_closes() {
    let (mut h, _) = open();
    let ctx = h.ctx.clone();
    super::commands::run(
        super::commands::Command::RenderSequence,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    // A new window is laid out invisibly on its first frame.
    h.idle();
    h.idle();
    let Some(Dialog::RenderSequence(d)) = &h.ui.dialog else {
        panic!("the render dialog: {:?}", h.ui.dialog);
    };
    assert_eq!(d.sequence, SEQ, "it renders the timeline shown");
    assert!(d.out_dir.ends_with("intro"), "{}", d.out_dir);
    assert!(h.find_containing("Render Sequence").is_some());

    // Cancel closes it.
    h.click(h.find("Cancel").unwrap().center());
    h.idle();
    assert!(h.ui.dialog.is_none(), "{:?}", h.ui.dialog);

    // A render that cannot start keeps the dialog open with the reason.
    super::commands::run(
        super::commands::Command::RenderSequence,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    if let Some(Dialog::RenderSequence(d)) = &mut h.ui.dialog {
        d.out_dir.clear();
    }
    h.idle();
    h.idle();
    h.click(h.find("Render").unwrap().center());
    h.idle();
    assert!(
        h.find_containing("choose a folder").is_some(),
        "{:?}",
        h.texts()
    );
    assert!(h.ui.sequence_render.is_none());
    h.key(Key::Escape, Modifiers::NONE);
    h.idle();
    assert!(h.ui.dialog.is_none());
}

#[test]
fn space_plays_in_real_time_and_stops_at_the_end() {
    let (mut h, _) = open();
    // A click on the ruler moves the playhead and gives the timeline the keyboard: Home
    // goes to the start, Space plays.
    h.click(ruler_x(&h, 1.0));
    h.key(Key::Home, Modifiers::NONE);
    assert_eq!(playhead(&h), 0.0);
    h.key(Key::Space, Modifiers::NONE);
    assert!(
        h.ui.sequences[SEQ].playing,
        "{:?}",
        h.ctx.memory(|m| m.focused())
    );
    // The harness clock advances 1/60 s a frame.
    for _ in 0..60 {
        h.idle();
    }
    let t = playhead(&h);
    assert!((0.9..1.1).contains(&t), "one second played: {t}");
    // Space pauses; played from near the end it stops there.
    h.key(Key::Space, Modifiers::NONE);
    assert!(!h.ui.sequences[SEQ].playing);
    h.ui.sequences.get_mut(SEQ).unwrap().seek(4.95);
    h.key(Key::Space, Modifiers::NONE);
    for _ in 0..30 {
        h.idle();
    }
    assert_eq!(playhead(&h), 5.0);
    assert!(!h.ui.sequences[SEQ].playing, "stops at the end");
}

/// Where the move gizmo's X arrow on an object at `at` is on screen, `px` pixels
/// from its centre along the arrow.
fn x_arrow(h: &Harness, at: Vec3, px: f32) -> (Pos2, egui::Vec2) {
    use ember_runtime::core::glam::Vec2 as GVec2;
    let rect = h.ui.viewport_rect;
    let size = GVec2::new(rect.width(), rect.height());
    let cam = h.core.editor_camera.desc();
    let c = ember_runtime::render::world_to_screen(&cam, at, size).unwrap();
    let e = ember_runtime::render::world_to_screen(&cam, at + Vec3::X * 0.05, size).unwrap();
    let dir = (e - c).normalize();
    let p = c + dir * px;
    (
        pos2(rect.min.x + p.x, rect.min.y + p.y),
        egui::vec2(dir.x, dir.y),
    )
}

#[test]
fn the_gizmo_sits_on_the_previewed_pose_and_drags_from_it() {
    let (mut h, id) = open();
    // Keys at 0 s (x = 0) and 2 s (x = 4); the scene keeps x = 4.
    let key = h
        .find(&format!("{}  Key", icons::DIAMOND))
        .expect("the Key button");
    h.click(key.center());
    settle(&mut h);
    let at2 = ruler_x(&h, 2.0);
    h.click(at2);
    h.idle();
    move_hero(&mut h, id, Vec3::new(4.0, 0.0, 0.0));
    h.idle();
    h.key(Key::K, Modifiers::NONE);
    settle(&mut h);
    // Scrub to 1 s: the preview shows the hero half-way.
    let at1 = ruler_x(&h, 1.0);
    h.click(at1);
    settle(&mut h);
    let shown = position(h.core.sequence_preview().unwrap().world(), id);
    assert!(
        shown.x > 0.5 && shown.x < 3.5,
        "previewed half-way: {shown}"
    );

    // The gizmo is on the hero where the viewport shows it, not where the scene has it.
    let (on_preview, dir) = x_arrow(&h, shown, 60.0);
    let (on_scene, _) = x_arrow(&h, Vec3::new(4.0, 0.0, 0.0), 60.0);
    h.hover(on_scene);
    h.hover(on_scene);
    assert_ne!(
        h.ui.hovered_axis,
        Some(crate::gizmo::Axis::X),
        "no gizmo at the scene's position"
    );
    h.hover(on_preview);
    h.hover(on_preview);
    assert_eq!(
        h.ui.hovered_axis,
        Some(crate::gizmo::Axis::X),
        "the gizmo follows the preview"
    );

    // Dragging moves the hero on from the previewed pose, and K keys it there.
    h.drag(on_preview, on_preview + dir * 15.0, 4);
    settle(&mut h);
    let moved = position(h.core.active_world(), id).x;
    assert!(
        moved > shown.x + 0.01 && moved < shown.x + 1.5,
        "dragged from {} to {moved}",
        shown.x
    );
    let now = position(h.core.sequence_preview().unwrap().world(), id).x;
    assert!(
        (now - moved).abs() < 1e-4,
        "the preview shows the drag: {now}"
    );
}

#[test]
fn a_key_added_on_a_track_row_starts_empty_channels_from_the_scene() {
    let (mut h, id) = open();
    move_hero(&mut h, id, Vec3::new(1.0, 2.0, 3.0));
    // A transform track that keys only Position X: the other eight channels are empty.
    let mut seq = sequence(&h);
    let mut track = TransformTrack::default();
    track.position[0].set_key(0.0, -4.0, ember_runtime::core::sequence::Interp::Linear);
    seq.tracks.push(ember_runtime::core::sequence::Track {
        name: "Hero".into(),
        target: "Hero".into(),
        kind: TrackKind::Transform(track),
        ..Default::default()
    });
    h.core.write_sequence(SEQ, &seq, "Add track").unwrap();
    settle(&mut h);
    // Double-click the track's row at 2 s.
    let row = h
        .find_in("Hero", panel(&h))
        .expect("the track row in the timeline");
    let at = pos2(ruler_x(&h, 2.0).x, row.center().y);
    h.hover(at);
    let ev = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    for _ in 0..2 {
        h.frame(vec![ev(true)]);
        h.frame(vec![ev(false)]);
    }
    settle(&mut h);
    let tr = transform(&sequence(&h));
    let first = |c: &ember_runtime::core::sequence::Curve| c.keys.first().map(|k| k.value);
    assert_eq!(tr.position[0].keys.len(), 2, "the keyed channel got a key");
    assert_eq!(
        first(&tr.position[1]),
        Some(2.0),
        "Position Y from the scene"
    );
    assert_eq!(first(&tr.position[2]), Some(3.0));
    for s in &tr.scale {
        assert_eq!(first(s), Some(1.0), "scale starts at the scene's, not zero");
    }
}
