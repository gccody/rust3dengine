//! Finding the user's desktop display without environment variables.
//!
//! On Linux, winit locates the display server only through `WAYLAND_DISPLAY`
//! / `DISPLAY`. Programs started from IDE terminals, SSH sessions with a
//! local desktop, launchers or services often run without those variables
//! even though the user's desktop session is up. Rather than asking end users
//! to configure their environment, the editor and player look for a live
//! display socket owned by the current user and export the matching variable
//! for their own process before creating the event loop.
//!
//! Detection is safe, side-effect free and unit-tested
//! ([`detect_display`], [`detect_session_env`]); only [`apply_env`] mutates
//! the process environment, which is why it is `unsafe` (see its safety
//! contract).

use std::path::{Path, PathBuf};

/// A display server connection the window system can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Display {
    /// A Wayland compositor socket (absolute path).
    Wayland(PathBuf),
    /// An X11 display number (`:N`), e.g. Xorg or Xwayland.
    X11(u32),
}

impl Display {
    /// The environment variable and value selecting this display.
    pub fn env(&self) -> (&'static str, String) {
        match self {
            // An absolute path works even when XDG_RUNTIME_DIR is unset.
            Display::Wayland(path) => ("WAYLAND_DISPLAY", path.display().to_string()),
            Display::X11(n) => ("DISPLAY", format!(":{n}")),
        }
    }
}

impl std::fmt::Display for Display {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (k, v) = self.env();
        write!(f, "{k}={v}")
    }
}

fn env_set(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| !v.is_empty())
}

/// Returns a display to use when the environment names none, or `None` if
/// one is already configured (or on platforms where this does not apply, or
/// when no live display socket is found).
pub fn detect_display() -> Option<Display> {
    if !cfg!(all(unix, not(target_os = "macos"))) {
        return None;
    }
    if env_set("DISPLAY") || env_set("WAYLAND_DISPLAY") || env_set("WAYLAND_SOCKET") {
        return None;
    }
    let uid = current_uid()?;
    let mut runtime_dirs = Vec::new();
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        runtime_dirs.push(PathBuf::from(dir));
    }
    runtime_dirs.push(PathBuf::from(format!("/run/user/{uid}")));
    detect_in(&runtime_dirs, Path::new("/tmp/.X11-unix"), uid)
}

/// The real user id of this process (from `/proc/self`), Linux/BSD only.
#[cfg(unix)]
fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// Returns `true` if `path` is a Unix socket owned by `uid` that accepts a
/// connection (stale sockets from crashed compositors are skipped).
#[cfg(unix)]
fn live_socket(path: &Path, uid: Option<u32>) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.file_type().is_socket() || uid.is_some_and(|u| meta.uid() != u) {
        return false;
    }
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

#[cfg(not(unix))]
fn live_socket(_path: &Path, _uid: Option<u32>) -> bool {
    false
}

fn sorted_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Detection over explicit directories (testable). Wayland sockets owned by
/// `uid` are preferred (lowest name first); X11 sockets are accepted from any
/// owner because Xorg's socket belongs to root.
fn detect_in(runtime_dirs: &[PathBuf], x11_dir: &Path, uid: u32) -> Option<Display> {
    for dir in runtime_dirs {
        for name in sorted_names(dir) {
            let is_wayland = name
                .strip_prefix("wayland-")
                .is_some_and(|rest| !rest.is_empty() && !rest.contains('.'));
            if is_wayland && live_socket(&dir.join(&name), Some(uid)) {
                return Some(Display::Wayland(dir.join(name)));
            }
        }
    }
    let mut x11: Vec<u32> = sorted_names(x11_dir)
        .into_iter()
        .filter_map(|n| n.strip_prefix('X').and_then(|d| d.parse().ok()))
        .filter(|n| live_socket(&x11_dir.join(format!("X{n}")), None))
        .collect();
    x11.sort_unstable();
    x11.first().copied().map(Display::X11)
}

