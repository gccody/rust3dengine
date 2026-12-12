//! Vertex colours painted onto one placed mesh.
//!
//! Artists paint masks onto meshes to blend material layers (moss on the top of a rock,
//! dirt along the bottom of a wall, wet patches), to tint variations of one model, or to
//! darken crevices: Unreal's mesh paint mode, Unity's Polybrush. The colours belong to the
//! *instance*, not the model: two copies of one rock carry different moss. So they live on
//! the [`crate::MeshRenderer`] ([`crate::MeshRenderer::vertex_paint`]) and travel with the
//! scene, prefabs, copies and undo snapshots like any component value; the model file
//! stays untouched.
//!
//! The colours replace the mesh's own vertex colours, one list per *part* in the order the
//! renderer draws them: the primitives of a glTF node, the single mesh of a built-in
//! shape, the material runs of an editable mesh. A list whose length does not match its
//! part (the model was re-exported with other vertices, the editable mesh was edited) is
//! ignored, so the mesh draws as if unpainted rather than with scrambled colours.
//!
//! Colours are linear RGBA8, the values shaders read (a 50% mask is 128). Scenes store a
//! list as text: eight hex digits per vertex, `xN` after one for a run of `N` equal ones,
//! so unpainted stretches cost a few bytes. Lists are shared (`Arc`): copying a renderer,
//! undo snapshots and the renderer's GPU cache share one list until it changes.

use std::fmt::Write as _;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Most vertices one painted part may have.
pub const MAX_PAINT_VERTICES: usize = 1 << 22;
/// Most painted parts one mesh renderer may have.
pub const MAX_PAINT_PARTS: usize = 256;
/// The colour of an unpainted vertex (white: multiplies to no change, masks at full).
pub const UNPAINTED: [u8; 4] = [255, 255, 255, 255];

/// Why a stored colour list is not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VertexPaintError {
    /// A token is not eight hex digits with an optional `xN` run length.
    #[error("vertex colour `{0}` is not eight hex digits (with an optional xN repeat)")]
    BadToken(String),
    /// The list (or a run) is longer than [`MAX_PAINT_VERTICES`].
    #[error("a painted part has more than {MAX_PAINT_VERTICES} vertices")]
    TooLong,
    /// More parts than [`MAX_PAINT_PARTS`].
    #[error("more than {MAX_PAINT_PARTS} painted parts")]
    TooManyParts,
}

/// The painted colours of one mesh part, one linear RGBA8 colour per vertex.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct VertexColors(pub Arc<Vec<[u8; 4]>>);

impl VertexColors {
    /// `n` unpainted (white) vertices.
    #[must_use]
    pub fn unpainted(n: usize) -> Self {
        Self(Arc::new(vec![UNPAINTED; n.min(MAX_PAINT_VERTICES)]))
    }

    /// The number of vertices.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the list has no vertices.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether every vertex is unpainted (white).
    #[must_use]
    pub fn is_unpainted(&self) -> bool {
        self.0.iter().all(|c| *c == UNPAINTED)
    }

    /// The colours as linear floats.
    #[must_use]
    pub fn linear(&self, i: usize) -> Option<[f32; 4]> {
        self.0.get(i).map(|c| c.map(|v| f32::from(v) / 255.0))
    }

    /// The compact text form (see the module docs).
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let mut i = 0;
        let colors = &self.0;
        while i < colors.len() {
            let c = colors[i];
            let mut run = 1;
            while i + run < colors.len() && colors[i + run] == c {
                run += 1;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{:02x}{:02x}{:02x}{:02x}", c[0], c[1], c[2], c[3]);
            if run > 1 {
                let _ = write!(out, "x{run}");
            }
            i += run;
        }
        out
    }

