//! The `.pak` asset bundle format used by exported games.
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! magic        8 bytes   b"EMBERPAK"
//! version      u32       currently 1
//! entry_count  u32
//! entries      entry_count × {
//!     path_len u16, path [u8; path_len] (UTF-8, normalized asset path),
//!     offset u64 (from start of file), size u64, hash u64 (FNV-1a 64 of data)
//! }
//! data         concatenated blobs
//! ```
//!
//! Readers validate the header, every index entry (bounds, normalized unique
//! paths) and each blob's hash on read, so a truncated or tampered bundle
//! yields [`AssetError::Corrupt`] instead of undefined behaviour.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

use crate::assets::{AssetError, AssetSource, FsAssetSource, normalize_path};

/// File magic.
pub const MAGIC: &[u8; 8] = b"EMBERPAK";
/// Current format version.
pub const VERSION: u32 = 1;
const MAX_ENTRIES: u32 = 1_000_000;

/// 64-bit FNV-1a hash used for integrity checks.
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Builds a `.pak` bundle.
#[derive(Debug, Default)]
pub struct PakWriter {
    entries: BTreeMap<String, Vec<u8>>,
}

impl PakWriter {
    /// An empty bundle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) an asset.
    pub fn add(&mut self, path: &str, data: Vec<u8>) -> Result<(), AssetError> {
        let p = normalize_path(path)?;
        if p.len() > u16::MAX as usize {
            return Err(AssetError::InvalidPath(path.to_string()));
        }
        self.entries.insert(p, data);
        Ok(())
    }