/// Session variables a desktop program needs and that are missing from the
/// environment: `XDG_RUNTIME_DIR` (audio servers such as PipeWire and
/// PulseAudio, Wayland), `DBUS_SESSION_BUS_ADDRESS` (clipboard, portals),
/// the display (see [`detect_display`]) and `XAUTHORITY` for that display
/// when its X server is the session's own. Values are only proposed for
/// files, directories and sockets that exist and belong to the current
/// user.
pub fn detect_session_env() -> Vec<(&'static str, String)> {
    let mut vars = Vec::new();
    if !cfg!(all(unix, not(target_os = "macos"))) {
        return vars;
    }
    if let Some(uid) = current_uid() {
        let run = PathBuf::from(format!("/run/user/{uid}"));
        if !env_set("XDG_RUNTIME_DIR") && owned_dir(&run, uid) {
            vars.push(("XDG_RUNTIME_DIR", run.display().to_string()));
        }
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .unwrap_or(run);
        let bus = runtime.join("bus");
        if !env_set("DBUS_SESSION_BUS_ADDRESS") && live_socket(&bus, Some(uid)) {
            vars.push((
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", bus.display()),
            ));
        }
    }
    if let Some(d) = detect_display() {
        let (k, v) = d.env();
        vars.push((k, v));
        // Alongside Wayland, expose the session's Xwayland too: toolkits
        // fall back to X11 for features the compositor lacks (e.g. the
        // clipboard on GNOME). Window creation still prefers Wayland.
        if matches!(d, Display::Wayland(_))
            && let Some(uid) = current_uid()
            && let Some(Display::X11(n)) = detect_in(&[], Path::new("/tmp/.X11-unix"), uid)
        {
            vars.push(("DISPLAY", format!(":{n}")));
        }
    }
    // The X authority belongs to one X server: fill it in only for the
    // display actually chosen (the one detected above, or the one the
    // environment names), and only when that display's server is the
    // session's own. A private server (e.g. an Xvfb test desktop) never
    // gets the desktop session's cookie.
    if !env_set("XAUTHORITY")
        && let Some(uid) = current_uid()
        && let Some(number) = vars
            .iter()
            .find(|(k, _)| *k == "DISPLAY")
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("DISPLAY").ok())
            .as_deref()
            .and_then(local_display_number)
    {
        let runtime = vars
            .iter()
            .find(|(k, _)| *k == "XDG_RUNTIME_DIR")
            .map(|(_, v)| PathBuf::from(v))
            .or_else(|| {
                std::env::var_os("XDG_RUNTIME_DIR")
                    .filter(|d| !d.is_empty())
                    .map(PathBuf::from)
            });
        if let Some(auth) = x11_authority(
            number,
            uid,
            Path::new("/proc"),
            Path::new("/tmp"),
            runtime.as_deref(),
        ) {
            vars.push(("XAUTHORITY", auth.display().to_string()));
        }
    }
    vars
}

/// The display number of a `DISPLAY` value naming a local X server
/// (`:N`, `:N.S` or `unix:N`). Remote and TCP displays (`host:N`, as set by
/// SSH forwarding) give `None`: their authority is not the session's.
fn local_display_number(display: &str) -> Option<u32> {
    let (host, rest) = display.rsplit_once(':')?;
    if !(host.is_empty() || host == "unix") {
        return None;
    }
    rest.split('.').next()?.parse().ok()
}

/// Upper bound on a `/proc/<pid>/cmdline` or lock file read.
const MAX_PROC_READ: u64 = 64 * 1024;

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_PROC_READ)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// The arguments of process `pid` under `proc_root`.
fn process_args(proc_root: &Path, pid: &str) -> Option<Vec<String>> {
    let bytes = read_bounded(&proc_root.join(pid).join("cmdline"))?;
    let args: Vec<String> = bytes
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    (!args.is_empty()).then_some(args)
}

