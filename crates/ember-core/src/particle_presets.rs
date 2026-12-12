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
//!
//! The presets draw the engine's generated textures (`builtin:flame`, `builtin:smoke`,
//! `builtin:spark`; see [`BuiltinParticleTexture`]) so they look like the real thing in a
//! project without any images, and use the lifetime curves and turbulence to move like it.
//!
//! Each preset is a module stack ([`crate::particle_modules`]), written out in run order
//! so the editor shows exactly what the effect is made of: fire and smoke rise on a
//! *Force* (buoyancy, not gravity), the magic swirl orbits on a *Vortex* held together by a
//! *Speed Limit*. The others only use built-in modules in their classic order, so the GPU
//! can still simulate them.

use glam::{Vec3, Vec4};

use crate::particle_modules::{
    ForceModule, ModuleSlot, ParticleModule, SpeedLimitModule, VortexModule,
};
use crate::particles::{
    BuiltinParticleTexture, EmitterShape, Flipbook, FloatRange, ParticleBlend, ParticleBurst,
    ParticleCurve, ParticleEmitter, ParticleGradient, ParticleNoise,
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
    /// Glowing motes spiralling up around the entity (portals, spells, pickups).
    MagicSwirl,
}

impl EffectPreset {
    /// Every preset, in menu order.
    pub const ALL: [EffectPreset; 6] = [
        EffectPreset::Sparkles,
        EffectPreset::SparkleBurst,
        EffectPreset::Fire,
        EffectPreset::Smoke,
        EffectPreset::Dust,
        EffectPreset::MagicSwirl,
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
            Self::MagicSwirl => "Magic Swirl",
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

    /// The emitter of this effect, with its module stack.
    #[must_use]
    pub fn emitter(self) -> ParticleEmitter {
        let mut e = self.settings();
        e.modules = self
            .modules()
            .into_iter()
            .map(|module| ModuleSlot {
                module,
                enabled: true,
            })
            .collect();
        e
    }

    /// The module stack of this effect, in run order.
    fn modules(self) -> Vec<ParticleModule> {
        use ParticleModule as M;
        let spawn = [
            M::Shape,
            M::Velocity,
            M::Lifetime,
            M::Size,
            M::Rotation,
            M::Color,
        ];
        let (emit, update, render): (&[M], Vec<M>, &[M]) = match self {
            Self::Sparkles => (
                &[M::SpawnRate],
                vec![M::Gravity, M::SpeedOverLife],
                &[M::SizeOverLife, M::ColorOverLife, M::Sprite],
            ),
            Self::SparkleBurst => (
                &[M::SpawnBursts],
                vec![M::Gravity, M::Drag],
                &[M::SizeOverLife, M::ColorOverLife, M::Sprite],
            ),
            Self::Fire => (
                &[M::SpawnRate],
                vec![
                    M::Force(ForceModule {
                        acceleration: Vec3::new(0.0, 2.0, 0.0),
                        local: false,
                    }),
                    M::Turbulence,
                    M::Drag,
                ],
                &[M::SizeOverLife, M::ColorOverLife, M::Sprite],
            ),
            Self::Smoke => (
                &[M::SpawnRate],
                vec![
                    M::Force(ForceModule {
                        acceleration: Vec3::new(0.0, 0.25, 0.0),
                        local: false,
                    }),
                    M::Turbulence,
                    M::Drag,
                    M::SpinOverLife,
                ],
                &[M::SizeOverLife, M::ColorOverLife, M::Sprite],
            ),
            Self::Dust => (
                &[M::SpawnBursts],
                vec![M::Gravity, M::Turbulence, M::Drag, M::SpeedOverLife],
                &[M::SizeOverLife, M::ColorOverLife, M::Sprite],
            ),
            Self::MagicSwirl => (
                &[M::SpawnRate],
                vec![
                    // At the speed limit a pull of v²/r holds a ring of r = 0.6 m.
                    M::Vortex(VortexModule {
                        axis: Vec3::Y,
                        strength: 6.0,
                        pull: 3.3,
                    }),
                    M::Force(ForceModule {
                        acceleration: Vec3::new(0.0, 1.5, 0.0),
                        local: true,
                    }),
                    M::Drag,
                    M::SpeedLimit(SpeedLimitModule { max_speed: 1.4 }),
                ],
                &[M::SizeOverLife, M::ColorOverLife, M::Sprite],
            ),
        };
        let mut all: Vec<M> = emit.to_vec();
        all.extend(spawn);
        all.extend(update);
        all.extend_from_slice(render);
        all
    }

    /// The emitter settings of this effect (the built-in modules' settings).
    fn settings(self) -> ParticleEmitter {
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
                // Shoot out, then float.
                speed_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (0.6, 0.45)]),
                angular_velocity: FloatRange::new(-90.0, 90.0),
                blend: ParticleBlend::Alpha,
                texture: Some(BuiltinParticleTexture::Spark.path()),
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
                angular_velocity: FloatRange::new(-180.0, 180.0),
                blend: ParticleBlend::Alpha,
                texture: Some(BuiltinParticleTexture::Spark.path()),
                ..base
            },
            // Large, upright flame tongues from the built-in flipbook (each starts on a
            // random frame, so neighbours never flicker in step) overlapping into one fire
            // (small separate tongues read as a cluster of candles) whose hot
            // yellow base cools to red tips, rising faster as they go (buoyancy) and swayed
            // by a fine, fast turbulence.
            Self::Fire => ParticleEmitter {
                rate: 45.0,
                prewarm: true,
                lifetime: FloatRange::new(0.55, 0.9),
                speed: FloatRange::new(0.35, 0.8),
                shape: EmitterShape::Cone {
                    angle: 6.0,
                    radius: 0.14,
                },
                direction_randomness: 0.05,
                size: FloatRange::new(0.6, 0.95),
                rotation: FloatRange::new(-8.0, 8.0),
                color: Vec4::new(1.0, 0.6, 0.2, 1.0),
                color_alt: Some(Vec4::new(1.0, 0.45, 0.12, 1.0)),
                intensity: 2.2,
                // A torch reads as a flame in a night scene too, not a white blob: the
                // night exposure brightens it by only a fifth of its stops.
                exposure_weight: 0.2,
                // Buoyancy is the Force module (see `modules`).
                drag: 0.6,
                noise: ParticleNoise {
                    strength: 1.6,
                    frequency: 1.6,
                    scroll: 1.2,
                    octaves: 2,
                },
                size_over_lifetime: ParticleCurve::from_keys(&[
                    (0.0, 0.55),
                    (0.2, 1.0),
                    (0.65, 0.75),
                    (1.0, 0.2),
                ]),
                color_over_lifetime: ParticleGradient::from_keys(&[
                    (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                    (0.12, Vec4::new(1.0, 1.0, 1.0, 0.8)),
                    (0.45, Vec4::new(1.0, 0.65, 0.4, 0.65)),
                    (0.8, Vec4::new(0.9, 0.35, 0.2, 0.3)),
                    (1.0, Vec4::new(0.5, 0.2, 0.15, 0.0)),
                ]),
                blend: ParticleBlend::Alpha,
                soft_distance: 0.25,
                texture: Some(BuiltinParticleTexture::Flame.path()),
                flipbook: Flipbook {
                    columns: 4,
                    rows: 4,
                    fps: 18.0,
                    random_start: true,
                },
                ..base
            },
            // Light grey, thin puffs that grow a lot and overlap: a dark, opaque puff
            // reads as a blob against a dark room, a light thin one as smoke against both
            // a room and the sky.
            Self::Smoke => ParticleEmitter {
                rate: 10.0,
                prewarm: true,
                lifetime: FloatRange::new(3.5, 5.0),
                speed: FloatRange::new(0.35, 0.7),
                shape: EmitterShape::Cone {
                    angle: 10.0,
                    radius: 0.25,
                },
                direction_randomness: 0.15,
                size: FloatRange::new(0.5, 0.8),
                angular_velocity: FloatRange::new(-20.0, 20.0),
                color: Vec4::new(0.55, 0.55, 0.57, 1.0),
                color_alt: Some(Vec4::new(0.7, 0.7, 0.72, 1.0)),
                // Rises on the Force module (see `modules`).
                drag: 0.4,
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.8), (1.0, 3.2)]),
                // Slows its spin as it spreads; curls on broad, slow turbulence.
                spin_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (1.0, 0.25)]),
                noise: ParticleNoise {
                    strength: 0.35,
                    frequency: 0.5,
                    scroll: 0.3,
                    octaves: 2,
                },
                texture: Some(BuiltinParticleTexture::Smoke.path()),
                color_over_lifetime: ParticleGradient::from_keys(&[
                    (0.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                    (0.2, Vec4::new(1.0, 1.0, 1.0, 0.6)),
                    (0.6, Vec4::new(1.0, 1.0, 1.0, 0.35)),
                    (1.0, Vec4::new(1.0, 1.0, 1.0, 0.0)),
                ]),
                blend: ParticleBlend::Alpha,
                soft_distance: 0.6,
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
                // Thrown out, then hanging in the air and drifting.
                speed_over_lifetime: ParticleCurve::from_keys(&[(0.0, 1.0), (0.5, 0.35)]),
                noise: ParticleNoise {
                    strength: 0.5,
                    frequency: 0.7,
                    scroll: 0.4,
                    octaves: 2,
                },
                texture: Some(BuiltinParticleTexture::Smoke.path()),
                blend: ParticleBlend::Alpha,
                soft_distance: 0.3,
                lit: 1.0,
                ..base
            },
            // Motes born on a ring, swept round by the vortex (whose pull keeps the ring
            // together) and lifted by an upward force; the speed limit stops the swirl
            // from flinging them out as the vortex keeps pushing.
            Self::MagicSwirl => ParticleEmitter {
                rate: 70.0,
                lifetime: FloatRange::new(1.8, 2.6),
                speed: FloatRange::new(0.1, 0.3),
                shape: EmitterShape::Cone {
                    angle: 90.0,
                    radius: 0.6,
                },
                direction_randomness: 0.3,
                size: FloatRange::new(0.12, 0.22),
                color: Vec4::new(0.6, 0.35, 1.0, 1.0),
                color_alt: Some(Vec4::new(0.3, 0.85, 1.0, 1.0)),
                intensity: 3.0,
                drag: 0.3,
                size_over_lifetime: ParticleCurve::from_keys(&[(0.0, 0.3), (0.2, 1.0), (1.0, 0.0)]),
                color_over_lifetime: fade(1.0, 0.15),
                angular_velocity: FloatRange::new(-120.0, 120.0),
                blend: ParticleBlend::Alpha,
                texture: Some(BuiltinParticleTexture::Spark.path()),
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

    /// Fire reads as a flame, not a pile of orange balls: overlapping flipbook flame tongues whose hot
    /// yellow base cools to red tips and tapers as it rises. Smoke is light and thin, so
    /// it does not read as a dark blob in a dim room.
    #[test]
    fn fire_tapers_and_cools_and_smoke_is_thin() {
        let fire = EffectPreset::Fire.emitter();
        let tint = |e: &ParticleEmitter, t: f32| e.color * e.color_over_lifetime.evaluate(t);
        let (young, old) = (tint(&fire, 0.1), tint(&fire, 0.8));
        assert!(
            young.y / young.x > 2.0 * old.y / old.x,
            "yellow base, red tips: {young} -> {old}"
        );
        assert!(
            fire.size_over_lifetime.evaluate(1.0) < 0.3 * fire.size_over_lifetime.evaluate(0.15)
        );
        let buoyancy = fire.module_stack().iter().find_map(|s| match &s.module {
            ParticleModule::Force(f) => Some(f.acceleration),
            _ => None,
        });
        assert!(
            buoyancy.is_some_and(|a| a.y > 0.0),
            "flames rise faster as they go (a buoyancy force)"
        );
        assert_eq!(fire.gravity, Vec3::ZERO);
        assert!(
            fire.rate >= 30.0 && fire.size.max <= 1.0,
            "many overlapping tongues"
        );
        assert!(fire.soft_distance > 0.0);
        // A night exposure (+6 stops) does not blow the flame out to white: it gets
        // brighter on screen, by far fewer stops than a lamp.
        let night = fire.exposed_intensity(6.0) * 6.0f32.exp2();
        assert!(
            night > fire.intensity && night < 4.0 * fire.intensity,
            "{night}"
        );
        // Animated flame tongues that stay upright.
        let flame = BuiltinParticleTexture::Flame;
        assert_eq!(fire.texture.as_deref(), Some(flame.path().as_str()));
        assert_eq!(fire.flipbook.grid(), flame.grid());
        assert!(fire.flipbook.fps > 0.0 && fire.flipbook.random_start);
        assert!(fire.rotation.min.abs() <= 15.0 && fire.rotation.max.abs() <= 15.0);
        assert_eq!(fire.angular_velocity, FloatRange::constant(0.0));

        let smoke = EffectPreset::Smoke.emitter();
        let peak = (0..=20)
            .map(|i| smoke.color_over_lifetime.evaluate(i as f32 / 20.0).w)
            .fold(0.0_f32, f32::max);
        assert!(peak <= 0.65, "thin puffs: {peak}");
        assert!(smoke.color.x >= 0.5, "light grey: {}", smoke.color);
        assert!(
            smoke.size_over_lifetime.evaluate(1.0) >= 3.0 * smoke.size_over_lifetime.evaluate(0.0)
        );
        assert!(smoke.soft_distance >= 0.5);
        assert!(smoke.noise.active(), "smoke curls");
    }

    /// Every preset draws a built-in texture (they look real in a project without images).
    #[test]
    fn presets_use_builtin_textures() {
        for p in EffectPreset::ALL {
            let e = p.emitter();
            let texture = e.texture.as_deref().unwrap_or_default();
            assert!(
                BuiltinParticleTexture::from_path(texture).is_some(),
                "{}: {texture}",
                p.label()
            );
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

    /// Every preset is a written-out module stack that is exactly what runs (no module
    /// added behind its back), and the presets without stackable modules keep the classic
    /// pipeline the GPU can simulate.
    #[test]
    fn presets_are_module_stacks() {
        for p in EffectPreset::ALL {
            let e = p.emitter();
            assert!(!e.modules.is_empty(), "{}", p.label());
            assert_eq!(e.module_stack(), e.modules, "{}", p.label());
            let stackable = e.modules.iter().any(|s| s.module.is_stackable());
            assert_eq!(e.has_plain_stack(), !stackable, "{}", p.label());
        }
        for p in [
            EffectPreset::Sparkles,
            EffectPreset::SparkleBurst,
            EffectPreset::Dust,
        ] {
            assert!(
                p.emitter().gpu_unsupported_reason().is_none(),
                "{}",
                p.label()
            );
        }
        let swirl = EffectPreset::MagicSwirl.emitter();
        let ids: Vec<_> = swirl.modules.iter().map(|s| s.module.info().id).collect();
        let vortex = ids.iter().position(|i| *i == "vortex").unwrap();
        let limit = ids.iter().position(|i| *i == "speed_limit").unwrap();
        assert!(
            vortex < limit,
            "the limit holds back the vortex above it: {ids:?}"
        );
        assert_eq!(
            EffectPreset::from_label("magic_swirl"),
            Some(EffectPreset::MagicSwirl)
        );
    }
}
