//! Zipping an exported game for sharing.
//!
//! An export is a folder (an executable and its `.pak`, or a macOS `.app`),
//! and people share games by sending one file. Testers zipped the wrong
//! thing (the output folder of several exports mixed together), or zipped
//! on Windows, which drops the executable permission Linux and macOS
//! players need. [`zip_export`] writes exactly the exported package into a
//! zip next to the output folder, with Unix permissions recorded so the
//! game starts after unzipping on any system, whichever system made it.
//!
//! The writer is a small, dependency-light implementation of the classic
//! zip format (deflate via `flate2`, CRC-32, no zip64): exports are tens of
//! megabytes, and anything that would need zip64 (a file, the archive or
//! an offset of 4 GiB or more, 65 535 or more entries counting folders) is
//! refused with an error instead of producing an archive other tools
//! misread (those values are zip64's markers). Files are streamed from
//! disk into a temporary file that replaces the zip only when complete
//! ([`ember_core::fsutil::atomic_write_with`]); a zip can be cancelled
//! between chunks ([`zip_export_cancellable`]), which removes that
//! temporary file. Symbolic links inside a macOS app are stored as links,
//! never followed: a link pointing outside the app must not pull foreign
//! files into a game people share, and a link to a parent folder must not
//! loop.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use crate::export::{ExportError, ExportReport, ExportTarget};

/// Unix permissions of the executable (rwxr-xr-x).
const MODE_EXEC: u32 = 0o100_755;
/// Unix permissions of other files (rw-r--r--).
const MODE_FILE: u32 = 0o100_644;
/// Unix permissions of folders.
const MODE_DIR: u32 = 0o040_755;
/// Unix mode of a symbolic link (its target is the entry's data).
const MODE_LINK: u32 = 0o120_777;
/// Largest number of entries (files, folders and links) without zip64:
/// 65 535 itself is zip64's marker value.
const MAX_ENTRIES: usize = u16::MAX as usize - 1;
/// Folder nesting followed inside a macOS app (they are shallow; the bound
/// stops symlink loops).
const MAX_DEPTH: usize = 32;

/// A finished zip.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ZipReport {
    /// The zip file.
    pub path: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
    /// Files stored (folders not counted).
    pub files: usize,
}

/// One entry: its name inside the zip and where its data comes from
/// (neither for a folder).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    /// A file to store.
    source: Option<PathBuf>,
    /// A symbolic link's target, stored as the entry's data.
    link: Option<String>,
    mode: u32,
}

impl Entry {
    fn folder(name: String) -> Self {
        Self {
            name,
            source: None,
            link: None,
            mode: MODE_DIR,
        }
    }

    fn is_dir(&self) -> bool {
        self.source.is_none() && self.link.is_none()
    }
}

/// The error for more entries than a zip without zip64 holds.
fn too_many(path: &Path) -> ExportError {
    io_error(
        path,
        format!("more than {MAX_ENTRIES} entries (files and folders) do not fit in a zip"),
    )
}

/// The base name the export used for its files (`space-game` for
/// `space-game.pak`).
fn stem(report: &ExportReport) -> String {
    report
        .bundle
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "game".into())
}

/// Where [`zip_export`] puts the zip by default, named after the game and
/// the target: next to the output folder when that is the editor's
/// per-system folder (`space-game-build/space-game-linux.zip` for an export
/// into `space-game-build/linux`), otherwise inside the output folder, so a
/// folder typed by hand (the home folder, say) never sends the zip into
/// its parent.
pub fn default_zip_path(report: &ExportReport, out_dir: &Path) -> PathBuf {
    let name = format!("{}-{}.zip", stem(report), report.target.name());
    let per_system = out_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(report.target.name()));
    match out_dir.parent() {
        Some(p) if per_system && !p.as_os_str().is_empty() => p.join(name),
        _ => out_dir.join(name),
    }
}