/// The value of an X server's `-auth <file>` argument.
fn auth_arg(args: &[String]) -> Option<PathBuf> {
    let i = args.iter().position(|a| a == "-auth")?;
    args.get(i + 1).map(PathBuf::from)
}

/// Whether `args` start an X server (`Xorg`, `Xwayland`, `Xvfb`, ...).
fn is_x_server(args: &[String]) -> bool {
    args.first()
        .and_then(|a| Path::new(a).file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('X'))
}

/// The X authority file of local display `number`, if its server is one of
/// the user's own and uses one.
///
/// The server holding `<tmp>/.X<number>-lock` is asked first: an X server
/// names its file with `-auth` (no `-auth` means no access control, so
/// there is nothing to fill in). A Wayland compositor holds the lock for
/// the Xwayland it runs (GNOME, KDE): then the Xwayland process of that
/// display names the file, or, when the compositor starts Xwayland on
/// demand and has not yet, the session's file in its runtime directory is
/// the one it will pass. Only regular files owned by `uid` are returned.
fn x11_authority(
    number: u32,
    uid: u32,
    proc_root: &Path,
    tmp: &Path,
    runtime_dir: Option<&Path>,
) -> Option<PathBuf> {
    let owned = |p: PathBuf| owned_file(&p, uid).then_some(p);
    let lock = read_bounded(&tmp.join(format!(".X{number}-lock")))?;
    let holder = String::from_utf8_lossy(&lock).trim().to_string();
    if holder.is_empty() || !holder.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let args = process_args(proc_root, &holder)?;
    if let Some(auth) = auth_arg(&args) {
        return owned(auth);
    }
    if is_x_server(&args) || !owned_path(&proc_root.join(&holder), uid) {
        return None;
    }
    let display = format!(":{number}");
    for pid in sorted_names(proc_root) {
        if !pid.bytes().all(|b| b.is_ascii_digit()) || !owned_path(&proc_root.join(&pid), uid) {
            continue;
        }
        if let Some(args) = process_args(proc_root, &pid)
            && is_x_server(&args)
            && args.iter().skip(1).any(|a| *a == display)
        {
            return auth_arg(&args).and_then(owned);
        }
    }
    runtime_dir.and_then(|dir| find_xauthority(dir, uid))
}

/// The newest X authority file a desktop session keeps in its runtime
/// directory (GNOME/Mutter: `.mutter-Xwaylandauth.*`, KDE: `xauth_*`).
#[cfg(unix)]
fn find_xauthority(runtime_dir: &Path, uid: u32) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    sorted_names(runtime_dir)
        .into_iter()
        .filter(|n| n.starts_with(".mutter-Xwaylandauth.") || n.starts_with("xauth_"))
        .filter_map(|n| {
            let p = runtime_dir.join(n);
            let m = std::fs::metadata(&p).ok()?;
            (m.is_file() && m.uid() == uid).then(|| (m.modified().ok(), p))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

#[cfg(not(unix))]
fn find_xauthority(_runtime_dir: &Path, _uid: u32) -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn owned_file(path: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.uid() == uid)
}

#[cfg(not(unix))]
fn owned_file(_path: &Path, _uid: u32) -> bool {
    false
}

#[cfg(unix)]
fn owned_path(path: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|m| m.uid() == uid)
}

#[cfg(not(unix))]
fn owned_path(_path: &Path, _uid: u32) -> bool {
    false
}

#[cfg(unix)]
fn owned_dir(path: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == uid)
}

#[cfg(not(unix))]
fn owned_dir(_path: &Path, _uid: u32) -> bool {
    false
}

