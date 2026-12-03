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
//! [`find_player`] looks in the usual places (next to the editor, a
//! `players/<target>/` folder shipped with the editor, and cargo's
//! `target/<triple>/{release,debug}` folders), [`detect_binary_format`]
//! refuses a player built for the wrong system before anything is written,
//! and [`Toolchain::detect`] + [`guidance`] turn a missing player into
//! concrete steps (the exact commands for what is missing on this machine).

use std::path::{Path, PathBuf};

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

/// Recognises an executable format from the start of a file (at least 64
/// bytes are needed to verify a PE header).
pub fn detect_binary_format(bytes: &[u8]) -> Option<BinaryFormat> {
    match bytes {
        [0x7f, b'E', b'L', b'F', ..] => Some(BinaryFormat::Elf),
        // 64- and 32-bit thin Mach-O (little endian) and universal binaries.
        [0xcf, 0xfa, 0xed, 0xfe, ..]
        | [0xce, 0xfa, 0xed, 0xfe, ..]
        | [0xca, 0xfe, 0xba, 0xbe, ..]
        | [0xca, 0xfe, 0xba, 0xbf, ..] => Some(BinaryFormat::MachO),
        [b'M', b'Z', ..] => {
            // The DOS stub points at the "PE\0\0" signature.
            let offset = bytes
                .get(0x3c..0x40)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)?;
            (bytes.get(offset..offset + 4) == Some(b"PE\0\0")).then_some(BinaryFormat::Pe)
        }
        _ => None,
    }
}

/// Reads enough of `path` to recognise its format.
pub fn binary_format_of(path: &Path) -> std::io::Result<Option<BinaryFormat>> {
    use std::io::Read;
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(path)?
        .take(4096)
        .read_to_end(&mut head)?;
    Ok(detect_binary_format(&head))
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

/// Places a player for `target` may be, best first, given the folder of
/// the running editor: next to it (the host's own player), in a
/// `players/<target>/` folder shipped with the editor, and — when the
/// editor runs from a cargo `target/<profile>/` folder — in
/// `target/<triple>/release` and `target/<triple>/debug`.
pub fn player_candidates(target: ExportTarget, exe_dir: &Path) -> Vec<PathBuf> {
    let file = target.player_file_name();
    let mut out = Vec::new();
    if Some(target) == ExportTarget::host() {
        out.push(exe_dir.join(&file));
    }
    out.push(exe_dir.join("players").join(target.name()).join(&file));
    // `.../target/debug` → `.../target`. Cross builds land in
    // `.../target/<triple>/<profile>`.
    let target_dir = exe_dir
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "target"));
    if let Some(target_dir) = target_dir {
        for profile in ["release", "debug"] {
            if Some(target) == ExportTarget::host() {
                out.push(target_dir.join(profile).join(&file));
            }
            for triple in target.triples() {
                out.push(target_dir.join(triple).join(profile).join(&file));
            }
        }
    }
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
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    player_candidates(target, dir)
        .into_iter()
        .find(|p| p.is_file())
}

/// What is installed on this machine for building players.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toolchain {
    /// `cargo` is on the PATH.
    pub cargo: bool,
    /// Installed Rust targets (`rustup target list --installed`), or `None`
    /// when rustup is not available.
    pub rust_targets: Option<Vec<String>>,
    /// The MinGW-w64 linker (`x86_64-w64-mingw32-gcc`) is on the PATH.
    pub mingw: bool,
}

/// Is an executable called `name` on the PATH?
pub fn on_path(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        dir.join(name).is_file()
            || dir
                .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
                .is_file()
    })
}

impl Toolchain {
    /// Probes the PATH and rustup (runs `rustup target list --installed`).
    pub fn detect() -> Toolchain {
        let rust_targets = std::process::Command::new("rustup")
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
        Toolchain {
            cargo: on_path("cargo"),
            rust_targets,
            mingw: on_path("x86_64-w64-mingw32-gcc"),
        }
    }

    fn has_target(&self, triple: &str) -> bool {
        self.rust_targets
            .as_ref()
            .is_some_and(|t| t.iter().any(|x| x == triple))
    }
}

/// How to get a player for a target that has none yet.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PlayerGuidance {
    /// One sentence saying what is missing.
    pub summary: String,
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
            "In the Ember source folder, build the player: `cargo build --release -p ember-runtime --bin ember-player`.".into(),
        );
        steps.push(
            "Export from the editor built next to it, or choose `target/release/".to_string()
                + &file
                + "` as the player.",
        );
        return PlayerGuidance {
            summary: format!("No {} player was found next to the editor.", target.label()),
            steps,
            build_command: Some("cargo build --release -p ember-runtime --bin ember-player".into()),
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
            let command = format!("cargo build --release -p ember-runtime --bin ember-player --target {triple}");
            steps.push(format!(
                "In the Ember source folder, build the player: `{command}` (it lands in `target/{triple}/release/{file}`, where the export finds it)."
            ));
            steps.push(prebuilt);
            let ready = toolchain.cargo && has_target && toolchain.mingw;
            PlayerGuidance {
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
            steps: vec![
                "On a Mac with Rust installed, in the Ember source folder: `cargo build --release -p ember-runtime --bin ember-player` (add `--target x86_64-apple-darwin` for Intel Macs).".into(),
                format!("Copy `target/release/{file}` to this computer and choose it as the player for macOS."),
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
            steps: vec![
                format!(
                    "On a {} computer{} with Rust installed, in the Ember source folder: `cargo build --release -p ember-runtime --bin ember-player`.",
                    target.label(),
                    if target == ExportTarget::Linux { " (or WSL on Windows)" } else { "" }
                ),
                format!("Copy `target/release/{file}` here and choose it as the player."),
            ],
            build_command: None,
            ready_to_build: false,
        },
    }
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
}

