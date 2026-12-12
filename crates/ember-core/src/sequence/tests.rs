use glam::{Vec2, Vec3};

use super::*;
use crate::{Camera, Name, PointLight, World};

fn curve(keys: &[(f32, f32, Interp)]) -> Curve {
    let mut c = Curve::default();
    for &(t, v, i) in keys {
        c.set_key(t, v, i);
    }
    c
}

#[test]
fn curves_interpolate_by_the_left_key() {
    assert_eq!(Curve::default().sample(1.0), None);
    let c = curve(&[(0.0, 0.0, Interp::Linear), (2.0, 10.0, Interp::Linear)]);
    assert_eq!(c.sample(-1.0), Some(0.0), "holds before the first key");
    assert_eq!(c.sample(1.0), Some(5.0));
    assert_eq!(c.sample(3.0), Some(10.0), "holds after the last key");

    let c = curve(&[(0.0, 0.0, Interp::Constant), (2.0, 10.0, Interp::Linear)]);
    assert_eq!(c.sample(1.99), Some(0.0), "constant steps at the next key");
    assert_eq!(c.sample(2.0), Some(10.0));

    let c = curve(&[(0.0, 0.0, Interp::Ease), (2.0, 10.0, Interp::Linear)]);
    assert_eq!(c.sample(1.0), Some(5.0), "ease is symmetric");
    assert!(c.sample(0.2).unwrap() < 1.0, "and slow out of the key");

    // Bézier with flat handles behaves like ease; steep handles overshoot.
    let mut c = curve(&[(0.0, 0.0, Interp::Bezier), (1.0, 1.0, Interp::Bezier)]);
    c.keys[0].out_tangent = Vec2::new(0.33, 0.0);
    c.keys[1].in_tangent = Vec2::new(-0.33, 0.0);
    let mid = c.sample(0.5).unwrap();
    assert!((mid - 0.5).abs() < 1e-3, "{mid}");
    c.keys[0].out_tangent = Vec2::new(0.3, 3.0);
    assert!(c.sample(0.3).unwrap() > 1.0, "handles shape the curve");
    // Handles beyond the segment are clamped: still a function of time, no NaN.
    c.keys[0].out_tangent = Vec2::new(50.0, 1.0);
    c.keys[1].in_tangent = Vec2::new(-50.0, 0.0);
    for i in 0..=20 {
        assert!(c.sample(i as f32 / 20.0).unwrap().is_finite());
    }
}

#[test]
fn keys_are_replaced_moved_and_auto_tangents_are_smooth() {
    let mut c = curve(&[(0.0, 0.0, Interp::Linear), (1.0, 1.0, Interp::Linear)]);
    assert_eq!(c.set_key(1.0 + KEY_EPSILON / 2.0, 5.0, Interp::Linear), 1);
    assert_eq!(c.keys.len(), 2, "a key at the same time is replaced");
    assert_eq!(c.keys[1].value, 5.0);
    let i = c.move_key(0, 2.0).unwrap();
    assert_eq!(i, 1);
    assert_eq!(
        c.keys.iter().map(|k| k.time).collect::<Vec<_>>(),
        vec![1.0, 2.0]
    );
    assert!(c.move_key(9, 1.0).is_none());
    assert!(c.move_key(0, f32::NAN).is_none());

    let mut b = curve(&[(0.0, 0.0, Interp::Bezier), (2.0, 2.0, Interp::Bezier)]);
    b.set_key(1.0, 1.0, Interp::Bezier);
    let k = b.keys[1];
    assert!(
        (k.out_tangent.y / k.out_tangent.x - 1.0).abs() < 1e-4,
        "slope through neighbours: {k:?}"
    );
    assert!((k.in_tangent.y / k.in_tangent.x - 1.0).abs() < 1e-4);
}

fn sample_sequence() -> Sequence {
    let mut s = Sequence {
        duration: 4.0,
        ..Sequence::default()
    };
    let mut tr = TransformTrack::default();
    tr.position[1] = curve(&[(0.0, 0.0, Interp::Linear), (2.0, 4.0, Interp::Linear)]);
    tr.rotation[1] = curve(&[(0.0, 0.0, Interp::Linear), (2.0, 180.0, Interp::Linear)]);
    s.tracks.push(Track {
        name: "Box".into(),
        target: "Box".into(),
        kind: TrackKind::Transform(tr),
        ..Track::default()
    });
    s.tracks.push(Track {
        name: "Lamp".into(),
        target: "Rig/Lamp".into(),
        kind: TrackKind::Property(PropertyTrack {
            component: "point_light".into(),
            field: "color".into(),
            channels: vec![
                curve(&[(0.0, 1.0, Interp::Linear), (2.0, 0.0, Interp::Linear)]),
                Curve::default(),
                curve(&[(0.0, 0.5, Interp::Constant)]),
            ],
        }),
        ..Track::default()
    });
    s.tracks.push(Track {
        name: "Cameras".into(),
        kind: TrackKind::CameraCuts(CameraCutTrack {
            cuts: vec![
                CameraCut {
                    start: 0.0,
                    camera: "A".into(),
                    blend: 0.0,
                },
                CameraCut {
                    start: 2.0,
                    camera: "B".into(),
                    blend: 1.0,
                },
            ],
        }),
        ..Track::default()
    });
    s.tracks.push(Track {
        name: "Cues".into(),
        kind: TrackKind::Event(EventTrack {
            keys: vec![
                EventKey {
                    time: 0.0,
                    name: "start".into(),
                    ..EventKey::default()
                },
                EventKey {
                    time: 1.5,
                    name: "boom".into(),
                    function: "explode".into(),
                    argument: "big".into(),
                },
            ],
        }),
        ..Track::default()
    });
    s
}

