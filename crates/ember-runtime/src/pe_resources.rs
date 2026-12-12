//! Windows executable resources: the icon and the version details of an
//! exported game.
//!
//! # Why
//!
//! Explorer, the taskbar, Steam's library and SmartScreen show what a
//! Windows executable carries in its resources: the icon (`RT_GROUP_ICON`
//! and its `RT_ICON` images) and the version details (`RT_VERSION`:
//! product name, company, copyright, version — what **Properties →
//! Details** lists). Every game ships a copy of the same prebuilt
//! `ember-player.exe`, so the export patches the copy's resources. It is
//! done here in pure Rust, without `rc.exe`, `windres` or Windows itself,
//! so exporting for Windows from Linux or macOS gives the same executable.
//!
//! # How
//!
//! The existing resource tree (if any) is read, the icon and version
//! entries are replaced and the whole tree is written into a new `.rsrc`
//! section appended at the end of the file — after any COFF symbol table
//! (MinGW players keep one for crash backtraces), so nothing addressed by
//! file offset moves. The resource data directory points at the new
//! section; the image size, the initialised-data size and the checksum are
//! updated. Changing a signed file would break its signature, so a signed
//! player is refused (sign the game after exporting; see
//! `docs/shipping.md`).
//!
//! [`read_resources`] and [`read_version_strings`] read the result back
//! (tests, and checking an exported game).

use std::collections::BTreeMap;

/// Resource type of one icon image.
pub const RT_ICON: u16 = 3;
/// Resource type of an icon (the directory of its images).
pub const RT_GROUP_ICON: u16 = 14;
/// Resource type of the version details.
pub const RT_VERSION: u16 = 16;
/// US English, the language the version strings are written in.
pub const LANG_EN_US: u16 = 0x0409;

/// Errors patching an executable.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PeError {
    /// The file is not a Windows executable this code understands.
    #[error("not a Windows executable: {0}")]
    Malformed(String),
    /// The executable carries a code signature, which any change would
    /// break.
    #[error(
        "the Windows player is code-signed; export with an unsigned player and sign the exported game afterwards"
    )]
    Signed,
    /// The headers have no room for one more section.
    #[error("the Windows player has no room for a resource section")]
    NoRoom,
}

/// A resource type or name: a number, or a string.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResName {
    /// A string name (sorted before numbers in the directory).
    Name(String),
    /// A numeric identifier.
    Id(u16),
}

/// One resource: its type, name, language and bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource {
    /// Resource type (e.g. [`RT_ICON`]).
    pub kind: ResName,
    /// Resource name.
    pub name: ResName,
    /// Language identifier.
    pub lang: u16,
    /// The data.
    pub data: Vec<u8>,
}

fn bad(what: impl Into<String>) -> PeError {
    PeError::Malformed(what.into())
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, PeError> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| bad(format!("truncated at {at}")))
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, PeError> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| bad(format!("truncated at {at}")))
}

fn put_u16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn align(v: usize, to: usize) -> usize {
    if to <= 1 { v } else { v.div_ceil(to) * to }
}

/// A section header.
#[derive(Clone, Copy, Debug)]
struct Section {
    virtual_size: u32,
    virtual_address: u32,
    raw_size: u32,
    raw_ptr: u32,
}

/// The parts of the headers this module reads and changes.
#[derive(Debug)]
struct Headers {
    /// Offset of the COFF file header.
    coff: usize,
    /// Offset of the optional header.
    opt: usize,
    /// Offset of the data directories.
    dirs: usize,
    /// Number of data directories.
    dir_count: u32,
    /// Offset of the section table.
    section_table: usize,
    sections: Vec<Section>,
    section_alignment: u32,
    file_alignment: u32,
    size_of_headers: u32,
}

/// Data directory indices.
const DIR_RESOURCE: usize = 2;
const DIR_SECURITY: usize = 4;
/// Most sections and resources read from a file (sanity bounds).
const MAX_SECTIONS: usize = 96;
const MAX_RESOURCES: usize = 4096;

