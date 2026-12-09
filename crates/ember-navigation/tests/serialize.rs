//! Serialisation: round trips, determinism and robustness against damaged input.

mod common;

use common::*;
use ember_navigation::glam::Vec3;
use ember_navigation::{DecodeError, InputGeometry, NavMesh, NavRng, decode, encode};

fn level() -> NavMesh {
    let mut g = InputGeometry::new();
    floor(&mut g, 0.0, 0.0, 12.0, 8.0, 0.0);
    floor_area(&mut g, 12.0, 0.0, 16.0, 8.0, 0.0, 3);
    block(&mut g, Vec3::new(5.0, 0.0, 2.0), Vec3::new(6.0, 1.5, 6.0));
    ramp_x(&mut g, 0.0, 0.0, 4.0, 1.0, 8.0, 10.0);
    let mut mesh = bake(g);
    mesh.set_area_cost(3, 2.5);
    mesh
}

/// FNV-1a, as used by the format's trailer.
fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn with_checksum(mut body: Vec<u8>) -> Vec<u8> {
    let len = body.len();
    body.truncate(len - 8);
    let sum = fnv(&body);
    body.extend_from_slice(&sum.to_le_bytes());
    body
}

#[test]
fn round_trip_is_lossless_and_byte_identical() {
    let mesh = level();
    let bytes = encode(&mesh);
    let back = decode(&bytes).unwrap();
    assert_eq!(encode(&back), bytes);
    assert_eq!(back.poly_count(), mesh.poly_count());
    assert_eq!(back.tile_count(), mesh.tile_count());
    assert_eq!(back.area_costs()[3], 2.5);
    assert_eq!(back.config(), mesh.config());
    assert_eq!(back.fingerprint(), mesh.fingerprint());
    // Queries agree.
    let (a, b) = (Vec3::new(1.0, 0.0, 1.0), Vec3::new(15.0, 0.0, 7.0));
    assert_eq!(
        path(&mesh, a, b).unwrap().points,
        path(&back, a, b).unwrap().points
    );
}

#[test]
fn agent_types_round_trip_and_version_1_files_still_load() {
    let mut mesh = level();
    mesh.set_agent_type(7);
    let bytes = encode(&mesh);
    assert_eq!(
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        ember_navigation::FORMAT_VERSION
    );
    let back = decode(&bytes).unwrap();
    assert_eq!(back.agent_type(), 7);
    assert_eq!(encode(&back), bytes);
    // A version 1 file is the same without the agent type after the version.
    let mut v1 = bytes[..12].to_vec();
    v1[8..12].copy_from_slice(&1u32.to_le_bytes());
    v1.extend_from_slice(&bytes[16..]);
    let v1 = with_checksum(v1);
    let old = decode(&v1).unwrap();
    assert_eq!(old.agent_type(), 0, "version 1 meshes are agent type 0");
    assert_eq!(old.poly_count(), mesh.poly_count());
    assert_eq!(old.config(), mesh.config());
    let (a, b) = (Vec3::new(1.0, 0.0, 1.0), Vec3::new(15.0, 0.0, 7.0));
    assert_eq!(
        path(&mesh, a, b).unwrap().points,
        path(&old, a, b).unwrap().points
    );
    // Versions newer than this build, and 0, are rejected.
    for v in [0u32, ember_navigation::FORMAT_VERSION + 1] {
        let mut bad = bytes.clone();
        bad[8..12].copy_from_slice(&v.to_le_bytes());
        assert!(matches!(
            decode(&with_checksum(bad)).unwrap_err(),
            DecodeError::UnsupportedVersion(..)
        ));
    }
}

#[test]
fn truncated_input_is_rejected_without_panicking() {
    let bytes = encode(&level());
    for len in 0..bytes.len() {
        assert!(
            decode(&bytes[..len]).is_err(),
            "prefix of {len} bytes decoded"
        );
    }
    assert_eq!(decode(b"nonsense").unwrap_err(), DecodeError::BadMagic);
    let mut v = bytes.clone();
    v[8] = 99;
    assert!(matches!(
        decode(&v).unwrap_err(),
        DecodeError::UnsupportedVersion(..)
    ));
    let mut c = bytes.clone();
    let mid = c.len() / 2;
    c[mid] ^= 0x40;
    assert_eq!(decode(&c).unwrap_err(), DecodeError::Checksum);
}

#[test]
fn fuzzed_input_never_panics() {
    let bytes = encode(&level());
    let mut rng = NavRng::new(1234);
    let mut accepted = 0;
    for round in 0..3000 {
        let mut v = bytes.clone();
        // Flip, overwrite or splice a few bytes after the header, then fix the checksum so
        // the structural validation (not just the checksum) is exercised.
        let edits = 1 + (rng.next_u64() % 4) as usize;
        for _ in 0..edits {
            let i = 12 + (rng.next_u64() as usize) % (v.len() - 20);
            match rng.next_u64() % 4 {
                0 => v[i] ^= 1 << (rng.next_u64() % 8),
                1 => v[i] = 0xff,
                2 => v[i] = 0,
                _ => {
                    let n = (rng.next_u64() % 16) as usize;
                    let at = i.min(v.len() - 8);
                    for _ in 0..n.min(v.len() - 8 - at) {
                        v.remove(at);
                    }
                }
            }
        }
        let v = with_checksum(v);
        if let Ok(mesh) = decode(&v) {
            accepted += 1;
            // Whatever decodes must be usable without panics.
            let _ = path(&mesh, Vec3::new(1.0, 0.0, 1.0), Vec3::new(15.0, 0.0, 7.0));
            let _ = encode(&mesh);
        }
        // Random garbage of random length.
        if round % 10 == 0 {
            let n = (rng.next_u64() % 512) as usize;
            let mut junk: Vec<u8> = (0..n).map(|_| rng.next_u64() as u8).collect();
            if junk.len() >= 8 {
                junk[..8].copy_from_slice(b"EMBNAVMS");
            }
            let _ = decode(&junk);
        }
    }
    // Most mutations are caught; a few (e.g. a changed vertex coordinate) are valid meshes.
    assert!(accepted < 3000);
}

#[test]
fn huge_counts_do_not_allocate() {
    let mesh = level();
    let bytes = encode(&mesh);
    // The tile count lives right after the header, config, fingerprint, grid and costs.
    let tile_count_at = 8 + 4 + 12 * 4 + 4 + 8 + 4 + 4 + 8 + 12 + 4 + 4 + 4 + 32 * 4;
    let mut v = bytes.clone();
    v[tile_count_at..tile_count_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let err = decode(&with_checksum(v)).unwrap_err();
    assert!(matches!(err, DecodeError::Invalid(_)), "{err}");
}
