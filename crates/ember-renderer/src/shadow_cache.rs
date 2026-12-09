//! Reuse of local-light shadow tiles between frames.
//!
//! A point light's shadow is six depth renders of everything around it, and a
//! level lit by torches has many of them. Yet in most frames nothing in a
//! light's range moves: the walls, floors and props are static and the camera
//! does not affect a local light's shadow at all. Re-rendering identical depth
//! every frame was most of the shadow cost of a torch-lit dungeon, so each
//! atlas tile remembers what it was rendered from: the tile's view-projection
//! and a hash of the casters it saw (mesh, transform, cut-out material). A tile
//! whose light and casters are unchanged keeps last frame's depth; only changed
//! tiles are cleared and rendered again. Light planning keeps lights in the
//! same tiles across frames (`lights::assign_shadows`) so this holds while the
//! camera moves and lights change importance.
//!
//! Casters whose depth can change without their draw changing — skinned or
//! morphed meshes and custom shaders (vertex hooks may animate with time) —
//! make a tile *volatile*: it is rendered every frame.

use std::hash::Hasher;

use glam::Mat4;

use crate::shadow_atlas::AtlasRect;

/// A fast, non-cryptographic 64-bit hasher (multiply-rotate per word) for
/// frame-local cache keys. Not stable across versions; never stored.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FastHasher(u64);

impl Default for FastHasher {
    fn default() -> Self {
        Self(0x243f_6a88_85a3_08d3)
    }
}

impl FastHasher {
    /// Mixes one word in.
    #[inline]
    pub(crate) fn word(&mut self, w: u64) {
        self.0 = (self.0.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        // Final avalanche so similar inputs spread over every bit.
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^ (h >> 33)
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.word(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.word(u64::from_le_bytes(w) ^ ((rest.len() as u64) << 56));
        }
    }

    fn write_u64(&mut self, i: u64) {
        self.word(i);
    }

    fn write_u32(&mut self, i: u32) {
        self.word(u64::from(i));
    }

    fn write_usize(&mut self, i: usize) {
        self.word(i as u64);
    }
}

/// What a tile was last rendered from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CachedTile {
    view_proj: Mat4,
    /// Hash of its casters; `None` when one of them was volatile.
    contents: Option<u64>,
}

/// The remembered contents of the tiles of the local shadow atlas.
///
/// Tiles have several sizes and move between frames, so they are remembered by their place
/// in the atlas. Rendering a tile overwrites whatever tiles of earlier frames it overlaps,
/// so those are forgotten; the remembered tiles never overlap.
#[derive(Debug, Default)]
pub(crate) struct ShadowTileCache {
    tiles: Vec<(AtlasRect, CachedTile)>,
    /// Atlas and largest tile edge the tiles were rendered with.
    layout: (u32, u32),
}

impl ShadowTileCache {
    /// Sets the atlas layout `(atlas edge, largest tile edge)`; a different layout
    /// changes every tile, so the cache is cleared.
    pub(crate) fn set_layout(&mut self, layout: (u32, u32)) {
        if self.layout != layout {
            self.layout = layout;
            self.clear();
        }
    }

    /// Forgets every tile (the atlas was recreated, or its depth is no longer
    /// trustworthy).
    pub(crate) fn clear(&mut self) {
        self.tiles.clear();
    }

    /// The remembered tiles with the view-projection last rendered into each, for stable
    /// tile placement.
    pub(crate) fn previous(&self) -> Vec<(AtlasRect, Mat4)> {
        self.tiles.iter().map(|(r, t)| (*r, t.view_proj)).collect()
    }

    /// Whether tile `rect` holds depth rendered for `view_proj` from casters that were not
    /// volatile (whose contents only change when their draws do).
    pub(crate) fn holds(&self, rect: AtlasRect, view_proj: Mat4) -> bool {
        self.tiles
            .iter()
            .any(|(r, t)| *r == rect && t.view_proj == view_proj && t.contents.is_some())
    }

