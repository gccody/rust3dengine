//! Uploading an export to itch.io with butler, itch.io's command-line
//! uploader.
//!
//! Testers had a finished game and no idea how to get it to friends beyond
//! a zip. itch.io is where first games go, and butler is how it wants
//! builds: it uploads only what changed and keeps versions per channel
//! (`windows`, `linux`, `mac`). The editor offers it only when butler is
//! installed and logged in, and never handles credentials: butler keeps its
//! own login (`butler login`, once, in a terminal), and the editor only
//! checks that the credentials file exists (or `BUTLER_API_KEY` is set). An
//! upload runs `butler push <folder> <user>/<game>:<channel> --userversion
//! <version>` in the background ([`PushJob`]), its progress shown as butler
//! prints it. Nothing is uploaded unless the user asks.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use ember_runtime::export::ExportTarget;
use serde_json::{Value, json};

/// Longest itch.io user or game name accepted.
const MAX_NAME: usize = 64;
/// Lines of butler's output kept.
const MAX_LOG_LINES: usize = 200;

/// What the editor knows about butler on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ButlerStatus {
    /// The butler executable, if found.
    pub path: Option<PathBuf>,
    /// `butler version`'s first line.
    pub version: Option<String>,
    /// butler has credentials (`butler login` was run, or
    /// `BUTLER_API_KEY` is set).
    pub logged_in: bool,
}

impl ButlerStatus {
    /// Ready to upload?
    pub fn ready(&self) -> bool {
        self.path.is_some() && self.logged_in
    }

    /// What to do before uploading, in a sentence (`None` when ready).
    pub fn advice(&self) -> Option<String> {
        if self.path.is_none() {
            Some("To upload to itch.io from here, install butler (itch.io/docs/butler) and run `butler login` once in a terminal. Or upload the zip on your game's itch.io page.".into())
        } else if !self.logged_in {
            Some("butler is installed but not logged in: run `butler login` once in a terminal (butler keeps the login; Ember never sees it).".into())
        } else {
            None
        }
    }

    /// JSON for RPC clients.
    pub fn to_json(&self) -> Value {
        json!({
            "installed": self.path.is_some(),
            "path": self.path.as_ref().map(|p| p.display().to_string()),
            "version": self.version,
            "logged_in": self.logged_in,
            "ready": self.ready(),
            "advice": self.advice(),
        })
    }
}

/// The executable's file name.
fn exe_name() -> &'static str {
    if cfg!(windows) {
        "butler.exe"
    } else {
        "butler"
    }
}

/// Where butler may be: on `PATH`, or where the itch app installs it.
/// `env` reads environment variables (separate for tests).
pub fn butler_candidates(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = env("PATH")
        .map(|p| {
            std::env::split_paths(&OsString::from(p))
                .map(|d| d.join(exe_name()))
                .collect()
        })
        .unwrap_or_default();
    let home = env("HOME")
        .or_else(|| env("USERPROFILE"))
        .map(PathBuf::from);
    if cfg!(windows) {
        if let Some(appdata) = env("APPDATA") {
            out.push(PathBuf::from(appdata).join("itch/apps/butler/butler.exe"));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(h) = &home {
            out.push(h.join("Library/Application Support/itch/apps/butler/butler"));
        }
    } else {
        let config = env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        if let Some(c) = config {
            out.push(c.join("itch/apps/butler/butler"));
        }
    }
    out
}

/// Where butler keeps its credentials after `butler login`.
pub fn credentials_path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if cfg!(windows) {
        env("USERPROFILE").map(|h| PathBuf::from(h).join(".config/itch/butler_creds"))
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/itch/butler_creds"))
    } else {
        env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|c| c.join("itch/butler_creds"))
    }
}

/// Looks for butler and its login (runs `butler version`, a local command).
pub fn butler_status() -> ButlerStatus {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let path = butler_candidates(&env).into_iter().find(|p| p.is_file());
    let version = path.as_ref().and_then(|p| {
        let out = Command::new(p)
            .arg("version")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        // butler prints its version on stderr.
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        text.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| l.chars().take(120).collect())
    });
    let logged_in =
        env("BUTLER_API_KEY").is_some() || credentials_path(&env).is_some_and(|p| p.is_file());
    ButlerStatus {
        path,
        version,
        logged_in,
    }
}

