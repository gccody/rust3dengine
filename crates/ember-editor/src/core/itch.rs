//! Uploading an export to itch.io with butler, itch.io's command-line
//! uploader.
//!
//! Testers had a finished game and no idea how to get it to friends beyond
//! a zip. itch.io is where first games go, and butler is how it wants
//! builds: it uploads only what changed and keeps versions per channel
//! (`windows`, `linux`, `mac`). The editor offers it when butler is
//! installed and has a login: butler's own (`butler login`, once, in a
//! terminal; the editor only checks that the credentials file exists),
//! `BUTLER_API_KEY` in the environment, or an itch.io API key pasted into
//! the export result page. A pasted key is kept in the project, in
//! [`KEY_FILE`] (readable by the user only, listed in a `.gitignore` next to
//! it so it is never committed, and left out of exports like everything
//! under `.ember/`), and handed to butler as `BUTLER_API_KEY`; it is never
//! logged or shown again. An upload runs `butler push <folder>
//! <user>/<game>:<channel> --userversion <version>` in the background
//! ([`PushJob`]), its progress shown as butler prints it. Nothing is
//! uploaded unless the user asks.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use ember_runtime::export::ExportTarget;
use serde_json::{Value, json};

/// Longest itch.io user or game name accepted.
const MAX_NAME: usize = 64;
/// Where a pasted itch.io API key is kept, relative to the project folder.
pub const KEY_FILE: &str = ".ember/itch_api_key";
/// Longest API key accepted (itch.io keys are about 40 characters).
const MAX_KEY: usize = 256;
/// Lines of butler's output kept.
const MAX_LOG_LINES: usize = 200;

/// What the editor knows about butler on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ButlerStatus {
    /// The butler executable, if found.
    pub path: Option<PathBuf>,
    /// `butler version`'s first line.
    pub version: Option<String>,
    /// butler has credentials (`butler login` was run, `BUTLER_API_KEY` is
    /// set, or the project has a saved API key).
    pub logged_in: bool,
    /// The project has a saved API key ([`KEY_FILE`]).
    pub project_key: bool,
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
            Some("butler needs your itch.io login: paste an API key below (itch.io → Settings → API keys → Generate new API key), or run `butler login` once in a terminal.".into())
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
            "project_key": self.project_key,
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

/// Checks a pasted itch.io API key; returns it trimmed.
///
/// # Errors
/// An empty, overlong or multi-word key.
pub fn check_key(key: &str) -> Result<String, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("paste the API key from itch.io → Settings → API keys".into());
    }
    if key.len() > MAX_KEY || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err("that is not an itch.io API key (one word of letters and digits)".into());
    }
    Ok(key.to_string())
}

/// The API key saved in the project at `project_dir`, if any.
pub fn saved_key(project_dir: &Path) -> Option<String> {
    let path = project_dir.join(KEY_FILE);
    if std::fs::metadata(&path).ok()?.len() > MAX_KEY as u64 + 2 {
        return None;
    }
    check_key(&std::fs::read_to_string(path).ok()?).ok()
}

/// Saves (or with `None`, forgets) the project's API key: [`KEY_FILE`],
/// readable by the user only, with a `.gitignore` next to it that keeps it
/// out of version control.
///
/// # Errors
/// An invalid key, or the file cannot be written or removed.
pub fn save_key(project_dir: &Path, key: Option<&str>) -> Result<(), String> {
    let path = project_dir.join(KEY_FILE);
    let Some(key) = key else {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot forget the API key: {e}")),
        };
    };
    let key = check_key(key)?;
    let dir = path.parent().unwrap_or(project_dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot save the API key: {e}"))?;
    let name = Path::new(KEY_FILE)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ignore = dir.join(".gitignore");
    let listed = std::fs::read_to_string(&ignore)
        .is_ok_and(|t| t.lines().any(|l| l.trim() == name || l.trim() == "*"));
    if !listed {
        let mut text = std::fs::read_to_string(&ignore).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("{name}\n"));
        ember_runtime::core::fsutil::atomic_write(&ignore, text.as_bytes())
            .map_err(|e| format!("cannot save the API key: {e}"))?;
    }
    ember_runtime::core::fsutil::atomic_write_with(&path, |file| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        std::io::Write::write_all(file, key.as_bytes())
    })
    .map_err(|e| format!("cannot save the API key: {e}"))
}

