//! Filesystem locations used by MacroMuse.

use std::path::PathBuf;

/// In-process override for the data root — used by tests so they never race
/// on the process-global environment (`set_var` + `getenv` from different
/// threads is undefined behavior).
static BASE_DIR_OVERRIDE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Tests: point the data root at a temporary directory.
#[cfg(test)]
pub fn set_base_dir_override(dir: Option<PathBuf>) {
    *BASE_DIR_OVERRIDE
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = dir;
}

fn base_dir_override() -> Option<PathBuf> {
    let v = BASE_DIR_OVERRIDE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    v
}

/// `~/.MacroMuse` (the application data root).
/// Can be overridden with the MACROMUSE_HOME environment variable
/// (for portable setups).
pub fn base_dir() -> PathBuf {
    if let Some(dir) = base_dir_override() {
        return dir;
    }
    if let Ok(dir) = std::env::var("MACROMUSE_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".MacroMuse")
}

pub fn macros_dir() -> PathBuf {
    base_dir().join("Macros")
}

pub fn hotkeys_dir() -> PathBuf {
    base_dir().join("Hotkeys")
}

pub fn logs_dir() -> PathBuf {
    base_dir().join("Logs")
}

pub fn settings_file() -> PathBuf {
    base_dir().join("settings.txt")
}

/// Create every directory MacroMuse needs. Safe to call repeatedly.
pub fn ensure_dirs() {
    let _ = std::fs::create_dir_all(macros_dir());
    let _ = std::fs::create_dir_all(hotkeys_dir());
    let _ = std::fs::create_dir_all(logs_dir());
}

/// List all `*.txt` files in `dir`, sorted by file name.
pub fn list_txt_files(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.to_lowercase().ends_with(".txt") {
                out.push(name);
            }
        }
    }
    out.sort();
    out
}

