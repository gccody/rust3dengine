//! Export targets: shipping a game for Linux, Windows or macOS from any
//! desktop.
//!
//! An exported game is a copy of the `ember-player` executable plus a `.pak`
//! with the game's assets (see [`crate::export`]). The bundle is platform
//! independent, so exporting for another operating system only needs a
//! player *built for* that system. Ember does not try to hide that in a
//! hosted build farm; instead it makes the two practical routes easy:
//!
//! * **Cross-compiling** where the free toolchain exists: Windows players
//!   build on Linux and macOS with the `x86_64-pc-windows-gnu` Rust target
//!   and MinGW-w64 (`rustup target add …`, `apt install
//!   gcc-mingw-w64-x86-64`, then one `cargo build`).
//! * **Prebuilt players**: a player built on the target system (CI, a
//!   friend's Mac) chosen once in the export dialog (`--player` on the
//!   command line, `player` over RPC). macOS players cannot be
//!   cross-compiled without Apple's SDK, so this is the macOS route.
//!
//! Editors packaged with `tools/build_dist.py` ship release players
//! for every target the build machine can produce in a `players/<target>/`
//! folder next to the editor, so people who download the editor never need
//! a Rust toolchain. [`target_status`] also reports what kind of build the
//! player is ([`crate::build_info`]), with a warning before a debug player
//! ships.
//!
//! [`find_player`] looks in the usual places (the `players/<target>/`
//! folder, cargo's release folders, next to the editor, cargo's debug
//! folders; see [`player_candidates`]), [`detect_binary_format`]
//! refuses a player built for the wrong system or CPU before anything is
//! written, and [`Toolchain::detect`] + [`guidance`] turn a missing player
//! into concrete steps (the exact commands for what is missing on this
//! machine). Probing the toolchain runs `rustup`, which can take a while
//! on a cold machine, so the editor probes on a background thread
//! ([`ToolchainProbe`]) and other callers share a short-lived cache
//! ([`Toolchain::cached`]).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::build_info::{BuildInfo, player_warnings, read_build_info, same_sources, this_build};

/// An operating system a game can be exported for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportTarget {
    /// Linux (x86-64): an ELF executable and the bundle.
    Linux,
    /// Windows (x86-64): an `.exe` and the bundle.
    Windows,
    /// macOS: an `.app` bundle with the executable and the bundle inside.
    #[serde(rename = "macos")]
    MacOs,
}

/// Executable formats, recognised from a file's first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryFormat {
    /// ELF (Linux).
    Elf,
    /// PE/COFF (Windows).
    Pe,
    /// Mach-O, thin or universal (macOS).
    MachO,
}

impl BinaryFormat {
    /// Human-readable name, naming the system that runs it.
    pub fn describe(self) -> &'static str {
        match self {
            BinaryFormat::Elf => "a Linux (ELF) executable",
            BinaryFormat::Pe => "a Windows (PE) executable",
            BinaryFormat::MachO => "a macOS (Mach-O) executable",
        }
    }
}

/// ELF `e_machine` values of the CPUs players are built for (x86-64,
/// AArch64).
const ELF_MACHINES: [u16; 2] = [62, 183];
/// PE `Machine` values (AMD64, ARM64).
const PE_MACHINES: [u16; 2] = [0x8664, 0xaa64];
/// Mach-O `cputype` values (x86-64, ARM64).
const MACHO_CPUS: [u32; 2] = [0x0100_0007, 0x0100_000c];
/// Bytes of a PE header [`detect_binary_format`] reads: the signature and
/// the COFF file header.
const PE_HEADER_LEN: usize = 24;
/// Furthest into a file a PE header may start (the DOS stub's `e_lfanew`).
/// Linkers put it within the first few hundred bytes; the bound keeps a
/// hostile file from sending the reader far away.
pub const MAX_PE_HEADER_OFFSET: usize = 1 << 20;
/// More architectures than any universal binary has. Java class files share
/// the `CAFEBABE` magic and store their version (45 or more) where a
/// universal binary stores its architecture count, so this tells them
/// apart.
const MAX_FAT_ARCHES: u32 = 16;
/// How much of a file [`binary_format_of`] reads to recognise it.
const HEAD_LEN: usize = 4096;

fn u16_le(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|x| u16::from_le_bytes([x[0], x[1]]))
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn u32_be(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]))
}

/// A 64-bit little-endian ELF executable (`ET_EXEC`, or `ET_DYN` for
/// position-independent executables) for a supported CPU.
fn elf_executable(b: &[u8]) -> bool {
    b.get(4) == Some(&2)
        && b.get(5) == Some(&1)
        && matches!(u16_le(b, 16), Some(2 | 3))
        && u16_le(b, 18).is_some_and(|m| ELF_MACHINES.contains(&m))
}

/// A thin 64-bit Mach-O main executable (`MH_EXECUTE`) for a supported CPU.
fn macho_executable(b: &[u8]) -> bool {
    u32_le(b, 4).is_some_and(|cpu| MACHO_CPUS.contains(&cpu)) && u32_le(b, 12) == Some(2)
}

/// A universal binary with a slice for a supported CPU (`entry` is the size
/// of one architecture record: 20 bytes, or 32 for `fat_arch_64`).
fn fat_executable(b: &[u8], entry: usize) -> bool {
    let Some(count) = u32_be(b, 4).filter(|n| (1..=MAX_FAT_ARCHES).contains(n)) else {
        return false;
    };
    (0..count as usize).any(|i| u32_be(b, 8 + i * entry).is_some_and(|c| MACHO_CPUS.contains(&c)))
}

/// Where the DOS stub of a PE file says the PE header starts.
fn pe_offset(b: &[u8]) -> Option<usize> {
    u32_le(b, 0x3c)
        .map(|o| o as usize)
        .filter(|o| *o <= MAX_PE_HEADER_OFFSET)
}

/// A PE header (`PE\0\0` + COFF header) of an executable image, not a DLL,
/// for a supported CPU.
fn pe_executable(h: &[u8]) -> bool {
    const EXECUTABLE_IMAGE: u16 = 0x0002;
    const DLL: u16 = 0x2000;
    h.get(..4) == Some(b"PE\0\0")
        && u16_le(h, 4).is_some_and(|m| PE_MACHINES.contains(&m))
        && u16_le(h, 22).is_some_and(|c| c & EXECUTABLE_IMAGE != 0 && c & DLL == 0)
}

/// Recognises a player executable from the start of a file: a 64-bit
/// program for x86-64 or ARM64 in one of the three formats. Libraries,
/// object files, other CPUs and look-alikes (Java class files share the
/// universal-binary magic) give `None`. A PE header past the end of
/// `bytes` is not found; [`binary_format_of`] reads it from the file.
pub fn detect_binary_format(bytes: &[u8]) -> Option<BinaryFormat> {
    let (ok, format) = match bytes {
        [0x7f, b'E', b'L', b'F', ..] => (elf_executable(bytes), BinaryFormat::Elf),
        [0xcf, 0xfa, 0xed, 0xfe, ..] => (macho_executable(bytes), BinaryFormat::MachO),
        [0xca, 0xfe, 0xba, 0xbe, ..] => (fat_executable(bytes, 20), BinaryFormat::MachO),
        [0xca, 0xfe, 0xba, 0xbf, ..] => (fat_executable(bytes, 32), BinaryFormat::MachO),
        [b'M', b'Z', ..] => {
            let header = pe_offset(bytes).and_then(|o| bytes.get(o..));
            (header.is_some_and(pe_executable), BinaryFormat::Pe)
        }
        _ => return None,
    };
    ok.then_some(format)
}

