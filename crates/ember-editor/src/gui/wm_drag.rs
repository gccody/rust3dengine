//! Which modifier the desktop's window manager takes for dragging windows.
//!
//! Unity, Unreal and Maya orbit with Alt+left drag, but many Linux window
//! managers (Xfce's xfwm4, Cinnamon, MATE, KDE Plasma 5, Openbox…) move the
//! whole window on Alt+drag and the editor never sees the press. Asking the
//! user to find the setting is a poor first experience, so the editor reads
//! the window manager's own setting once at start-up (a background thread:
//! `gsettings`, `xfconf-query` or `kwinrc`, picked by the desktop and the
//! running window manager) and the scene view's automatic orbit modifier
//! ([`super::view_tools::OrbitModifier::Auto`]) becomes Ctrl+Alt when Alt is
//! taken. Window managers grab one exact modifier combination, so Ctrl+Alt
//! still reaches the editor.
//!
//! The parsing is pure and unit-tested; only [`start_detection`] runs
//! programs, and only on Linux (other systems never take Alt+drag).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// The modifier a window manager moves windows with (on a left drag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WmModifier {
    /// Alt (Mod1): collides with Alt+drag orbiting.
    Alt,
    /// Super / Meta / the Windows key (GNOME, Plasma 6).
    Super,
    /// Something else, or window dragging turned off.
    Other,
}

/// A window manager the editor knows how to ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wm {
    /// GNOME Shell / Mutter (also Budgie, Pantheon, Unity): `gsettings`.
    Gnome,
    /// Cinnamon / Muffin: `gsettings`.
    Cinnamon,
    /// MATE / Marco: `gsettings`.
    Mate,
    /// Xfce's xfwm4: `xfconf-query`.
    Xfwm,
    /// KDE's KWin: `kwinrc`.
    KWin,
    /// A window manager that moves windows with Alt+drag out of the box
    /// and has no setting the editor reads (Openbox, Fluxbox, IceWM…).
    AltByDefault,
}

/// The detected modifier (set once by [`start_detection`]).
static DETECTED: OnceLock<Option<WmModifier>> = OnceLock::new();

/// Set when the window was seen moving under an Alt+drag this session
/// (see [`AltWatch`]): the window manager takes Alt+drag whatever its
/// settings said.
static SEEN_TAKING: AtomicBool = AtomicBool::new(false);

/// Whether the window manager is known to take Alt+left drag: its settings
/// say so, or the window was seen moving under an Alt+drag. `false` until
/// detection finished, when it could not tell, and on non-Linux systems.
pub fn takes_alt() -> bool {
    SEEN_TAKING.load(Ordering::Relaxed) || matches!(DETECTED.get(), Some(Some(WmModifier::Alt)))
}

/// Records that the window manager took an Alt+drag (the window moved).
/// Returns whether this is news (the first time this session).
pub fn note_alt_taken() -> bool {
    !SEEN_TAKING.swap(true, Ordering::Relaxed)
        && !matches!(DETECTED.get(), Some(Some(WmModifier::Alt)))
}

/// Watches for the window manager taking an Alt+drag while the editor
/// runs: settings can be missing, unreadable or overridden, and a window
/// manager the editor does not know may grab Alt+drag too. When the
/// window moves while Alt is held (without Ctrl or Shift) and the editor
/// saw no mouse button go down, the window manager took the press: the
/// automatic orbit and duplicate gestures switch to Ctrl+Alt from then on.
#[derive(Debug, Default, Clone, Copy)]
pub struct AltWatch {
    /// Window position when Alt went down (`None` while Alt is up).
    alt_down_at: Option<egui::Pos2>,
    /// A mouse button went down in the editor while Alt was held.
    pressed: bool,
}

impl AltWatch {
    /// Feeds one frame: `alt_only` is Alt held without Ctrl and Shift,
    /// `window` the window's outer position (`None` when unknown),
    /// `pressed` any mouse button down in the editor this frame. Returns
    /// `true` the frame the window manager is seen taking Alt+drag.
    pub fn update(&mut self, alt_only: bool, window: Option<egui::Pos2>, pressed: bool) -> bool {
        if !alt_only {
            *self = Self::default();
            return false;
        }
        let Some(pos) = window else {
            return false;
        };
        self.pressed |= pressed;
        let start = *self.alt_down_at.get_or_insert(pos);
        if !self.pressed && (pos - start).length() > 2.0 {
            // Once per Alt press.
            self.pressed = true;
            return true;
        }
        false
    }
}

