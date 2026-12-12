use super::*;
use ember_runtime::renderer::samples::{BipedStyle, biped_glb};

const HERO: &str = "assets/chars/hero.glb";
const MANNEQUIN: &str = "assets/chars/mannequin.glb";

fn core_with_bipeds() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.write_asset_bytes(HERO, &biped_glb(BipedStyle::Hero).unwrap())
        .unwrap();
    core.write_asset_bytes(MANNEQUIN, &biped_glb(BipedStyle::Mannequin).unwrap())
        .unwrap();
    (dir, core)
}

fn from_mannequin() -> AnimationSource {
    AnimationSource {
        model: MANNEQUIN.into(),
        ..AnimationSource::default()
    }
}

/// The world direction from bone `a` to bone `b` of one model in the preview.
fn bone_direction(p: &RetargetPreview, side: Side, a: &str, b: &str) -> Vec3 {
    let world = p.world();
    let root = p.root(side);
    let pos = |name: &str| {
        let id = world
            .descendants(root)
            .into_iter()
            .find(|&id| world.name(id) == name)
            .unwrap_or_else(|| panic!("no bone {name}"));
        world.global_transform(id).translation()
    };
    (pos(b) - pos(a)).normalize()
}

/// Mid-stride, the hero's left thigh points where the mannequin's does.
fn legs_agree(p: &RetargetPreview) -> f32 {
    let source = bone_direction(p, Side::Source, "mixamorig:LeftUpLeg", "mixamorig:LeftLeg");
    let target = bone_direction(p, Side::Target, "thigh_l", "calf_l");
    source.dot(target)
}

#[test]
fn the_preview_shows_both_models_side_by_side_in_lockstep() {
    let (_dir, mut core) = core_with_bipeds();
    let p = core.open_retarget(HERO, &from_mannequin(), None).unwrap();
    let info = p.info();
    assert_eq!(info.clips, ["Walk", "Wave"]);
    assert_eq!(
        info.retargeted,
        ["Walk", "Wave"],
        "the hero's own Wave is not in the way"
    );
    assert_eq!(info.matched, 12, "{:?}", info.bones);
    assert_eq!(info.clip, "Walk");
    // The source stands on the left, the target on the right.
    let x = |side| p.world().global_transform(p.root(side)).translation().x;
    assert!(x(Side::Source) < 0.0 && x(Side::Target) > 0.0);
    let (centre, radius) = p.frame();
    assert!(centre.x.abs() < radius && radius > 0.5, "{centre} {radius}");

    // Scrubbing poses both; stepping moves both by the same time.
    p.seek(0.3).unwrap();
    assert!(!p.playing);
    let thigh_at = |p: &RetargetPreview| bone_direction(p, Side::Target, "thigh_l", "calf_l");
    let first = thigh_at(p);
    assert!(legs_agree(p) > 0.999, "{}", legs_agree(p));
    p.playing = true;
    p.step(0.05);
    p.step(0.05);
    assert!((p.time() - 0.4).abs() < 1e-4, "{}", p.time());
    assert!(legs_agree(p) > 0.999);
    assert!(thigh_at(p).dot(first) < 0.9999, "the target moved");
    // A long frame steps at most MAX_STEP, and the clip loops.
    p.step(10.0);
    assert!((p.time() - 0.5).abs() < 1e-4);
    p.step(-1.0);
    p.step(f32::NAN);
    assert!((p.time() - 0.5).abs() < 1e-4);

    p.set_clip("Wave").unwrap();
    assert_eq!(p.time(), 0.0);
    assert!(
        p.set_clip("Dance")
            .unwrap_err()
            .to_string()
            .contains("Walk, Wave")
    );
    assert!(p.seek(f32::INFINITY).is_err());
    // Both are skinned: bones only when asked for.
    assert_eq!(p.skeleton_lines(Vec4::ONE, true).len(), 2 * 13);
    assert!(p.skeleton_lines(Vec4::ONE, false).is_empty());
}

#[test]
fn a_bone_matched_by_hand_shows_at_once_and_keeps_the_clip_and_time() {
    let (_dir, mut core) = core_with_bipeds();
    core.open_retarget(HERO, &from_mannequin(), Some("Walk"))
        .unwrap()
        .seek(0.3)
        .unwrap();
    // Leaving the left thigh out: it stays in its rest pose while the source's swings.
    let mut source = from_mannequin();
    source.bone_map.insert("thigh_l".into(), String::new());
    let p = core.open_retarget(HERO, &source, None).unwrap();
    assert_eq!((p.clip.as_str(), p.time()), ("Walk", 0.3));
    assert_eq!(p.info().matched, 11);
    assert!(legs_agree(p) < 0.999, "{}", legs_agree(p));
    // The right leg still follows.
    let s = bone_direction(
        p,
        Side::Source,
        "mixamorig:RightUpLeg",
        "mixamorig:RightLeg",
    );
    let t = bone_direction(p, Side::Target, "thigh_r", "calf_r");
    assert!(s.dot(t) > 0.999);
    // Matching it back by hand.
    source
        .bone_map
        .insert("thigh_l".into(), "mixamorig:LeftUpLeg".into());
    let p = core.open_retarget(HERO, &source, None).unwrap();
    assert!(legs_agree(p) > 0.999);
    assert!(core.close_retarget());
    assert!(core.retarget_preview().is_none());
    assert!(!core.close_retarget());
}