/// What goes into the zip for `report`: for Linux and Windows a folder
/// named after the game holding the executable and the bundle, for macOS
/// the `.app` (Finder unzips it into the app players double-click).
fn entries(report: &ExportReport) -> Result<Vec<Entry>, ExportError> {
    let mut out = Vec::new();
    match report.target {
        ExportTarget::MacOs => {
            let app = &report.package;
            let name = app
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| io_error(app, "the exported app has no name"))?;
            out.push(Entry::folder(format!("{name}/")));
            walk(app, &name, &report.executable, &mut out, 0)?;
        }
        ExportTarget::Linux | ExportTarget::Windows => {
            let folder = stem(report);
            out.push(Entry::folder(format!("{folder}/")));
            let library = report
                .native_scripts
                .as_ref()
                .map(|n| (&n.library, MODE_FILE));
            let files = [(&report.executable, MODE_EXEC), (&report.bundle, MODE_FILE)];
            for (path, mode) in files.into_iter().chain(library) {
                let file = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .ok_or_else(|| io_error(path, "not a file"))?;
                out.push(Entry {
                    name: format!("{folder}/{file}"),
                    source: Some(path.clone()),
                    link: None,
                    mode,
                });
            }
        }
    }
    if out.len() > MAX_ENTRIES {
        return Err(too_many(&report.package));
    }
    Ok(out)
}

/// Adds the contents of folder `dir` (named `prefix` in the zip), sorted by
/// name so the archive is the same every time. Symbolic links are stored
/// as links (see the module docs).
fn walk(
    dir: &Path,
    prefix: &str,
    executable: &Path,
    out: &mut Vec<Entry>,
    depth: usize,
) -> Result<(), ExportError> {
    if depth > MAX_DEPTH {
        return Err(io_error(dir, "folders nested too deeply"));
    }
    let mut children: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| io_error(dir, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| io_error(dir, e))?;
    children.sort_by_key(|c| c.file_name());
    for child in children {
        let path = child.path();
        let name = format!("{prefix}/{}", child.file_name().to_string_lossy());
        let meta = std::fs::symlink_metadata(&path).map_err(|e| io_error(&path, e))?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path).map_err(|e| io_error(&path, e))?;
            let target = target
                .to_str()
                .ok_or_else(|| io_error(&path, "a link whose target is not valid UTF-8"))?
                .replace('\\', "/");
            out.push(Entry {
                name,
                source: None,
                link: Some(target),
                mode: MODE_LINK,
            });
        } else if meta.is_dir() {
            out.push(Entry::folder(format!("{name}/")));
            walk(&path, &name, executable, out, depth + 1)?;
        } else {
            let mode = if path == executable {
                MODE_EXEC
            } else {
                MODE_FILE
            };
            out.push(Entry {
                name,
                source: Some(path),
                link: None,
                mode,
            });
        }
        if out.len() > MAX_ENTRIES {
            return Err(too_many(dir));
        }
    }
    Ok(())
}

fn io_error(path: &Path, e: impl std::fmt::Display) -> ExportError {
    ExportError::Io {
        path: path.to_path_buf(),
        message: e.to_string(),
    }
}

/// Zips the game `report` describes into `zip` (replacing an older zip
/// there), see the module docs. The output folder may hold other files;
/// only the exported game goes in.
pub fn zip_export(report: &ExportReport, zip: &Path) -> Result<ZipReport, ExportError> {
    zip_export_cancellable(report, zip, &AtomicBool::new(false))
}

/// [`zip_export`] that gives up as soon as `cancel` is set (checked
/// between chunks of a few hundred kilobytes): the temporary file is
/// removed and an older zip at `zip` stays as it was.
pub fn zip_export_cancellable(
    report: &ExportReport,
    zip: &Path,
    cancel: &AtomicBool,
) -> Result<ZipReport, ExportError> {
    let entries = entries(report)?;
    if let Some(parent) = zip.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
    }
    let stamp = Stamp::of(SystemTime::now());
    let mut files = 0;
    // The failing entry's path, for the error message.
    let mut failed: Option<PathBuf> = None;
    let written = ember_core::fsutil::atomic_write_with(zip, |file| {
        let mut central = Vec::new();
        for e in &entries {
            if let Some(src) = &e.source {
                files += 1;
                failed = Some(src.clone());
            }
            let record = write_entry(file, e, stamp, cancel)?;
            central.push(record);
        }
        failed = None;
        write_central(file, &central)
    });
    if let Err(e) = written {
        return Err(io_error(failed.as_deref().unwrap_or(zip), e));
    }
    let bytes = std::fs::metadata(zip).map_err(|e| io_error(zip, e))?.len();
    Ok(ZipReport {
        path: zip.to_path_buf(),
        bytes,
        files,
    })
}

