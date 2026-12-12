//! What kind of build a player executable is, read from the file itself.
//!
//! Testers shipped 240 MB games because the player they exported with was a
//! debug build (unoptimised, full of debug info); nothing told them. The
//! editor cannot ask a player what it is by running it — a Windows player
//! does not run on Linux — and folder names (`target/debug`) say nothing
//! once a player has been copied elsewhere. So every binary that links this
//! crate carries a small text marker, written by `build.rs`:
//!
//! ```text
//! EMBER-BUILD-INFO{version=0.1.0;profile=dist;target=x86_64-pc-windows-gnu;opt=3;debuginfo=false;assertions=false;source=3f2a9c0d81e4b7a6}
//! ```
//!
//! `source` is a hash of the engine sources the binary was built from (see
//! `build.rs`): an editor and a player built from the same checkout share
//! it whatever their profile, so the editor prefers a player built from its
//! own sources and warns about a stale one (a player left in
//! `target/release` while development moved on).
//!
//! [`read_build_info`] finds it in any player file (ELF, PE or Mach-O alike:
//! it is plain bytes in the read-only data) and [`player_warnings`] turns
//! what it says, plus the file size, into plain-language warnings for the
//! export dialog, the command line and RPC. Players built before the marker
//! existed, or by someone else, have none; then only the size and cargo's
//! folder layout are judged.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// The marker embedded in this binary (see the module docs). It starts
/// with [`MARKER_PREFIX`] (a test checks that).
static BUILD_INFO: &str = concat!("EMBER-BUILD-INFO{", env!("EMBER_BUILD_INFO"), "}");

/// The bytes a marker starts with. The scanner's own copy of this string
/// ends up in binaries too (as may other lookalikes); [`find_marker`] skips
/// every occurrence that is not followed by valid fields, so those are
/// harmless.
pub const MARKER_PREFIX: &str = "EMBER-BUILD-INFO{";

/// The longest marker [`read_build_info`] accepts (real ones are ~130 bytes).
pub const MAX_MARKER_LEN: usize = 512;
/// How much of a file [`read_build_info`] reads at most (debug players are
/// a few hundred MB; the marker sits in the data before the debug info).
pub const MAX_SCAN_BYTES: u64 = 2 << 30;
/// Players larger than this almost certainly carry debug info: release
/// players are a few tens of MB (see `docs/getting-started.md`).
pub const LARGE_PLAYER_BYTES: u64 = 120 << 20;
/// Bytes read per step while scanning.
const CHUNK: usize = 4 << 20;

/// How a binary was built, as recorded by its marker.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct BuildInfo {
    /// Engine version (`CARGO_PKG_VERSION`).
    pub version: String,
    /// Cargo profile: `dev`, `release`, `dist`, ... read from cargo's
    /// output folder, so profiles that share a folder report its name
    /// (`cargo bench` builds report `release`, `cargo test` ones `dev`).
    pub profile: String,
    /// Rust target triple.
    pub target: String,
    /// Optimisation level (`0`–`3`, `s`, `z`).
    pub opt_level: String,
    /// Compiled with debug info (it may still have been stripped).
    pub debuginfo: bool,
    /// Compiled with debug assertions: a debug build.
    pub debug_assertions: bool,
    /// Hash of the engine sources the binary was built from (`build.rs`);
    /// `None` in players built before the field existed.
    pub source: Option<String>,
    /// Built with Steam (the `steam` feature): Valve's `steam_api` library
    /// must ship next to it. False in players built before the field
    /// existed.
    pub steam: bool,
}

impl BuildInfo {
    /// Parses the inside of a marker (`version=…;profile=…;…`); `None` when
    /// a required field is missing or any field is malformed. `source` is
    /// optional (older players lack it); unknown fields are ignored so
    /// newer players stay readable.
    pub fn parse(text: &str) -> Option<BuildInfo> {
        let mut fields = HashMap::new();
        for pair in text.split(';') {
            let (k, v) = pair.split_once('=')?;
            let ok = v
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if !ok || fields.insert(k, v).is_some() {
                return None;
            }
        }
        let flag = |k: &str| match fields.get(k) {
            Some(&"true") => Some(true),
            Some(&"false") => Some(false),
            _ => None,
        };
        let text = |k: &str| fields.get(k).map(|v| v.to_string());
        Some(BuildInfo {
            version: text("version").filter(|v| !v.is_empty())?,
            profile: text("profile")?,
            target: text("target")?,
            opt_level: text("opt")?,
            debuginfo: flag("debuginfo")?,
            debug_assertions: flag("assertions")?,
            source: text("source").filter(|v| !v.is_empty()),
            steam: flag("steam").unwrap_or(false),
        })
    }

