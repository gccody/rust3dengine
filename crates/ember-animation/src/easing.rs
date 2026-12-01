//! Easing curves for tweening (UI motion, doors, camera moves, procedural animation).
//!
//! Every curve maps `t ∈ [0, 1]` to a progress value with `f(0) = 0` and `f(1) = 1`; inputs
//! outside the range (or NaN) are clamped first, so a script can feed a raw timer without
//! guarding it. `back` and `elastic` overshoot in between, by design. The formulas follow
//! Robert Penner's easing equations (the de-facto standard used by CSS and most engines), in
//! `f64` because Spark floats are 64-bit.

use std::f64::consts::PI;

macro_rules! easings {
    ($($variant:ident => $name:literal),* $(,)?) => {
        /// A named easing curve.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Easing {
            $(
                #[doc = concat!("`", $name, "`")]
                $variant
            ),*
        }

        impl Easing {
            /// Every curve, in documentation order.
            pub const ALL: &'static [Easing] = &[$(Easing::$variant),*];

            /// The snake_case name used by scripts.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self {
                    $(Easing::$variant => $name),*
                }
            }

            /// Looks a curve up by its snake_case name (case-insensitive).
            #[must_use]
            pub fn from_name(name: &str) -> Option<Self> {
                let lower = name.to_ascii_lowercase();
                match lower.as_str() {
                    $($name => Some(Easing::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

easings! {
    Linear => "linear",
    Smoothstep => "smoothstep",
    QuadIn => "quad_in",
    QuadOut => "quad_out",
    QuadInOut => "quad_in_out",
    CubicIn => "cubic_in",
    CubicOut => "cubic_out",
    CubicInOut => "cubic_in_out",
    QuartIn => "quart_in",
    QuartOut => "quart_out",
    QuartInOut => "quart_in_out",
    QuintIn => "quint_in",
    QuintOut => "quint_out",
    QuintInOut => "quint_in_out",
    SineIn => "sine_in",
    SineOut => "sine_out",
    SineInOut => "sine_in_out",
    ExpoIn => "expo_in",
    ExpoOut => "expo_out",
    ExpoInOut => "expo_in_out",
    CircIn => "circ_in",
    CircOut => "circ_out",
    CircInOut => "circ_in_out",
    BackIn => "back_in",
    BackOut => "back_out",
    BackInOut => "back_in_out",
    ElasticIn => "elastic_in",
    ElasticOut => "elastic_out",
    ElasticInOut => "elastic_in_out",
    BounceIn => "bounce_in",
    BounceOut => "bounce_out",
    BounceInOut => "bounce_in_out",
}

/// Builds an in-out curve from an "in" curve.
fn in_out(t: f64, f: impl Fn(f64) -> f64) -> f64 {
    if t < 0.5 {
        f(t * 2.0) * 0.5
    } else {
        1.0 - f((1.0 - t) * 2.0) * 0.5
    }
}

fn bounce_out(t: f64) -> f64 {
    const N: f64 = 7.5625;
    const D: f64 = 2.75;
    if t < 1.0 / D {
        N * t * t
    } else if t < 2.0 / D {
        let t = t - 1.5 / D;
        N * t * t + 0.75
    } else if t < 2.5 / D {
        let t = t - 2.25 / D;
        N * t * t + 0.9375
    } else {
        let t = t - 2.625 / D;
        N * t * t + 0.984375
    }
}

fn back_in(t: f64) -> f64 {
    const C1: f64 = 1.70158;
    const C3: f64 = C1 + 1.0;
    C3 * t * t * t - C1 * t * t
}

fn elastic_in(t: f64) -> f64 {
    if t <= 0.0 || t >= 1.0 {
        return t;
    }
    let c4 = 2.0 * PI / 3.0;
    -(2f64.powf(10.0 * t - 10.0)) * ((t * 10.0 - 10.75) * c4).sin()
}

fn expo_in(t: f64) -> f64 {
    if t <= 0.0 {
        0.0
    } else {
        2f64.powf(10.0 * t - 10.0)
    }
}

fn circ_in(t: f64) -> f64 {
    1.0 - (1.0 - t * t).max(0.0).sqrt()
}

impl Easing {
    /// Applies the curve to `t` (clamped to `[0, 1]`; NaN counts as 0).
    #[must_use]
    pub fn apply(self, t: f64) -> f64 {
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        // Exact end points for every curve (elastic/expo only approach them otherwise).
        if t == 0.0 || t == 1.0 {
            return t;
        }
        let out = |f: fn(f64) -> f64| 1.0 - f(1.0 - t);
        match self {
            Self::Linear => t,
            Self::Smoothstep => t * t * (3.0 - 2.0 * t),
            Self::QuadIn => t * t,
            Self::QuadOut => out(|t| t * t),
            Self::QuadInOut => in_out(t, |t| t * t),
            Self::CubicIn => t.powi(3),
            Self::CubicOut => out(|t| t.powi(3)),
            Self::CubicInOut => in_out(t, |t| t.powi(3)),
            Self::QuartIn => t.powi(4),
            Self::QuartOut => out(|t| t.powi(4)),
            Self::QuartInOut => in_out(t, |t| t.powi(4)),
            Self::QuintIn => t.powi(5),
            Self::QuintOut => out(|t| t.powi(5)),
            Self::QuintInOut => in_out(t, |t| t.powi(5)),
            Self::SineIn => 1.0 - (t * PI / 2.0).cos(),
            Self::SineOut => (t * PI / 2.0).sin(),
            Self::SineInOut => -((PI * t).cos() - 1.0) / 2.0,
            Self::ExpoIn => expo_in(t),
            Self::ExpoOut => out(expo_in),
            Self::ExpoInOut => in_out(t, expo_in),
            Self::CircIn => circ_in(t),
            Self::CircOut => out(circ_in),
            Self::CircInOut => in_out(t, circ_in),
            Self::BackIn => back_in(t),
            Self::BackOut => out(back_in),
            Self::BackInOut => in_out(t, back_in),
            Self::ElasticIn => elastic_in(t),
            Self::ElasticOut => out(elastic_in),
            Self::ElasticInOut => in_out(t, elastic_in),
            Self::BounceIn => 1.0 - bounce_out(1.0 - t),
            Self::BounceOut => bounce_out(t),
            Self::BounceInOut => in_out(t, |t| 1.0 - bounce_out(1.0 - t)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_curve_starts_at_zero_and_ends_at_one() {
        for &e in Easing::ALL {
            assert_eq!(e.apply(0.0), 0.0, "{e:?}");
            assert_eq!(e.apply(1.0), 1.0, "{e:?}");
            assert_eq!(e.apply(-3.0), 0.0, "{e:?} clamps below");
            assert_eq!(e.apply(7.0), 1.0, "{e:?} clamps above");
            assert_eq!(e.apply(f64::NAN), 0.0, "{e:?} NaN");
            for i in 1..100 {
                let v = e.apply(f64::from(i) / 100.0);
                assert!(v.is_finite() && (-0.5..=1.5).contains(&v), "{e:?}: {v}");
            }
            assert_eq!(Easing::from_name(e.name()), Some(e));
        }
    }

    #[test]
    fn known_values() {
        assert_eq!(Easing::Linear.apply(0.25), 0.25);
        assert_eq!(Easing::QuadIn.apply(0.5), 0.25);
        assert_eq!(Easing::QuadOut.apply(0.5), 0.75);
        assert_eq!(Easing::Smoothstep.apply(0.5), 0.5);
        assert!((Easing::SineInOut.apply(0.5) - 0.5).abs() < 1e-12);
        for e in [
            Easing::QuadInOut,
            Easing::CubicInOut,
            Easing::BounceInOut,
            Easing::BackInOut,
        ] {
            assert!((e.apply(0.5) - 0.5).abs() < 1e-9, "{e:?} is symmetric");
        }
        assert!(Easing::BackIn.apply(0.2) < 0.0, "back overshoots");
        assert!(Easing::ElasticOut.apply(0.1) > 1.0, "elastic overshoots");
        // Monotonic curves really are monotonic.
        for e in [
            Easing::CubicInOut,
            Easing::ExpoOut,
            Easing::CircIn,
            Easing::SineIn,
        ] {
            let mut last = 0.0;
            for i in 0..=100 {
                let v = e.apply(f64::from(i) / 100.0);
                assert!(v >= last - 1e-12, "{e:?}");
                last = v;
            }
        }
        assert_eq!(Easing::from_name("Quad_In"), Some(Easing::QuadIn));
        assert_eq!(Easing::from_name("wobble"), None);
    }
}