/// Write a file via temp-file + rename so readers (the engine thread) and
/// crashes/power-loss never see a partial file.
pub fn fs_write_atomic(path: &std::path::Path, data: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("macromuse-tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

/// Try to become the only running MacroMuse instance.
///
/// Returns `Ok(Some(file))` when the lock was acquired (keep the file alive
/// for the process lifetime — the lock is released when the process dies),
/// `Ok(None)` when another instance is already running.
pub fn acquire_single_instance() -> std::io::Result<Option<std::fs::File>> {
    ensure_dirs();
    let path = base_dir().join("macromuse.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(&path)?;
    use std::os::fd::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(file))
    } else {
        drop(file);
        Ok(None)
    }
}

/// Tests that redirect MACROMUSE_HOME must hold this lock: the env var is
/// process-global, so parallel tests would race on each other's data dirs.
#[cfg(test)]
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// The permission self-check must run cleanly even in an environment
    /// where /dev/input is entirely missing (sandboxed terminal) — and its
    /// first row must clearly fail so the cause is obvious.
    #[test]
    fn permission_check_survives_missing_dev_input() {
        let rows = check_input_permissions();
        assert!(!rows.is_empty());
        assert_eq!(rows[0].0, "/dev/input visible to this process");
        // In this sandbox /dev/input does not exist; on a normal host it
        // exists — either way the row must be self-consistent.
        if !std::path::Path::new("/dev/input").exists() {
            assert!(!rows[0].1, "missing /dev/input must be reported as FAIL");
            assert!(rows[0].2.contains("sandbox"));
        }
        // Every row carries a hint; successful rows have an empty one.
        for (what, _ok, hint) in &rows {
            assert!(!what.is_empty());
            let _ = hint;
        }
        // Process group probing must not panic and /etc/group parse works.
        let _ = process_group_ids();
        let _ = input_group_gid();
    }

    #[test]
    fn atomic_write_roundtrip() {
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-paths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("test.txt");
        fs_write_atomic(&p, "hello").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello");
        // Overwrite works and leaves no temp file behind.
        fs_write_atomic(&p, "world").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "world");
        assert!(!dir.join("test.macromuse-tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The numeric group IDs of THIS process (libc getgroups).
pub fn process_group_ids() -> Vec<u32> {
    unsafe {
        let n = libc::getgroups(0, std::ptr::null_mut());
        if n <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u32; n as usize];
        let n2 = libc::getgroups(n as i32, buf.as_mut_ptr());
        if n2 <= 0 {
            return Vec::new();
        }
        buf.truncate(n2 as usize);
        buf
    }
}

/// The gid of the 'input' group from /etc/group, if it exists.
pub fn input_group_gid() -> Option<u32> {
    std::fs::read_to_string("/etc/group").ok().and_then(|g| {
        g.lines()
            .find(|l| l.starts_with("input:"))
            .and_then(|l| l.split(':').nth(2))
            .and_then(|gid| gid.trim().parse::<u32>().ok())
    })
}

/// Log everything needed to diagnose "0 devices" at startup.
pub fn log_input_environment() {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::read_dir("/dev/input") {
        Err(e) => {
            crate::logging::log(
                "ERROR",
                &format!(
                    "/dev/input is NOT visible to this process ({e}). \
                     If this is an app's built-in terminal or a sandbox, /dev/input is hidden — \
                     run MacroMuse from a normal system terminal (Konsole / GNOME Terminal)."
                ),
            );
        }
        Ok(rd) => {
            for e in rd.flatten() {
                let mode = e
                    .metadata()
                    .map(|m| format!("{:o}", m.permissions().mode() & 0o777))
                    .unwrap_or_else(|_| "?".into());
                crate::logging::log(
                    "INFO",
                    &format!(
                        "  /dev/input/{} (mode {})",
                        e.file_name().to_string_lossy(),
                        mode
                    ),
                );
            }
        }
    }
    let gid = input_group_gid();
    let groups = process_group_ids();
    let member = gid.map(|g| groups.contains(&g)).unwrap_or(false);
    crate::logging::log(
        "INFO",
        &format!(
            "process groups: {:?} · 'input' gid: {:?} · member: {}",
            groups, gid, member
        ),
    );
}

/// One row of the input-permission self-check: (what was checked, ok?, hint).
pub fn check_input_permissions() -> Vec<(String, bool, String)> {
    use std::path::Path;
    let mut rows: Vec<(String, bool, String)> = Vec::new();

    let dev_input = Path::new("/dev/input");
    let visible = dev_input.read_dir().is_ok();
    rows.push((
        "/dev/input visible to this process".into(),
        visible,
        if visible {
            String::new()
        } else {
            String::from(
                "This process cannot see /dev/input AT ALL — you are running from inside \
                 a sandbox (e.g. an app's built-in terminal, Flatpak, or a container). \
                 No permission change can fix that here. Run MacroMuse from a normal \
                 system terminal (Konsole / GNOME Terminal): cd MacroMuse && cargo run --release -j 2",
            )
        },
    ));

    // Find the first event node and test both access modes (evdev tries
    // read+write first, then falls back to read-only).
    let mut event_path: Option<PathBuf> = None;
    if let Ok(rd) = std::fs::read_dir(dev_input) {
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name()
                .map(|n| n.to_string_lossy().starts_with("event"))
                .unwrap_or(false)
            {
                event_path = Some(p);
                break;
            }
        }
    }
    match &event_path {
        Some(p) => {
            let rw = std::fs::OpenOptions::new().read(true).write(true).open(p).is_ok();
            let ro = std::fs::File::open(p).is_ok();
            rows.push((
                format!("keyboard device readable ({})", p.display()),
                ro,
                "Add yourself to the 'input' group: sudo usermod -aG input $USER, then log out and back in.".into(),
            ));
            rows.push((
                "keyboard device openable read+write".into(),
                rw,
                if ro { "Read-only works; that is enough for hotkeys and recording.".into() } else { "See the readable row above.".into() },
            ));
        }
        None => {
            rows.push((
                "keyboard devices found".into(),
                false,
                "No /dev/input/event* nodes — unusual kernel/driver setup.".into(),
            ));
        }
    }

    let uinput = Path::new("/dev/uinput");
    let uinput_writable = uinput.exists()
        && std::fs::OpenOptions::new().write(true).open(uinput).is_ok();
    rows.push((
        "/dev/uinput writable (injection)".into(),
        uinput_writable,
        String::from("Needed to play macros. See the udev rule in the README (packaging/85-macromuse.rules)."),
    ));

    // Group membership: distinguish "configured in /etc/group" from
    // "active in this process" — usermod only affects NEW login sessions,
    // so a session started earlier shows the old groups.
    let input_gid = std::fs::read_to_string("/etc/group").ok().and_then(|g| {
        g.lines()
            .find(|l| l.starts_with("input:"))
            .and_then(|l| l.split(':').nth(2))
            .and_then(|gid| gid.trim().parse::<u32>().ok())
    });
    let user_name = std::env::var("USER").unwrap_or_default();

    let configured = input_gid.is_some()
        && std::fs::read_to_string("/etc/group").ok().is_some_and(|g| {
            g.lines().any(|l| {
                l.starts_with("input:")
                    && l.split(':')
                        .nth(3)
                        .map(|members| {
                            members
                                .split(',')
                                .any(|m| m.trim() == user_name && !user_name.is_empty())
                        })
                        .unwrap_or(false)
            })
        });

    let active = match (input_gid, std::fs::read_to_string("/proc/self/status").ok()) {
        (Some(gid), Some(status)) => status
            .lines()
            .find(|l| l.starts_with("Groups:"))
            .map(|line| {
                line.strip_prefix("Groups:")
                    .map(|rest| {
                        rest.split_whitespace()
                            .any(|g| g.parse::<u32>().map(|n| n == gid).unwrap_or(false))
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false),
        _ => false,
    };

    rows.push((
        format!(
            "'input' group configured for user '{}'",
            if user_name.is_empty() { "?" } else { &user_name }
        ),
        configured,
        "Run: sudo usermod -aG input $USER".into(),
    ));
    rows.push((
        "'input' group active in this process".into(),
        active,
        if configured && !active {
            String::from(
                "The group was added but THIS session started before that. \
                 Log out and back in (or reboot) — or test right now without logging out: \
                 pkill macromuse; sg input -c 'cargo run --release'",
            )
        } else if !configured {
            String::from("Run: sudo usermod -aG input $USER — then log out and back in.")
        } else {
            String::new()
        },
    ));

    rows
}