/// Exports `vars` for this process.
///
/// # Safety
///
/// Mutating the environment is only sound while no other thread can read
/// or write it (Rust 2024 marks `std::env::set_var` `unsafe` for this
/// reason). Call this at the very start of `main`, before spawning threads
/// or initializing anything that might (loggers, audio, GPU, RPC servers).
#[allow(unsafe_code)]
pub unsafe fn apply_env(vars: &[(&'static str, String)]) {
    for (key, value) in vars {
        // SAFETY: the caller guarantees the process is still
        // single-threaded, so no concurrent environment access can
        // observe the mutation.
        unsafe { std::env::set_var(key, value) };
    }
}

/// The message shown when no window can be opened at all.
pub fn no_display_message() -> String {
    "no desktop display found: no Wayland or X11 session for this user is running. \
     Start the program from a desktop session, or use the editor's --headless mode."
        .to_string()
}

/// Returns `true` if the environment names a display (after detection).
pub fn display_configured() -> bool {
    !cfg!(all(unix, not(target_os = "macos")))
        || env_set("DISPLAY")
        || env_set("WAYLAND_DISPLAY")
        || env_set("WAYLAND_SOCKET")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;

    fn uid_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().uid()
    }

    #[test]
    fn prefers_live_wayland_socket() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let x11 = dir.path().join("x11");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&x11).unwrap();
        let _l1 = UnixListener::bind(run.join("wayland-1")).unwrap();
        std::fs::write(run.join("wayland-1.lock"), "").unwrap();
        let _lx = UnixListener::bind(x11.join("X0")).unwrap();
        let uid = uid_of(&run);
        assert_eq!(
            detect_in(std::slice::from_ref(&run), &x11, uid),
            Some(Display::Wayland(run.join("wayland-1")))
        );
    }

    #[test]
    fn skips_stale_and_foreign_sockets_then_falls_back_to_x11() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let x11 = dir.path().join("x11");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&x11).unwrap();
        // A stale socket: bound, then the listener is dropped.
        drop(UnixListener::bind(run.join("wayland-0")).unwrap());
        // A regular file named like a socket.
        std::fs::write(run.join("wayland-2"), "").unwrap();
        let _l2 = UnixListener::bind(x11.join("X3")).unwrap();
        let _l1 = UnixListener::bind(x11.join("X1")).unwrap();
        let uid = uid_of(&run);
        assert_eq!(
            detect_in(std::slice::from_ref(&run), &x11, uid),
            Some(Display::X11(1))
        );
        // A live Wayland socket owned by someone else is ignored.
        let _l = UnixListener::bind(run.join("wayland-5")).unwrap();
        assert_eq!(
            detect_in(std::slice::from_ref(&run), &x11, uid.wrapping_add(1)),
            Some(Display::X11(1))
        );
    }

    #[test]
    fn nothing_found() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(detect_in(&[dir.path().to_path_buf()], dir.path(), 0), None);
        assert!(no_display_message().contains("--headless"));
    }

    #[test]
    fn session_env_only_proposes_missing_values() {
        // With the variables present (as in a normal desktop terminal) the
        // proposal never overrides them.
        for (k, _) in detect_session_env() {
            assert!(!env_set(k), "{k} is already set and must not be overridden");
        }
    }

    #[test]
    fn finds_session_xauthority() {
        let dir = tempfile::tempdir().unwrap();
        let uid = uid_of(dir.path());
        assert_eq!(find_xauthority(dir.path(), uid), None);
        std::fs::write(dir.path().join(".mutter-Xwaylandauth.ABC"), "cookie").unwrap();
        std::fs::write(dir.path().join("unrelated"), "x").unwrap();
        assert_eq!(
            find_xauthority(dir.path(), uid),
            Some(dir.path().join(".mutter-Xwaylandauth.ABC"))
        );
        assert_eq!(find_xauthority(dir.path(), uid.wrapping_add(1)), None);
    }

    /// A fake `/proc` entry for `pid` running `args`.
    fn fake_process(proc_root: &Path, pid: u32, args: &[&str]) {
        let dir = proc_root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let mut cmdline = args.join("\0");
        cmdline.push('\0');
        std::fs::write(dir.join("cmdline"), cmdline).unwrap();
    }

    #[test]
    fn local_display_numbers() {
        assert_eq!(local_display_number(":0"), Some(0));
        assert_eq!(local_display_number(":99.0"), Some(99));
        assert_eq!(local_display_number("unix:3"), Some(3));
        // SSH forwarding and other remote displays carry their own cookie.
        assert_eq!(local_display_number("localhost:10.0"), None);
        assert_eq!(local_display_number("host.example:0"), None);
        assert_eq!(local_display_number(""), None);
        assert_eq!(local_display_number(":x"), None);
    }

    #[test]
    fn xauthority_belongs_to_the_chosen_display() {
        let dir = tempfile::tempdir().unwrap();
        let (proc_root, tmp, run) = (
            dir.path().join("proc"),
            dir.path().join("tmp"),
            dir.path().join("run"),
        );
        for d in [&proc_root, &tmp, &run] {
            std::fs::create_dir_all(d).unwrap();
        }
        let uid = uid_of(&run);
        let session_auth = run.join(".mutter-Xwaylandauth.ABC");
        std::fs::write(&session_auth, "cookie").unwrap();
        let authority = |n| x11_authority(n, uid, &proc_root, &tmp, Some(&run));

        // GNOME: the compositor holds :0 and :1, its Xwayland serves :0.
        fake_process(&proc_root, 100, &["/usr/bin/gnome-shell", "--mode=ubuntu"]);
        fake_process(
            &proc_root,
            101,
            &[
                "/usr/bin/Xwayland",
                ":0",
                "-rootless",
                "-auth",
                session_auth.to_str().unwrap(),
            ],
        );
        std::fs::write(tmp.join(".X0-lock"), "       100\n").unwrap();
        std::fs::write(tmp.join(".X1-lock"), "       100\n").unwrap();
        assert_eq!(authority(0), Some(session_auth.clone()));
        // No Xwayland on :1 yet: the compositor starts one on demand with
        // the session's file.
        assert_eq!(authority(1), Some(session_auth.clone()));

        // A private test desktop (Xvfb without access control) gets nothing,
        // although the session's file is right there.
        fake_process(
            &proc_root,
            200,
            &["Xvfb", ":99", "-screen", "0", "800x600x24"],
        );
        std::fs::write(tmp.join(".X99-lock"), "200\n").unwrap();
        assert_eq!(authority(99), None);

        // An X server with its own file gets that file, not the session's.
        let own = dir.path().join("own.auth");
        std::fs::write(&own, "cookie").unwrap();
        fake_process(
            &proc_root,
            300,
            &["/usr/bin/Xorg", ":5", "-auth", own.to_str().unwrap()],
        );
        std::fs::write(tmp.join(".X5-lock"), "300").unwrap();
        assert_eq!(authority(5), Some(own));
        // ...unless that file is missing.
        fake_process(
            &proc_root,
            301,
            &["/usr/bin/Xorg", ":6", "-auth", "/nonexistent/auth"],
        );
        std::fs::write(tmp.join(".X6-lock"), "301").unwrap();
        assert_eq!(authority(6), None);

        // No server, a dead holder or a garbled lock: nothing.
        assert_eq!(authority(7), None);
        std::fs::write(tmp.join(".X8-lock"), "999").unwrap();
        assert_eq!(authority(8), None);
        std::fs::write(tmp.join(".X9-lock"), "../100").unwrap();
        assert_eq!(authority(9), None);
        // A compositor owned by someone else does not hand out our file.
        assert_eq!(
            x11_authority(1, uid.wrapping_add(1), &proc_root, &tmp, Some(&run)),
            None
        );
    }

    #[test]
    fn env_rendering() {
        assert_eq!(Display::X11(2).env(), ("DISPLAY", ":2".to_string()));
        assert_eq!(
            Display::Wayland(PathBuf::from("/run/user/1000/wayland-0")).to_string(),
            "WAYLAND_DISPLAY=/run/user/1000/wayland-0"
        );
    }
}