/// What the central directory repeats about an entry.
struct Record {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    compressed: u32,
    size: u32,
    offset: u32,
    mode: u32,
    is_dir: bool,
    stamp: Stamp,
}

/// The error a cancelled zip ends with.
fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "zipping was cancelled")
}

/// When the entries were written, in the two forms zip readers use.
#[derive(Debug, Clone, Copy)]
struct Stamp {
    /// MS-DOS date and time, in UTC (see [`dos_date_time`]).
    date: u16,
    time: u16,
    /// Seconds since 1970 for the "UT" extra field, which unzip, 7-Zip
    /// and the desktop archive tools prefer and show in local time.
    unix: u32,
}

impl Stamp {
    fn of(t: SystemTime) -> Self {
        let (date, time) = dos_date_time(t);
        let secs = t
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self {
            date,
            time,
            unix: u32::try_from(secs).unwrap_or(u32::MAX),
        }
    }

    /// The extended-timestamp extra field (0x5455) with the modification
    /// time, the same in the local and the central header.
    fn extra(self) -> [u8; 9] {
        let mut x = [0u8; 9];
        x[0..2].copy_from_slice(&0x5455u16.to_le_bytes());
        x[2..4].copy_from_slice(&5u16.to_le_bytes());
        x[4] = 1; // flags: modification time present
        x[5..9].copy_from_slice(&self.unix.to_le_bytes());
        x
    }
}

/// General purpose flag: names are UTF-8.
const FLAG_UTF8: u16 = 0x0800;
/// Version needed to extract (2.0: deflate, folders).
const VERSION_NEEDED: u16 = 20;
/// Version made by: Unix (3) in the high byte, so readers use the
/// permissions in the external attributes.
const VERSION_MADE_BY: u16 = (3 << 8) | 20;

fn too_big(what: &str) -> io::Error {
    io::Error::other(format!("{what} is larger than a zip can hold (4 GiB)"))
}

/// `n` as a zip size or offset; 0xFFFF_FFFF and above need zip64 (that
/// value is its marker).
fn u32_of(n: u64, what: &str) -> io::Result<u32> {
    u32::try_from(n)
        .ok()
        .filter(|v| *v != u32::MAX)
        .ok_or_else(|| too_big(what))
}

/// Counts what passes through to the file.
struct Counting<'a> {
    inner: &'a mut File,
    bytes: u64,
}