/// The itch.io channel of a target (itch.io recognises the platform from
/// these names).
pub fn channel(target: ExportTarget) -> &'static str {
    match target {
        ExportTarget::Windows => "windows",
        ExportTarget::Linux => "linux",
        ExportTarget::MacOs => "mac",
    }
}

/// Checks an itch.io project, `user/game` (as in its URL,
/// `user.itch.io/game`); returns it trimmed and lowercased.
///
/// # Errors
/// Anything else, with what is expected.
pub fn check_project(text: &str) -> Result<String, String> {
    let text = text.trim().trim_matches('/').to_ascii_lowercase();
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= MAX_NAME
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    match text.split_once('/') {
        Some((user, game)) if valid(user) && valid(game) => Ok(format!("{user}/{game}")),
        _ => Err(format!(
            "`{text}` is not an itch.io project: type it as your-name/your-game (from its address, your-name.itch.io/your-game)"
        )),
    }
}

/// butler's arguments to push `folder` to `project` on `channel`.
pub fn push_args(folder: &Path, project: &str, channel: &str, version: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "push".into(),
        folder.as_os_str().to_owned(),
        format!("{project}:{channel}").into(),
    ];
    let version: String = version.trim().chars().filter(|c| !c.is_control()).collect();
    if !version.is_empty() {
        args.push("--userversion".into());
        args.push(version.into());
    }
    args
}

/// An upload running in the background.
#[derive(Debug)]
pub struct PushJob {
    /// The folder being uploaded.
    pub folder: PathBuf,
    /// `user/game:channel`.
    pub destination: String,
    /// The result was announced.
    pub reported: bool,
    log: Arc<Mutex<Vec<String>>>,
    slot: Arc<OnceLock<Result<(), String>>>,
}

impl PushJob {
    /// Starts `butler push` (see [`push_args`]).
    pub fn start(
        butler: &Path,
        folder: PathBuf,
        project: &str,
        channel: &str,
        version: &str,
    ) -> PushJob {
        let log = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::new(OnceLock::new());
        let destination = format!("{project}:{channel}");
        let args = push_args(&folder, project, channel, version);
        let child = Command::new(butler)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match child {
            Err(e) => {
                let _ = slot.set(Err(format!("cannot start butler: {e}")));
            }
            Ok(mut child) => {
                let (lines, done) = (Arc::clone(&log), Arc::clone(&slot));
                let stdout = child.stdout.take();
                let stderr = child.stderr.take();
                let spawned = std::thread::Builder::new()
                    .name("butler-push".into())
                    .spawn(move || {
                        let err_lines = Arc::clone(&lines);
                        let err =
                            stderr.map(|e| std::thread::spawn(move || collect(e, &err_lines)));
                        if let Some(o) = stdout {
                            collect(o, &lines);
                        }
                        if let Some(t) = err {
                            let _ = t.join();
                        }
                        let r =
                            match child.wait() {
                                Ok(s) if s.success() => Ok(()),
                                Ok(s) => Err(last_line(&lines)
                                    .unwrap_or_else(|| format!("butler failed ({s})"))),
                                Err(e) => Err(format!("butler: {e}")),
                            };
                        let _ = done.set(r);
                    });
                if let Err(e) = spawned {
                    let _ = slot.set(Err(format!("cannot watch butler: {e}")));
                }
            }
        }
        PushJob {
            folder,
            destination,
            reported: false,
            log,
            slot,
        }
    }

    /// The result once butler has finished.
    pub fn result(&self) -> Option<&Result<(), String>> {
        self.slot.get()
    }

    /// The last thing butler printed.
    pub fn progress(&self) -> Option<String> {
        last_line(&self.log)
    }
}

/// Reads butler's output into `lines` (progress lines end in `\r`).
fn collect(from: impl Read, lines: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(from);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        let text = String::from_utf8_lossy(&buf);
        for part in text.split('\r') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Ok(mut l) = lines.lock() {
                l.push(part.chars().take(300).collect());
                let extra = l.len().saturating_sub(MAX_LOG_LINES);
                l.drain(..extra);
            }
        }
        buf.clear();
    }
}

