//! The Scene Settings sections, in panel order.
//!
//! To add a section: write `my_feature.rs` next to this file with a
//! `pub const SECTION: Section` (see [`super::section::Section`] and any
//! existing section, e.g. [`super::bloom`]), declare the module in
//! `scene_settings/mod.rs`, and add one line below. Nothing else in the
//! panel changes: the card, its enable checkbox, search, reset, copy and
//! paste all come from the `Section` value.

use super::section::Section;
use super::{
    ambient_occlusion, anti_aliasing, baked_lighting, bloom, exposure, fog, grading, lightmaps,
    physics, post_volumes, quick, reflection_probes, reflections, scenarios, screen_space_gi,
    shadows, sky, sun, tonemapping, volumetric_fog,
};

/// Every section, top to bottom.
pub const SECTIONS: &[Section] = &[
    quick::SECTION,
    scenarios::SECTION,
    sky::SECTION,
    sun::SECTION,
    fog::SECTION,
    volumetric_fog::SECTION,
    exposure::SECTION,
    tonemapping::SECTION,
    grading::SECTION,
    post_volumes::SECTION,
    bloom::SECTION,
    ambient_occlusion::SECTION,
    screen_space_gi::SECTION,
    reflections::SECTION,
    reflection_probes::SECTION,
    baked_lighting::SECTION,
    lightmaps::SECTION,
    anti_aliasing::SECTION,
    shadows::SECTION,
    physics::SECTION,
];

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::scene::SceneSettings;
    use serde_json::json;

    #[test]
    fn paste_refuses_unsupported_values() {
        use super::super::{anti_aliasing, baked_lighting, reflection_probes, section, shadows};
        let mut s = SceneSettings::default();
        let before = s.clone();
        for (sec, values) in [
            (
                &anti_aliasing::SECTION,
                json!({"environment.msaa_samples": 3}),
            ),
            (
                &shadows::SECTION,
                json!({"environment.shadows": {"cascades": 9, "resolution": 64}}),
            ),
            (
                &shadows::SECTION,
                json!({"environment.shadows": {"local_atlas_resolution": 512, "local_tile_resolution": 1024}}),
            ),
            (
                &reflection_probes::SECTION,
                json!({"environment.reflection_probes": {"max_per_frame": 0}}),
            ),
            (
                &reflection_probes::SECTION,
                json!({"environment.reflection_probes": {"face_budget": 25}}),
            ),
            (
                &baked_lighting::SECTION,
                json!({"environment.dynamic_gi": {"probes_per_frame": 70_000}}),
            ),
            (
                &baked_lighting::SECTION,
                json!({"environment.dynamic_gi": {"captures_per_frame": 65}}),
            ),
            (
                &baked_lighting::SECTION,
                json!({"environment.dynamic_gi": {"blend_time": -1.0}}),
            ),
        ] {
            let r = section::apply_values(sec, &mut s, &values);
            assert!(r.is_err(), "{values} was pasted");
            assert_eq!(s, before, "a refused paste leaves the settings alone");
        }
        section::apply_values(
            &anti_aliasing::SECTION,
            &mut s,
            &json!({"environment.msaa_samples": 8}),
        )
        .unwrap();
        assert_eq!(s.environment.msaa_samples, 8);
        // Resetting a section whose stored value is unsupported works.
        s.environment.shadows.cascades = 9;
        section::reset(&shadows::SECTION, &mut s, &SceneSettings::default());
        assert_eq!(s.environment.shadows.cascades, 4);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn the_simple_view_folds_the_expert_sections_until_a_search() {
        use super::super::{SIMPLE_SECTIONS, simple_split};
        let (first, folded) = simple_split(SECTIONS, "", false);
        assert_eq!((first.len(), folded.len()), (SECTIONS.len(), 0));
        let (first, folded) = simple_split(SECTIONS, "", true);
        let ids: Vec<&str> = first.iter().map(|s| s.id).collect();
        assert_eq!(
            ids, SIMPLE_SECTIONS,
            "the everyday sections, in panel order"
        );
        assert_eq!(first.len() + folded.len(), SECTIONS.len());
        assert_eq!(SECTIONS[0].id, "quick", "Quick setup comes first");
        // A search shows every match unfolded.
        let (first, folded) = simple_split(SECTIONS, "msaa", true);
        assert!(folded.is_empty());
        assert_eq!(
            first.iter().map(|s| s.id).collect::<Vec<_>>(),
            ["anti_aliasing"]
        );
        let (first, _) = simple_split(SECTIONS, "time of day", true);
        assert!(first.iter().any(|s| s.id == "quick"));
    }

    #[test]
    fn section_ids_are_unique() {
        let mut ids: Vec<&str> = SECTIONS.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }

    #[test]
    fn every_owned_path_exists_and_no_two_sections_own_the_same_setting() {
        let root = serde_json::to_value(SceneSettings::default()).unwrap();
        let mut seen: Vec<&str> = Vec::new();
        for s in SECTIONS {
            for p in s.owns {
                assert!(
                    super::super::section::get_path(&root, p).is_some(),
                    "{}: {p} is not a scene setting",
                    s.id
                );
                assert!(!seen.contains(p), "{p} is owned twice");
                seen.push(p);
            }
        }
    }

    #[test]
    fn every_setting_has_a_designed_row() {
        // A new engine setting still shows under "Other settings", but the
        // current ones all belong to a section.
        let left =
            super::super::section::unowned_environment_keys(SECTIONS, &SceneSettings::default());
        // `legacy_exposure` is migration-only and never written.
        assert!(left.is_empty(), "settings without a section: {left:?}");
    }
}