    /// Adds every file from `source` for which `filter` returns true.
    pub fn add_source(
        &mut self,
        source: &FsAssetSource,
        mut filter: impl FnMut(&str) -> bool,
    ) -> Result<usize, AssetError> {
        let mut count = 0;
        for path in source.list() {
            if filter(&path) {
                let data = source.read(&path)?;
                self.add(&path, data)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Number of assets.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Serializes the bundle.
    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        let header_len: u64 = 8 + 4 + 4;
        let index_len: u64 = self.entries.keys().map(|p| 2 + p.len() as u64 + 24).sum();
        let mut offset = header_len + index_len;
        out.write_all(MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        let count = u32::try_from(self.entries.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many entries"))?;
        out.write_all(&count.to_le_bytes())?;
        for (path, data) in &self.entries {
            out.write_all(&(path.len() as u16).to_le_bytes())?;
            out.write_all(path.as_bytes())?;
            out.write_all(&offset.to_le_bytes())?;
            out.write_all(&(data.len() as u64).to_le_bytes())?;
            out.write_all(&fnv1a64(data).to_le_bytes())?;
            offset += data.len() as u64;
        }
        for data in self.entries.values() {
            out.write_all(data)?;
        }
        Ok(())
    }

    /// Writes the bundle to a file atomically: a crash mid-export leaves
    /// the previous bundle intact (see [`crate::fsutil`]).
    pub fn write_to_file(&self, path: &Path) -> io::Result<()> {
        crate::fsutil::atomic_write_with(path, |file| {
            let mut out = io::BufWriter::new(file);
            self.write(&mut out)?;
            out.flush()
        })
    }

    /// Serializes the bundle into memory.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        // Writing to a Vec cannot fail.
        let _ = self.write(&mut v);
        v
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    offset: u64,
    size: u64,
    hash: u64,
}

trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// Reads assets from a `.pak` bundle.
pub struct PakAssetSource {
    reader: Mutex<Box<dyn ReadSeek>>,
    entries: BTreeMap<String, Entry>,
}

impl std::fmt::Debug for PakAssetSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PakAssetSource")
            .field("entries", &self.entries.len())
            .finish()
    }
}

fn corrupt(msg: impl Into<String>) -> AssetError {
    AssetError::Corrupt(msg.into())
}

fn read_exact<R: Read + ?Sized>(r: &mut R, buf: &mut [u8]) -> Result<(), AssetError> {
    r.read_exact(buf)
        .map_err(|_| corrupt("unexpected end of file"))
}

fn read_u16<R: Read + ?Sized>(r: &mut R) -> Result<u16, AssetError> {
    let mut b = [0u8; 2];
    read_exact(r, &mut b)?;
    Ok(u16::from_le_bytes(b))
}

fn read_u32<R: Read + ?Sized>(r: &mut R) -> Result<u32, AssetError> {
    let mut b = [0u8; 4];
    read_exact(r, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64<R: Read + ?Sized>(r: &mut R) -> Result<u64, AssetError> {
    let mut b = [0u8; 8];
    read_exact(r, &mut b)?;
    Ok(u64::from_le_bytes(b))
}

impl PakAssetSource {
    /// Opens a bundle file.
    pub fn open(path: &Path) -> Result<Self, AssetError> {
        let file = File::open(path).map_err(|e| AssetError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        Self::from_reader(Box::new(io::BufReader::new(file)))
    }

    /// Parses a bundle held in memory.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, AssetError> {
        Self::from_reader(Box::new(Cursor::new(bytes)))
    }

    fn from_reader(mut reader: Box<dyn ReadSeek>) -> Result<Self, AssetError> {
        let total_len = reader
            .seek(SeekFrom::End(0))
            .map_err(|e| corrupt(e.to_string()))?;
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|e| corrupt(e.to_string()))?;
        let mut magic = [0u8; 8];
        read_exact(&mut *reader, &mut magic)?;
        if &magic != MAGIC {
            return Err(corrupt("bad magic (not an Ember asset bundle)"));
        }
        let version = read_u32(&mut *reader)?;
        if version != VERSION {
            return Err(corrupt(format!("unsupported bundle version {version}")));
        }
        let count = read_u32(&mut *reader)?;
        if count > MAX_ENTRIES {
            return Err(corrupt(format!("entry count {count} exceeds limit")));
        }
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            let len = read_u16(&mut *reader)? as usize;
            let mut path = vec![0u8; len];
            read_exact(&mut *reader, &mut path)?;
            let path = String::from_utf8(path).map_err(|_| corrupt("entry path is not UTF-8"))?;
            let normalized = normalize_path(&path)
                .map_err(|_| corrupt(format!("invalid entry path `{path}`")))?;
            if normalized != path {
                return Err(corrupt(format!("entry path `{path}` is not normalized")));
            }
            let offset = read_u64(&mut *reader)?;
            let size = read_u64(&mut *reader)?;
            let hash = read_u64(&mut *reader)?;
            let end = offset
                .checked_add(size)
                .ok_or_else(|| corrupt("entry size overflow"))?;
            if end > total_len {
                return Err(corrupt(format!("entry `{path}` extends past end of file")));
            }
            if entries
                .insert(path.clone(), Entry { offset, size, hash })
                .is_some()
            {
                return Err(corrupt(format!("duplicate entry `{path}`")));
            }
        }
        Ok(Self {
            reader: Mutex::new(reader),
            entries,
        })
    }

    /// Number of assets in the bundle.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the bundle is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl AssetSource for PakAssetSource {
    fn read(&self, path: &str) -> Result<Vec<u8>, AssetError> {
        let p = normalize_path(path)?;
        let entry = *self
            .entries
            .get(&p)
            .ok_or_else(|| AssetError::NotFound(p.clone()))?;
        let size = usize::try_from(entry.size).map_err(|_| corrupt("entry too large"))?;
        let mut data = vec![0u8; size];
        {
            let mut reader = self
                .reader
                .lock()
                .map_err(|_| corrupt("bundle reader lock poisoned"))?;
            reader
                .seek(SeekFrom::Start(entry.offset))
                .map_err(|e| corrupt(e.to_string()))?;
            read_exact(&mut **reader, &mut data)?;
        }
        if fnv1a64(&data) != entry.hash {
            return Err(corrupt(format!("checksum mismatch for `{p}`")));
        }
        Ok(data)
    }

    fn exists(&self, path: &str) -> bool {
        normalize_path(path).is_ok_and(|p| self.entries.contains_key(&p))
    }

    fn list(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PakWriter {
        let mut w = PakWriter::new();
        w.add("scripts/a.spk", b"fn on_start() {}".to_vec())
            .unwrap();
        w.add("./models\\b.glb", vec![1, 2, 3, 4]).unwrap();
        w.add("empty.txt", Vec::new()).unwrap();
        w
    }

    #[test]
    fn fnv_known_values() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn round_trip_in_memory() {
        let pak = PakAssetSource::from_bytes(sample().to_bytes()).unwrap();
        assert_eq!(pak.len(), 3);
        assert_eq!(
            pak.list(),
            vec!["empty.txt", "models/b.glb", "scripts/a.spk"]
        );
        assert_eq!(pak.read("models/b.glb").unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(
            pak.read_string("scripts/a.spk").unwrap(),
            "fn on_start() {}"
        );
        assert_eq!(pak.read("empty.txt").unwrap(), Vec::<u8>::new());
        assert!(pak.exists("./scripts/a.spk"));
        assert!(!pak.exists("nope"));
        assert_eq!(pak.read("nope"), Err(AssetError::NotFound("nope".into())));
        assert!(matches!(pak.read("../x"), Err(AssetError::InvalidPath(_))));
    }

    #[test]
    fn round_trip_file_and_from_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("proj/scripts")).unwrap();
        std::fs::write(dir.path().join("proj/scripts/x.spk"), "let a = 1").unwrap();
        std::fs::write(dir.path().join("proj/notes.md"), "skip me").unwrap();
        let src = FsAssetSource::new(dir.path().join("proj"));
        let mut w = PakWriter::new();
        let n = w.add_source(&src, |p| !p.ends_with(".md")).unwrap();
        assert_eq!(n, 1);
        let out = dir.path().join("game.pak");
        w.write_to_file(&out).unwrap();
        let pak = PakAssetSource::open(&out).unwrap();
        assert_eq!(pak.list(), vec!["scripts/x.spk"]);
        assert_eq!(pak.read_string("scripts/x.spk").unwrap(), "let a = 1");
    }

    #[test]
    fn detects_corruption() {
        let mut bytes = sample().to_bytes();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        let pak = PakAssetSource::from_bytes(bytes).unwrap();
        assert!(matches!(
            pak.read("scripts/a.spk"),
            Err(AssetError::Corrupt(_))
        ));
    }

    #[test]
    fn rejects_bad_headers_and_truncation() {
        assert!(matches!(
            PakAssetSource::from_bytes(b"NOTAPAK!".to_vec()),
            Err(AssetError::Corrupt(_))
        ));
        assert!(matches!(
            PakAssetSource::from_bytes(Vec::new()),
            Err(AssetError::Corrupt(_))
        ));
        let bytes = sample().to_bytes();
        for cut in [10, 20, 40, bytes.len() - 1] {
            assert!(
                PakAssetSource::from_bytes(bytes[..cut].to_vec()).is_err(),
                "truncated at {cut} should fail"
            );
        }
        let mut wrong_version = bytes.clone();
        wrong_version[8] = 9;
        assert!(PakAssetSource::from_bytes(wrong_version).is_err());
        let mut huge = bytes;
        huge[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(PakAssetSource::from_bytes(huge).is_err());
    }

    #[test]
    fn rejects_escaping_entry_paths() {
        // Hand-craft a bundle containing "../evil".
        let path = b"../evil";
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&VERSION.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&(path.len() as u16).to_le_bytes());
        b.extend_from_slice(path);
        let offset = b.len() as u64 + 24;
        b.extend_from_slice(&offset.to_le_bytes());
        b.extend_from_slice(&1u64.to_le_bytes());
        b.extend_from_slice(&fnv1a64(b"x").to_le_bytes());
        b.push(b'x');
        assert!(matches!(
            PakAssetSource::from_bytes(b),
            Err(AssetError::Corrupt(_))
        ));
    }

    #[test]
    fn writer_rejects_invalid_paths() {
        let mut w = PakWriter::new();
        assert!(w.add("/abs", vec![]).is_err());
        assert!(w.add("a/../../b", vec![]).is_err());
        assert!(w.is_empty());
    }
}