/// Reads enough of `path` to recognise it with [`detect_binary_format`],
/// following a PE header that starts beyond the first 4 KiB (up to
/// [`MAX_PE_HEADER_OFFSET`]).
pub fn binary_format_of(path: &Path) -> std::io::Result<Option<BinaryFormat>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let mut head = Vec::with_capacity(HEAD_LEN);
    (&mut file).take(HEAD_LEN as u64).read_to_end(&mut head)?;
    if head.starts_with(b"MZ")
        && let Some(offset) = pe_offset(&head)
        && offset + PE_HEADER_LEN > head.len()
    {
        file.seek(SeekFrom::Start(offset as u64))?;
        let mut header = Vec::with_capacity(PE_HEADER_LEN);
        file.take(PE_HEADER_LEN as u64).read_to_end(&mut header)?;
        return Ok(pe_executable(&header).then_some(BinaryFormat::Pe));
    }
    Ok(detect_binary_format(&head))
}

/// A minimal file [`detect_binary_format`] accepts as an x86-64 executable
/// of `format` (for PE a complete tiny image whose resources an export can
/// patch): a stand-in player for tests and tools that exercise exporting
/// without building real players.
pub fn sample_header(format: BinaryFormat) -> Vec<u8> {
    let mut b = vec![0u8; 128];
    match format {
        BinaryFormat::Elf => {
            b[..4].copy_from_slice(b"\x7fELF");
            b[4] = 2; // 64-bit
            b[5] = 1; // little endian
            b[6] = 1; // version
            b[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN (PIE)
            b[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86-64
        }
        BinaryFormat::MachO => {
            b[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
            b[4..8].copy_from_slice(&MACHO_CPUS[0].to_le_bytes());
            b[12..16].copy_from_slice(&2u32.to_le_bytes()); // MH_EXECUTE
        }
        BinaryFormat::Pe => {
            // A whole (tiny) PE32+ image: headers and one `.text` section, so
            // exporting can patch its resources (`crate::pe_resources`).
            b.resize(0x400, 0);
            let put16 = |b: &mut Vec<u8>, at: usize, v: u16| {
                b[at..at + 2].copy_from_slice(&v.to_le_bytes());
            };
            let put32 = |b: &mut Vec<u8>, at: usize, v: u32| {
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            };
            b[..2].copy_from_slice(b"MZ");
            put32(&mut b, 0x3c, 0x40);
            b[0x40..0x44].copy_from_slice(b"PE\0\0");
            put16(&mut b, 0x44, PE_MACHINES[0]);
            put16(&mut b, 0x46, 1); // one section
            put16(&mut b, 0x54, 240); // optional header size
            // Executable image, large-address aware.
            put16(&mut b, 0x56, 0x0022);
            let opt = 0x58;
            put16(&mut b, opt, 0x20b); // PE32+
            put32(&mut b, opt + 16, 0x1000); // entry point
            put32(&mut b, opt + 32, 0x1000); // section alignment
            put32(&mut b, opt + 36, 0x200); // file alignment
            put32(&mut b, opt + 56, 0x2000); // image size
            put32(&mut b, opt + 60, 0x200); // header size
            put16(&mut b, opt + 68, 2); // GUI subsystem
            put32(&mut b, opt + 108, 16); // data directories
            let section = opt + 240;
            b[section..section + 8].copy_from_slice(b".text\0\0\0");
            put32(&mut b, section + 8, 1);
            put32(&mut b, section + 12, 0x1000);
            put32(&mut b, section + 16, 0x200);
            put32(&mut b, section + 20, 0x200);
            put32(&mut b, section + 36, 0x6000_0020);
            b[0x200] = 0xc3; // ret
        }
    }
    b
}

impl ExportTarget {
    /// Every target, in the order the export dialog lists them.
    pub const ALL: [ExportTarget; 3] = [
        ExportTarget::Windows,
        ExportTarget::MacOs,
        ExportTarget::Linux,
    ];

    /// The system the editor runs on, if games can be exported for it.
    pub fn host() -> Option<ExportTarget> {
        if cfg!(target_os = "windows") {
            Some(ExportTarget::Windows)
        } else if cfg!(target_os = "macos") {
            Some(ExportTarget::MacOs)
        } else if cfg!(target_os = "linux") {
            Some(ExportTarget::Linux)
        } else {
            None
        }
    }

    /// Short name used on the command line and over RPC.
    pub fn name(self) -> &'static str {
        match self {
            ExportTarget::Linux => "linux",
            ExportTarget::Windows => "windows",
            ExportTarget::MacOs => "macos",
        }
    }

    /// Name shown in the export dialog.
    pub fn label(self) -> &'static str {
        match self {
            ExportTarget::Linux => "Linux",
            ExportTarget::Windows => "Windows",
            ExportTarget::MacOs => "macOS",
        }
    }

    /// Parses [`ExportTarget::name`] (case-insensitive; `mac`, `osx` and
    /// `win` are accepted too).
    pub fn from_name(name: &str) -> Option<ExportTarget> {
        match name.trim().to_ascii_lowercase().as_str() {
            "linux" => Some(ExportTarget::Linux),
            "windows" | "win" => Some(ExportTarget::Windows),
            "macos" | "mac" | "osx" => Some(ExportTarget::MacOs),
            _ => None,
        }
    }

    /// Every target name, for messages.
    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|t| t.name()).collect()
    }

    /// Executable file suffix.
    pub fn exe_suffix(self) -> &'static str {
        match self {
            ExportTarget::Windows => ".exe",
            _ => "",
        }
    }

    /// The executable format the target runs.
    pub fn binary_format(self) -> BinaryFormat {
        match self {
            ExportTarget::Linux => BinaryFormat::Elf,
            ExportTarget::Windows => BinaryFormat::Pe,
            ExportTarget::MacOs => BinaryFormat::MachO,
        }
    }

    /// Rust target triples whose players run on this target; the first is
    /// the one [`guidance`] builds.
    pub fn triples(self) -> &'static [&'static str] {
        match self {
            ExportTarget::Linux => &["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"],
            ExportTarget::Windows => &["x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"],
            ExportTarget::MacOs => &["aarch64-apple-darwin", "x86_64-apple-darwin"],
        }
    }

    /// File name of the player executable for this target.
    pub fn player_file_name(self) -> String {
        format!("ember-player{}", self.exe_suffix())
    }
}

impl std::fmt::Display for ExportTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Cargo built into this folder: it keeps a `.cargo-lock` file in every
/// profile folder it writes (`<target dir>/<profile>/` and
/// `<target dir>/<triple>/<profile>/`), in every layout cargo has used.
pub fn is_cargo_build_dir(dir: &Path) -> bool {
    dir.join(".cargo-lock").is_file()
}

/// The folder is a cargo profile folder (`<target dir>/debug` or
/// `<target dir>/release`, or any folder cargo built into; with
/// `CARGO_TARGET_DIR` the target dir can be anywhere and called anything).
fn is_cargo_profile_dir(dir: &Path) -> bool {
    dir.file_name()
        .is_some_and(|n| n == "debug" || RELEASE_PROFILES.iter().any(|p| n == *p))
        || is_cargo_build_dir(dir)
}

/// The folder next to the editor where packaged editors keep the player for
/// `target`: `<editor folder>/players/<target>/`.
pub fn shipped_player_dir(target: ExportTarget, exe_dir: &Path) -> PathBuf {
    exe_dir.join("players").join(target.name())
}

/// Cargo profiles whose output ships, best first: `dist` (no debug info, LTO;
/// what `tools/build_dist.py` builds) and `release`.
pub const RELEASE_PROFILES: [&str; 2] = ["dist", "release"];