fn parse_headers(b: &[u8]) -> Result<Headers, PeError> {
    if b.get(0..2) != Some(b"MZ") {
        return Err(bad("no MZ header"));
    }
    let pe = u32_at(b, 0x3c)? as usize;
    if b.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err(bad("no PE signature"));
    }
    let coff = pe + 4;
    let count = u16_at(b, coff + 2)? as usize;
    if count > MAX_SECTIONS {
        return Err(bad(format!("{count} sections")));
    }
    let opt_size = u16_at(b, coff + 16)? as usize;
    let opt = coff + 20;
    let (count_at, dirs) = match u16_at(b, opt)? {
        0x10b => (opt + 92, opt + 96),
        0x20b => (opt + 108, opt + 112),
        m => return Err(bad(format!("optional header magic {m:#x}"))),
    };
    let dir_count = u32_at(b, count_at)?;
    if dirs + dir_count as usize * 8 > opt + opt_size || dir_count as usize <= DIR_SECURITY {
        return Err(bad("data directories"));
    }
    let section_table = opt + opt_size;
    let mut sections = Vec::with_capacity(count);
    for i in 0..count {
        let h = section_table + i * 40;
        sections.push(Section {
            virtual_size: u32_at(b, h + 8)?,
            virtual_address: u32_at(b, h + 12)?,
            raw_size: u32_at(b, h + 16)?,
            raw_ptr: u32_at(b, h + 20)?,
        });
    }
    Ok(Headers {
        coff,
        opt,
        dirs,
        dir_count,
        section_table,
        sections,
        section_alignment: u32_at(b, opt + 32)?,
        file_alignment: u32_at(b, opt + 36)?,
        size_of_headers: u32_at(b, opt + 60)?,
    })
}

impl Headers {
    fn dir(&self, b: &[u8], index: usize) -> Result<(u32, u32), PeError> {
        if index as u32 >= self.dir_count {
            return Ok((0, 0));
        }
        let at = self.dirs + index * 8;
        Ok((u32_at(b, at)?, u32_at(b, at + 4)?))
    }

    /// The file offset of `rva`, if it lies in a section's file data.
    fn offset_of(&self, rva: u32) -> Option<usize> {
        self.sections.iter().find_map(|s| {
            let size = s.raw_size.min(s.virtual_size.max(s.raw_size));
            (rva >= s.virtual_address && rva - s.virtual_address < size)
                .then(|| (s.raw_ptr + (rva - s.virtual_address)) as usize)
        })
    }
}

/// Reads every resource of a Windows executable (empty when it has none).
pub fn read_resources(b: &[u8]) -> Result<Vec<Resource>, PeError> {
    let h = parse_headers(b)?;
    let (rva, size) = h.dir(b, DIR_RESOURCE)?;
    if rva == 0 || size == 0 {
        return Ok(Vec::new());
    }
    let base = h
        .offset_of(rva)
        .ok_or_else(|| bad("resource directory outside the file"))?;
    let mut out = Vec::new();
    let types = read_dir(b, base, 0)?;
    for (kind, type_off) in types {
        let DirTarget::Dir(type_dir) = type_off else {
            return Err(bad("resource type is not a directory"));
        };
        for (name, name_off) in read_dir(b, base, type_dir)? {
            let DirTarget::Dir(name_dir) = name_off else {
                return Err(bad("resource name is not a directory"));
            };
            for (lang, lang_off) in read_dir(b, base, name_dir)? {
                let DirTarget::Data(entry) = lang_off else {
                    return Err(bad("resource language is not data"));
                };
                let lang = match lang {
                    ResName::Id(id) => id,
                    ResName::Name(_) => return Err(bad("named resource language")),
                };
                let data_rva = u32_at(b, base + entry)?;
                let data_size = u32_at(b, base + entry + 4)? as usize;
                let at = h
                    .offset_of(data_rva)
                    .ok_or_else(|| bad("resource data outside the file"))?;
                let data = b
                    .get(at..at + data_size)
                    .ok_or_else(|| bad("truncated resource data"))?
                    .to_vec();
                out.push(Resource {
                    kind: kind.clone(),
                    name: name.clone(),
                    lang,
                    data,
                });
                if out.len() > MAX_RESOURCES {
                    return Err(bad("too many resources"));
                }
            }
        }
    }
    Ok(out)
}

/// Where a directory entry leads (offsets relative to the resource section).
enum DirTarget {
    Dir(usize),
    Data(usize),
}

fn read_dir(b: &[u8], base: usize, at: usize) -> Result<Vec<(ResName, DirTarget)>, PeError> {
    let named = u16_at(b, base + at + 12)? as usize;
    let ids = u16_at(b, base + at + 14)? as usize;
    if named + ids > MAX_RESOURCES {
        return Err(bad("resource directory too large"));
    }
    let mut out = Vec::with_capacity(named + ids);
    for i in 0..named + ids {
        let e = base + at + 16 + i * 8;
        let name = u32_at(b, e)?;
        let target = u32_at(b, e + 4)?;
        let name = if name & 0x8000_0000 != 0 {
            let s = base + (name & 0x7fff_ffff) as usize;
            let len = u16_at(b, s)? as usize;
            let units: Vec<u16> = (0..len)
                .map(|k| u16_at(b, s + 2 + k * 2))
                .collect::<Result<_, _>>()?;
            ResName::Name(String::from_utf16_lossy(&units))
        } else {
            ResName::Id((name & 0xffff) as u16)
        };
        let target = if target & 0x8000_0000 != 0 {
            let off = (target & 0x7fff_ffff) as usize;
            // Directories only ever point forward; this also stops loops.
            if off <= at {
                return Err(bad("resource directory loop"));
            }
            DirTarget::Dir(off)
        } else {
            DirTarget::Data(target as usize)
        };
        out.push((name, target));
    }
    Ok(out)
}