/// Starts the one-off detection on a background thread (Linux only; a
/// no-op elsewhere and when already started).
pub fn start_detection() {
    if !cfg!(target_os = "linux") || DETECTED.get().is_some() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("wm-drag-detect".into())
        .spawn(|| {
            let found = detect();
            log::debug!("window manager drag modifier: {found:?}");
            let _ = DETECTED.set(found);
        });
    if let Err(e) = spawned {
        log::debug!("cannot start the window manager detection: {e}");
    }
}

/// Reads the running window manager's drag modifier.
fn detect() -> Option<WmModifier> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    // A machine can run several sessions (a private test display beside
    // the desktop): the window manager on this editor's display first.
    let display = std::env::var("DISPLAY").ok().filter(|d| !d.is_empty());
    let wm = identify(&desktop, &process_names(display.as_deref()))
        .or_else(|| identify("", &process_names(None)))?;
    Some(match wm {
        Wm::Gnome => gsettings("org.gnome.desktop.wm.preferences", "mouse-button-modifier")
            .unwrap_or(WmModifier::Super),
        Wm::Cinnamon => gsettings(
            "org.cinnamon.desktop.wm.preferences",
            "mouse-button-modifier",
        )
        .unwrap_or(WmModifier::Alt),
        Wm::Mate => {
            gsettings("org.mate.Marco.general", "mouse-button-modifier").unwrap_or(WmModifier::Alt)
        }
        Wm::Xfwm => run(
            "xfconf-query",
            &["-c", "xfwm4", "-p", "/general/easy_click"],
        )
        .and_then(|out| parse_modifier_name(&out))
        .unwrap_or(WmModifier::Alt),
        Wm::KWin => {
            let plasma6 = std::env::var("KDE_SESSION_VERSION").is_ok_and(|v| v.trim() != "5");
            let rc = config_dir()
                .map(|d| d.join("kwinrc"))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .unwrap_or_default();
            parse_kwinrc(&rc, plasma6)
        }
        Wm::AltByDefault => WmModifier::Alt,
    })
}

/// The window manager from the desktop name (`XDG_CURRENT_DESKTOP`, a
/// colon-separated list) or, without one, from the running processes.
pub fn identify(desktop: &str, processes: &[String]) -> Option<Wm> {
    for d in desktop.split(':').map(str::to_ascii_lowercase) {
        let wm = match d.as_str() {
            "gnome" | "gnome-classic" | "ubuntu" | "unity" | "budgie" | "pantheon" => Wm::Gnome,
            "x-cinnamon" | "cinnamon" => Wm::Cinnamon,
            "mate" => Wm::Mate,
            "xfce" => Wm::Xfwm,
            "kde" => Wm::KWin,
            "lxde" | "lxqt" | "openbox" => Wm::AltByDefault,
            _ => continue,
        };
        return Some(wm);
    }
    processes.iter().find_map(|p| match p.as_str() {
        "gnome-shell" | "mutter" => Some(Wm::Gnome),
        "cinnamon" | "muffin" => Some(Wm::Cinnamon),
        "marco" => Some(Wm::Mate),
        "xfwm4" => Some(Wm::Xfwm),
        "kwin_x11" | "kwin_wayland" | "kwin" => Some(Wm::KWin),
        "openbox" | "fluxbox" | "icewm" | "metacity" | "jwm" => Some(Wm::AltByDefault),
        _ => None,
    })
}

/// A `gsettings` modifier value (`'<Alt>'`, `'<Super>'`, `''`).
pub fn parse_gsettings(out: &str) -> Option<WmModifier> {
    let v = out.trim().trim_matches('\'').trim();
    if v.is_empty() || v.eq_ignore_ascii_case("disabled") {
        return Some(WmModifier::Other);
    }
    parse_modifier_name(v.trim_start_matches('<').trim_end_matches('>'))
}

/// A modifier name as window managers write it (`Alt`, `Super`, `Meta`,
/// `Mod4`, `<Alt>`).
pub fn parse_modifier_name(name: &str) -> Option<WmModifier> {
    let n = name
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_ascii_lowercase();
    Some(match n.as_str() {
        "" => return None,
        "alt" | "mod1" => WmModifier::Alt,
        "super" | "meta" | "mod4" | "hyper" => WmModifier::Super,
        _ => WmModifier::Other,
    })
}

/// KWin's `CommandAllKey` in `[MouseBindings]` of `kwinrc`; without one,
/// Plasma 6 uses Meta and Plasma 5 Alt.
pub fn parse_kwinrc(text: &str, plasma6: bool) -> WmModifier {
    let mut in_section = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_section = line == "[MouseBindings]";
            continue;
        }
        if in_section
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "CommandAllKey"
            && let Some(m) = parse_modifier_name(v)
        {
            return m;
        }
    }
    if plasma6 {
        WmModifier::Super
    } else {
        WmModifier::Alt
    }
}