#[test]
fn files_round_trip_and_are_sorted_and_bounded() {
    let mut s = sample_sequence();
    // Unsorted keys are sorted when read.
    if let TrackKind::Event(e) = &mut s.tracks[3].kind {
        e.keys.reverse();
    }
    let text = sequence_to_ron(&s).unwrap();
    let back = parse_sequence(&text).unwrap();
    let TrackKind::Event(e) = &back.tracks[3].kind else {
        panic!()
    };
    assert_eq!(e.keys[0].name, "start");
    assert_eq!(back.tracks[0], s.tracks[0]);

    assert!(matches!(
        parse_sequence("(teapot: 1)"),
        Err(SequenceError::Parse(_))
    ));
    let mut bad = sample_sequence();
    bad.duration = f32::INFINITY;
    assert!(bad.check().is_err());
    let mut bad = sample_sequence();
    if let TrackKind::Transform(t) = &mut bad.tracks[0].kind {
        t.position[0]
            .keys
            .push(Key::new(1.0, f32::NAN, Interp::Linear));
    }
    let err = bad.check().unwrap_err().to_string();
    assert!(err.contains("track 0 (Box)"), "{err}");
    let mut bad = sample_sequence();
    if let TrackKind::Property(p) = &mut bad.tracks[1].kind {
        p.channels = vec![Curve::default(); 5];
    }
    assert!(bad.check().is_err());
    assert!(matches!(
        parse_sequence(&"x".repeat(MAX_SEQUENCE_BYTES + 1)),
        Err(SequenceError::TooLarge(_))
    ));
    assert_eq!(
        sequence_path("cine/intro.sequence").unwrap(),
        "cine/intro.sequence"
    );
    assert!(sequence_path("../intro.sequence").is_err());
    assert!(sequence_path("intro.ron").is_err());
}

#[test]
fn sampling_gives_channels_cameras_and_crossed_events() {
    let s = sample_sequence();
    let Some(TrackValue::Transform {
        position,
        rotation,
        scale,
    }) = s.tracks[0].sample(1.0)
    else {
        panic!()
    };
    assert_eq!(position, [None, Some(2.0), None]);
    assert_eq!(rotation[1], Some(90.0));
    assert_eq!(scale, [None; 3]);
    assert_eq!(
        s.tracks[1].sample(1.0),
        Some(TrackValue::Property(vec![Some(0.5), None, Some(0.5)]))
    );

    let shot = s.camera_at(1.0).unwrap();
    assert_eq!((shot.from, shot.to.as_str(), shot.blend), (None, "A", 1.0));
    let mid = s.camera_at(2.5).unwrap();
    assert_eq!(mid.from.as_deref(), Some("A"));
    assert!((mid.blend - 0.5).abs() < 1e-6, "smoothstep midpoint");
    assert_eq!(s.camera_at(3.5).unwrap().from, None, "blend finished");

    // Playing from the start fires keys at 0; each key fires once over a sweep.
    let names = |a: f32, b: f32| -> Vec<String> {
        s.events_between(a, b)
            .iter()
            .map(|(_, k)| k.name.clone())
            .collect()
    };
    assert_eq!(names(-1.0, 1.0), vec!["start"]);
    assert_eq!(names(1.0, 1.5), vec!["boom"]);
    assert!(names(1.5, 3.0).is_empty());
    let mut muted = s.clone();
    muted.tracks[3].muted = true;
    assert!(muted.events_between(-1.0, 4.0).is_empty());
    assert!(muted.tracks[3].sample(0.0).is_none());

    assert!((s.snap(1.016) - 1.0).abs() < 1e-6, "snaps to 30 fps frames");
    assert_eq!(s.loop_end_time(), 4.0);
}