#[test]
fn baked_clips_play_on_the_target_without_the_source() {
    let (_dir, mut core) = core_with_bipeds();
    let bake = core
        .bake_retargeted_clips(HERO, &from_mannequin(), None)
        .unwrap();
    assert_eq!(bake.path, "assets/chars/hero_from_mannequin.glb");
    assert_eq!(bake.clips, ["Walk", "Wave"]);
    assert!(core.assets.exists(&bake.path));

    // The baked file has the hero's skeleton: every bone matches by name, and its clips
    // pose the hero as the live retarget does.
    let baked = AnimationSource {
        model: bake.path.clone(),
        ..AnimationSource::default()
    };
    let report = core.retarget_report(HERO, &baked).unwrap();
    assert!(
        report
            .bones
            .iter()
            .all(|(b, s)| s.as_deref() == Some(b.as_str())),
        "{:?}",
        report.bones
    );
    let live = {
        let p = core.open_retarget(HERO, &from_mannequin(), None).unwrap();
        p.seek(0.3).unwrap();
        bone_direction(p, Side::Target, "thigh_l", "calf_l")
    };
    let p = core.open_retarget(HERO, &baked, Some("Walk")).unwrap();
    p.seek(0.3).unwrap();
    // The baked file draws nothing: its bones always show.
    assert!(!p.skeleton_lines(Vec4::ONE, false).is_empty());
    let from_bake = bone_direction(p, Side::Target, "thigh_l", "calf_l");
    assert!(live.dot(from_bake) > 0.9999, "{live} {from_bake}");
    // Played as it is, the baked file poses its skeleton as the hero plays it.
    let native = bone_direction(p, Side::Source, "thigh_l", "calf_l");
    assert!(native.dot(from_bake) > 0.9999, "{native} {from_bake}");

    // Using the baked clips in place of the live retarget.
    let hero = core.import_model(HERO, None, None).unwrap();
    core.use_animation_source(HERO, &from_mannequin(), None)
        .unwrap();
    let stored = core
        .use_animation_source(HERO, &baked, Some(MANNEQUIN))
        .unwrap();
    assert_eq!(stored.animation_sources.len(), 1);
    assert_eq!(stored.animation_sources[0].model, bake.path);
    let clips = core.animation_clips(hero).unwrap();
    assert!(
        clips["clips"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "Walk" && c["from"] == bake.path.as_str()),
        "{clips}"
    );

    // Baking is one undo step: undoing it removes the new file.
    let other = core
        .bake_retargeted_clips(HERO, &from_mannequin(), Some("assets/anims/walks.glb"))
        .unwrap();
    assert!(core.assets.exists(&other.path));
    let undone = core.undo().unwrap();
    assert!(undone.is_some_and(|l| l.contains("walks.glb")));
    assert!(!core.assets.exists(&other.path));
}

#[test]
fn bad_retarget_requests_are_refused() {
    let (_dir, mut core) = core_with_bipeds();
    let own = AnimationSource {
        model: HERO.into(),
        ..AnimationSource::default()
    };
    assert!(core.open_retarget(HERO, &own, None).is_err());
    let missing = AnimationSource {
        model: "assets/nope.glb".into(),
        ..AnimationSource::default()
    };
    assert!(core.open_retarget(HERO, &missing, None).is_err());
    let not_model = AnimationSource {
        model: "assets/chars/hero.png".into(),
        ..AnimationSource::default()
    };
    assert!(core.open_retarget(HERO, &not_model, None).is_err());
    let src = from_mannequin();
    assert!(core.open_retarget("../outside.glb", &src, None).is_err());
    assert!(core.open_retarget(HERO, &src, Some("Dance")).is_err());
    for out in ["assets/x.png", HERO, MANNEQUIN, "../x.glb"] {
        assert!(
            core.bake_retargeted_clips(HERO, &src, Some(out)).is_err(),
            "{out}"
        );
    }
    // Nothing matches: nothing to bake.
    let mut none = from_mannequin();
    for (bone, _) in core.retarget_report(HERO, &src).unwrap().bones {
        none.bone_map.insert(bone, String::new());
    }
    let e = core.bake_retargeted_clips(HERO, &none, None).unwrap_err();
    assert!(e.to_string().contains("no clip"), "{e}");
}