/// Looks for butler and its login (runs `butler version`, a local command);
/// with `project_dir`, a key saved in that project counts as a login.
pub fn butler_status(project_dir: Option<&Path>) -> ButlerStatus {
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
    let project_key = project_dir.is_some_and(|d| saved_key(d).is_some());
    let logged_in = project_key
        || env("BUTLER_API_KEY").is_some()
        || credentials_path(&env).is_some_and(|p| p.is_file());
    ButlerStatus {
        path,
        version,
        logged_in,
        project_key,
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
    /// Starts `butler push` (see [`push_args`]); with `api_key`, butler logs
    /// in with it (as `BUTLER_API_KEY`) instead of its own login.
    pub fn start(
        butler: &Path,
        folder: PathBuf,
        project: &str,
        channel: &str,
        version: &str,
        api_key: Option<&str>,
    ) -> PushJob {
        let log = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::new(OnceLock::new());
        let destination = format!("{project}:{channel}");
        let args = push_args(&folder, project, channel, version);
        let mut command = Command::new(butler);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(key) = api_key {
            command.env("BUTLER_API_KEY", key);
        }
        let child = command.spawn();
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

    /// How far the upload is (0–1), from the last percentage butler printed.
    pub fn fraction(&self) -> Option<f32> {
        let lines = self.log.lock().ok()?;
        lines.iter().rev().find_map(|l| percent_in(l))
    }

    /// JSON for RPC clients: {destination, folder, running, ok, error,
    /// progress, fraction}.
    pub fn to_json(&self) -> Value {
        let result = self.result();
        json!({
            "destination": self.destination,
            "folder": self.folder.display().to_string(),
            "running": result.is_none(),
            "ok": result.map(Result::is_ok),
            "error": result.and_then(|r| r.as_ref().err()),
            "progress": self.progress(),
            "fraction": self.fraction(),
        })
    }
}

/// The last percentage in a line of butler's output (`▐▓▓▓░░▌ 42.10% @ 1.2 MiB/s`).
fn percent_in(line: &str) -> Option<f32> {
    let end = line.rfind('%')?;
    let start = line[..end]
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map_or(0, |i| i + 1);
    let v: f32 = line[start..end].parse().ok()?;
    (0.0..=100.0).contains(&v).then_some(v / 100.0)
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

impl crate::core::EditorCore {
    /// Whether exports of this project can be uploaded to itch.io (a key
    /// saved in the project counts as butler's login).
    pub fn itch_status(&self) -> ButlerStatus {
        butler_status(Some(&self.project_dir))
    }

    /// Saves (or with `None`, forgets) the project's itch.io API key (see
    /// [`save_key`]).
    ///
    /// # Errors
    /// An invalid key, or the file cannot be written.
    pub fn set_itch_key(&mut self, key: Option<&str>) -> crate::core::EditorResult<()> {
        save_key(&self.project_dir, key).map_err(crate::core::EditorError::Invalid)?;
        let msg = if key.is_some() {
            "Saved the itch.io API key in this project (.ember/itch_api_key, kept out of version control)"
        } else {
            "Forgot the project's itch.io API key"
        };
        self.log.info("editor", msg);
        Ok(())
    }

    /// Starts uploading the exported game in `folder` (built for `target`)
    /// to the itch.io `project` (`user/game`), on the target's channel,
    /// versioned with the project's version. One upload at a time. `status`
    /// is butler as already found (the result page looks once); `None`
    /// looks now.
    ///
    /// # Errors
    /// butler missing or without a login, an upload already running, an
    /// invalid project or a folder that does not exist.
    pub fn start_itch_push(
        &mut self,
        folder: &Path,
        project: &str,
        target: ExportTarget,
        status: Option<&ButlerStatus>,
    ) -> crate::core::EditorResult<&PushJob> {
        use crate::core::EditorError::Invalid;
        if self
            .itch_push
            .as_ref()
            .is_some_and(|j| j.result().is_none())
        {
            return Err(Invalid("an itch.io upload is already running".into()));
        }
        let project = check_project(project).map_err(Invalid)?;
        if !folder.is_dir() {
            return Err(Invalid(format!(
                "{} is not an exported game's folder",
                folder.display()
            )));
        }
        let status = match status {
            Some(s) => s.clone(),
            None => self.itch_status(),
        };
        let butler = match (&status.path, status.advice()) {
            (Some(path), None) => path.clone(),
            (_, advice) => return Err(Invalid(advice.unwrap_or_default())),
        };
        let key = saved_key(&self.project_dir);
        let job = PushJob::start(
            &butler,
            folder.to_path_buf(),
            &project,
            channel(target),
            &self.manifest.version,
            key.as_deref(),
        );
        self.log.info(
            "editor",
            format!("Uploading to itch.io ({})…", job.destination),
        );
        Ok(self.itch_push.insert(job))
    }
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
            project_key: false,
        };
        assert!(none.advice().unwrap().contains("install butler"));
        assert!(!none.ready());
        let out = ButlerStatus {
            path: Some("/bin/butler".into()),
            ..none.clone()
        };
        let advice = out.advice().unwrap();
        assert!(
            advice.contains("API key") && advice.contains("butler login"),
            "{advice}"
        );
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
        let ok = PushJob::start(&fake, dir.path().to_path_buf(), "a/b", "linux", "1.0", None);
        wait(&ok);
        assert_eq!(ok.result(), Some(&Ok(())));
        assert_eq!(ok.destination, "a/b:linux");
        assert_eq!(ok.to_json()["ok"], true);
        let failed = PushJob::start(&fake, dir.path().to_path_buf(), "a/b", "mac", "1.0", None);
        wait(&failed);
        assert!(failed.result().unwrap().is_err());
        let missing = PushJob::start(
            &dir.path().join("nope"),
            dir.path().into(),
            "a/b",
            "mac",
            "",
            None,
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

    #[cfg(unix)]
    #[test]
    fn a_pasted_key_is_kept_in_the_project_and_handed_to_butler() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(saved_key(dir.path()), None);
        assert!(save_key(dir.path(), Some("  ")).is_err());
        assert!(save_key(dir.path(), Some("two words")).is_err());
        save_key(dir.path(), Some(" abcDEF123 \n")).unwrap();
        assert_eq!(saved_key(dir.path()).as_deref(), Some("abcDEF123"));
        let file = dir.path().join(KEY_FILE);
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "readable by the user only");
        let ignore = std::fs::read_to_string(dir.path().join(".ember/.gitignore")).unwrap();
        assert_eq!(ignore, "itch_api_key\n", "never committed");
        // Saving again does not list it twice.
        save_key(dir.path(), Some("other")).unwrap();
        let ignore = std::fs::read_to_string(dir.path().join(".ember/.gitignore")).unwrap();
        assert_eq!(ignore.matches("itch_api_key").count(), 1);
        // The key counts as a login, and butler gets it.
        assert!(butler_status(Some(dir.path())).project_key);
        let fake = dir.path().join("butler");
        std::fs::write(&fake, "#!/bin/sh\necho \"key=$BUTLER_API_KEY 12.5%\"\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let key = saved_key(dir.path());
        let job = PushJob::start(&fake, dir.path().into(), "a/b", "linux", "", key.as_deref());
        let start = std::time::Instant::now();
        while job.result().is_none() {
            assert!(start.elapsed().as_secs() < 30, "butler never finished");
            std::thread::yield_now();
        }
        assert_eq!(job.progress().as_deref(), Some("key=other 12.5%"));
        assert_eq!(job.fraction(), Some(0.125));
        save_key(dir.path(), None).unwrap();
        assert_eq!(saved_key(dir.path()), None);
        assert!(!butler_status(Some(dir.path())).project_key);
        save_key(dir.path(), None).unwrap();
    }

    #[test]
    fn progress_is_read_from_butlers_percentages() {
        assert_eq!(percent_in("▐▓▓░░▌ 42.50% @ 1.2 MiB/s"), Some(0.425));
        assert_eq!(percent_in("100%"), Some(1.0));
        assert_eq!(percent_in("no number here"), None);
        assert_eq!(percent_in("250%"), None);
    }
}
