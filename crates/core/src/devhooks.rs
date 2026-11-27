//! Test and measurement hooks read from environment variables. They exist only in debug
//! builds and in builds with the `devhooks` feature (the app's `soak` feature turns it on for
//! the soak and event tests); a release build ignores them.
//!
//! | Variable | Effect |
//! |---|---|
//! | `STINKSHOT_TEST_GPU_LOSS` | `N` destroys the GPU device while the Nth overlay paints, `idle:S` S seconds after start-up |
//! | `STINKSHOT_TEST_DISK_RESERVE_MB` | free space (MB) below which a recording stops for low disk |
//! | `STINKSHOT_TRIM_IDLE_SECS` | seconds idle before the working set is trimmed (0 turns it off) |
//! | `STINKSHOT_LOGO_CORES` | pretend the machine has this many cores for the About logo render |
//! | `STINKSHOT_LOGO_CACHE` | `off` disables the About logo's disk cache |
//! | `STINKSHOT_PSEUDO` | `1` forces pseudo-localization |
//!
//! Variables every build honors (not hooks): `STINKSHOT_PROFILE=<name>` runs a separate
//! profile with its own config, history, mutex and IPC window (`config::profile_suffix`), and
//! `STINKSHOT_LOG=debug|trace` raises the log level. `STINKSHOT_RESTART_AFTER` and
//! `STINKSHOT_GPU_RESTARTS` are set by the app itself when it restarts after a GPU loss.

/// Whether this build reads the hooks.
pub const ENABLED: bool = cfg!(any(debug_assertions, feature = "devhooks"));

/// The value of hook variable `name`, or None in a build without hooks.
pub fn var(name: &str) -> Option<String> {
    if ENABLED {
        std::env::var(name).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_follow_the_build() {
        // SAFETY: test-only variable that no other test reads.
        unsafe { std::env::set_var("STINKSHOT_DEVHOOKS_SELFTEST", "7") };
        let v = var("STINKSHOT_DEVHOOKS_SELFTEST");
        if ENABLED {
            assert_eq!(v.as_deref(), Some("7"));
        } else {
            assert_eq!(v, None);
        }
        assert_eq!(var("STINKSHOT_DEVHOOKS_UNSET_XYZ"), None);
    }
}
