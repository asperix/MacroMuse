//! System tray integration (KDE Plasma supports the StatusNotifier spec
//! through ksni, which works on both X11 and Wayland).

use std::sync::mpsc::Sender;

/// Messages the tray can send to the main loop.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TrayCmd {
    Show,
    Quit,
}

pub struct MuseTray {
    tx: Sender<TrayCmd>,
}

impl ksni::Tray for MuseTray {
    /// Left-click on the tray icon: bring the window back.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCmd::Show);
    }

    /// Middle-click: also just show.
    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCmd::Show);
    }

    fn id(&self) -> String {
        "macromuse".into()
    }

    fn icon_name(&self) -> String {
        // Breeze (Plasma) icon; the pixmap below is the fallback.
        "input-keyboard".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // Draw a simple 24x24 ARGB icon ourselves so the tray entry always
        // has something to show, even if the icon theme lacks the name above.
        let size = 24usize;
        let mut data = vec![0u8; size * size * 4]; // ARGB32, network byte order
        let put = |data: &mut [u8], x: usize, y: usize, argb: [u8; 4]| {
            let o = (y * size + x) * 4;
            data[o..o + 4].copy_from_slice(&argb);
        };
        for y in 0..size {
            for x in 0..size {
                // Rounded dark-indigo square background.
                let corner = (x < 3 || x > 20) && (y < 3 || y > 20);
                let edge_x = x < 2 || x > 21;
                let edge_y = y < 2 || y > 21;
                if !(corner && (edge_x || edge_y)) {
                    put(&mut data, x, y, [255, 52, 63, 110]); // opaque #343F6E
                }
            }
        }
        // Three white "action bars" of different heights, like a step sequence.
        let bars = [(5usize, 14usize), (10, 8), (15, 18)]; // (x, top y)
        for (bx, top) in bars {
            for y in top..21 {
                for x in bx..bx + 4 {
                    put(&mut data, x, y, [255, 245, 245, 245]);
                }
            }
        }
        vec![ksni::Icon {
            width: size as i32,
            height: size as i32,
            data,
        }]
    }

    fn title(&self) -> String {
        "MacroMuse".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: "input-keyboard".into(),
            icon_pixmap: vec![],
            title: format!("MacroMuse v{}", crate::version::semver()),
            description: format!(
                "Keyboard & mouse macros\nbuild {}",
                crate::version::build_stamp()
            ),
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let show_tx = self.tx.clone();
        let quit_tx = self.tx.clone();
        vec![
            // Informational entry: makes the running build visible at a glance.
            StandardItem {
                label: format!(
                    "MacroMuse v{} · build {}",
                    crate::version::semver(),
                    crate::version::build_stamp()
                ),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Show MacroMuse".into(),
                activate: Box::new(move |_tray: &mut Self| {
                    let _ = show_tx.send(TrayCmd::Show);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(move |_tray: &mut Self| {
                    let _ = quit_tx.send(TrayCmd::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Spawn the tray service. Returns the channel the GUI listens on for tray commands.
/// Failures (e.g. no D-Bus session) are logged but never crash the app.
pub fn spawn_tray(tx: Sender<TrayCmd>) {
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            // Owning the bus name is what makes tray clicks and the menu
            // fully functional in Plasma. Sandboxed sessions (e.g. an app's
            // built-in terminal) reject the name request — fall back to the
            // name-less registration there (icon shows; menus may be limited).
            let service = ksni::TrayService::new(MuseTray { tx: tx.clone() });
            match service.run() {
                Ok(()) => crate::log_info!("system tray stopped"),
                Err(e) => {
                    crate::log_warn!(
                        "tray: owning a bus name failed ({e}) — \
                         retrying in sandbox-compatible mode (icon only)"
                    );
                    let service = ksni::TrayService::new(MuseTray { tx });
                    if let Err(e2) = service.run_without_dbus_name() {
                        crate::log_error!("system tray unavailable: {e2}");
                    }
                }
            }
        })
        .ok();
}
