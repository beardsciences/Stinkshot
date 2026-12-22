//! System event types and the instance-to-instance argument encoding, shared by every
//! backend.

// The argument encoding is only used by the Windows IPC window so far.
#![cfg_attr(not(windows), allow(dead_code))]

pub(crate) fn encode_args(args: &[String]) -> Vec<u8> {
    args.join("\0").into_bytes()
}

pub(crate) fn decode_args(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    String::from_utf8_lossy(bytes)
        .split('\0')
        .map(str::to_owned)
        .collect()
}

/// Whether two exe paths name the same file: both resolved on disk when they can be
/// (8.3 names, links, `\\?\` prefixes), compared without case.
pub(crate) fn same_exe_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    let key = |p: &std::path::Path| -> String {
        let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let s = p.to_string_lossy().replace('/', "\\");
        let s = s
            .strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| s.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or(s);
        s.to_lowercase()
    };
    key(a) == key(b)
}

/// A system event after which the cached capture session is likely invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// The session was unlocked or reconnected to the console (left the secure desktop).
    Unlock,
    /// A display was added, removed, or changed mode.
    DisplayChange,
    /// Resumed from sleep or hibernation.
    Resume,
    /// Windows is shutting down, restarting or signing the user out (`WM_ENDSESSION` with
    /// the session really ending). The end-session handler has already run.
    EndSession,
}

/// What the running instance said to `send_to_running_instance`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forwarded {
    /// It has the arguments.
    Taken,
    /// It is closing (`refuse_forwarded`), so it does nothing with them.
    Closing,
    /// No instance of this exe answered.
    NoAnswer,
}

/// Step of a Windows shutdown, restart or sign-out, passed to the handler set with
/// `set_end_session_handler`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndSessionPhase {
    /// `WM_QUERYENDSESSION`: the session is about to end (it can still be cancelled). Start
    /// finishing work here and return true when that needs time: Windows is then given the
    /// handler's reason text and waits instead of ending the process after a few seconds.
    Query,
    /// `WM_ENDSESSION`, session ending: the last chance to do exit work, synchronously. The
    /// process may be ended as soon as the handler returns.
    End,
    /// `WM_ENDSESSION`, the shutdown was cancelled: keep running.
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_roundtrip() {
        let a = vec!["region".to_string(), "--delay".to_string(), "3".to_string()];
        assert_eq!(decode_args(&encode_args(&a)), a);
        assert!(decode_args(&encode_args(&[])).is_empty());
    }

    #[test]
    fn exe_paths_compare_by_file() {
        use std::path::Path;
        let exe = std::env::current_exe().unwrap();
        assert!(same_exe_path(&exe, &exe));
        let upper = std::path::PathBuf::from(exe.to_string_lossy().to_uppercase());
        if cfg!(windows) {
            assert!(same_exe_path(&exe, &upper));
        }
        let other = exe.with_file_name("not-stinkshot.exe");
        assert!(!same_exe_path(&exe, &other));
        // Paths that do not exist fall back to text, prefix and case aside.
        assert!(same_exe_path(
            Path::new(r"\\?\Z:\nope\Stinkshot.exe"),
            Path::new(r"z:\NOPE\stinkshot.exe")
        ));
        assert!(!same_exe_path(
            Path::new(r"Z:\nope\stinkshot.exe"),
            Path::new(r"Z:\other\stinkshot.exe")
        ));
    }
}