/// Lays out a resource section (directories, names, data entries, data) to
/// be loaded at `section_rva`.
fn build_section(resources: &[Resource], section_rva: u32) -> Vec<u8> {
    // type → name → lang → data, in directory order (names before numbers).
    let mut tree: BTreeMap<&ResName, BTreeMap<&ResName, BTreeMap<u16, &[u8]>>> = BTreeMap::new();
    for r in resources {
        tree.entry(&r.kind)
            .or_default()
            .entry(&r.name)
            .or_default()
            .insert(r.lang, &r.data);
    }
    let dir_size = |entries: usize| 16 + entries * 8;
    // Pass 1: offsets.
    let mut offset = dir_size(tree.len());
    let mut type_dirs = Vec::new();
    for names in tree.values() {
        type_dirs.push(offset);
        offset += dir_size(names.len());
    }
    let mut name_dirs = Vec::new();
    for names in tree.values() {
        for langs in names.values() {
            name_dirs.push(offset);
            offset += dir_size(langs.len());
        }
    }
    let mut strings: BTreeMap<String, usize> = BTreeMap::new();
    let mut add_string = |s: &str, offset: &mut usize| {
        if !strings.contains_key(s) {
            strings.insert(s.to_string(), *offset);
            *offset += 2 + s.encode_utf16().count() * 2;
        }
    };
    for (kind, names) in &tree {
        if let ResName::Name(s) = kind {
            add_string(s, &mut offset);
        }
        for name in names.keys() {
            if let ResName::Name(s) = name {
                add_string(s, &mut offset);
            }
        }
    }
    offset = align(offset, 4);
    let leaf_count: usize = tree
        .values()
        .flat_map(|n| n.values())
        .map(BTreeMap::len)
        .sum();
    let entries_at = offset;
    offset += leaf_count * 16;
    let mut data_at = Vec::with_capacity(leaf_count);
    for langs in tree.values().flat_map(|n| n.values()) {
        for data in langs.values() {
            offset = align(offset, 8);
            data_at.push(offset);
            offset += data.len();
        }
    }
    // Pass 2: bytes.
    let mut out = vec![0u8; align(offset, 8)];
    let write_dir = |out: &mut Vec<u8>, at: usize, named: usize, ids: usize| {
        // Characteristics, time stamp and version stay zero.
        put_u16(out, at + 12, named as u16);
        put_u16(out, at + 14, ids as u16);
    };
    let name_field = |name: &ResName| match name {
        ResName::Id(id) => u32::from(*id),
        ResName::Name(s) => 0x8000_0000 | strings[s] as u32,
    };
    let count_named = |names: &mut dyn Iterator<Item = &ResName>| {
        names.filter(|n| matches!(n, ResName::Name(_))).count()
    };
    let named = count_named(&mut tree.keys().copied());
    write_dir(&mut out, 0, named, tree.len() - named);
    let mut name_dir = name_dirs.iter();
    let mut leaf = 0usize;
    for (t, (kind, names)) in tree.iter().enumerate() {
        let e = 16 + t * 8;
        put_u32(&mut out, e, name_field(kind));
        put_u32(&mut out, e + 4, 0x8000_0000 | type_dirs[t] as u32);
        let named = count_named(&mut names.keys().copied());
        write_dir(&mut out, type_dirs[t], named, names.len() - named);
        for (n, (name, langs)) in names.iter().enumerate() {
            let e = type_dirs[t] + 16 + n * 8;
            let dir = *name_dir.next().unwrap_or(&0);
            put_u32(&mut out, e, name_field(name));
            put_u32(&mut out, e + 4, 0x8000_0000 | dir as u32);
            write_dir(&mut out, dir, 0, langs.len());
            for (l, (lang, data)) in langs.iter().enumerate() {
                let e = dir + 16 + l * 8;
                let entry = entries_at + leaf * 16;
                put_u32(&mut out, e, u32::from(*lang));
                put_u32(&mut out, e + 4, entry as u32);
                put_u32(&mut out, entry, section_rva + data_at[leaf] as u32);
                put_u32(&mut out, entry + 4, data.len() as u32);
                out[data_at[leaf]..data_at[leaf] + data.len()].copy_from_slice(data);
                leaf += 1;
            }
        }
    }
    for (s, at) in &strings {
        let units: Vec<u16> = s.encode_utf16().collect();
        put_u16(&mut out, *at, units.len() as u16);
        for (k, u) in units.iter().enumerate() {
            put_u16(&mut out, at + 2 + k * 2, *u);
        }
    }
    out
}