/// Places a player for `target` may be, best first, given the folder of
/// the running editor:
///
/// 1. the `players/<target>/` folder shipped with packaged editors;
/// 2. when the editor runs from a cargo profile folder, the release
///    folders ([`RELEASE_PROFILES`]) in cargo's target folder (the parent,
///    whatever its name): `<profile>` and `<triple>/<profile>`;
/// 3. next to the editor (the host's own player);
/// 4. cargo's debug folders: `debug` and `<triple>/debug`.
///
/// Release players come before the debug player next to a development
/// editor, so a debug player only ships when nothing better exists (and
/// then with a warning, see [`TargetStatus::warnings`]).
pub fn player_candidates(target: ExportTarget, exe_dir: &Path) -> Vec<PathBuf> {
    let file = target.player_file_name();
    let host = Some(target) == ExportTarget::host();
    let mut out = vec![shipped_player_dir(target, exe_dir).join(&file)];
    // `<target dir>/debug` → `<target dir>`. Cross builds land in
    // `<target dir>/<triple>/<profile>`.
    let target_dir = exe_dir.parent().filter(|_| is_cargo_profile_dir(exe_dir));
    let in_profile = |profile: &str| {
        let mut paths = Vec::new();
        if let Some(target_dir) = target_dir {
            if host {
                paths.push(target_dir.join(profile).join(&file));
            }
            for triple in target.triples() {
                paths.push(target_dir.join(triple).join(profile).join(&file));
            }
        }
        paths
    };
    for profile in RELEASE_PROFILES {
        out.extend(in_profile(profile));
    }
    if host {
        out.push(exe_dir.join(&file));
    }
    out.extend(in_profile("debug"));
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.clone()));
    out
}

/// Finds a player for `target`: `configured` if given (it must exist),
/// otherwise the first existing [`player_candidates`] entry next to the
/// running executable.
pub fn find_player(target: ExportTarget, configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured {
        return p.is_file().then(|| p.to_path_buf());
    }
    find_player_near(target, &editor_dir()?)
}

/// The player for an editor in `exe_dir`: among the existing
/// [`player_candidates`], the first built from the running editor's own
/// engine sources (see [`crate::build_info`]), otherwise the first one.
pub fn find_player_near(target: ExportTarget, exe_dir: &Path) -> Option<PathBuf> {
    find_player_matching(target, exe_dir, &this_build())
}

/// [`find_player_near`] for an editor built as `editor` says. A fresh
/// player next to a development editor beats a stale one left in
/// `target/release`; with a single candidate no file is scanned.
pub fn find_player_matching(
    target: ExportTarget,
    exe_dir: &Path,
    editor: &BuildInfo,
) -> Option<PathBuf> {
    let existing: Vec<PathBuf> = player_candidates(target, exe_dir)
        .into_iter()
        .filter(|p| p.is_file())
        .collect();
    if existing.len() > 1 && editor.source.is_some() {
        let matching = existing
            .iter()
            .find(|p| read_build_info(p).is_some_and(|b| same_sources(&b, editor)));
        if let Some(found) = matching {
            return Some(found.clone());
        }
    }
    existing.into_iter().next()
}

/// What is installed on this machine for building players.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toolchain {
    /// `cargo` is on the PATH or in cargo's own `bin` folder.
    pub cargo: bool,
    /// Installed Rust targets (`rustup target list --installed`), or `None`
    /// when rustup is not available.
    pub rust_targets: Option<Vec<String>>,
    /// The MinGW-w64 linker (`x86_64-w64-mingw32-gcc`) is on the PATH.
    pub mingw: bool,
}

/// Is an executable called `name` on the PATH?
pub fn on_path(name: &str) -> bool {
    find_tool_in(name, std::env::var_os("PATH").as_deref(), None).is_some()
}

/// Cargo's own `bin` folder (`$CARGO_HOME/bin`, by default `~/.cargo/bin`),
/// where rustup installs `cargo` and `rustup`. Editors started from a
/// desktop launcher often lack it on their PATH even though the user's
/// terminals have it.
pub fn cargo_bin_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(home).join("bin"));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".cargo").join("bin"))
}

/// Finds the executable `name` on the PATH, then in [`cargo_bin_dir`].
pub fn find_tool(name: &str) -> Option<PathBuf> {
    find_tool_in(
        name,
        std::env::var_os("PATH").as_deref(),
        cargo_bin_dir().as_deref(),
    )
}

/// [`find_tool`] with an explicit PATH value and fallback folder.
fn find_tool_in(name: &str, path: Option<&OsStr>, fallback: Option<&Path>) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    dirs.iter()
        .map(PathBuf::as_path)
        .chain(fallback)
        .flat_map(|dir| {
            [
                dir.join(name),
                dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)),
            ]
        })
        .find(|p| p.is_file())
}

/// The last [`Toolchain::detect`] result and when it was taken.
static LAST_TOOLCHAIN: Mutex<Option<(Instant, Toolchain)>> = Mutex::new(None);
/// How long [`Toolchain::cached`] trusts a probe.
const TOOLCHAIN_CACHE_TTL: Duration = Duration::from_secs(30);

fn last_toolchain() -> std::sync::MutexGuard<'static, Option<(Instant, Toolchain)>> {
    // The value is plain data; a panic while holding the lock cannot leave
    // it half-written.
    LAST_TOOLCHAIN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Toolchain {
    /// Probes the PATH, cargo's `bin` folder and rustup (runs `rustup
    /// target list --installed`, which can take seconds; see
    /// [`ToolchainProbe`] and [`Toolchain::cached`]). The result is
    /// remembered for [`Toolchain::cached`].
    pub fn detect() -> Toolchain {
        let rustup = find_tool("rustup").unwrap_or_else(|| PathBuf::from("rustup"));
        let rust_targets = std::process::Command::new(rustup)
            .args(["target", "list", "--installed"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            });
        let toolchain = Toolchain {
            cargo: find_tool("cargo").is_some(),
            rust_targets,
            mingw: on_path("x86_64-w64-mingw32-gcc"),
        };
        *last_toolchain() = Some((Instant::now(), toolchain.clone()));
        toolchain
    }

    /// The last probe if it is recent, otherwise a new [`Toolchain::detect`]
    /// (for callers that need an answer now, like the `export.targets` RPC
    /// and command-line errors).
    pub fn cached() -> Toolchain {
        if let Some((at, t)) = last_toolchain().as_ref()
            && at.elapsed() < TOOLCHAIN_CACHE_TTL
        {
            return t.clone();
        }
        Toolchain::detect()
    }

    /// The last probe's result, however old, without probing.
    pub fn last_known() -> Option<Toolchain> {
        last_toolchain().as_ref().map(|(_, t)| t.clone())
    }

    fn has_target(&self, triple: &str) -> bool {
        self.rust_targets
            .as_ref()
            .is_some_and(|t| t.iter().any(|x| x == triple))
    }
}

/// A [`Toolchain::detect`] running on a background thread, so opening the
/// export dialog never waits for `rustup`. Poll [`ToolchainProbe::result`]
/// each frame.
#[derive(Clone, Debug)]
pub struct ToolchainProbe {
    slot: Arc<OnceLock<Toolchain>>,
}

impl ToolchainProbe {
    /// Starts probing. If no thread can be spawned the probe runs here.
    pub fn start() -> ToolchainProbe {
        let slot = Arc::new(OnceLock::new());
        let worker = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("toolchain-probe".into())
            .spawn(move || {
                let _ = worker.set(Toolchain::detect());
            });
        if spawned.is_err() {
            let _ = slot.set(Toolchain::detect());
        }
        ToolchainProbe { slot }
    }

    /// A probe that has already finished with `toolchain` (tests).
    pub fn finished(toolchain: Toolchain) -> ToolchainProbe {
        let slot = Arc::new(OnceLock::new());
        let _ = slot.set(toolchain);
        ToolchainProbe { slot }
    }

    /// The result, once the probe has finished.
    pub fn result(&self) -> Option<&Toolchain> {
        self.slot.get()
    }
}

impl PartialEq for ToolchainProbe {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.slot, &other.slot)
    }
}

/// How to get a player for a target that has none yet.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlayerGuidance {
    /// One sentence saying what is missing.
    pub summary: String,
    /// What it means and what to do, in words for someone who downloaded the editor
    /// (no commands): the official download ships the players, so a missing one is
    /// usually an incomplete download or an editor built from source. The editor shows
    /// it above the steps, which are for developers.
    pub advice: String,
    /// Steps, in order; commands are in backticks.
    pub steps: Vec<String>,
    /// The `cargo` command that builds the player, when this machine can
    /// build it (after the steps).
    pub build_command: Option<String>,
    /// Everything needed to build the player here is installed.
    pub ready_to_build: bool,
}

