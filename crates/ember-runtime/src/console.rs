//! Text output from Windows GUI programs started in a terminal.
//!
//! Release builds of `ember-player` use the Windows GUI subsystem, so a game
//! started from Explorer does not open a console window behind itself. Such
//! a program starts without a console and without standard output: run from
//! `cmd.exe` or PowerShell, `ember-player --version` would print nothing.
//! [`attach_parent_console`] attaches the process to the console of the
//! program that started it (the terminal), after which `println!` reaches
//! it. Only the command-line paths (`--version`, `--help`, errors before a
//! window opens) call it: a game launched from a terminal must not tie its
//! lifetime or output to that console.
//!
//! Output that was redirected (`ember-player --version > v.txt`, or a pipe)
//! already has valid standard handles, which attaching leaves as they are.
//! The terminal does not wait for GUI programs, so in `cmd.exe` the prompt
//! comes back before the text appears; `start /wait ember-player --version`
//! or a pipe (`| more`) keeps it in order.
//!
//! This is one of the engine's few `unsafe` calls (listed in AGENTS.md): a
//! single Win32 call taking a plain integer, isolated here.

/// Attaches this process to its parent's console, if it has none yet and
/// the parent has one. Returns whether the process is now attached. Does
/// nothing (and returns `false`) outside Windows.
pub fn attach_parent_console() -> bool {
    imp::attach_parent_console()
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

    #[allow(unsafe_code)]
    pub(super) fn attach_parent_console() -> bool {
        // SAFETY: `AttachConsole` takes a process id by value and touches no
        // memory of ours; `ATTACH_PARENT_PROCESS` is the documented
        // sentinel for "the parent's console". It fails harmlessly (returns
        // 0) when the process already has a console or the parent has none.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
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
        // A test process already has a console (or standard handles):
        // attaching again fails on Windows and is a no-op elsewhere. The
        // GUI-subsystem case is checked under Wine
        // (`tests/windows_player.rs`).
        assert!(!super::attach_parent_console());
    }
}