/// The PE checksum of `b` (the checksum field at `checksum_at` counts as 0).
fn pe_checksum(b: &[u8], checksum_at: usize) -> u32 {
    let mut sum: u64 = 0;
    for (i, chunk) in b.chunks(2).enumerate() {
        let at = i * 2;
        if at >= checksum_at && at < checksum_at + 4 {
            continue;
        }
        let word = u64::from(chunk[0]) | (u64::from(*chunk.get(1).unwrap_or(&0)) << 8);
        sum += word;
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum = (sum & 0xffff) + (sum >> 16);
    (sum as u32).wrapping_add(b.len() as u32)
}

/// Replaces the resources of the types in `replace` with `add` (keeping
/// every other resource, e.g. a manifest) and returns the patched
/// executable.
pub fn replace_resources(
    exe: &[u8],
    replace: &[u16],
    add: &[Resource],
) -> Result<Vec<u8>, PeError> {
    let h = parse_headers(exe)?;
    if h.dir(exe, DIR_SECURITY)? != (0, 0) {
        return Err(PeError::Signed);
    }
    let mut resources: Vec<Resource> = read_resources(exe)?
        .into_iter()
        .filter(|r| !matches!(r.kind, ResName::Id(id) if replace.contains(&id)))
        .collect();
    resources.extend(add.iter().cloned());
    // Room for one more section header before the first section's data.
    let first_data = h
        .sections
        .iter()
        .filter(|s| s.raw_size > 0)
        .map(|s| s.raw_ptr as usize)
        .min()
        .unwrap_or(h.size_of_headers as usize);
    let new_header = h.section_table + h.sections.len() * 40;
    if new_header + 40 > (h.size_of_headers as usize).min(first_data) {
        return Err(PeError::NoRoom);
    }
    let section_align = h.section_alignment.max(1) as usize;
    let file_align = h.file_alignment.max(1) as usize;
    let image_end = h
        .sections
        .iter()
        .map(|s| s.virtual_address as usize + s.virtual_size.max(s.raw_size) as usize)
        .max()
        .unwrap_or(h.size_of_headers as usize);
    let rva = align(image_end, section_align);
    let section = build_section(&resources, rva as u32);
    let raw_ptr = align(exe.len(), file_align);
    let raw_size = align(section.len(), file_align);
    if raw_ptr + raw_size > u32::MAX as usize || rva + section.len() > u32::MAX as usize {
        return Err(bad("the executable is too large"));
    }
    let mut out = exe.to_vec();
    out.resize(raw_ptr, 0);
    out.extend_from_slice(&section);
    out.resize(raw_ptr + raw_size, 0);
    // The section header.
    let s = new_header;
    out[s..s + 8].copy_from_slice(b".rsrc\0\0\0");
    put_u32(&mut out, s + 8, section.len() as u32);
    put_u32(&mut out, s + 12, rva as u32);
    put_u32(&mut out, s + 16, raw_size as u32);
    put_u32(&mut out, s + 20, raw_ptr as u32);
    for at in [24, 28, 32] {
        put_u32(&mut out, s + at, 0);
    }
    // Initialised, readable data.
    put_u32(&mut out, s + 36, 0x4000_0040);
    put_u16(&mut out, h.coff + 2, (h.sections.len() + 1) as u16);
    let initialised = u32_at(&out, h.opt + 8)?;
    put_u32(
        &mut out,
        h.opt + 8,
        initialised.saturating_add(raw_size as u32),
    );
    put_u32(
        &mut out,
        h.opt + 56,
        align(rva + section.len(), section_align) as u32,
    );
    put_u32(&mut out, h.dirs + DIR_RESOURCE * 8, rva as u32);
    put_u32(
        &mut out,
        h.dirs + DIR_RESOURCE * 8 + 4,
        section.len() as u32,
    );
    let checksum_at = h.opt + 64;
    put_u32(&mut out, checksum_at, 0);
    let sum = pe_checksum(&out, checksum_at);
    put_u32(&mut out, checksum_at, sum);
    Ok(out)
}

/// One image of an icon: a square of `size` pixels, RGBA (straight alpha).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconImage {
    /// Width and height in pixels (1..=256).
    pub size: u32,
    /// `size * size * 4` bytes, rows top to bottom.
    pub rgba: Vec<u8>,
}