/// `gsettings get <schema> <key>`, parsed.
fn gsettings(schema: &str, key: &str) -> Option<WmModifier> {
    run("gsettings", &["get", schema, key]).and_then(|o| parse_gsettings(&o))
}

/// Runs `program` and returns its standard output when it succeeds.
fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
fn config_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")))
}

/// The names of the running processes (`/proc/<pid>/comm`), only those
/// started with `DISPLAY=<display>` when one is given (another user's
/// processes, whose environment cannot be read, then drop out).
fn process_names(display: Option<&str>) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let wanted = display.map(|d| format!("DISPLAY={d}"));
    dir.filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .filter(|e| {
            let Some(wanted) = &wanted else {
                return true;
            };
            std::fs::read(e.path().join("environ"))
                .is_ok_and(|env| env.split(|b| *b == 0).any(|v| v == wanted.as_bytes()))
        })
        .filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok())
        .map(|s| s.trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_moving_under_alt_without_a_press_means_the_wm_took_it() {
        let p = |x: f32| Some(egui::pos2(x, 100.0));
        let mut w = AltWatch::default();
        assert!(!w.update(true, p(10.0), false));
        assert!(!w.update(true, p(11.0), false), "a pixel is noise");
        assert!(w.update(true, p(40.0), false), "the window moved");
        assert!(!w.update(true, p(80.0), false), "reported once");
        // Alt up resets; a press seen in the editor means the editor got
        // the drag (moving the window with the title bar afterwards is not
        // the window manager's Alt+drag).
        assert!(!w.update(false, p(80.0), false));
        assert!(!w.update(true, p(80.0), true));
        assert!(!w.update(true, p(200.0), false));
        // No position known: nothing to tell.
        let mut w = AltWatch::default();
        assert!(!w.update(true, None, false));
        assert!(!w.update(true, None, false));
    }

    #[test]
    fn the_desktop_name_picks_the_window_manager() {
        assert_eq!(identify("ubuntu:GNOME", &[]), Some(Wm::Gnome));
        assert_eq!(identify("X-Cinnamon", &[]), Some(Wm::Cinnamon));
        assert_eq!(identify("XFCE", &[]), Some(Wm::Xfwm));
        assert_eq!(identify("KDE", &[]), Some(Wm::KWin));
        assert_eq!(identify("MATE", &[]), Some(Wm::Mate));
        assert_eq!(identify("", &[]), None);
        assert_eq!(identify("sway", &[]), None);
    }

    #[test]
    fn without_a_desktop_name_the_running_window_manager_counts() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(identify("", &p(&["bash", "xfwm4"])), Some(Wm::Xfwm));
        assert_eq!(identify("", &p(&["openbox"])), Some(Wm::AltByDefault));
        assert_eq!(identify("", &p(&["kwin_wayland"])), Some(Wm::KWin));
        assert_eq!(identify("", &p(&["bash", "ember-editor"])), None);
    }

    #[test]
    fn settings_values_parse() {
        assert_eq!(parse_gsettings("'<Alt>'\n"), Some(WmModifier::Alt));
        assert_eq!(parse_gsettings("'<Super>'\n"), Some(WmModifier::Super));
        assert_eq!(parse_gsettings("''\n"), Some(WmModifier::Other));
        assert_eq!(parse_gsettings("'disabled'"), Some(WmModifier::Other));
        assert_eq!(parse_modifier_name("Alt\n"), Some(WmModifier::Alt));
        assert_eq!(parse_modifier_name("Super"), Some(WmModifier::Super));
        assert_eq!(parse_modifier_name("none"), Some(WmModifier::Other));
        assert_eq!(parse_modifier_name(" "), None);
    }

    #[test]
    fn kwin_reads_its_mouse_bindings_or_falls_back_by_version() {
        let rc =
            "[Windows]\nCommandAllKey=Alt\n[MouseBindings]\nCommandAll1=Move\nCommandAllKey=Alt\n";
        assert_eq!(parse_kwinrc(rc, true), WmModifier::Alt);
        let rc = "[MouseBindings]\nCommandAllKey=Meta\n";
        assert_eq!(parse_kwinrc(rc, false), WmModifier::Super);
        assert_eq!(
            parse_kwinrc("[Windows]\nCommandAllKey=Alt\n", true),
            WmModifier::Super
        );
        assert_eq!(parse_kwinrc("", false), WmModifier::Alt);
    }
}
