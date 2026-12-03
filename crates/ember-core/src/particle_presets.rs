//! Ready-made particle effects: the emitter a newcomer gets from **Add Component →
//! Particle Emitter**, and the Create menu's effect presets (sparkle burst, fire, smoke,
//! dust).
//!
//! [`ParticleEmitter::default`] is the *data* default: scene files leave out fields equal
//! to it, so changing it would silently change every emitter already saved. It is also a
//! poor first impression — a pale additive glow that vanishes against a bright sky and a
//! light floor. New emitters therefore start from [`EffectPreset::Sparkles`] instead, and
//! every preset is chosen to read on the default scene (sky, sun, light grey floor) as well
//! as on a dark one: alpha blending (additive light disappears on bright backgrounds),
//! saturated colours with an intensity above 1 so they also glow through bloom in the dark,
//! and sizes that are visible from the default camera distance. Presets only set fields
//! that matter for the effect and take the rest from the data default, so fields added to
//! the emitter later keep their defaults here too.

use glam::{Vec3, Vec4};

use crate::particles::{
    EmitterShape, FloatRange, ParticleBlend, ParticleBurst, ParticleCurve, ParticleEmitter,
    ParticleGradient,
};

/// A ready-made particle effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectPreset {
    /// A steady fountain of warm sparkles: the emitter **Add Component** creates.
    Sparkles,
    /// Bright sparks bursting out in every direction and falling (pickups, hits); repeats
    /// every 1.5 s until *Looping* is turned off.
    SparkleBurst,
    /// A flickering flame rising from a small disc (torches, campfires, lava).
    Fire,
    /// Soft grey puffs that rise, grow and drift (chimneys, burning things).
    Smoke,
    /// A ring of brown dust kicked up from the ground (landings, footsteps); repeats every
    /// 2 s until *Looping* is turned off.
    Dust,
}

impl EffectPreset {
    /// Every preset, in menu order.
    pub const ALL: [EffectPreset; 5] = [
        EffectPreset::Sparkles,
        EffectPreset::SparkleBurst,
        EffectPreset::Fire,
        EffectPreset::Smoke,
        EffectPreset::Dust,
    ];

    /// Name shown in menus (and given to the entity a menu creates).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Sparkles => "Sparkles",
            Self::SparkleBurst => "Sparkle Burst",
            Self::Fire => "Fire",
            Self::Smoke => "Smoke",
            Self::Dust => "Dust",
        }
    }

    /// The preset called `label` (case-insensitive; `-`, `_` and spaces are ignored, so
    /// `"sparkle_burst"` works too).
    #[must_use]
    pub fn from_label(label: &str) -> Option<Self> {
        let key = |s: &str| -> String {
            s.chars()
                .filter(|c| !matches!(c, ' ' | '-' | '_'))
                .flat_map(char::to_lowercase)
                .collect()
        };
        let want = key(label);
        Self::ALL.into_iter().find(|p| key(p.label()) == want)
    }

    /// The emitter of this effect.
    #[must_use]
    pub fn emitter(self) -> ParticleEmitter {
        let fade = |peak: f32, at: f32| {
            ParticleGradient::from_keys(&[
                (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                (at, Vec4::new(1.0, 1.0, 1.0, peak)),
                (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
            ])
        };
        let base = ParticleEmitter::default();
        match self {
            Self::Sparkles => ParticleEmitter {
                rate: 30.0,
                lifetime: FloatRange::new(1.0, 1.6),
                speed: FloatRange::new(1.8, 2.8),
                shape: EmitterShape::Cone {
                    angle: 25.0,
                    radius: 0.15,
                },
                size: FloatRange::new(0.22, 0.36),
                color: Vec4::new(1.0, 0.42, 0.06, 1.0),
                color_alt: Some(Vec4::new(1.0, 0.68, 0.12, 1.0)),
                intensity: 2.0,
                gravity: Vec3::new(0.0, -1.5, 0.0),
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.3)]),
                color_over_lifetime: fade(1.0, 0.1),
                blend: ParticleBlend::Alpha,
                ..base
            },
            Self::SparkleBurst => ParticleEmitter {
                duration: 1.5,
                rate: 0.0,
                bursts: vec![ParticleBurst {
                    time: 0.0,
                    count: 45,
                    cycles: 1,
                    interval: 0.0,
                }],
                lifetime: FloatRange::new(0.6, 1.1),
                speed: FloatRange::new(3.0, 6.0),
                shape: EmitterShape::Sphere {
                    radius: 0.1,
                    surface: false,
                },
                size: FloatRange::new(0.1, 0.2),
                color: Vec4::new(1.0, 0.85, 0.3, 1.0),
                color_alt: Some(Vec4::new(1.0, 0.45, 0.85, 1.0)),
                intensity: 4.0,
                gravity: Vec3::new(0.0, -6.0, 0.0),
                drag: 1.5,
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.0)]),
                color_over_lifetime: fade(1.0, 0.05),
                blend: ParticleBlend::Alpha,
                ..base
            },
            Self::Fire => ParticleEmitter {
                rate: 45.0,
                prewarm: true,
                lifetime: FloatRange::new(0.6, 1.1),
                speed: FloatRange::new(0.6, 1.4),
                shape: EmitterShape::Cone {
                    angle: 12.0,
                    radius: 0.25,
                },
                size: FloatRange::new(0.45, 0.75),
                angular_velocity: FloatRange::new(-90.0, 90.0),
                color: Vec4::new(1.0, 0.22, 0.02, 1.0),
                color_alt: Some(Vec4::new(1.0, 0.45, 0.04, 1.0)),
                intensity: 2.0,
                gravity: Vec3::new(0.0, 1.5, 0.0),
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.6), (0.3, 1.0), (1.0, 0.2)]),
                color_over_lifetime: ParticleGradient::from_keys(&[
                    (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                    (0.1, Vec4::ONE),
                    (0.6, Vec4::new(1.0, 0.6, 0.4, 0.8)),
                    (1.0, Vec4::new(0.6, 0.3, 0.2, 0.0)),
                ]),
                blend: ParticleBlend::Alpha,
                soft_distance: 0.2,
                ..base
            },
            Self::Smoke => ParticleEmitter {
                rate: 12.0,
                prewarm: true,
                lifetime: FloatRange::new(3.0, 4.5),
                speed: FloatRange::new(0.5, 0.9),
                shape: EmitterShape::Cone {
                    angle: 15.0,
                    radius: 0.3,
                },
                direction_randomness: 0.1,
                size: FloatRange::new(0.6, 0.9),
                angular_velocity: FloatRange::new(-25.0, 25.0),
                color: Vec4::new(0.32, 0.32, 0.35, 1.0),
                color_alt: Some(Vec4::new(0.5, 0.5, 0.53, 1.0)),
                gravity: Vec3::new(0.0, 0.35, 0.0),
                drag: 0.3,
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 2.8)]),
                color_over_lifetime: fade(0.65, 0.15),
                blend: ParticleBlend::Alpha,
                soft_distance: 0.5,
                lit: 1.0,
                ..base
            },
            Self::Dust => ParticleEmitter {
                duration: 2.0,
                rate: 0.0,
                bursts: vec![ParticleBurst {
                    time: 0.0,
                    count: 30,
                    cycles: 1,
                    interval: 0.0,
                }],
                lifetime: FloatRange::new(0.8, 1.4),
                speed: FloatRange::new(1.5, 3.0),
                shape: EmitterShape::Cone {
                    angle: 80.0,
                    radius: 0.3,
                },
                size: FloatRange::new(0.35, 0.6),
                angular_velocity: FloatRange::new(-40.0, 40.0),
                color: Vec4::new(0.6, 0.5, 0.38, 1.0),
                color_alt: Some(Vec4::new(0.75, 0.66, 0.52, 1.0)),
                gravity: Vec3::new(0.0, -0.5, 0.0),
                drag: 3.0,
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.6), (1.0, 2.2)]),
                color_over_lifetime: fade(0.8, 0.08),
                blend: ParticleBlend::Alpha,
                soft_distance: 0.3,
                lit: 1.0,
                ..base
            },
        }
    }
}

