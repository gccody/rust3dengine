//! Text output from Windows GUI programs started in a terminal.
//!
//! Release builds of `ember-player` use the Windows GUI subsystem, so a game
//! started from Explorer does not open a console window behind itself. Such
//! a program starts without a console, and a terminal gives it no standard
//! handles for its own console: run from `cmd.exe` or PowerShell,
//! `ember-player --version` would print nothing. [`attach_parent_console`]
//! attaches the process to the console of the program that started it (the
//! terminal), after which `println!` reaches it. Only the command-line paths
//! (`--version`, `--help`, errors before a window opens) call it: a game
//! launched from a terminal must not tie its lifetime or output to that
//! console.
//!
//! Output that was redirected (`ember-player --version > v.txt`, a pipe, or
//! the pipes of a program that runs the player and reads its output, such
//! as an SSH session without a terminal) arrives as valid file or pipe
//! handles. Windows' `AttachConsole` replaces all three standard handles
//! with the console's, which would send that output to the console instead
//! (or into a hidden one, nowhere); so redirected handles are put back after
//! attaching, and when standard output and error are both redirected the
//! process does not attach at all. Checked on Windows 11 24H2 in `cmd.exe`
//! and PowerShell, interactively (a console handle-less GUI process, which
//! attaches) and redirected (`tests/windows_player.rs`).
//!
//! The terminal does not wait for GUI programs, so in `cmd.exe` the prompt
//! comes back before the text appears; `start /wait ember-player --version`
//! or a pipe (`| more`) keeps it in order. PowerShell waits when the output
//! is piped (`| Out-String`).
//!
//! This is one of the engine's few `unsafe` modules (listed in AGENTS.md):
//! Win32 calls on plain integers and handle values, isolated here.

/// Attaches this process to its parent's console, if it has none yet, the
/// parent has one and the output is not already redirected; standard
/// handles that point to a file or pipe stay as they are. Returns whether
/// the process is now attached. Does nothing (and returns `false`) outside
/// Windows.
pub fn attach_parent_console() -> bool {
    imp::attach_parent_console()
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };

    /// Standard input, output and error.
    const STREAMS: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

    /// The process's standard handle for `stream` (null when it has none).
    #[allow(unsafe_code)]
    fn std_handle(stream: STD_HANDLE) -> HANDLE {
        // SAFETY: `GetStdHandle` takes a constant by value and only reads
        // the process parameters; it returns null or INVALID_HANDLE_VALUE
        // when there is no usable handle.
        unsafe { GetStdHandle(stream) }
    }

    /// Whether `handle` is a file or pipe: output someone redirected.
    #[allow(unsafe_code)]
    fn redirected(handle: HANDLE) -> bool {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `GetFileType` only queries the handle (one of this
        // process's standard handles, passed by value) and returns
        // FILE_TYPE_UNKNOWN for anything that is not a valid handle.
        let kind = unsafe { GetFileType(handle) };
        kind == FILE_TYPE_DISK || kind == FILE_TYPE_PIPE
    }

    #[allow(unsafe_code)]
    pub(super) fn attach_parent_console() -> bool {
        let saved = STREAMS.map(std_handle);
        let keep = saved.map(redirected);
        if keep[1] && keep[2] {
            // Output and errors already go somewhere readable.
            return false;
        }
        // SAFETY: `AttachConsole` takes a process id by value and touches no
        // memory of ours; `ATTACH_PARENT_PROCESS` is the documented
        // sentinel for "the parent's console". It fails harmlessly (returns
        // 0) when the process already has a console or the parent has none.
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
            return false;
        }
        for ((stream, handle), keep) in STREAMS.into_iter().zip(saved).zip(keep) {
            if keep {
                // SAFETY: puts back the handle value this process had a
                // moment ago (still open: attaching replaces the standard
                // handles without closing them); `SetStdHandle` stores it
                // in the process parameters and touches no memory of ours.
                unsafe { SetStdHandle(stream, handle) };
            }
        }
        true
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn attach_parent_console() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn attaching_is_harmless() {
        // A test process already has a console or redirected standard
        // handles (cargo's pipes): attaching again fails or is skipped on
        // Windows and is a no-op elsewhere. A GUI-subsystem player is
        // checked in `tests/windows_player.rs` (on Windows, and under Wine).
        assert!(!super::attach_parent_console());
    }
}