    /// Parses the compact text form.
    ///
    /// # Errors
    /// A malformed token or a list longer than [`MAX_PAINT_VERTICES`].
    pub fn from_text(text: &str) -> Result<Self, VertexPaintError> {
        let mut colors = Vec::new();
        for token in text.split_whitespace() {
            let (hex, run) = match token.split_once('x') {
                Some((hex, run)) => (
                    hex,
                    run.parse::<usize>()
                        .map_err(|_| VertexPaintError::BadToken(token.into()))?,
                ),
                None => (token, 1),
            };
            if hex.len() != 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(VertexPaintError::BadToken(token.into()));
            }
            let byte = |i: usize| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0);
            let c = [byte(0), byte(1), byte(2), byte(3)];
            if colors.len() + run > MAX_PAINT_VERTICES {
                return Err(VertexPaintError::TooLong);
            }
            colors.extend(std::iter::repeat_n(c, run));
        }
        Ok(Self(Arc::new(colors)))
    }
}

impl Serialize for VertexColors {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_text())
    }
}

impl<'de> Deserialize<'de> for VertexColors {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::from_text(&text).map_err(serde::de::Error::custom)
    }
}

/// The vertex colours painted onto one mesh renderer: one list per mesh part (an empty
/// list leaves its part unpainted). See the module docs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct VertexPaint {
    /// The lists, in the renderer's part order.
    pub parts: Vec<VertexColors>,
}

impl<'de> Deserialize<'de> for VertexPaint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let parts = Vec::<VertexColors>::deserialize(d)?;
        if parts.len() > MAX_PAINT_PARTS {
            return Err(serde::de::Error::custom(VertexPaintError::TooManyParts));
        }
        Ok(Self { parts })
    }
}

impl VertexPaint {
    /// Whether nothing is painted (scenes then do not write it).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parts.iter().all(VertexColors::is_empty)
    }

    /// The colours of part `part` when they fit a part of `vertices` vertices.
    #[must_use]
    pub fn part(&self, part: usize, vertices: usize) -> Option<&VertexColors> {
        self.parts
            .get(part)
            .filter(|c| !c.is_empty() && c.len() == vertices)
    }

    /// Whether some non-empty list does not fit its part (`sizes`: the vertex count of
    /// each part of the mesh as it is now): the mesh changed since it was painted.
    #[must_use]
    pub fn mismatched(&self, sizes: &[usize]) -> bool {
        self.parts.len() > sizes.len() && self.parts[sizes.len()..].iter().any(|c| !c.is_empty())
            || self
                .parts
                .iter()
                .zip(sizes)
                .any(|(c, n)| !c.is_empty() && c.len() != *n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips_with_runs() {
        let mut v = vec![UNPAINTED; 5];
        v[2] = [255, 0, 0, 255];
        v.extend([[0, 0, 0, 0]; 3]);
        let c = VertexColors(Arc::new(v));
        let text = c.to_text();
        assert_eq!(text, "ffffffffx2 ff0000ff ffffffffx2 00000000x3");
        assert_eq!(VertexColors::from_text(&text).unwrap(), c);
        assert_eq!(VertexColors::from_text("").unwrap().len(), 0);
    }

    #[test]
    fn bad_text_is_refused() {
        for bad in ["fff", "zzzzzzzz", "ffffffffxq", "ffffffffx99999999999"] {
            assert!(VertexColors::from_text(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parts_fit_only_their_own_size() {
        let paint = VertexPaint {
            parts: vec![VertexColors::unpainted(4), VertexColors::default()],
        };
        assert!(paint.part(0, 4).is_some());
        assert!(paint.part(0, 5).is_none());
        assert!(paint.part(1, 0).is_none(), "an empty list paints nothing");
        assert!(!paint.mismatched(&[4, 9]));
        assert!(paint.mismatched(&[5, 9]));
        assert!(!paint.is_empty());
        assert!(VertexPaint::default().is_empty());
    }

    #[test]
    fn serde_uses_the_compact_text() {
        let paint = VertexPaint {
            parts: vec![VertexColors::unpainted(3)],
        };
        let ron = ron::to_string(&paint).unwrap();
        assert_eq!(ron, "[\"ffffffffx3\"]");
        let back: VertexPaint = ron::from_str(&ron).unwrap();
        assert_eq!(back, paint);
        assert!(ron::from_str::<VertexPaint>("[\"nothex!!\"]").is_err());
    }
}
