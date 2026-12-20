//! Build script: stamps every binary with the moment it was compiled and
//! (when available) the git revision it was built from.
//!
//! This is what makes version reporting reliable: `cargo build` alone never
//! lies about what is running, because the binary itself carries a build
//! stamp you can query with `macromuse --version` or read in
//! `~/.MacroMuse/Logs`. The stamp changes automatically whenever any source
//! changes, because the rerun-if-changed directives below cover the whole
//! crate.

use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    // Reproducible-builds friendly: SOURCE_DATE_EPOCH wins when set.
    let stamp = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });
    println!("cargo:rustc-env=MM_BUILD_EPOCH={stamp}");

    // Git revision ("" when the folder is not a git checkout — that is fine).
    let rev = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=MM_GIT_REV={rev}");

    // Re-stamp on any input change so the stamp always matches the binary.
    // NOTE: `rerun-if-changed=src` only watches the directory's own mtime —
    // EDITING a file inside it does not touch the directory, so the stamp
    // would silently go stale (the exact "old version still running" bug
    // this script exists to prevent). Walk the tree and list every file.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let mut stack = vec![std::path::PathBuf::from("src")];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
    }
}