fn last_line(lines: &Mutex<Vec<String>>) -> Option<String> {
    lines.lock().ok().and_then(|l| l.last().cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn projects_are_checked_like_itch_addresses() {
        assert_eq!(
            check_project(" Slime/slime-quest/ "),
            Ok("slime/slime-quest".into())
        );
        for bad in [
            "",
            "slime",
            "slime/",
            "/game",
            "a/b/c",
            "sl ime/game",
            "slime/gäme",
        ] {
            assert!(check_project(bad).is_err(), "{bad:?}");
        }
        assert!(check_project(&format!("a/{}", "x".repeat(MAX_NAME + 1))).is_err());
    }

    #[test]
    fn push_arguments_name_the_channel_and_version() {
        let args = push_args(
            Path::new("/out/windows"),
            "slime/quest",
            "windows",
            " 1.2\n",
        );
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into()).collect();
        assert_eq!(
            args,
            [
                "push",
                "/out/windows",
                "slime/quest:windows",
                "--userversion",
                "1.2"
            ]
        );
        let args = push_args(Path::new("/out"), "a/b", "mac", "");
        assert_eq!(args.len(), 3, "no empty version");
        assert_eq!(channel(ExportTarget::MacOs), "mac");
        assert_eq!(channel(ExportTarget::Linux), "linux");
    }

    #[test]
    fn butler_is_looked_for_on_the_path_and_where_the_itch_app_puts_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = std::env::join_paths([dir.path().join("bin")]).unwrap();
        let path = path.to_string_lossy().into_owned();
        let home = dir.path().display().to_string();
        let vars = [
            ("PATH", path.as_str()),
            ("HOME", home.as_str()),
            ("USERPROFILE", home.as_str()),
            ("APPDATA", home.as_str()),
        ];
        let env = env_of(&vars);
        let c = butler_candidates(&env);
        assert_eq!(c[0], dir.path().join("bin").join(exe_name()));
        assert!(
            c.iter().any(|p| p.to_string_lossy().contains("itch")),
            "{c:?}"
        );
        let creds = credentials_path(&env).unwrap();
        assert!(creds.ends_with("butler_creds") && creds.starts_with(dir.path()));
    }

    #[test]
    fn the_status_says_what_to_do() {
        let none = ButlerStatus {
            path: None,
            version: None,
            logged_in: false,
        };
        assert!(none.advice().unwrap().contains("install butler"));
        assert!(!none.ready());
        let out = ButlerStatus {
            path: Some("/bin/butler".into()),
            ..none.clone()
        };
        assert!(out.advice().unwrap().contains("butler login"));
        let ready = ButlerStatus {
            logged_in: true,
            ..out
        };
        assert!(ready.ready() && ready.advice().is_none());
        assert_eq!(ready.to_json()["ready"], true);
    }

    #[cfg(unix)]
    #[test]
    fn a_push_runs_butler_and_reports_its_output() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // A stand-in butler that echoes its arguments, then fails or not.
        let fake = dir.path().join("butler");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho \"pushing $2 to $3\"\nprintf 'step 1\\rstep 2\\r' >&2\nexit $([ \"$3\" = \"a/b:linux\" ] && echo 0 || echo 3)\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let wait = |job: &PushJob| {
            let start = std::time::Instant::now();
            while job.result().is_none() {
                assert!(start.elapsed().as_secs() < 30, "butler never finished");
                std::thread::yield_now();
            }
        };
        let ok = PushJob::start(&fake, dir.path().to_path_buf(), "a/b", "linux", "1.0");
        wait(&ok);
        assert_eq!(ok.result(), Some(&Ok(())));
        assert_eq!(ok.destination, "a/b:linux");
        let failed = PushJob::start(&fake, dir.path().to_path_buf(), "a/b", "mac", "1.0");
        wait(&failed);
        assert!(failed.result().unwrap().is_err());
        let missing = PushJob::start(
            &dir.path().join("nope"),
            dir.path().into(),
            "a/b",
            "mac",
            "",
        );
        assert!(
            missing
                .result()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("cannot start")
        );
    }
}