    /// A debug build: compiled with debug assertions (cargo's `dev`
    /// profile and anything like it).
    pub fn is_debug(&self) -> bool {
        self.debug_assertions
    }

    /// One line for people: "release build (dist profile), Ember 0.1.0"
    /// (", with Steam" for Steam players).
    pub fn describe(&self) -> String {
        let kind = if self.is_debug() { "debug" } else { "release" };
        let steam = if self.steam { ", with Steam" } else { "" };
        format!(
            "{kind} build ({} profile), Ember {}{steam}",
            self.profile, self.version
        )
    }
}

/// How the running binary was built.
pub fn this_build() -> BuildInfo {
    // `black_box` keeps the marker bytes in the binary even if the
    // optimiser could see through the parse.
    let text = std::hint::black_box(BUILD_INFO);
    text.strip_prefix(MARKER_PREFIX)
        .and_then(|t| t.strip_suffix('}'))
        .and_then(BuildInfo::parse)
        .unwrap_or_else(|| BuildInfo {
            version: env!("CARGO_PKG_VERSION").into(),
            profile: "unknown".into(),
            target: "unknown".into(),
            opt_level: "unknown".into(),
            debuginfo: cfg!(debug_assertions),
            debug_assertions: cfg!(debug_assertions),
            source: None,
            steam: cfg!(feature = "steam"),
        })
}

/// Finds the first valid marker in `bytes`.
pub fn find_marker(bytes: &[u8]) -> Option<BuildInfo> {
    let finder = memchr::memmem::Finder::new(MARKER_PREFIX.as_bytes());
    finder
        .find_iter(bytes)
        .find_map(|at| parse_marker_at(&bytes[at + MARKER_PREFIX.len()..]))
}

/// Parses `fields}` at the start of `rest`.
fn parse_marker_at(rest: &[u8]) -> Option<BuildInfo> {
    let window = &rest[..rest.len().min(MAX_MARKER_LEN)];
    let end = window.iter().position(|&b| b == b'}')?;
    BuildInfo::parse(std::str::from_utf8(&window[..end]).ok()?)
}