#[test]
fn paths_resolve_and_values_apply_to_a_world() {
    let mut w = World::new();
    let rig = w.spawn_named("Rig");
    let lamp = w.spawn_named("Lamp");
    w.set_parent(lamp, Some(rig)).unwrap();
    w.insert(lamp, PointLight::default()).unwrap();
    let other_lamp = w.spawn_named("Lamp");
    let boxy = w.spawn_named("Box");
    w.insert(boxy, crate::Transform::default()).unwrap();
    w.insert(lamp, crate::Transform::default()).unwrap();

    assert_eq!(resolve_path(&w, "Rig/Lamp"), Some(lamp));
    assert_eq!(
        resolve_path(&w, "Lamp"),
        Some(other_lamp),
        "a root named Lamp wins"
    );
    assert_eq!(resolve_path(&w, "Rig/Nope"), None);
    assert_eq!(resolve_path(&w, ""), None);
    assert_eq!(entity_path(&w, lamp).as_deref(), Some("Rig/Lamp"));
    assert_eq!(entity_path(&w, boxy).as_deref(), Some("Box"));
    w.insert(boxy, Name("a/b".into())).unwrap();
    assert_eq!(
        entity_path(&w, boxy),
        None,
        "names with a slash cannot be addressed"
    );
    w.insert(boxy, Name("Box".into())).unwrap();

    let s = sample_sequence();
    let v = s.tracks[0].sample(1.0).unwrap();
    assert!(apply_transform(&mut w, boxy, &v));
    let t = *w.get::<crate::Transform>(boxy).unwrap();
    assert_eq!(t.translation, Vec3::new(0.0, 2.0, 0.0));
    assert!((t.euler_degrees().y - 90.0).abs() < 1e-3);

    let TrackValue::Property(values) = s.tracks[1].sample(2.0).unwrap() else {
        panic!()
    };
    apply_property(&mut w, lamp, "point_light", "color", &values).unwrap();
    let light = *w.get::<PointLight>(lamp).unwrap();
    assert_eq!(light.color.x, 0.0);
    assert_eq!(
        light.color.y,
        PointLight::default().color.y,
        "unkeyed channel kept"
    );
    assert_eq!(light.color.z, 0.5);
    apply_property(&mut w, lamp, "point_light", "intensity", &[Some(7.0)]).unwrap();
    assert_eq!(w.get::<PointLight>(lamp).unwrap().intensity, 7.0);
    assert!(apply_property(&mut w, lamp, "point_light", "nope", &[Some(1.0)]).is_err());
    assert!(apply_property(&mut w, lamp, "point_light", "cast_shadows", &[Some(1.0)]).is_err());
    assert!(apply_property(&mut w, boxy, "point_light", "intensity", &[Some(1.0)]).is_err());
    assert!(apply_property(&mut w, lamp, "teapot", "x", &[Some(1.0)]).is_err());

    let fields = numeric_fields(
        &w.get_component_json(lamp, crate::ComponentKind::PointLight)
            .unwrap(),
    );
    assert!(fields.contains(&("color".to_string(), 3)), "{fields:?}");
    assert!(fields.contains(&("intensity".to_string(), 1)), "{fields:?}");
    assert!(!fields.iter().any(|(f, _)| f == "cast_shadows"));

    let mut settings = crate::scene::SceneSettings::default();
    apply_settings_property(&mut settings, "gravity", &[None, Some(-3.0), None]).unwrap();
    assert_eq!(settings.gravity.y, -3.0);
}

#[test]
fn camera_blends_interpolate_pose_and_lens() {
    let mut w = World::new();
    let a = w.spawn_named("A");
    let b = w.spawn_named("B");
    w.insert(a, crate::Transform::from_translation(Vec3::ZERO))
        .unwrap();
    w.insert(
        b,
        crate::Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)),
    )
    .unwrap();
    w.insert(
        a,
        Camera {
            fov_y_degrees: 40.0,
            ..Camera::default()
        },
    )
    .unwrap();
    w.insert(
        b,
        Camera {
            fov_y_degrees: 80.0,
            ..Camera::default()
        },
    )
    .unwrap();
    w.update_global_transforms();
    let (t, c) = blended_camera(&w, Some(a), b, 0.5).unwrap();
    assert_eq!(t.translation, Vec3::new(5.0, 0.0, 0.0));
    assert_eq!(c.fov_y_degrees, 60.0);
    let (t, _) = blended_camera(&w, None, b, 0.0).unwrap();
    assert_eq!(t.translation.x, 10.0, "no from camera: the cut camera");
    let nocam = w.spawn_named("C");
    assert!(blended_camera(&w, Some(a), nocam, 0.5).is_none());
}

/// The file format example of `docs/sequencer.md` is a valid sequence.
#[test]
fn the_documented_example_parses() {
    let doc = include_str!("../../../../docs/sequencer.md");
    let start = doc.find("```ron\n").expect("a RON example") + "```ron\n".len();
    let end = start + doc[start..].find("```").expect("its end");
    let seq = parse_sequence(&doc[start..end]).unwrap();
    assert_eq!(seq.tracks.len(), 2);
    assert_eq!(seq.tracks[0].target, "Crate");
    let TrackKind::Event(events) = &seq.tracks[1].kind else {
        panic!("{:?}", seq.tracks[1].kind);
    };
    assert_eq!(events.keys[1].function, "open");
}