impl Write for Counting<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_entry(
    file: &mut File,
    e: &Entry,
    stamp: Stamp,
    cancel: &AtomicBool,
) -> io::Result<Record> {
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled());
    }
    let offset = u32_of(file.stream_position()?, "the zip")?;
    let name = e.name.as_bytes().to_vec();
    let name_len = u16::try_from(name.len()).map_err(|_| io::Error::other("file name too long"))?;
    let method: u16 = if e.source.is_some() { 8 } else { 0 };
    // Local header with the sizes left blank; filled in once known.
    let extra = stamp.extra();
    let mut h = Vec::with_capacity(30 + name.len() + extra.len());
    h.extend(0x0403_4b50u32.to_le_bytes());
    h.extend(VERSION_NEEDED.to_le_bytes());
    h.extend(FLAG_UTF8.to_le_bytes());
    h.extend(method.to_le_bytes());
    h.extend(stamp.time.to_le_bytes());
    h.extend(stamp.date.to_le_bytes());
    h.extend([0u8; 12]); // crc, compressed size, size
    h.extend(name_len.to_le_bytes());
    h.extend((extra.len() as u16).to_le_bytes());
    h.extend(&name);
    h.extend(extra);
    file.write_all(&h)?;
    let (mut crc, mut compressed, mut size) = (0u32, 0u32, 0u32);
    if let Some(src) = &e.source {
        let mut input = File::open(src)?;
        let mut hasher = flate2::Crc::new();
        let mut total = 0u64;
        let mut counting = Counting {
            inner: &mut *file,
            bytes: 0,
        };
        {
            let mut enc =
                flate2::write::DeflateEncoder::new(&mut counting, flate2::Compression::default());
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                total += n as u64;
                if total >= u64::from(u32::MAX) {
                    return Err(too_big(&src.display().to_string()));
                }
                enc.write_all(&buf[..n])?;
            }
            enc.finish()?;
        }
        crc = hasher.sum();
        size = u32_of(total, &src.display().to_string())?;
        compressed = u32_of(counting.bytes, &src.display().to_string())?;
        let end = file.stream_position()?;
        file.seek(SeekFrom::Start(u64::from(offset) + 14))?;
        let mut sizes = Vec::with_capacity(12);
        sizes.extend(crc.to_le_bytes());
        sizes.extend(compressed.to_le_bytes());
        sizes.extend(size.to_le_bytes());
        file.write_all(&sizes)?;
        file.seek(SeekFrom::Start(end))?;
    } else if let Some(target) = &e.link {
        // A link's data is its target path, stored uncompressed.
        let data = target.as_bytes();
        let mut hasher = flate2::Crc::new();
        hasher.update(data);
        crc = hasher.sum();
        size = u32_of(data.len() as u64, &e.name)?;
        compressed = size;
        file.write_all(data)?;
        let end = file.stream_position()?;
        file.seek(SeekFrom::Start(u64::from(offset) + 14))?;
        let mut sizes = Vec::with_capacity(12);
        sizes.extend(crc.to_le_bytes());
        sizes.extend(compressed.to_le_bytes());
        sizes.extend(size.to_le_bytes());
        file.write_all(&sizes)?;
        file.seek(SeekFrom::Start(end))?;
    }
    Ok(Record {
        name,
        method,
        crc,
        compressed,
        size,
        offset,
        mode: e.mode,
        is_dir: e.is_dir(),
        stamp,
    })
}

fn write_central(file: &mut File, records: &[Record]) -> io::Result<()> {
    let start = u32_of(file.stream_position()?, "the zip")?;
    let mut cd = Vec::new();
    for r in records {
        cd.extend(0x0201_4b50u32.to_le_bytes());
        cd.extend(VERSION_MADE_BY.to_le_bytes());
        cd.extend(VERSION_NEEDED.to_le_bytes());
        cd.extend(FLAG_UTF8.to_le_bytes());
        cd.extend(r.method.to_le_bytes());
        cd.extend(r.stamp.time.to_le_bytes());
        cd.extend(r.stamp.date.to_le_bytes());
        cd.extend(r.crc.to_le_bytes());
        cd.extend(r.compressed.to_le_bytes());
        cd.extend(r.size.to_le_bytes());
        cd.extend((r.name.len() as u16).to_le_bytes());
        let extra = r.stamp.extra();
        cd.extend((extra.len() as u16).to_le_bytes());
        cd.extend(0u16.to_le_bytes()); // comment
        cd.extend(0u16.to_le_bytes()); // disk
        cd.extend(0u16.to_le_bytes()); // internal attributes
        // Unix mode in the high half; the MS-DOS folder bit for folders.
        let external = (r.mode << 16) | if r.is_dir { 0x10 } else { 0 };
        cd.extend(external.to_le_bytes());
        cd.extend(r.offset.to_le_bytes());
        cd.extend(&r.name);
        cd.extend(extra);
    }
    let size = u32_of(cd.len() as u64, "the zip directory")?;
    let count = u16::try_from(records.len())
        .ok()
        .filter(|n| usize::from(*n) <= MAX_ENTRIES)
        .ok_or_else(|| io::Error::other("too many entries for a zip"))?;
    cd.extend(0x0605_4b50u32.to_le_bytes());
    cd.extend(0u16.to_le_bytes()); // this disk
    cd.extend(0u16.to_le_bytes()); // disk of the directory
    cd.extend(count.to_le_bytes());
    cd.extend(count.to_le_bytes());
    cd.extend(size.to_le_bytes());
    cd.extend(start.to_le_bytes());
    cd.extend(0u16.to_le_bytes()); // comment
    file.write_all(&cd)
}