impl ParticleEmitter {
    /// The emitter a newly added Particle Emitter component starts with in the editor
    /// ([`EffectPreset::Sparkles`]; see the module docs for why it is not
    /// [`ParticleEmitter::default`]).
    #[must_use]
    pub fn starter() -> Self {
        EffectPreset::Sparkles.emitter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_round_trip_and_are_unique() {
        for p in EffectPreset::ALL {
            assert_eq!(EffectPreset::from_label(p.label()), Some(p));
        }
        assert_eq!(
            EffectPreset::from_label("sparkle_burst"),
            Some(EffectPreset::SparkleBurst)
        );
        assert_eq!(EffectPreset::from_label("FIRE"), Some(EffectPreset::Fire));
        assert_eq!(EffectPreset::from_label("lava lamp"), None);
        let mut labels: Vec<_> = EffectPreset::ALL.iter().map(|p| p.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), EffectPreset::ALL.len());
    }

    /// Every preset reads on a bright default scene as well as a dark one: alpha blended
    /// (additive light vanishes on a bright sky), visible size, actually emits, and
    /// stays within the sanitizing limits so nothing is clamped away.
    #[test]
    fn presets_are_visible_and_sane() {
        for p in EffectPreset::ALL {
            let e = p.emitter();
            let name = p.label();
            assert_eq!(e.blend, ParticleBlend::Alpha, "{name}");
            assert!(e.play_on_start && e.looping, "{name} plays in the editor");
            let emits =
                e.rate_clamped() > 0.0 || e.active_bursts().iter().any(|b| b.count_clamped() > 0);
            assert!(emits, "{name}");
            assert!(e.size.min >= 0.1, "{name} is big enough to see");
            let alpha_peak = (0..=20)
                .map(|i| e.color_over_lifetime.evaluate(i as f32 / 20.0).w)
                .fold(0.0_f32, f32::max);
            assert!(alpha_peak >= 0.6, "{name} becomes opaque enough");
            assert!(e.intensity_clamped() == e.intensity, "{name}");
            assert!(e.max_lifetime() <= e.duration_clamped().max(5.0), "{name}");
            if e.lit_clamped() < 0.5 {
                // Self-lit effects glow: saturated colour, brighter than the surface.
                assert!(e.intensity >= 2.0, "{name}");
            }
        }
    }

    #[test]
    fn starter_differs_from_the_data_default() {
        let starter = ParticleEmitter::starter();
        assert_eq!(starter, EffectPreset::Sparkles.emitter());
        assert_ne!(starter, ParticleEmitter::default());
        // The data default stays what scene files were written against.
        let d = ParticleEmitter::default();
        assert_eq!(d.blend, ParticleBlend::Additive);
        assert_eq!(d.rate, 20.0);
    }
}
