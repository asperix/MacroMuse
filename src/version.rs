//! Build identity: version + build stamp.
//!
//! The version lives in exactly ONE place — `Cargo.toml` — and `build.rs`
//! stamps every binary with its compile time (`MM_BUILD_EPOCH`). Any binary
//! can therefore tell you exactly what it is via `macromuse --version`, the
//! startup log, the Settings tab or the tray tooltip. No more guessing
//! which build is actually running.

/// Semantic version, straight from Cargo.toml (compile-time env).
pub fn semver() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Seconds since the Unix epoch at compile time (0 when unknown).
pub fn build_epoch() -> u64 {
    option_env!("MM_BUILD_EPOCH")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

/// Short git revision at build time ("" when not a git checkout).
pub fn git_rev() -> &'static str {
    option_env!("MM_GIT_REV").unwrap_or("")
}

/// Civil (year, month, day) from days since the Unix epoch —
/// Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

/// Human readable build time in the machine's LOCAL timezone (so it
/// matches the wall clock you compare it against), e.g.
/// "2026-12-20 17:42 local". Falls back to UTC when localtime is not
/// available. (Rendering UTC while labelling builds for a user on
/// UTC+1 made every fresh build look an hour old.)
pub fn build_stamp() -> String {
    let e = build_epoch();
    if e == 0 {
        return "unknown".into();
    }
    // SAFETY: localtime_r with a valid time_t and a properly sized tm.
    unsafe {
        let t: libc::time_t = e as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&t, &mut tm).is_null() {
            return format!(
                "{y:04}-{m:02}-{d:02} {:02}:{:02} local",
                tm.tm_hour,
                tm.tm_min,
                y = tm.tm_year + 1900,
                m = tm.tm_mon + 1,
                d = tm.tm_mday
            );
        }
    }
    // UTC fallback (civil_from_days)
    let days = (e / 86_400) as i64;
    let secs = e % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// One-line full identity for logs and `--version`, e.g.
/// "MacroMuse 1.3.1 (build 2026-12-20 13:42 UTC)".
pub fn full() -> String {
    let rev = git_rev();
    let rev = if rev.is_empty() {
        String::new()
    } else {
        format!(", git {rev}")
    };
    format!("MacroMuse {} (build {}{})", semver(), build_stamp(), rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_has_three_parts() {
        let parts: Vec<&str> = semver().split('.').collect();
        assert_eq!(parts.len(), 3, "semver must look like X.Y.Z: {:?}", semver());
        assert!(parts.iter().all(|p| p.parse::<u32>().is_ok()));
    }

    #[test]
    fn civil_date_math() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
        // Leap year: 2024-02-29 is day 19782 since the epoch.
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }
}