    /// Does tile `rect` have to be rendered for `view_proj` and casters hashing to
    /// `contents` (`None`: volatile)? Records the new contents either way (callers render
    /// the tile when this returns `true`), forgetting the tiles it overwrites.
    pub(crate) fn needs_render(
        &mut self,
        rect: AtlasRect,
        view_proj: Mat4,
        contents: Option<u64>,
    ) -> bool {
        let next = CachedTile {
            view_proj,
            contents,
        };
        if let Some(entry) = self.tiles.iter_mut().find(|(r, _)| *r == rect) {
            let reuse = contents.is_some() && entry.1 == next;
            entry.1 = next;
            return !reuse;
        }
        self.tiles.retain(|(r, _)| !r.overlaps(&rect));
        self.tiles.push((rect, next));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u32, y: u32, size: u32) -> AtlasRect {
        AtlasRect { x, y, size }
    }

    #[test]
    fn tiles_render_once_until_their_light_or_casters_change() {
        let mut cache = ShadowTileCache::default();
        let a = Mat4::from_translation(glam::Vec3::X);
        let b = Mat4::from_translation(glam::Vec3::Y);
        let t = rect(512, 0, 512);
        assert!(cache.needs_render(t, a, Some(7)), "first use");
        assert!(!cache.needs_render(t, a, Some(7)), "unchanged");
        assert!(cache.needs_render(t, a, Some(8)), "a caster changed");
        assert!(cache.needs_render(t, b, Some(8)), "the light moved");
        assert!(!cache.needs_render(t, b, Some(8)));
        assert!(cache.holds(t, b) && !cache.holds(t, a));
        assert!(cache.needs_render(t, b, None), "volatile casters");
        assert!(!cache.holds(t, b), "volatile tiles are never held");
        assert!(cache.needs_render(t, b, None), "volatile tiles never reuse");
        assert_eq!(cache.previous(), vec![(t, b)]);
        cache.clear();
        assert!(cache.needs_render(t, b, Some(8)), "cleared");
        cache.set_layout((4096, 512));
        assert!(cache.needs_render(t, b, Some(8)), "new layout");
        assert!(!cache.needs_render(t, b, Some(8)));
        cache.set_layout((4096, 512));
        assert!(!cache.needs_render(t, b, Some(8)), "same layout");
    }

    #[test]
    fn rendering_a_tile_forgets_the_tiles_it_overwrites() {
        let mut cache = ShadowTileCache::default();
        let (a, b) = (Mat4::IDENTITY, Mat4::from_translation(glam::Vec3::Z));
        assert!(cache.needs_render(rect(0, 0, 512), a, Some(1)));
        assert!(cache.needs_render(rect(512, 0, 256), b, Some(1)));
        // A small tile inside the big one overwrites part of its depth.
        assert!(cache.needs_render(rect(256, 256, 256), b, Some(2)));
        assert_eq!(
            cache.previous(),
            vec![(rect(512, 0, 256), b), (rect(256, 256, 256), b)]
        );
        assert!(
            cache.needs_render(rect(0, 0, 512), a, Some(1)),
            "the big tile's depth is gone"
        );
        assert!(
            !cache.needs_render(rect(512, 0, 256), b, Some(1)),
            "untouched"
        );
    }

    #[test]
    fn the_hasher_separates_close_inputs() {
        let hash = |words: &[u64]| {
            let mut h = FastHasher::default();
            for w in words {
                h.write_u64(*w);
            }
            h.finish()
        };
        assert_eq!(hash(&[1, 2, 3]), hash(&[1, 2, 3]));
        assert_ne!(hash(&[1, 2, 3]), hash(&[1, 3, 2]));
        assert_ne!(hash(&[0]), hash(&[0, 0]));
        let bytes = |b: &[u8]| {
            let mut h = FastHasher::default();
            h.write(b);
            h.finish()
        };
        assert_ne!(bytes(&[1, 0]), bytes(&[1]));
    }
}