fn mingw_install_hint(host: Option<ExportTarget>) -> &'static str {
    match host {
        Some(ExportTarget::MacOs) => "Install MinGW-w64: `brew install mingw-w64`.",
        _ => {
            "Install MinGW-w64: `sudo apt install gcc-mingw-w64-x86-64` (Debian, Ubuntu), `sudo dnf install mingw64-gcc` (Fedora) or `sudo pacman -S mingw-w64-gcc` (Arch)."
        }
    }
}

/// Steps to get a player for `target` on a machine running `host` with the
/// given toolchain. Engine sources are needed to build one (`cargo` runs in
/// the Ember repository); a prebuilt player always works.
pub fn guidance(
    target: ExportTarget,
    host: Option<ExportTarget>,
    toolchain: &Toolchain,
) -> PlayerGuidance {
    let file = target.player_file_name();
    let prebuilt = format!(
        "Or copy an `{file}` built on {} and choose it as the player.",
        target.label()
    );
    let install_rust = "Install Rust from https://rustup.rs.".to_string();
    if Some(target) == host {
        let mut steps = Vec::new();
        if !toolchain.cargo {
            steps.push(install_rust);
        }
        steps.push(
            "In the Ember source folder, build the player: `cargo build --profile dist -p ember-runtime --bin ember-player`.".into(),
        );
        steps.push(format!(
            "Export from the editor built next to it, or choose `dist/{file}` in cargo's target folder (`target/`, or `$CARGO_TARGET_DIR` if you set it) as the player."
        ));
        return PlayerGuidance {
            summary: format!("No {} player was found next to the editor.", target.label()),
            advice: format!(
                "Ember turns your project into a game with its player program ({file}). The official Ember download includes it in the `players` folder next to the editor: if you downloaded Ember, unpack the whole download again so that folder is there. If you built the editor from source code yourself, see the details."
            ),
            steps,
            build_command: Some(
                "cargo build --profile dist -p ember-runtime --bin ember-player".into(),
            ),
            ready_to_build: toolchain.cargo,
        };
    }
    match target {
        ExportTarget::Windows if matches!(host, Some(ExportTarget::Linux | ExportTarget::MacOs)) => {
            let triple = target.triples()[0];
            let mut steps = Vec::new();
            if !toolchain.cargo {
                steps.push(install_rust);
            }
            let has_target = toolchain.has_target(triple);
            if !has_target {
                steps.push(format!("Add the Windows target: `rustup target add {triple}`."));
            }
            if !toolchain.mingw {
                steps.push(mingw_install_hint(host).into());
            }
            let command = format!("cargo build --profile dist -p ember-runtime --bin ember-player --target {triple}");
            steps.push(format!(
                "In the Ember source folder, build the player: `{command}` (it lands in `{triple}/dist/{file}` inside cargo's target folder, `target/` or `$CARGO_TARGET_DIR` if you set it, where the export finds it)."
            ));
            steps.push(prebuilt);
            let ready = toolchain.cargo && has_target && toolchain.mingw;
            PlayerGuidance {
                advice: "To make a Windows version of your game, Ember needs its Windows player (ember-player.exe). The official Ember download includes it, so exporting for Windows works out of the box there. If you have that file (from an Ember download for Windows, for example), choose it as the Player above. If you built the editor from source code yourself, see the details.".into(),
                summary: if ready {
                    "No Windows player yet; this computer has everything to build one.".into()
                } else {
                    "No Windows player yet, and the Windows build tools are not installed.".into()
                },
                steps,
                build_command: Some(command),
                ready_to_build: ready,
            }
        }
        ExportTarget::MacOs => PlayerGuidance {
            summary: "macOS players can only be built on a Mac (Apple's SDK is required).".into(),
            advice: "To make a Mac version of your game, export it with Ember on a Mac (or ask someone with a Mac to). If you have a macOS ember-player, choose it as the Player above.".into(),
            steps: vec![
                format!("On a Mac with Rust installed, in the Ember source folder: `cargo build --profile dist -p ember-runtime --bin ember-player`. It lands in `target/dist/{file}`."),
                format!("For Intel Macs, add `--target x86_64-apple-darwin` on an Apple Silicon Mac and take `target/x86_64-apple-darwin/dist/{file}` instead."),
                "Copy the player to this computer and choose it as the player for macOS.".into(),
                "Apps exported away from a Mac are not code-signed, and macOS blocks unsigned downloads: sign the exported app on a Mac with `codesign --force --deep -s - <Game>.app`, or tell players how to open it anyway (see \"Save and share\" in docs/getting-started.md).".into(),
            ],
            build_command: None,
            ready_to_build: false,
        },
        _ => PlayerGuidance {
            summary: format!(
                "{} players are built on {}.",
                target.label(),
                target.label()
            ),
            advice: format!(
                "To make a {0} version of your game, Ember needs its {0} player ({file}). The official Ember download for {0} includes it: choose that file as the Player above, or export from Ember on a {0} computer.",
                target.label()
            ),
            steps: vec![
                format!(
                    "On a {} computer{} with Rust installed, in the Ember source folder: `cargo build --profile dist -p ember-runtime --bin ember-player`.",
                    target.label(),
                    if target == ExportTarget::Linux { " (or WSL on Windows)" } else { "" }
                ),
                format!("Copy `target/dist/{file}` here and choose it as the player."),
            ],
            build_command: None,
            ready_to_build: false,
        },
    }
}

/// A player built by cargo's `debug` profile: it sits directly in a
/// `debug` folder of cargo's layout (`<target dir>/debug/` or
/// `<target dir>/<triple>/debug/`), recognised by the lock file cargo
/// keeps there ([`is_cargo_build_dir`]). A user's own folder called
/// `debug` is not flagged. Only a hint for players without a build marker
/// (see [`crate::build_info`]).
pub fn is_cargo_debug_build(path: &Path) -> bool {
    path.parent()
        .is_some_and(|dir| dir.file_name().is_some_and(|n| n == "debug") && is_cargo_build_dir(dir))
}

/// What is known about a player file: its build marker, size and the
/// warnings about shipping it ([`crate::build_info::player_warnings`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlayerDetails {
    /// How the player was built, when it carries a marker.
    pub build: Option<BuildInfo>,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Plain-language warnings (debug build, debug info, other version).
    pub warnings: Vec<String>,
}

/// Inspects the player at `path` (cached; see
/// [`crate::build_info::read_build_info`]).
pub fn player_details(path: &Path) -> PlayerDetails {
    let build = read_build_info(path);
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let warnings = player_warnings(
        build.as_ref(),
        size_bytes,
        is_cargo_debug_build(path),
        older_than_editor(path),
        &this_build(),
    );
    PlayerDetails {
        build,
        size_bytes,
        warnings,
    }
}

/// The file at `path` was last modified before the running editor's
/// executable (false when either time is unknown).
fn older_than_editor(path: &Path) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let editor = std::env::current_exe().ok().and_then(|exe| modified(&exe));
    matches!((modified(path), editor), (Some(player), Some(editor)) if player < editor)
}

/// The step that tells where a packaged editor looks for players, for the
/// guidance shown when there is none (`exe_dir` is the editor's folder).
pub fn shipped_player_step(target: ExportTarget, exe_dir: &Path) -> String {
    format!(
        "Put an `{}` built for {} into `{}` and the editor finds it automatically (editors packaged with `tools/build_dist.py` come with players there).",
        target.player_file_name(),
        target.label(),
        shipped_player_dir(target, exe_dir).display()
    )
}

