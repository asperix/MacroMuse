//! Embedded application icons + XDG desktop integration.
//!
//! Both icons are compiled into the binary (include_bytes!) so the tray and
//! window look right no matter where the binary runs from — cargo run, the
//! installed ~/.local/bin copy, or the autostart entry.
//!
//! For the KDE application menu, the taskbar and desktop shortcuts the icons
//! are additionally installed to ~/.local/share/icons/hicolor/... and two
//! .desktop entries are written (menu + ~/Desktop shortcut). That is done by
//! [`integrate`], which runs once at startup and is fully idempotent.

use std::io::Cursor;
use std::sync::OnceLock;

/// 256px application icon (window icon, menu entry, taskbar, desktop shortcut).
pub const APP_ICON_PNG: &[u8] = include_bytes!("../icons/macromuse-app-icon.png");
/// 64px tray icon (StatusNotifierItem pixmap).
pub const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/macromuse-tray-icon.png");

struct Decoded {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
}

/// Decode an embedded PNG to RGBA8. The bundled files are known-good
/// 8-bit RGBA, but a corrupt icon must never take the app down — on any
/// error we log and fall back to whatever the compositor draws by default.
fn decode(bytes: &[u8], what: &str) -> Option<Decoded> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = match decoder.read_info() {
        Ok(r) => r,
        Err(e) => {
            crate::log_warn!("could not decode {what} icon: {e}");
            return None;
        }
    };
    if reader.info().color_type != png::ColorType::Rgba || reader.info().bit_depth != png::BitDepth::Eight
    {
        crate::log_warn!("{what} icon is not 8-bit RGBA — skipping");
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = match reader.next_frame(&mut buf) {
        Ok(i) => i,
        Err(e) => {
            crate::log_warn!("could not decode {what} icon: {e}");
            return None;
        }
    };
    buf.truncate(info.buffer_size());
    Some(Decoded {
        rgba: buf,
        width: info.width,
        height: info.height,
    })
}

fn app_icon() -> Option<&'static Decoded> {
    static APP: OnceLock<Option<Decoded>> = OnceLock::new();
    APP.get_or_init(|| decode(APP_ICON_PNG, "app")).as_ref()
}

fn tray_icon() -> Option<&'static Decoded> {
    static TRAY: OnceLock<Option<Decoded>> = OnceLock::new();
    TRAY.get_or_init(|| decode(TRAY_ICON_PNG, "tray")).as_ref()
}

/// The window icon for eframe (ViewportBuilder::with_icon).
pub fn app_icon_egui() -> Option<egui::IconData> {
    app_icon().map(|d| egui::IconData {
        width: d.width,
        height: d.height,
        rgba: d.rgba.clone(),
    })
}

/// The tray icon as a StatusNotifierItem ARGB32 pixmap (network byte order:
/// one A,R,G,B byte tuple per pixel — matches ksni::Icon).
pub fn tray_pixmap() -> Vec<ksni::Icon> {
    match tray_icon() {
        None => Vec::new(),
        Some(d) => {
            let mut data = Vec::with_capacity(d.rgba.len());
            for px in d.rgba.chunks_exact(4) {
                // RGBA in memory → ARGB32 on the wire (alpha first).
                data.push(px[3]); // A
                data.push(px[0]); // R
                data.push(px[1]); // G
                data.push(px[2]); // B
            }
            vec![ksni::Icon {
                width: d.width as i32,
                height: d.height as i32,
                data,
            }]
        }
    }
}

/// The desktop entry body shared by the menu entry and the desktop shortcut.
fn desktop_entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=MacroMuse\n\
         GenericName=Macro program\n\
         Comment=Keyboard & mouse macros\n\
         Exec={exe}\n\
         TryExec={exe}\n\
         Icon=macromuse\n\
         Terminal=false\n\
         Categories=Utility;Accessibility;\n\
         StartupWMClass=macromuse\n"
    )
}

/// The path the desktop entries should launch. Prefer the installed binary
/// (stable across `cargo clean`); fall back to wherever we are running from.
fn preferred_exe() -> String {
    let installed = dirs::home_dir()
        .map(|h| h.join(".local/bin/macromuse"))
        .filter(|p| p.exists());
    match installed {
        Some(p) => p.to_string_lossy().to_string(),
        None => std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "macromuse".to_string()),
    }
}

/// Write `content` to `path` only if it changed; returns whether it wrote.
fn write_if_changed(path: &std::path::Path, content: &[u8]) -> std::io::Result<bool> {
    if std::fs::read(path).ok().as_deref() == Some(content) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, content)?;
    Ok(true)
}

/// Install icons + .desktop entries into the user's XDG directories so the
/// application menu finds MacroMuse and the taskbar shows the real icon.
/// Called once at startup; silent no-op when everything is already current.
pub fn integrate() {
    let changed = match integrate_inner() {
        Ok(n) => n,
        Err(e) => {
            crate::log_warn!("desktop integration incomplete: {e}");
            return;
        }
    };
    if changed {
        // Speed up menu/icon discovery; harmless if it is not installed.
        let _ = std::process::Command::new("kbuildsycoca6")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        crate::log_info!("desktop integration updated (menu entry, icons, shortcut)");
    }
}

fn integrate_inner() -> Result<bool, String> {
    let home = dirs::home_dir().ok_or("no home directory")?;
    let exe = preferred_exe();
    let entry = desktop_entry(&exe);

    let mut changed = false;

    // Icons into the user icon theme (app icon at 256, tray icon at 64).
    let icon_paths = [
        (home.join(".local/share/icons/hicolor/256x256/apps/macromuse.png"), APP_ICON_PNG),
        (home.join(".local/share/icons/hicolor/64x64/apps/macromuse.png"), TRAY_ICON_PNG),
    ];
    for (path, bytes) in icon_paths {
        match write_if_changed(&path, bytes) {
            Ok(wrote) => changed |= wrote,
            Err(e) => return Err(format!("could not write {}: {e}", path.display())),
        }
    }

    // Application menu entry (what the taskbar app-menu search finds).
    let menu = home.join(".local/share/applications/macromuse.desktop");
    match write_if_changed(&menu, entry.as_bytes()) {
        Ok(wrote) => changed |= wrote,
        Err(e) => return Err(format!("could not write {}: {e}", menu.display())),
    }

    // Desktop shortcut (only when a Desktop folder actually exists).
    let desktop_dir = home.join("Desktop");
    if desktop_dir.is_dir() {
        let shortcut = desktop_dir.join("macromuse.desktop");
        match write_if_changed(&shortcut, entry.as_bytes()) {
            Ok(wrote) => changed |= wrote,
            Err(e) => return Err(format!("could not write {}: {e}", shortcut.display())),
        }
        // Plasma only launches .desktop files on the desktop when they are
        // executable; the trust prompt on first click is KDE's own policy.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&shortcut, std::fs::Permissions::from_mode(0o755));
        }
    }
    Ok(changed)
}
