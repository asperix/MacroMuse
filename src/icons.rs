//! Embedded application icons.
//!
//! Both icons are compiled into the binary (include_bytes!) so the tray and
//! window look right no matter where the binary runs from — cargo run, the
//! installed ~/.local/bin copy, or the autostart entry.
//!
//! Desktop integration (application-menu entry, icon theme files) is done by
//! install.sh — deliberately NOT by the app: launching a program must never
//! scatter files onto the desktop or into config directories uninvited.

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