/// The running editor's folder.
fn editor_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// [`guidance`] for this editor: starts with where packaged editors keep
/// players ([`shipped_player_step`]), since that is the route that needs
/// no toolchain.
fn guidance_here(
    target: ExportTarget,
    host: Option<ExportTarget>,
    toolchain: &Toolchain,
) -> PlayerGuidance {
    let mut g = guidance(target, host, toolchain);
    if let Some(dir) = editor_dir() {
        g.steps.insert(0, shipped_player_step(target, &dir));
    }
    g
}

/// Readiness of one export target: the player that would ship, or why
/// there is none and how to get one.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct TargetStatus {
    /// The target.
    pub target: ExportTarget,
    /// Display name.
    pub label: &'static str,
    /// The editor runs on this system.
    pub host: bool,
    /// The player that would ship, if a usable one was found.
    pub player: Option<PathBuf>,
    /// Why the configured (or found) player cannot be used.
    pub problem: Option<String>,
    /// How to get a player, when there is no usable one.
    pub guidance: Option<PlayerGuidance>,
    /// What kind of build the usable player is, its size and warnings
    /// about shipping it (a debug build).
    pub details: Option<PlayerDetails>,
}

impl TargetStatus {
    /// A usable player was found.
    pub fn ready(&self) -> bool {
        self.player.is_some()
    }

    /// Warnings about the player that would ship (empty without one).
    pub fn warnings(&self) -> &[String] {
        self.details.as_ref().map_or(&[], |d| d.warnings.as_slice())
    }
}

/// What a file that [`detect_binary_format`] does not accept is called in
/// messages.
pub const NOT_A_PLAYER: &str = "not a 64-bit x86-64 or ARM64 program";