/// The bytes of one `RT_ICON` image: PNG for 256 pixels (what Windows
/// expects at that size), a 32-bit DIB with its AND mask below.
fn icon_image_bytes(img: &IconImage) -> Vec<u8> {
    let n = img.size as usize;
    if n >= 256 {
        let mut png = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut png);
        use image::ImageEncoder;
        if encoder
            .write_image(
                &img.rgba,
                img.size,
                img.size,
                image::ExtendedColorType::Rgba8,
            )
            .is_ok()
        {
            return png;
        }
    }
    let mask_row = align(n.div_ceil(8), 4);
    let mut out = Vec::with_capacity(40 + n * n * 4 + mask_row * n);
    // BITMAPINFOHEADER: the height counts the colour and mask rows.
    for v in [40u32, n as u32, (n * 2) as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((n * n * 4 + mask_row * n) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    // BGRA rows, bottom to top.
    for y in (0..n).rev() {
        for x in 0..n {
            let p = &img.rgba[(y * n + x) * 4..(y * n + x) * 4 + 4];
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    // The AND mask: set bits are transparent.
    for y in (0..n).rev() {
        let mut row = vec![0u8; mask_row];
        for x in 0..n {
            if img.rgba[(y * n + x) * 4 + 3] == 0 {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}

/// The resources of an icon made of `images` (`RT_ICON` 1..=n and the
/// `RT_GROUP_ICON` 1 that lists them; Explorer shows the first group).
pub fn icon_resources(images: &[IconImage]) -> Vec<Resource> {
    let mut out = Vec::with_capacity(images.len() + 1);
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (i, img) in images.iter().enumerate() {
        let id = i as u16 + 1;
        let data = icon_image_bytes(img);
        // 0 means 256 in the one-byte width and height.
        let side = if img.size >= 256 { 0 } else { img.size as u8 };
        group.extend_from_slice(&[side, side, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&32u16.to_le_bytes());
        group.extend_from_slice(&(data.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
        out.push(Resource {
            kind: ResName::Id(RT_ICON),
            name: ResName::Id(id),
            lang: LANG_EN_US,
            data,
        });
    }
    out.push(Resource {
        kind: ResName::Id(RT_GROUP_ICON),
        name: ResName::Id(1),
        lang: LANG_EN_US,
        data: group,
    });
    out
}

/// What the executable's **Properties → Details** say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionInfo {
    /// The game's name (`ProductName` and `FileDescription`, which the
    /// task manager shows).
    pub product_name: String,
    /// The version text (`ProductVersion`, `FileVersion`); its leading
    /// numbers also make the numeric version.
    pub version: String,
    /// `CompanyName`.
    pub company: String,
    /// `LegalCopyright`.
    pub copyright: String,
    /// The executable's file name (`OriginalFilename`).
    pub file_name: String,
}

/// The four numbers of a version text: `"1.2.3-beta"` → `[1, 2, 3, 0]`.
pub fn version_numbers(text: &str) -> [u16; 4] {
    let mut out = [0u16; 4];
    let numeric: String = text
        .trim()
        .trim_start_matches(['v', 'V'])
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    for (slot, part) in out.iter_mut().zip(numeric.split('.')) {
        *slot = part.parse::<u64>().unwrap_or(0).min(u64::from(u16::MAX)) as u16;
    }
    out
}

/// One `VS_VERSIONINFO` node: header, key, value and children, each on a
/// 32-bit boundary.
fn version_node(key: &str, value: &[u8], value_len: u16, text: bool, children: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 6];
    for u in key.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.resize(align(out.len(), 4), 0);
    out.extend_from_slice(value);
    if !children.is_empty() {
        out.resize(align(out.len(), 4), 0);
        out.extend_from_slice(children);
    }
    let len = out.len() as u16;
    put_u16(&mut out, 0, len);
    put_u16(&mut out, 2, value_len);
    put_u16(&mut out, 4, u16::from(text));
    out
}

/// Appends `node` to `children` on a 32-bit boundary.
fn push_child(children: &mut Vec<u8>, node: &[u8]) {
    children.resize(align(children.len(), 4), 0);
    children.extend_from_slice(node);
}

/// The `RT_VERSION` resource for `info`.
pub fn version_resource(info: &VersionInfo) -> Resource {
    let v = version_numbers(&info.version);
    let ms = (u32::from(v[0]) << 16) | u32::from(v[1]);
    let ls = (u32::from(v[2]) << 16) | u32::from(v[3]);
    let mut fixed = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BDu32, // signature
        0x0001_0000,    // structure version
        ms,
        ls,
        ms,
        ls,
        0x3F,        // flags mask
        0,           // flags
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0,
        0,
    ] {
        fixed.extend_from_slice(&word.to_le_bytes());
    }
    let clean = |s: &str| -> String { s.chars().filter(|c| !c.is_control()).collect() };
    let version = clean(&info.version);
    let version = if version.trim().is_empty() {
        format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3])
    } else {
        version
    };
    let product = clean(&info.product_name);
    let pairs = [
        ("CompanyName", clean(&info.company)),
        ("FileDescription", product.clone()),
        ("FileVersion", version.clone()),
        ("InternalName", product.clone()),
        ("LegalCopyright", clean(&info.copyright)),
        ("OriginalFilename", clean(&info.file_name)),
        ("ProductName", product),
        ("ProductVersion", version),
    ];
    let mut strings = Vec::new();
    for (key, value) in pairs {
        let mut bytes = Vec::new();
        let units: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        for u in &units {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let node = version_node(key, &bytes, units.len() as u16, true, &[]);
        push_child(&mut strings, &node);
    }
    // US English, Unicode.
    let table = version_node("040904B0", &[], 0, true, &strings);
    let string_info = version_node("StringFileInfo", &[], 0, true, &table);
    let mut translation = Vec::new();
    translation.extend_from_slice(&LANG_EN_US.to_le_bytes());
    translation.extend_from_slice(&1200u16.to_le_bytes());
    let var = version_node("Translation", &translation, 4, false, &[]);
    let var_info = version_node("VarFileInfo", &[], 0, true, &var);
    let mut children = Vec::new();
    push_child(&mut children, &string_info);
    push_child(&mut children, &var_info);
    let root = version_node("VS_VERSION_INFO", &fixed, 52, false, &children);
    Resource {
        kind: ResName::Id(RT_VERSION),
        name: ResName::Id(1),
        lang: LANG_EN_US,
        data: root,
    }
}

/// A parsed `VS_VERSIONINFO` node: key, value bytes and children.
struct Node<'a> {
    key: String,
    value: &'a [u8],
    text: bool,
    children: Vec<Node<'a>>,
}

fn parse_node(b: &[u8], depth: usize) -> Result<Node<'_>, PeError> {
    if depth > 8 {
        return Err(bad("version info nested too deep"));
    }
    let len = (u16_at(b, 0)? as usize).min(b.len());
    let value_len = u16_at(b, 2)? as usize;
    let text = u16_at(b, 4)? == 1;
    let mut at = 6;
    let mut key = Vec::new();
    loop {
        let u = u16_at(b, at)?;
        at += 2;
        if u == 0 {
            break;
        }
        key.push(u);
    }
    at = align(at, 4);
    let value_bytes = if text { value_len * 2 } else { value_len };
    let value = b.get(at..(at + value_bytes).min(len)).unwrap_or(&[]);
    at = align(at + value_bytes, 4);
    let mut children = Vec::new();
    while at + 6 <= len {
        let child = &b[at..len];
        let child_len = u16_at(child, 0)? as usize;
        if child_len == 0 {
            break;
        }
        children.push(parse_node(child, depth + 1)?);
        at = align(at + child_len, 4);
    }
    Ok(Node {
        key: String::from_utf16_lossy(&key),
        value,
        text,
        children,
    })
}

/// The strings and the numeric file version of an `RT_VERSION` resource.
pub fn read_version_strings(data: &[u8]) -> Result<(BTreeMap<String, String>, [u16; 4]), PeError> {
    let root = parse_node(data, 0)?;
    if root.key != "VS_VERSION_INFO" || root.value.len() < 16 {
        return Err(bad("not version info"));
    }
    let ms = u32_at(root.value, 8)?;
    let ls = u32_at(root.value, 12)?;
    let numbers = [
        (ms >> 16) as u16,
        (ms & 0xffff) as u16,
        (ls >> 16) as u16,
        (ls & 0xffff) as u16,
    ];
    let mut strings = BTreeMap::new();
    for info in root.children.iter().filter(|c| c.key == "StringFileInfo") {
        for table in &info.children {
            for s in table.children.iter().filter(|s| s.text) {
                let units: Vec<u16> = s
                    .value
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .take_while(|u| *u != 0)
                    .collect();
                strings.insert(s.key.clone(), String::from_utf16_lossy(&units));
            }
        }
    }
    Ok((strings, numbers))
}

/// Gives the executable `exe` the icon `images` (when not empty) and the
/// version details `info`; every other resource is kept.
pub fn brand_executable(
    exe: &[u8],
    images: &[IconImage],
    info: &VersionInfo,
) -> Result<Vec<u8>, PeError> {
    let mut add = Vec::new();
    let mut replace = vec![RT_VERSION];
    if !images.is_empty() {
        add.extend(icon_resources(images));
        replace.extend([RT_ICON, RT_GROUP_ICON]);
    }
    add.push(version_resource(info));
    replace_resources(exe, &replace, &add)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal PE32+ executable: headers, one `.text` section with a
    /// `ret`, a fake COFF symbol table after it and `extra` sections' worth
    /// of resources (none).
    pub(crate) fn tiny_exe() -> Vec<u8> {
        let mut b = vec![0u8; 0x400];
        b[0..2].copy_from_slice(b"MZ");
        put_u32(&mut b, 0x3c, 0x80);
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        put_u16(&mut b, coff, 0x8664);
        put_u16(&mut b, coff + 2, 1);
        put_u32(&mut b, coff + 8, 0x600); // symbol table after the section
        put_u16(&mut b, coff + 16, 240);
        put_u16(&mut b, coff + 18, 0x22);
        let opt = coff + 20;
        put_u16(&mut b, opt, 0x20b);
        put_u32(&mut b, opt + 16, 0x1000); // entry point
        put_u32(&mut b, opt + 32, 0x1000);
        put_u32(&mut b, opt + 36, 0x200);
        put_u32(&mut b, opt + 56, 0x2000);
        put_u32(&mut b, opt + 60, 0x400);
        put_u16(&mut b, opt + 68, 2); // GUI subsystem
        put_u32(&mut b, opt + 108, 16);
        let sec = opt + 240;
        b[sec..sec + 8].copy_from_slice(b".text\0\0\0");
        put_u32(&mut b, sec + 8, 1);
        put_u32(&mut b, sec + 12, 0x1000);
        put_u32(&mut b, sec + 16, 0x200);
        put_u32(&mut b, sec + 20, 0x400);
        put_u32(&mut b, sec + 36, 0x6000_0020);
        b.resize(0x600, 0);
        b[0x400] = 0xc3;
        // A fake symbol table and string table that must not move.
        b.extend_from_slice(b"SYMBOLS-STAY-PUT");
        b
    }

    fn checker(size: u32) -> IconImage {
        let mut rgba = Vec::new();
        for y in 0..size {
            for x in 0..size {
                let on = (x / 4 + y / 4) % 2 == 0;
                rgba.extend_from_slice(&[
                    if on { 255 } else { 0 },
                    128,
                    32,
                    if x == 0 { 0 } else { 255 },
                ]);
            }
        }
        IconImage { size, rgba }
    }

    #[test]
    fn version_numbers_come_from_the_version_text() {
        assert_eq!(version_numbers("1.2.3"), [1, 2, 3, 0]);
        assert_eq!(version_numbers("v0.10-beta"), [0, 10, 0, 0]);
        assert_eq!(version_numbers("2026.12.31.7.9"), [2026, 12, 31, 7]);
        assert_eq!(version_numbers("early access"), [0, 0, 0, 0]);
        assert_eq!(version_numbers("99999.1"), [65535, 1, 0, 0]);
    }

    #[test]
    fn icon_and_version_resources_are_written_and_read_back() {
        let exe = tiny_exe();
        let images = [checker(16), checker(32), checker(256)];
        let info = VersionInfo {
            product_name: "Slime Grove".into(),
            version: "1.2.3".into(),
            company: "Slime Studio".into(),
            copyright: "© 2026 Slime Studio".into(),
            file_name: "slime-grove.exe".into(),
        };
        let out = brand_executable(&exe, &images, &info).unwrap();
        // Nothing before the end of the old file moved, except the header fields.
        assert_eq!(&out[0x400..0x610], &exe[0x400..0x610]);
        let h = parse_headers(&out).unwrap();
        assert_eq!(h.sections.len(), 2);
        let (rva, size) = h.dir(&out, DIR_RESOURCE).unwrap();
        assert_eq!(rva, 0x2000);
        assert!(size > 0);
        assert_eq!(
            u32_at(&out, h.opt + 56).unwrap(),
            align(0x2000 + size as usize, 0x1000) as u32
        );
        assert_eq!(out.len() % 0x200, 0);
        // The checksum is the PE checksum of the file.
        let at = h.opt + 64;
        assert_eq!(u32_at(&out, at).unwrap(), pe_checksum(&out, at));

        let resources = read_resources(&out).unwrap();
        let of = |kind: u16| -> Vec<&Resource> {
            resources
                .iter()
                .filter(|r| r.kind == ResName::Id(kind))
                .collect()
        };
        assert_eq!(of(RT_ICON).len(), 3);
        let group = &of(RT_GROUP_ICON)[0].data;
        assert_eq!(u16_at(group, 4).unwrap(), 3, "three images in the group");
        // The 16-pixel image is a DIB of 16 x 32 rows with its mask.
        let small = &of(RT_ICON)[0].data;
        assert_eq!(u32_at(small, 4).unwrap(), 16);
        assert_eq!(u32_at(small, 8).unwrap(), 32);
        assert_eq!(small.len(), 40 + 16 * 16 * 4 + 4 * 16);
        // The bottom-left pixel (x = 0) is transparent in the mask.
        assert_eq!(small[40 + 16 * 16 * 4] & 0x80, 0x80);
        // The 256-pixel image is a PNG.
        assert!(of(RT_ICON)[2].data.starts_with(b"\x89PNG"));
        assert_eq!(group[6], 16);
        assert_eq!(group[6 + 28], 0, "256 is written as 0");

        let (strings, numbers) = read_version_strings(&of(RT_VERSION)[0].data).unwrap();
        assert_eq!(numbers, [1, 2, 3, 0]);
        assert_eq!(strings["ProductName"], "Slime Grove");
        assert_eq!(strings["FileDescription"], "Slime Grove");
        assert_eq!(strings["CompanyName"], "Slime Studio");
        assert_eq!(strings["LegalCopyright"], "© 2026 Slime Studio");
        assert_eq!(strings["ProductVersion"], "1.2.3");
        assert_eq!(strings["OriginalFilename"], "slime-grove.exe");

        // Branding again replaces the resources instead of adding to them, and keeps
        // resources of other types.
        let manifest = Resource {
            kind: ResName::Id(24),
            name: ResName::Id(1),
            lang: LANG_EN_US,
            data: b"<assembly/>".to_vec(),
        };
        let with_manifest = replace_resources(&out, &[], std::slice::from_ref(&manifest)).unwrap();
        let again = brand_executable(
            &with_manifest,
            &[checker(48)],
            &VersionInfo {
                version: "2.0".into(),
                ..info.clone()
            },
        )
        .unwrap();
        let resources = read_resources(&again).unwrap();
        assert_eq!(
            resources
                .iter()
                .filter(|r| r.kind == ResName::Id(RT_ICON))
                .count(),
            1
        );
        assert!(resources.contains(&manifest));
        let version = resources
            .iter()
            .find(|r| r.kind == ResName::Id(RT_VERSION))
            .unwrap();
        assert_eq!(read_version_strings(&version.data).unwrap().1, [2, 0, 0, 0]);
        // Without images the icon is left alone.
        let kept = brand_executable(&again, &[], &info).unwrap();
        assert_eq!(
            read_resources(&kept)
                .unwrap()
                .iter()
                .filter(|r| r.kind == ResName::Id(RT_ICON))
                .count(),
            1
        );
    }

    #[test]
    fn named_resources_round_trip() {
        let named = Resource {
            kind: ResName::Name("GAMEDATA".into()),
            name: ResName::Name("LEVELS".into()),
            lang: 0,
            data: vec![1, 2, 3],
        };
        let out = replace_resources(&tiny_exe(), &[], std::slice::from_ref(&named)).unwrap();
        assert_eq!(read_resources(&out).unwrap(), vec![named]);
    }

    #[test]
    fn bad_and_signed_executables_are_refused() {
        assert!(matches!(
            replace_resources(b"not an exe", &[], &[]),
            Err(PeError::Malformed(_))
        ));
        let mut truncated = tiny_exe();
        truncated.truncate(0x90);
        assert!(replace_resources(&truncated, &[], &[]).is_err());
        let mut signed = tiny_exe();
        let h = parse_headers(&signed).unwrap();
        put_u32(&mut signed, h.dirs + DIR_SECURITY * 8, 0x610);
        put_u32(&mut signed, h.dirs + DIR_SECURITY * 8 + 4, 8);
        assert_eq!(replace_resources(&signed, &[], &[]), Err(PeError::Signed));
        // No room for another section header.
        let mut full = tiny_exe();
        put_u32(&mut full, h.opt + 60, (h.section_table + 40) as u32);
        assert_eq!(replace_resources(&full, &[], &[]), Err(PeError::NoRoom));
    }
}
