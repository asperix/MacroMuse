//! Application settings and XDG autostart management.

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Settings {
    /// Start MacroMuse automatically when you log in (XDG autostart).
    pub run_on_startup: bool,
    /// When autostarting, keep the window hidden (tray only) until the
    /// user opens it from the tray. Only meaningful with run_on_startup.
    pub launch_hidden: bool,
    /// Closing the window hides it to the system tray instead of exiting.
    pub close_to_tray: bool,
    /// Light colour theme instead of dark.
    pub light_mode: bool,
    /// Verbose diagnostic logging to ~/.MacroMuse/Logs (`--debug` or checkbox).
    pub debug: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            run_on_startup: false,
            launch_hidden: false,
            close_to_tray: false,
            light_mode: false,
            debug: false,
        }
    }
}

impl Settings {
    pub fn load() -> Settings {
        let mut s = Settings::default();
        if let Ok(text) = std::fs::read_to_string(crate::paths::settings_file()) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    let on = v.trim().eq_ignore_ascii_case("true")
                        || v.trim() == "1"
                        || v.trim().eq_ignore_ascii_case("yes");
                    match k.trim() {
                        "run_on_startup" => s.run_on_startup = on,
                        "launch_hidden" => s.launch_hidden = on,
                        "close_to_tray" => s.close_to_tray = on,
                        "light_mode" => s.light_mode = on,
                        "debug" => s.debug = on,
                        _ => {}
                    }
                }
            }
        }
        s
    }

    pub fn save(&self) {
        let text = format!(
            "# MacroMuse settings\nrun_on_startup={}\nlaunch_hidden={}\nclose_to_tray={}\nlight_mode={}\ndebug={}\n",
            self.run_on_startup,
            self.launch_hidden,
            self.close_to_tray,
            self.light_mode,
            self.debug
        );
        if let Err(e) = crate::paths::fs_write_atomic(&crate::paths::settings_file(), &text) {
            crate::log_error!("failed to save settings: {e}");
        }
    }
}

/// Path of the XDG autostart desktop entry.
pub fn autostart_file() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("autostart")
        .join("macromuse.desktop")
}

/// Enable or disable login autostart by creating/removing the desktop entry.
/// With `launch_hidden` the entry launches with `--tray`, telling the app
/// this is an autostart launch that may start hidden in the tray. Entries
/// created by the application menu or a desktop link carry no flag, so they
/// always open the window.
pub fn set_autostart(enable: bool, launch_hidden: bool) -> std::io::Result<()> {
    let path = autostart_file();
    if !enable {
        if path.exists() {
            std::fs::remove_file(&path)?;
            crate::log_info!("autostart entry removed");
        }
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "macromuse".to_string());
    let hidden_flag = if launch_hidden { " --tray" } else { "" };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=MacroMuse\nComment=Keyboard & mouse macros\nExec={exe}{hidden_flag}\nTerminal=false\nX-GNOME-Autostart-enabled=true\nCategories=Utility;\n"
    );
    crate::paths::fs_write_atomic(&path, &entry)?;
    crate::log_info!("autostart entry written to {}", path.display());
    Ok(())
}

/// Bring an existing autostart entry in line with the launch_hidden setting:
/// entries written before v1.4.1 had no --tray marker, so after an update
/// the app would no longer start hidden at login. Safe to call every start.
pub fn sync_autostart_flag(launch_hidden: bool) {
    if !autostart_enabled() {
        return;
    }
    let has_flag = std::fs::read_to_string(autostart_file())
        .map(|c| c.contains("--tray"))
        .unwrap_or(false);
    if has_flag != launch_hidden {
        match set_autostart(true, launch_hidden) {
            Ok(()) => crate::log_info!("autostart entry updated for launch_hidden={launch_hidden}"),
            Err(e) => crate::log_warn!("could not update autostart entry: {e}"),
        }
    }
}

/// True if the autostart desktop entry currently exists.
pub fn autostart_enabled() -> bool {
    autostart_file().exists()
}