/// Scans a file for its marker, reading at most [`MAX_SCAN_BYTES`] in
/// chunks (consecutive chunks overlap, so a marker across a boundary is
/// found).
pub fn scan_file(path: &Path) -> std::io::Result<Option<BuildInfo>> {
    let file = std::fs::File::open(path)?;
    let mut reader = file.take(MAX_SCAN_BYTES);
    let mut buf = vec![0u8; CHUNK + MAX_MARKER_LEN];
    let mut carried = 0usize;
    loop {
        let mut filled = carried;
        while filled < buf.len() {
            match reader.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if let Some(info) = find_marker(&buf[..filled]) {
            return Ok(Some(info));
        }
        if filled < buf.len() {
            return Ok(None);
        }
        // Keep the tail: a marker may start there.
        buf.copy_within(filled - MAX_MARKER_LEN..filled, 0);
        carried = MAX_MARKER_LEN;
    }
}

type CacheKey = (PathBuf, u64, Option<SystemTime>);

/// Scan results by (path, size, modification time): the export dialog asks
/// on every keystroke in its player field, and a debug player takes a
/// moment to scan.
static CACHE: Mutex<Option<HashMap<CacheKey, Option<BuildInfo>>>> = Mutex::new(None);
/// More cached files than anyone has players; the cache is cleared beyond.
const MAX_CACHED: usize = 64;

/// The marker of the player at `path`, cached; `None` for files without
/// one (or that cannot be read).
pub fn read_build_info(path: &Path) -> Option<BuildInfo> {
    let meta = std::fs::metadata(path).ok()?;
    let key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    let lock = || {
        CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(hit) = lock().as_ref().and_then(|c| c.get(&key)) {
        return hit.clone();
    }
    let info = scan_file(path).ok().flatten();
    let mut cache = lock();
    let map = cache.get_or_insert_with(HashMap::new);
    if map.len() >= MAX_CACHED {
        map.clear();
    }
    map.insert(key, info.clone());
    info
}

/// File sizes for people: "243 MB", "812 KB".
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MB * 10.0 {
        format!("{:.0} MB", b / MB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", (b / 1024.0).max(1.0))
    }
}

/// Where the plain-language part of a player warning ends and the technical part
/// (commands, build tools) begins; the editor shows the second part behind a "Details
/// for developers" expander ([`split_details`]).
pub const DEVELOPER_DETAILS: &str = "\n\nFor developers: ";

/// A warning's plain-language part and its technical details, if any
/// ([`DEVELOPER_DETAILS`]).
pub fn split_details(warning: &str) -> (&str, Option<&str>) {
    match warning.split_once(DEVELOPER_DETAILS) {
        Some((plain, details)) => (plain, Some(details)),
        None => (warning, None),
    }
}

/// Plain-language warnings about shipping the player at `path` (built as
/// `build` says, `size` bytes): a debug build, debug info, an unusually
/// large file, a player from another engine version than `editor`, or one
/// built from other engine sources. `cargo_debug_dir` says the file sits
/// in cargo's `debug` folder, the only hint left for players without a
/// marker; `older_than_editor` says the file was modified before the
/// editor's executable. Age alone is no problem (cargo does not rebuild a
/// player for editor-only changes), so it only sharpens the source
/// mismatch warning, or stands in for it when the player has no source id.
pub fn player_warnings(
    build: Option<&BuildInfo>,
    size: u64,
    cargo_debug_dir: bool,
    older_than_editor: bool,
    editor: &BuildInfo,
) -> Vec<String> {
    let mut out = Vec::new();
    let mb = format_size(size);
    let fix = format!(
        "{DEVELOPER_DETAILS}Ship a release player: editors packaged with `tools/build_dist.py` include one for every target in their `players/` folder, or build one with `cargo build --profile dist -p ember-runtime --bin ember-player`."
    );
    let works = "Your game works, but it is many times bigger than it needs to be and runs slower. The official Ember download comes with fast release players, so you only see this in an editor built from source code. You can still export to try your game.";
    match build {
        Some(b) if b.is_debug() => out.push(format!(
            "This player is a debug build ({mb}), the kind made while developing Ember itself. {works}{fix}"
        )),
        Some(b) if b.debuginfo && size > LARGE_PLAYER_BYTES => out.push(format!(
            "This player was built with debug information ({mb}, {} profile), which games do not need: it is much bigger than it should be. The official Ember download comes with small release players.{fix}",
            b.profile
        )),
        None if cargo_debug_dir => out.push(format!(
            "This player comes from cargo's debug folder ({mb}): a debug build. {works}{fix}"
        )),
        None if size > LARGE_PLAYER_BYTES => out.push(format!(
            "This player is unusually large ({mb}); it probably carries debug information, which games do not need.{fix}"
        )),
        _ => {}
    }
    if let Some(b) = build
        && b.version != editor.version
    {
        out.push(format!(
            "This player is from Ember {} but the editor is Ember {}; the game may not start. Use the player that came with this editor.",
            b.version, editor.version
        ));
    } else if let Some(b) = build {
        match (&b.source, &editor.source) {
            (Some(player), Some(ed)) if player != ed => {
                let age = if older_than_editor { "older " } else { "other " };
                out.push(format!(
                    "This player was built from {age}engine sources than the editor (player {player}, editor {ed}), so the game may behave differently from Play mode. Use the player that came with this editor, or rebuild it."
                ));
            }
            (None, Some(_)) if older_than_editor => out.push(
                "This player is older than the editor and does not record which engine sources it was built from; it may be out of date. Use the player that came with this editor, or rebuild it.".to_string(),
            ),
            _ => {}
        }
    }
    out
}

/// The player's `source` matches the editor's (both known and equal).
pub fn same_sources(player: &BuildInfo, editor: &BuildInfo) -> bool {
    player.source.is_some() && player.source == editor.source
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(fields: &str) -> Vec<u8> {
        format!("{MARKER_PREFIX}{fields}}}").into_bytes()
    }

    const FIELDS: &str = "version=1.2.3;profile=dist;target=x86_64-pc-windows-gnu;opt=3;debuginfo=false;assertions=false;source=00ff00ff00ff00ff";

    #[test]
    fn this_binary_carries_a_valid_marker() {
        let me = this_build();
        assert_eq!(me.version, env!("CARGO_PKG_VERSION"));
        // build.rs found the real profile name in cargo's folder layout.
        assert!(
            ["dev", "release", "dist", "test", "bench"].contains(&me.profile.as_str()),
            "{me:?}"
        );
        assert!(me.target.contains('-'), "{me:?}");
        assert_eq!(me.debug_assertions, cfg!(debug_assertions));
        assert!(BUILD_INFO.starts_with(MARKER_PREFIX));
        let source = me.source.clone().unwrap();
        assert_eq!(source.len(), 16, "{me:?}");
        assert!(source.chars().all(|c| c.is_ascii_hexdigit()), "{me:?}");
        // The test executable links this crate, so the marker is in it.
        let exe = std::env::current_exe().unwrap();
        assert_eq!(scan_file(&exe).unwrap(), Some(me.clone()));
        assert_eq!(read_build_info(&exe), Some(me));
    }

    #[test]
    fn parses_markers_and_rejects_malformed_ones() {
        let b = BuildInfo::parse(FIELDS).unwrap();
        assert_eq!(b.version, "1.2.3");
        assert_eq!(b.profile, "dist");
        assert_eq!(b.target, "x86_64-pc-windows-gnu");
        assert!(!b.is_debug() && !b.debuginfo);
        assert_eq!(b.describe(), "release build (dist profile), Ember 1.2.3");
        assert_eq!(b.source.as_deref(), Some("00ff00ff00ff00ff"));
        // Markers from before the source id, and with fields from newer
        // engines, still parse.
        let old = BuildInfo::parse(
            "version=1;profile=dist;target=x;opt=3;debuginfo=false;assertions=false",
        )
        .unwrap();
        assert_eq!(old.source, None);
        assert!(
            BuildInfo::parse(
                "version=1;profile=dist;target=x;opt=3;debuginfo=false;assertions=false;future=1"
            )
            .is_some()
        );
        for bad in [
            "",
            "version=1",
            "version=1.2.3;profile=dist;target=x;opt=3;debuginfo=maybe;assertions=false",
            "version=1;version=2;profile=dist;target=x;opt=3;debuginfo=false;assertions=false",
            "version=1 2;profile=dist;target=x;opt=3;debuginfo=false;assertions=false",
            "version=;profile=dist;target=x;opt=3;debuginfo=false;assertions=false",
        ] {
            assert_eq!(BuildInfo::parse(bad), None, "{bad}");
        }
        let debug =
            BuildInfo::parse("version=1;profile=dev;target=x;opt=1;debuginfo=true;assertions=true")
                .unwrap();
        assert!(debug.is_debug());
        assert!(debug.describe().starts_with("debug build (dev profile)"));
    }

    #[test]
    fn finds_markers_anywhere_and_skips_lookalikes() {
        let mut bytes = vec![0u8; 1000];
        // A bare prefix (like a search needle) and a broken marker first.
        bytes.extend(MARKER_PREFIX.as_bytes());
        bytes.extend(b"\0\0garbage");
        bytes.extend(marker("version=1;broken"));
        bytes.extend(marker(FIELDS));
        bytes.extend(vec![7u8; 100]);
        assert_eq!(find_marker(&bytes).unwrap().version, "1.2.3");
        assert_eq!(find_marker(b"nothing here"), None);
        // Unterminated within the length bound.
        let mut long = MARKER_PREFIX.as_bytes().to_vec();
        long.extend(vec![b'a'; MAX_MARKER_LEN + 10]);
        long.push(b'}');
        assert_eq!(find_marker(&long), None);
    }

    #[test]
    fn scans_files_across_chunk_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let m = marker(FIELDS);
        for offset in [0, CHUNK - 20, CHUNK + MAX_MARKER_LEN - 3, 2 * CHUNK + 5] {
            let mut bytes = vec![0u8; offset];
            bytes.extend(&m);
            bytes.extend(vec![0u8; 64]);
            let p = dir.path().join(format!("player-{offset}"));
            std::fs::write(&p, &bytes).unwrap();
            assert_eq!(
                scan_file(&p).unwrap().map(|b| b.profile),
                Some("dist".into()),
                "marker at {offset}"
            );
        }
        let none = dir.path().join("none");
        std::fs::write(&none, vec![1u8; CHUNK + 10]).unwrap();
        assert_eq!(scan_file(&none).unwrap(), None);
        assert_eq!(read_build_info(&none), None);
        assert!(scan_file(&dir.path().join("missing")).is_err());
        assert_eq!(read_build_info(&dir.path().join("missing")), None);
    }

    #[test]
    fn the_cache_notices_a_replaced_player() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ember-player");
        std::fs::write(&p, marker(FIELDS)).unwrap();
        assert_eq!(read_build_info(&p).unwrap().profile, "dist");
        // Rebuilt as a debug player: a different size invalidates the entry.
        std::fs::write(
            &p,
            marker("version=1.2.3;profile=dev;target=x;opt=0;debuginfo=true;assertions=true"),
        )
        .unwrap();
        assert!(read_build_info(&p).unwrap().is_debug());
    }

    #[test]
    fn warnings_explain_debug_players_and_versions() {
        let editor = BuildInfo::parse(FIELDS).unwrap();
        let release = editor.clone();
        assert!(player_warnings(Some(&release), 40 << 20, false, false, &editor).is_empty());
        // Release players are not judged by folder.
        assert!(player_warnings(Some(&release), 40 << 20, true, true, &editor).is_empty());

        let debug = BuildInfo {
            debug_assertions: true,
            debuginfo: true,
            profile: "dev".into(),
            ..editor.clone()
        };
        let w = player_warnings(Some(&debug), 243 << 20, false, false, &editor);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("debug build (243 MB)"), "{w:?}");
        assert!(w[0].contains("players/"), "{w:?}");
        // The plain part speaks to someone who downloaded the editor; the commands are
        // developer details.
        let (plain, details) = split_details(&w[0]);
        assert!(!plain.contains("cargo") && !plain.contains('`'), "{plain}");
        assert!(plain.contains("official Ember download"), "{plain}");
        assert!(details.is_some_and(|d| d.contains("cargo build")));
        assert_eq!(split_details("plain"), ("plain", None));

        let fat_release = BuildInfo {
            debuginfo: true,
            profile: "release".into(),
            ..editor.clone()
        };
        let w = player_warnings(Some(&fat_release), 200 << 20, false, false, &editor);
        assert!(w[0].contains("debug information"), "{w:?}");
        // Debug info that was stripped away: small file, no warning.
        assert!(player_warnings(Some(&fat_release), 40 << 20, false, false, &editor).is_empty());

        // No marker: the folder and the size are all there is.
        assert!(player_warnings(None, 200 << 20, true, false, &editor)[0].contains("debug folder"));
        assert!(
            player_warnings(None, 200 << 20, false, false, &editor)[0].contains("unusually large")
        );
        assert!(player_warnings(None, 30 << 20, false, true, &editor).is_empty());

        let old = BuildInfo {
            version: "0.0.9".into(),
            ..editor.clone()
        };
        let w = player_warnings(Some(&old), 40 << 20, false, false, &editor);
        assert_eq!(w.len(), 1);
        assert!(
            w[0].contains("Ember 0.0.9") && w[0].contains("Ember 1.2.3"),
            "{w:?}"
        );
    }

    #[test]
    fn steam_players_say_so() {
        assert!(
            !BuildInfo::parse(FIELDS).unwrap().steam,
            "older players: no Steam"
        );
        let steam = BuildInfo::parse(&format!("{FIELDS};steam=true")).unwrap();
        assert!(steam.steam);
        assert!(BuildInfo::parse(&format!("{FIELDS};steam=maybe")).is_some_and(|b| !b.steam));
        assert!(
            steam.describe().ends_with(", with Steam"),
            "{}",
            steam.describe()
        );
        assert_eq!(this_build().steam, cfg!(feature = "steam"));
    }

    #[test]
    fn warnings_explain_players_from_other_sources() {
        let editor = BuildInfo::parse(FIELDS).unwrap();
        assert!(same_sources(&editor, &editor));
        let stale = BuildInfo {
            source: Some("1111222233334444".into()),
            ..editor.clone()
        };
        assert!(!same_sources(&stale, &editor));
        let w = player_warnings(Some(&stale), 40 << 20, false, false, &editor);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("built from other engine sources"), "{w:?}");
        assert!(w[0].contains("1111222233334444"), "{w:?}");
        let w = player_warnings(Some(&stale), 40 << 20, false, true, &editor);
        assert!(w[0].contains("from older engine sources"), "{w:?}");
        // Same sources: an older file is fine (cargo skips unchanged
        // players).
        assert!(player_warnings(Some(&editor), 40 << 20, false, true, &editor).is_empty());
        // No source id: only age can tell.
        let unknown = BuildInfo {
            source: None,
            ..editor.clone()
        };
        assert!(!same_sources(&unknown, &editor));
        assert!(player_warnings(Some(&unknown), 40 << 20, false, false, &editor).is_empty());
        let w = player_warnings(Some(&unknown), 40 << 20, false, true, &editor);
        assert!(w[0].contains("older than the editor"), "{w:?}");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_size(243 << 20), "243 MB");
        assert_eq!(format_size(3 << 20), "3.0 MB");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(0), "1 KB");
    }
}
