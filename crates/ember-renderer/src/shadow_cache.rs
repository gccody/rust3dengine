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

/// The remembered contents of every tile of the local shadow atlas.
#[derive(Debug, Default)]
pub(crate) struct ShadowTileCache {
    tiles: Vec<Option<CachedTile>>,
    /// Atlas and tile edge the tiles were rendered with.
    layout: (u32, u32),
}

impl ShadowTileCache {
    /// Sets the atlas layout `(atlas edge, tile edge)`; a different layout
    /// moves every tile, so the cache is cleared.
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

    /// The view-projection last rendered into each tile, for stable tile
    /// placement.
    pub(crate) fn previous(&self) -> Vec<Option<Mat4>> {
        self.tiles.iter().map(|t| t.map(|t| t.view_proj)).collect()
    }

    /// Does tile `tile` have to be rendered for `view_proj` and casters
    /// hashing to `contents` (`None`: volatile)? Records the new contents
    /// either way (callers render the tile when this returns `true`).
    pub(crate) fn needs_render(
        &mut self,
        tile: u32,
        view_proj: Mat4,
        contents: Option<u64>,
    ) -> bool {
        let i = tile as usize;
        if self.tiles.len() <= i {
            self.tiles.resize(i + 1, None);
        }
        let next = CachedTile {
            view_proj,
            contents,
        };
        let reuse = contents.is_some() && self.tiles[i] == Some(next);
        self.tiles[i] = Some(next);
        !reuse
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_render_once_until_their_light_or_casters_change() {
        let mut cache = ShadowTileCache::default();
        let a = Mat4::from_translation(glam::Vec3::X);
        let b = Mat4::from_translation(glam::Vec3::Y);
        assert!(cache.needs_render(2, a, Some(7)), "first use");
        assert!(!cache.needs_render(2, a, Some(7)), "unchanged");
        assert!(cache.needs_render(2, a, Some(8)), "a caster changed");
        assert!(cache.needs_render(2, b, Some(8)), "the light moved");
        assert!(!cache.needs_render(2, b, Some(8)));
        assert!(cache.needs_render(2, b, None), "volatile casters");
        assert!(cache.needs_render(2, b, None), "volatile tiles never reuse");
        assert_eq!(cache.previous(), vec![None, None, Some(b)]);
        cache.clear();
        assert!(cache.needs_render(2, b, Some(8)), "cleared");
        cache.set_layout((4096, 512));
        assert!(cache.needs_render(2, b, Some(8)), "new layout");
        assert!(!cache.needs_render(2, b, Some(8)));
        cache.set_layout((4096, 512));
        assert!(!cache.needs_render(2, b, Some(8)), "same layout");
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