/// MS-DOS date and time (two-second resolution) of `t`, as zip stores
/// them; times before 1980 (the format's start) become 1980-01-01.
///
/// By convention this field holds local time, but finding the local UTC
/// offset portably needs either a time-zone crate or `unsafe` calls into
/// the C library, which the engine avoids; it holds UTC instead. Every
/// entry also carries the "UT" extra field ([`Stamp::extra`]) with the
/// exact moment, which unzip, 7-Zip, macOS' Archive Utility and the Linux
/// archive tools prefer and show in local time; Windows Explorer reads only
/// this field and shows the UTC time.
fn dos_date_time(t: SystemTime) -> (u16, u16) {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    if y < 1980 {
        return ((1 << 5) | 1, 0);
    }
    let y = y.min(2107);
    let date = (((y - 1980) as u16) << 9) | ((m as u16) << 5) | d as u16;
    let time = (((rem / 3600) as u16) << 11)
        | ((((rem % 3600) / 60) as u16) << 5)
        | ((rem % 60) / 2) as u16;
    (date, time)
}

/// Year, month (1–12) and day (1–31) of the day `z` days after 1970-01-01
/// (Howard Hinnant's civil-from-days algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal zip reader for the tests: (name, mode, data) per entry,
    /// read through the central directory like unzip tools do.
    fn read_zip(path: &Path) -> Vec<(String, u32, Vec<u8>)> {
        let bytes = std::fs::read(path).unwrap();
        let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let eocd = bytes.len() - 22;
        assert_eq!(u32_at(eocd), 0x0605_4b50, "end record");
        let count = u16_at(eocd + 10) as usize;
        let mut at = u32_at(eocd + 16) as usize;
        let mut out = Vec::new();
        for _ in 0..count {
            assert_eq!(u32_at(at), 0x0201_4b50);
            assert_eq!(u16_at(at + 4) >> 8, 3, "made on Unix");
            let method = u16_at(at + 10);
            let crc = u32_at(at + 16);
            let csize = u32_at(at + 20) as usize;
            let size = u32_at(at + 24) as usize;
            let nlen = u16_at(at + 28) as usize;
            let xlen = u16_at(at + 30) as usize;
            let clen = u16_at(at + 32) as usize;
            let external = u32_at(at + 38);
            let local = u32_at(at + 42) as usize;
            let name = String::from_utf8(bytes[at + 46..at + 46 + nlen].to_vec()).unwrap();
            // The local header agrees.
            assert_eq!(u32_at(local), 0x0403_4b50);
            assert_eq!(u32_at(local + 14), crc);
            assert_eq!(u32_at(local + 18) as usize, csize);
            let data_at = local + 30 + u16_at(local + 26) as usize + u16_at(local + 28) as usize;
            let raw = &bytes[data_at..data_at + csize];
            let data = if method == 8 {
                let mut d = Vec::new();
                flate2::read::DeflateDecoder::new(raw)
                    .read_to_end(&mut d)
                    .unwrap();
                d
            } else {
                raw.to_vec()
            };
            assert_eq!(data.len(), size);
            let mut h = flate2::Crc::new();
            h.update(&data);
            assert_eq!(h.sum(), crc, "{name}");
            // Both headers carry the same "UT" modification time.
            let central_x = &bytes[at + 46 + nlen..at + 46 + nlen + xlen];
            let local_x_at = local + 30 + u16_at(local + 26) as usize;
            let local_x = &bytes[local_x_at..local_x_at + u16_at(local + 28) as usize];
            assert_eq!(central_x, local_x, "{name}");
            assert_eq!(&central_x[..5], &[0x55, 0x54, 5, 0, 1], "{name}");
            out.push((name, external >> 16, data));
            at += 46 + nlen + xlen + clen;
        }
        out
    }

    fn report(target: ExportTarget, out: &Path) -> ExportReport {
        let (package, exe_dir, data_dir) = if target == ExportTarget::MacOs {
            let app = out.join("space-game.app");
            (
                app.clone(),
                app.join("Contents/MacOS"),
                app.join("Contents/Resources"),
            )
        } else {
            (out.to_path_buf(), out.to_path_buf(), out.to_path_buf())
        };
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let executable = exe_dir.join(format!("space-game{}", target.exe_suffix()));
        let bundle = data_dir.join("space-game.pak");
        // Compressible and incompressible content.
        std::fs::write(&executable, b"player ".repeat(5000)).unwrap();
        let noise: Vec<u8> = (0..70_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(&bundle, &noise).unwrap();
        ExportReport {
            target,
            package,
            executable,
            bundle,
            asset_count: 1,
            baked_models: 0,
            baked_textures: 0,
            bundle_bytes: 0,
            executable_bytes: 0,
            signed: false,
            notes: Vec::new(),
            identifier_assigned: None,
            escape: String::new(),
            native_scripts: None,
            icon: String::new(),
        }
    }

    #[test]
    fn a_linux_export_zips_into_a_folder_with_the_executable_bit() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("space-game-build/linux");
        let r = report(ExportTarget::Linux, &out);
        // Something else in the output folder stays out of the zip.
        std::fs::write(out.join("notes.txt"), b"mine").unwrap();
        let zip = default_zip_path(&r, &out);
        assert_eq!(
            zip,
            dir.path().join("space-game-build/space-game-linux.zip")
        );
        let z = zip_export(&r, &zip).unwrap();
        assert_eq!(z.files, 2);
        assert_eq!(z.bytes, std::fs::metadata(&zip).unwrap().len());
        let entries = read_zip(&zip);
        let names: Vec<_> = entries.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(
            names,
            [
                "space-game/",
                "space-game/space-game",
                "space-game/space-game.pak"
            ]
        );
        assert_eq!(entries[0].1, MODE_DIR);
        assert_eq!(entries[1].1, MODE_EXEC, "starts after unzipping");
        assert_eq!(entries[2].1, MODE_FILE);
        assert_eq!(entries[1].2, std::fs::read(&r.executable).unwrap());
        assert_eq!(entries[2].2, std::fs::read(&r.bundle).unwrap());
        // Zipping again replaces the zip (no temp files left behind).
        zip_export(&r, &zip).unwrap();
        let left: Vec<_> = std::fs::read_dir(dir.path().join("space-game-build"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }

    #[test]
    fn a_windows_export_keeps_its_exe_name() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("windows");
        let r = report(ExportTarget::Windows, &out);
        let zip = default_zip_path(&r, &out);
        assert_eq!(zip, dir.path().join("space-game-windows.zip"));
        zip_export(&r, &zip).unwrap();
        let names: Vec<_> = read_zip(&zip).into_iter().map(|e| e.0).collect();
        assert!(
            names.contains(&"space-game/space-game.exe".to_string()),
            "{names:?}"
        );
    }

    #[test]
    fn a_mac_export_zips_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("macos");
        let r = report(ExportTarget::MacOs, &out);
        std::fs::write(r.package.join("Contents/Info.plist"), b"<plist/>").unwrap();
        let zip = dir.path().join("game.zip");
        let z = zip_export(&r, &zip).unwrap();
        assert_eq!(z.files, 3);
        let entries = read_zip(&zip);
        let names: Vec<_> = entries.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(
            names,
            [
                "space-game.app/",
                "space-game.app/Contents/",
                "space-game.app/Contents/Info.plist",
                "space-game.app/Contents/MacOS/",
                "space-game.app/Contents/MacOS/space-game",
                "space-game.app/Contents/Resources/",
                "space-game.app/Contents/Resources/space-game.pak",
            ]
        );
        let exe = entries
            .iter()
            .find(|e| e.0.ends_with("MacOS/space-game"))
            .unwrap();
        assert_eq!(exe.1, MODE_EXEC);
    }

    #[test]
    fn a_missing_file_fails_and_leaves_no_zip() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("linux");
        let r = report(ExportTarget::Linux, &out);
        std::fs::remove_file(&r.bundle).unwrap();
        let zip = dir.path().join("g.zip");
        let err = zip_export(&r, &zip).unwrap_err().to_string();
        assert!(err.contains("space-game.pak"), "{err}");
        assert!(!zip.exists());
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temp file"
        );
    }

    #[test]
    fn a_hand_typed_folder_keeps_the_zip_inside() {
        let dir = tempfile::tempdir().unwrap();
        // The home folder typed as the output: the zip must not go to its
        // parent (`/home`).
        let out = dir.path().join("me");
        let r = report(ExportTarget::Linux, &out);
        let zip = default_zip_path(&r, &out);
        assert_eq!(zip, out.join("space-game-linux.zip"));
        zip_export(&r, &zip).unwrap();
        // The zip holds the game, not itself.
        let names: Vec<_> = read_zip(&zip).into_iter().map(|e| e.0).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        // The per-system folder of another system is not "per-system".
        let r = report(ExportTarget::Windows, &dir.path().join("linux"));
        assert_eq!(
            default_zip_path(&r, &dir.path().join("linux")),
            dir.path().join("linux/space-game-windows.zip")
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_in_an_app_are_stored_as_links() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("macos");
        let r = report(ExportTarget::MacOs, &out);
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, b"outside the app").unwrap();
        let res = r.package.join("Contents/Resources");
        std::os::unix::fs::symlink(&secret, res.join("outside.txt")).unwrap();
        std::os::unix::fs::symlink("space-game.pak", res.join("current.pak")).unwrap();
        // A link to a parent folder used to be followed until the depth
        // limit.
        std::os::unix::fs::symlink(&r.package, r.package.join("Contents/loop")).unwrap();
        let zip = dir.path().join("game.zip");
        let z = zip_export(&r, &zip).unwrap();
        assert_eq!(z.files, 2, "links are not files");
        let entries = read_zip(&zip);
        let get = |n: &str| entries.iter().find(|e| e.0.ends_with(n)).unwrap();
        let outside = get("Resources/outside.txt");
        assert_eq!(outside.1, MODE_LINK);
        assert_eq!(outside.2, secret.to_str().unwrap().as_bytes());
        assert!(
            entries.iter().all(|e| e.2 != b"outside the app"),
            "the file outside the app is not in the zip"
        );
        assert_eq!(get("Resources/current.pak").2, b"space-game.pak");
        assert_eq!(get("Contents/loop").1, MODE_LINK);
        assert!(!entries.iter().any(|e| e.0.contains("loop/")));
        // unzip recreates them as links.
        assert_eq!(
            get("Contents/loop").2,
            r.package.to_str().unwrap().as_bytes()
        );
    }

    #[test]
    fn a_cancelled_zip_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("linux");
        let r = report(ExportTarget::Linux, &out);
        let zip = dir.path().join("g.zip");
        let cancel = AtomicBool::new(true);
        let err = zip_export_cancellable(&r, &zip, &cancel)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cancelled"), "{err}");
        assert!(!zip.exists());
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temp file"
        );
        // An older zip stays as it was.
        zip_export(&r, &zip).unwrap();
        let before = std::fs::read(&zip).unwrap();
        assert!(zip_export_cancellable(&r, &zip, &cancel).is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), before);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn limits_stop_below_the_zip64_markers() {
        // 0xFFFF_FFFF is zip64's marker: refused, one less is fine.
        assert!(u32_of(u64::from(u32::MAX), "f").is_err());
        assert!(u32_of(u64::from(u32::MAX) + 1, "f").is_err());
        assert_eq!(u32_of(u64::from(u32::MAX) - 1, "f").unwrap(), u32::MAX - 1);
        // 65 535 entries is the marker too.
        assert_eq!(MAX_ENTRIES, 65_534);
        let msg = too_many(Path::new("a.app")).to_string();
        assert!(msg.contains("65534 entries (files and folders)"), "{msg}");
    }

    #[test]
    fn dos_dates() {
        let t = |s: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
        // 2026-12-03 16:30:58 UTC.
        let (date, time) = dos_date_time(t(1_796_315_458));
        assert_eq!(date >> 9, 2026 - 1980);
        assert_eq!((date >> 5) & 0xf, 12);
        assert_eq!(date & 0x1f, 3);
        assert_eq!(time >> 11, 16);
        assert_eq!((time >> 5) & 0x3f, 30);
        assert_eq!(time & 0x1f, 29);
        // Before 1980: the format's first day.
        assert_eq!(dos_date_time(t(0)), ((1 << 5) | 1, 0));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        // The "UT" field holds the same moment as Unix seconds.
        let x = Stamp::of(t(1_796_315_458)).extra();
        assert_eq!(x[..5], [0x55, 0x54, 5, 0, 1]);
        assert_eq!(
            u32::from_le_bytes(x[5..].try_into().unwrap()),
            1_796_315_458
        );
    }
}