impl TargetStatus {
    /// A usable player was found.
    pub fn ready(&self) -> bool {
        self.player.is_some()
    }
}

/// Checks a candidate player: it must exist and be built for `target`.
pub fn check_player(target: ExportTarget, path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("{} does not exist", path.display()));
    }
    match binary_format_of(path) {
        Ok(Some(f)) if f == target.binary_format() => Ok(()),
        Ok(found) => Err(format!(
            "{} is {}, not a {} player",
            path.display(),
            found.map_or("not an executable", BinaryFormat::describe),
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
    let guidance = player.is_none().then(|| guidance(target, host, toolchain));
    TargetStatus {
        target,
        label: target.label(),
        host: Some(target) == host,
        player,
        problem,
        guidance,
    }
}

/// An error message for a missing player, with the steps for this machine
/// (probes the toolchain).
pub fn missing_player_help(target: ExportTarget) -> String {
    let g = guidance(target, ExportTarget::host(), &Toolchain::detect());
    let mut out = g.summary;
    for step in &g.steps {
        out.push_str("\n  - ");
        out.push_str(step);
    }
    out
}

/// The `Info.plist` of a macOS app bundle.
pub fn info_plist(display_name: &str, executable: &str, version: &str) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let version = if version.trim().is_empty() {
        "1.0".to_string()
    } else {
        version.trim().to_string()
    };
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
    <string>org.ember.games.{exe}</string>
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
</dict>
</plist>
"#,
        name = esc(display_name),
        exe = esc(executable),
        version = esc(&version),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal headers of each format, as the tests' fake players.
    pub(crate) fn fake_binary(format: BinaryFormat) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        match format {
            BinaryFormat::Elf => b[..4].copy_from_slice(b"\x7fELF"),
            BinaryFormat::MachO => b[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]),
            BinaryFormat::Pe => {
                b[..2].copy_from_slice(b"MZ");
                b[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
                b[0x40..0x44].copy_from_slice(b"PE\0\0");
            }
        }
        b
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
        assert_eq!(
            detect_binary_format(&[0xca, 0xfe, 0xba, 0xbe]),
            Some(BinaryFormat::MachO)
        );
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
        let release = s.iter().position(|p| p.contains("gnu/release")).unwrap();
        let debug = s.iter().position(|p| p.contains("gnu/debug")).unwrap();
        assert!(release < debug, "release players are preferred");
        // Outside a cargo folder only the shipped layouts are searched.
        let c = player_candidates(ExportTarget::MacOs, Path::new("/opt/ember"));
        assert!(
            c.iter()
                .all(|p| !p.to_string_lossy().contains("apple-darwin"))
        );
        assert!(c.contains(&PathBuf::from("/opt/ember/players/macos/ember-player")));
        // The host's own player next to the editor comes first.
        let host = ExportTarget::host().unwrap();
        let c = player_candidates(host, root);
        assert_eq!(c[0], root.join(host.player_file_name()));
        let unique: std::collections::HashSet<_> = c.iter().collect();
        assert_eq!(unique.len(), c.len(), "no duplicates");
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
                "cargo build --release -p ember-runtime --bin ember-player --target x86_64-pc-windows-gnu"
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

        let native = guidance(ExportTarget::Linux, linux, &ready);
        assert!(native.ready_to_build);
        assert_eq!(
            native.build_command.as_deref(),
            Some("cargo build --release -p ember-runtime --bin ember-player")
        );
        let from_windows = guidance(ExportTarget::Linux, Some(ExportTarget::Windows), &ready);
        assert!(from_windows.steps[0].contains("WSL"));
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
        assert!(check_player(ExportTarget::Windows, &exe).is_ok());
        let json = serde_json::to_value(&ok).unwrap();
        assert_eq!(json["target"], "windows");
        assert_eq!(json["label"], "Windows");
        assert!(missing_player_help(ExportTarget::MacOs).contains("Mac"));
    }

    #[test]
    fn info_plist_is_escaped() {
        let p = info_plist("Tom & Jerry <3", "tom-jerry-3", "");
        assert!(p.contains("<string>Tom &amp; Jerry &lt;3</string>"));
        assert!(p.contains("<key>CFBundleExecutable</key>\n    <string>tom-jerry-3</string>"));
        assert!(p.contains("<string>1.0</string>"), "empty versions default");
        assert!(p.starts_with("<?xml"));
    }
}