/// Checks a candidate player: it must exist and be built for `target`.
pub fn check_player(target: ExportTarget, path: &Path) -> Result<(), String> {
    if path.is_dir() {
        return Err(format!(
            "{} is a folder; choose the {} file inside it",
            path.display(),
            target.player_file_name()
        ));
    }
    if !path.is_file() {
        return Err(format!("{} does not exist", path.display()));
    }
    match binary_format_of(path) {
        Ok(Some(f)) if f == target.binary_format() => Ok(()),
        Ok(found) => Err(format!(
            "{} is {}, not a {} player",
            path.display(),
            found.map_or(NOT_A_PLAYER, BinaryFormat::describe),
            target.label()
        )),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The status of `target`: `configured` (a player the user chose) or the
/// first player [`find_player`] finds, checked with [`check_player`];
/// guidance for this machine (`host`, `toolchain`) when none is usable.
pub fn target_status(
    target: ExportTarget,
    configured: Option<&Path>,
    host: Option<ExportTarget>,
    toolchain: &Toolchain,
) -> TargetStatus {
    let candidate = match configured {
        Some(p) => Some(p.to_path_buf()),
        None => find_player(target, None),
    };
    let (player, problem) = match candidate {
        Some(p) => match check_player(target, &p) {
            Ok(()) => (Some(p), None),
            Err(e) => (None, Some(e)),
        },
        None => (None, None),
    };
    let guidance = player
        .is_none()
        .then(|| guidance_here(target, host, toolchain));
    let details = player.as_deref().map(player_details);
    TargetStatus {
        target,
        label: target.label(),
        host: Some(target) == host,
        player,
        problem,
        guidance,
        details,
    }
}

/// An error message for a missing player, with the steps for this machine
/// (probes the toolchain).
pub fn missing_player_help(target: ExportTarget) -> String {
    let g = guidance_here(target, ExportTarget::host(), &Toolchain::cached());
    let mut out = format!("{} {}", g.summary, g.advice.replace('`', ""));
    for step in &g.steps {
        out.push_str("\n  - ");
        out.push_str(step);
    }
    out
}

/// A macOS bundle identifier (`CFBundleIdentifier`) from the project's
/// `identifier`: only letters, digits, `.` and `-` are allowed, everything
/// else becomes `-`. Without a usable identifier it is
/// `org.ember.games.<executable>`.
pub fn bundle_identifier(identifier: &str, executable: &str) -> String {
    let clean = |s: &str| -> String {
        let mapped: String = s
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        mapped.trim_matches(|c| c == '.' || c == '-').to_string()
    };
    let id = clean(identifier);
    if !id.is_empty() {
        return id;
    }
    let exe = clean(executable);
    format!(
        "org.ember.games.{}",
        if exe.is_empty() { "game" } else { exe.as_str() }
    )
}

/// A macOS bundle version: up to three numeric dot-separated groups from
/// the start of `version` (`"0.1.0-beta"` → `"0.1.0"`), which is all
/// `CFBundleVersion` allows; `"1.0"` when there are none.
pub fn bundle_version(version: &str) -> String {
    let mut groups = Vec::new();
    for raw in version.trim().split('.').take(3) {
        let digits = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
        if digits == 0 {
            break;
        }
        groups.push(&raw[..digits]);
        if digits != raw.len() {
            break;
        }
    }
    if groups.is_empty() {
        "1.0".to_string()
    } else {
        groups.join(".")
    }
}

/// The `Info.plist` of a macOS app bundle. `identifier` is the project's
/// (see [`bundle_identifier`]), `version` is reduced with
/// [`bundle_version`], and control characters are dropped from the names.
pub fn info_plist(display_name: &str, executable: &str, version: &str, identifier: &str) -> String {
    branded_info_plist(display_name, executable, version, identifier, "", None)
}

/// [`info_plist`] with the app's copyright line (Finder's Get Info;
/// omitted when empty) and icon file in `Contents/Resources` (`None`: the
/// generic app icon).
pub fn branded_info_plist(
    display_name: &str,
    executable: &str,
    version: &str,
    identifier: &str,
    copyright: &str,
    icon_file: Option<&str>,
) -> String {
    let esc = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let name = match esc(display_name) {
        n if n.is_empty() => esc(executable),
        n => n,
    };
    let version = bundle_version(version);
    let bundle_id = bundle_identifier(identifier, executable);
    let mut extra = String::new();
    if let Some(icon) = icon_file {
        extra.push_str(&format!(
            "    <key>CFBundleIconFile</key>\n    <string>{}</string>\n",
            esc(icon)
        ));
    }
    let copyright = esc(copyright);
    if !copyright.is_empty() {
        extra.push_str(&format!(
            "    <key>NSHumanReadableCopyright</key>\n    <string>{copyright}</string>\n"
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>{name}</string>
    <key>CFBundleDisplayName</key>
    <string>{name}</string>
    <key>CFBundleExecutable</key>
    <string>{exe}</string>
    <key>CFBundleIdentifier</key>
    <string>{bundle_id}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
{extra}</dict>
</plist>
"#,
        exe = esc(executable),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal headers of each format, as the tests' fake players.
    pub(crate) fn fake_binary(format: BinaryFormat) -> Vec<u8> {
        sample_header(format)
    }

    #[test]
    fn names_round_trip() {
        for t in ExportTarget::ALL {
            assert_eq!(ExportTarget::from_name(t.name()), Some(t));
            assert_eq!(ExportTarget::from_name(&t.name().to_uppercase()), Some(t));
            assert_eq!(
                serde_json::to_value(t).unwrap(),
                serde_json::json!(t.name())
            );
        }
        assert_eq!(ExportTarget::from_name("osx"), Some(ExportTarget::MacOs));
        assert_eq!(ExportTarget::from_name("win"), Some(ExportTarget::Windows));
        assert_eq!(ExportTarget::from_name("amiga"), None);
        assert_eq!(ExportTarget::Windows.player_file_name(), "ember-player.exe");
        assert_eq!(ExportTarget::MacOs.player_file_name(), "ember-player");
        assert!(ExportTarget::host().is_some(), "CI runs on a supported OS");
    }

    #[test]
    fn recognises_executable_formats() {
        for f in [BinaryFormat::Elf, BinaryFormat::Pe, BinaryFormat::MachO] {
            assert_eq!(detect_binary_format(&fake_binary(f)), Some(f));
        }
        assert_eq!(detect_binary_format(b"#!/bin/sh\n"), None);
        assert_eq!(detect_binary_format(b""), None);
        // A DOS stub without a PE header, or pointing past the end.
        let mut dos = fake_binary(BinaryFormat::Pe);
        dos[0x40..0x44].copy_from_slice(b"XX\0\0");
        assert_eq!(detect_binary_format(&dos), None);
        let mut far = fake_binary(BinaryFormat::Pe);
        far[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(detect_binary_format(&far), None);
        assert_eq!(detect_binary_format(b"MZ"), None);

        // The test binary itself is a native executable of the host.
        let me = std::env::current_exe().unwrap();
        let host = ExportTarget::host().unwrap();
        assert_eq!(binary_format_of(&me).unwrap(), Some(host.binary_format()));
    }

    #[test]
    fn wrong_cpus_and_file_types_are_not_players() {
        let patched = |format, at: usize, bytes: &[u8]| {
            let mut b = fake_binary(format);
            b[at..at + bytes.len()].copy_from_slice(bytes);
            detect_binary_format(&b)
        };
        use BinaryFormat::{Elf, MachO, Pe};
        // ELF: 32-bit, big endian, relocatable object, 32-bit ARM, AArch64.
        assert_eq!(patched(Elf, 4, &[1]), None);
        assert_eq!(patched(Elf, 5, &[2]), None);
        assert_eq!(patched(Elf, 16, &1u16.to_le_bytes()), None);
        assert_eq!(patched(Elf, 16, &2u16.to_le_bytes()), Some(Elf));
        assert_eq!(patched(Elf, 18, &40u16.to_le_bytes()), None);
        assert_eq!(patched(Elf, 18, &183u16.to_le_bytes()), Some(Elf));
        // PE: i386, ARM64, a DLL, an image not marked executable.
        assert_eq!(patched(Pe, 0x44, &0x014cu16.to_le_bytes()), None);
        assert_eq!(patched(Pe, 0x44, &0xaa64u16.to_le_bytes()), Some(Pe));
        assert_eq!(patched(Pe, 0x56, &0x2022u16.to_le_bytes()), None);
        assert_eq!(patched(Pe, 0x56, &0u16.to_le_bytes()), None);
        // Mach-O: a dylib, PowerPC, ARM64, 32-bit.
        assert_eq!(patched(MachO, 12, &6u32.to_le_bytes()), None);
        assert_eq!(patched(MachO, 4, &18u32.to_le_bytes()), None);
        assert_eq!(
            patched(MachO, 4, &0x0100_000cu32.to_le_bytes()),
            Some(MachO)
        );
        assert_eq!(patched(MachO, 0, &[0xce, 0xfa, 0xed, 0xfe]), None);

        // Universal binaries: count and CPU are big endian.
        let fat = |magic: u8, cpus: &[u32], entry: usize| {
            let mut b = vec![0xca, 0xfe, 0xba, magic];
            b.extend((cpus.len() as u32).to_be_bytes());
            for cpu in cpus {
                let mut rec = vec![0u8; entry];
                rec[..4].copy_from_slice(&cpu.to_be_bytes());
                b.extend(rec);
            }
            detect_binary_format(&b)
        };
        assert_eq!(fat(0xbe, &[0x0100_0007, 0x0100_000c], 20), Some(MachO));
        assert_eq!(fat(0xbf, &[0x0100_000c], 32), Some(MachO));
        assert_eq!(fat(0xbe, &[18], 20), None, "PowerPC only");
        assert_eq!(fat(0xbe, &[], 20), None);
        // A Java class file (version 55.0) shares the magic.
        let class = [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 55, 0, 0, 0, 0];
        assert_eq!(detect_binary_format(&class), None);
        assert_eq!(detect_binary_format(&[0xca, 0xfe, 0xba, 0xbe]), None);
    }

    #[test]
    fn pe_headers_far_into_the_file_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, offset: usize| {
            let mut b = vec![0u8; offset + 64];
            b[..2].copy_from_slice(b"MZ");
            b[0x3c..0x40].copy_from_slice(&(offset as u32).to_le_bytes());
            let h = &fake_binary(BinaryFormat::Pe)[0x40..0x58];
            b[offset..offset + h.len()].copy_from_slice(h);
            let p = dir.path().join(name);
            std::fs::write(&p, b).unwrap();
            p
        };
        let far = write("far.exe", 10_000);
        assert_eq!(binary_format_of(&far).unwrap(), Some(BinaryFormat::Pe));
        let too_far = write("too-far.exe", MAX_PE_HEADER_OFFSET + 8);
        assert_eq!(binary_format_of(&too_far).unwrap(), None);
        // Pointing past the end of the file.
        let mut short = fake_binary(BinaryFormat::Pe);
        short[0x3c..0x40].copy_from_slice(&9000u32.to_le_bytes());
        let p = dir.path().join("short.exe");
        std::fs::write(&p, short).unwrap();
        assert_eq!(binary_format_of(&p).unwrap(), None);
    }

    #[test]
    fn tools_are_found_in_cargos_bin_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path_dir = dir.path().join("path");
        let cargo_bin = dir.path().join("cargo-bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&cargo_bin).unwrap();
        let exe = format!("cargo{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(cargo_bin.join(&exe), b"").unwrap();
        let path = std::env::join_paths([&path_dir]).unwrap();
        assert_eq!(find_tool_in("cargo", Some(&path), None), None);
        assert_eq!(
            find_tool_in("cargo", Some(&path), Some(&cargo_bin)),
            Some(cargo_bin.join(&exe))
        );
        assert_eq!(
            find_tool_in("cargo", None, Some(&cargo_bin)),
            Some(cargo_bin.join(&exe))
        );
        // The PATH wins.
        std::fs::write(path_dir.join(&exe), b"").unwrap();
        assert_eq!(
            find_tool_in("cargo", Some(&path), Some(&cargo_bin)),
            Some(path_dir.join(&exe))
        );
    }

    #[test]
    fn toolchain_probes_finish_and_are_cached() {
        let probe = ToolchainProbe::finished(Toolchain::default());
        assert_eq!(probe.result(), Some(&Toolchain::default()));
        assert_eq!(probe, probe.clone());
        assert_ne!(probe, ToolchainProbe::finished(Toolchain::default()));
        // A real probe finishes on its thread and fills the cache.
        let real = ToolchainProbe::start();
        let deadline = Instant::now() + Duration::from_secs(120);
        while real.result().is_none() {
            assert!(Instant::now() < deadline, "probe finishes");
            std::thread::yield_now();
        }
        assert!(Toolchain::last_known().is_some());
        assert_eq!(Toolchain::cached(), Toolchain::last_known().unwrap());
    }

    #[test]
    fn player_candidates_cover_cargo_and_shipped_layouts() {
        let root = Path::new("/work/ember/target/debug");
        let c = player_candidates(ExportTarget::Windows, root);
        let s: Vec<String> = c
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(
            s.contains(&"/work/ember/target/debug/players/windows/ember-player.exe".to_string())
        );
        assert!(s.contains(
            &"/work/ember/target/x86_64-pc-windows-gnu/release/ember-player.exe".to_string()
        ));
        assert!(s.contains(
            &"/work/ember/target/x86_64-pc-windows-msvc/debug/ember-player.exe".to_string()
        ));
        let pos = |needle: &str| s.iter().position(|p| p.contains(needle)).unwrap();
        assert_eq!(pos("players/windows"), 0, "shipped players come first");
        assert!(pos("gnu/dist") < pos("gnu/release"), "dist before release");
        assert!(
            pos("gnu/release") < pos("gnu/debug"),
            "release before debug"
        );
        // Outside a cargo folder only the shipped layouts are searched (for
        // another system than this one; see below for the host's own).
        let other = if ExportTarget::host() == Some(ExportTarget::MacOs) {
            ExportTarget::Linux
        } else {
            ExportTarget::MacOs
        };
        let c = player_candidates(other, Path::new("/opt/ember"));
        assert!(c.iter().all(|p| {
            let p = p.to_string_lossy();
            other.triples().iter().all(|t| !p.contains(t))
        }));
        assert_eq!(
            c,
            vec![shipped_player_dir(other, Path::new("/opt/ember")).join(other.player_file_name())]
        );
        // The host's own player: shipped, then cargo's release builds,
        // then the (debug) one next to a development editor, then debug.
        let host = ExportTarget::host().unwrap();
        let file = host.player_file_name();
        let c = player_candidates(host, root);
        assert_eq!(c[0], shipped_player_dir(host, root).join(&file));
        assert_eq!(c[1], Path::new("/work/ember/target/dist").join(&file));
        let next_to_editor = c.iter().position(|p| *p == root.join(&file)).unwrap();
        let release = c
            .iter()
            .position(|p| *p == Path::new("/work/ember/target/release").join(&file))
            .unwrap();
        assert!(release < next_to_editor);
        let unique: std::collections::HashSet<_> = c.iter().collect();
        assert_eq!(unique.len(), c.len(), "no duplicates");
        // A packaged editor: shipped folder first, then its own folder.
        let c = player_candidates(host, Path::new("/opt/ember"));
        assert_eq!(
            c,
            vec![
                shipped_player_dir(host, Path::new("/opt/ember")).join(&file),
                Path::new("/opt/ember").join(&file)
            ]
        );
        // A custom CARGO_TARGET_DIR with any name.
        let c = player_candidates(ExportTarget::Windows, Path::new("/cache/build/release"));
        assert!(c.contains(&PathBuf::from(
            "/cache/build/x86_64-pc-windows-gnu/release/ember-player.exe"
        )));
        // A profile folder recognised by cargo's lock file, whatever its name.
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("out").join("dist");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let c = player_candidates(ExportTarget::Windows, &profile);
        assert!(
            c.contains(
                &dir.path()
                    .join("out")
                    .join("x86_64-pc-windows-gnu")
                    .join("debug")
                    .join("ember-player.exe")
            )
        );
    }

    #[test]
    fn packaged_editors_find_their_players_folder() {
        // The layout tools/build_dist.py produces.
        let dir = tempfile::tempdir().unwrap();
        let editor = dir.path().join("ember-0.1.0-linux");
        for (target, format) in [
            (ExportTarget::Linux, BinaryFormat::Elf),
            (ExportTarget::Windows, BinaryFormat::Pe),
        ] {
            let folder = shipped_player_dir(target, &editor);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(target.player_file_name()), fake_binary(format)).unwrap();
        }
        let win = find_player_near(ExportTarget::Windows, &editor).unwrap();
        assert_eq!(win, editor.join("players/windows/ember-player.exe"));
        assert!(check_player(ExportTarget::Windows, &win).is_ok());
        let linux = find_player_near(ExportTarget::Linux, &editor).unwrap();
        assert_eq!(linux, editor.join("players/linux/ember-player"));
        assert_eq!(find_player_near(ExportTarget::MacOs, &editor), None);
        // A shipped player wins over one next to the editor.
        if let Some(host) = ExportTarget::host() {
            let beside = editor.join(host.player_file_name());
            std::fs::write(&beside, fake_binary(host.binary_format())).unwrap();
            let shipped = shipped_player_dir(host, &editor).join(host.player_file_name());
            let expected = if shipped.is_file() { shipped } else { beside };
            assert_eq!(find_player_near(host, &editor), Some(expected));
        }
        // The missing-player guidance names the exact folder.
        let step = shipped_player_step(ExportTarget::MacOs, &editor);
        assert!(step.contains("players"), "{step}");
        assert!(step.contains("macos"), "{step}");
        assert!(step.contains("automatically"), "{step}");
    }

    #[test]
    fn player_details_flag_debug_players() {
        let dir = tempfile::tempdir().unwrap();
        // A fake player without a marker in cargo's debug folder.
        let debug = dir.path().join("target/debug");
        std::fs::create_dir_all(&debug).unwrap();
        std::fs::write(debug.join(".cargo-lock"), b"").unwrap();
        let exe = debug.join("ember-player.exe");
        std::fs::write(&exe, fake_binary(BinaryFormat::Pe)).unwrap();
        assert!(is_cargo_debug_build(&exe));
        let d = player_details(&exe);
        assert_eq!(d.build, None);
        assert_eq!(d.size_bytes, fake_binary(BinaryFormat::Pe).len() as u64);
        assert_eq!(d.warnings.len(), 1);
        assert!(d.warnings[0].contains("debug"), "{:?}", d.warnings);
        let status = target_status(
            ExportTarget::Windows,
            Some(&exe),
            Some(ExportTarget::Linux),
            &Toolchain::default(),
        );
        assert_eq!(status.warnings(), d.warnings.as_slice());
        // The same file elsewhere, with this build's own marker: judged by
        // the marker.
        let shipped = dir.path().join("players/windows");
        std::fs::create_dir_all(&shipped).unwrap();
        let mut bytes = fake_binary(BinaryFormat::Pe);
        bytes.extend(this_build_marker());
        let exe = shipped.join("ember-player.exe");
        std::fs::write(&exe, bytes).unwrap();
        assert!(!is_cargo_debug_build(&exe));
        let d = player_details(&exe);
        assert_eq!(d.build.as_ref(), Some(&this_build()));
        assert_eq!(
            d.warnings.is_empty(),
            !cfg!(debug_assertions),
            "{:?}",
            d.warnings
        );
        // No player, no details.
        let none = target_status(
            ExportTarget::MacOs,
            Some(&dir.path().join("nope")),
            Some(ExportTarget::Linux),
            &Toolchain::default(),
        );
        assert!(none.details.is_none() && none.warnings().is_empty());
        assert!(
            none.guidance.unwrap().steps[0].contains("players"),
            "the first step names the shipped folder"
        );
    }

    #[test]
    fn players_built_from_the_editors_sources_win() {
        let dir = tempfile::tempdir().unwrap();
        let target_dir = dir.path().join("target");
        let debug = target_dir.join("debug");
        let release = target_dir.join("release");
        for d in [&debug, &release] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(".cargo-lock"), b"").unwrap();
        }
        let Some(host) = ExportTarget::host() else {
            return;
        };
        let file = host.player_file_name();
        let editor = this_build();
        let with_source = |source: &str| {
            let mut bytes = fake_binary(host.binary_format());
            bytes.extend(
                format!(
                    "{}version={};profile=x;target=x;opt=3;debuginfo=false;assertions=false;source={source}}}",
                    crate::build_info::MARKER_PREFIX,
                    editor.version
                )
                .as_bytes(),
            );
            bytes
        };
        let mine = editor.source.clone().unwrap();
        // A stale release player and a fresh one next to the editor.
        std::fs::write(release.join(&file), with_source("0000000000000000")).unwrap();
        std::fs::write(debug.join(&file), with_source(&mine)).unwrap();
        assert_eq!(
            find_player_matching(host, &debug, &editor),
            Some(debug.join(&file))
        );
        let stale = player_details(&release.join(&file));
        assert!(
            stale.warnings.iter().any(|w| w.contains("engine sources")),
            "{:?}",
            stale.warnings
        );
        // Both fresh: the usual order (release first).
        std::fs::write(release.join(&file), with_source(&mine)).unwrap();
        assert_eq!(
            find_player_matching(host, &debug, &editor),
            Some(release.join(&file))
        );
        // Neither matches: the usual order too.
        std::fs::write(release.join(&file), with_source("1")).unwrap();
        std::fs::write(debug.join(&file), with_source("2")).unwrap();
        assert_eq!(
            find_player_matching(host, &debug, &editor),
            Some(release.join(&file))
        );
    }

    /// This build's marker, as embedded in its binaries.
    fn this_build_marker() -> Vec<u8> {
        concat!("EMBER-BUILD-INFO{", env!("EMBER_BUILD_INFO"), "}")
            .as_bytes()
            .to_vec()
    }

    #[test]
    fn find_player_honours_the_configured_path() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("my-player.exe");
        std::fs::write(&p, fake_binary(BinaryFormat::Pe)).unwrap();
        assert_eq!(
            find_player(ExportTarget::Windows, Some(&p)),
            Some(p.clone())
        );
        assert_eq!(
            find_player(ExportTarget::Windows, Some(&dir.path().join("missing"))),
            None,
            "a configured path that does not exist is not replaced by a guess"
        );
        assert_eq!(
            find_player(ExportTarget::Windows, Some(dir.path())),
            None,
            "a folder"
        );
    }

    #[test]
    fn guidance_names_exactly_what_is_missing() {
        let linux = Some(ExportTarget::Linux);
        let nothing = Toolchain::default();
        let g = guidance(ExportTarget::Windows, linux, &nothing);
        assert!(!g.ready_to_build);
        let all = g.steps.join("\n");
        assert!(all.contains("rustup.rs"), "{all}");
        assert!(
            all.contains("rustup target add x86_64-pc-windows-gnu"),
            "{all}"
        );
        assert!(all.contains("gcc-mingw-w64-x86-64"), "{all}");
        assert!(all.contains("choose it as the player"), "{all}");
        assert_eq!(
            g.build_command.as_deref(),
            Some(
                "cargo build --profile dist -p ember-runtime --bin ember-player --target x86_64-pc-windows-gnu"
            )
        );

        let ready = Toolchain {
            cargo: true,
            rust_targets: Some(vec![
                "x86_64-unknown-linux-gnu".into(),
                "x86_64-pc-windows-gnu".into(),
            ]),
            mingw: true,
        };
        let g = guidance(ExportTarget::Windows, linux, &ready);
        assert!(g.ready_to_build);
        let all = g.steps.join("\n");
        assert!(
            !all.contains("rustup target add") && !all.contains("apt install"),
            "{all}"
        );

        let mac_host = guidance(ExportTarget::Windows, Some(ExportTarget::MacOs), &nothing);
        assert!(mac_host.steps.join("\n").contains("brew install mingw-w64"));

        let mac = guidance(ExportTarget::MacOs, linux, &ready);
        assert!(!mac.ready_to_build && mac.build_command.is_none());
        assert!(mac.summary.contains("Mac"));
        let all = mac.steps.join("\n");
        assert!(
            all.contains("target/x86_64-apple-darwin/dist/ember-player"),
            "{all}"
        );
        assert!(all.contains("codesign --force --deep -s -"), "{all}");

        let native = guidance(ExportTarget::Linux, linux, &ready);
        assert!(native.ready_to_build);
        assert_eq!(
            native.build_command.as_deref(),
            Some("cargo build --profile dist -p ember-runtime --bin ember-player")
        );
        let from_windows = guidance(ExportTarget::Linux, Some(ExportTarget::Windows), &ready);
        assert!(from_windows.steps[0].contains("WSL"));

        // Every case explains itself in plain words first: no commands, and a missing
        // Windows player is "included in the official download", not a cargo recipe.
        for g in [&g, &mac_host, &mac, &native, &from_windows] {
            assert!(
                !g.advice.is_empty() && !g.advice.contains("cargo") && !g.advice.contains("rustup"),
                "{}",
                g.advice
            );
        }
        assert!(
            g.advice.contains("official Ember download includes it"),
            "{}",
            g.advice
        );
    }

    #[test]
    fn target_status_reports_players_and_problems() {
        let dir = tempfile::tempdir().unwrap();
        let toolchain = Toolchain::default();
        let linux = Some(ExportTarget::Linux);
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, fake_binary(BinaryFormat::Pe)).unwrap();
        let ok = target_status(ExportTarget::Windows, Some(&exe), linux, &toolchain);
        assert!(ok.ready() && ok.problem.is_none() && ok.guidance.is_none());
        assert_eq!(ok.player.as_deref(), Some(exe.as_path()));
        assert!(!ok.host);

        let wrong = target_status(ExportTarget::MacOs, Some(&exe), linux, &toolchain);
        assert!(!wrong.ready());
        assert!(wrong.problem.as_deref().unwrap().contains("Windows (PE)"));
        assert!(wrong.guidance.is_some());

        let missing = dir.path().join("nope");
        let gone = target_status(ExportTarget::Windows, Some(&missing), linux, &toolchain);
        assert!(gone.problem.as_deref().unwrap().contains("does not exist"));
        let folder = target_status(ExportTarget::Windows, Some(dir.path()), linux, &toolchain);
        let problem = folder.problem.unwrap();
        assert!(
            problem.contains("is a folder") && problem.contains("ember-player.exe"),
            "{problem}"
        );
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "hello").unwrap();
        let err = check_player(ExportTarget::Linux, &text).unwrap_err();
        assert!(err.contains(NOT_A_PLAYER), "{err}");
        assert!(check_player(ExportTarget::Windows, &exe).is_ok());
        let json = serde_json::to_value(&ok).unwrap();
        assert_eq!(json["target"], "windows");
        assert_eq!(json["label"], "Windows");
        // "macOS players can only be built on a Mac", or on a Mac "No macOS
        // player was found".
        assert!(missing_player_help(ExportTarget::MacOs).contains("macOS"));
    }

    #[test]
    fn info_plist_names_the_icon_and_copyright() {
        let p = branded_info_plist("G", "g", "1", "", "© 2026 <Us>", Some("g.icns"));
        assert!(p.contains("<key>CFBundleIconFile</key>\n    <string>g.icns</string>"));
        assert!(p.contains(
            "<key>NSHumanReadableCopyright</key>\n    <string>© 2026 &lt;Us&gt;</string>"
        ));
        assert!(p.ends_with("</dict>\n</plist>\n"));
        let plain = info_plist("G", "g", "1", "");
        assert!(!plain.contains("CFBundleIconFile") && !plain.contains("Copyright"));
    }

    #[test]
    fn info_plist_is_escaped() {
        let p = info_plist("Tom & Jerry <3\u{7}", "tom-jerry-3", "", "");
        assert!(p.contains("<string>Tom &amp; Jerry &lt;3</string>"));
        assert!(!p.contains('\u{7}'), "control characters dropped");
        assert!(p.contains("<key>CFBundleExecutable</key>\n    <string>tom-jerry-3</string>"));
        assert!(p.contains("<string>1.0</string>"), "empty versions default");
        assert!(p.contains("<string>org.ember.games.tom-jerry-3</string>"));
        assert!(p.starts_with("<?xml"));
        let named = info_plist("\u{1}\n", "game", "0.1.0-beta", "com.Studio.My Game!");
        assert!(named.contains("<key>CFBundleName</key>\n    <string>game</string>"));
        assert!(
            named.contains("<string>com.Studio.My-Game</string>"),
            "{named}"
        );
        assert!(named.contains("<key>CFBundleVersion</key>\n    <string>0.1.0</string>"));
    }

    #[test]
    fn bundle_identifiers_and_versions_are_valid() {
        assert_eq!(bundle_identifier("com.studio.game", "x"), "com.studio.game");
        assert_eq!(bundle_identifier(" com.ac_me.gäme ", "x"), "com.ac-me.g-me");
        assert_eq!(
            bundle_identifier("..", "space-game"),
            "org.ember.games.space-game"
        );
        assert_eq!(bundle_identifier("", ""), "org.ember.games.game");
        assert_eq!(bundle_version("1.2.3"), "1.2.3");
        assert_eq!(bundle_version("0.1.0-beta"), "0.1.0");
        assert_eq!(bundle_version("2.0rc1"), "2.0");
        assert_eq!(bundle_version("1.2.3.4"), "1.2.3");
        assert_eq!(bundle_version("1..2"), "1");
        assert_eq!(bundle_version("v1.0"), "1.0");
        assert_eq!(bundle_version("beta"), "1.0");
        assert_eq!(bundle_version(""), "1.0");
    }
}
