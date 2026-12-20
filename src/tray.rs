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
        // Resolves once the app icon is installed to the user's hicolor
        // theme (icons::integrate); the pixmap below is the always-works
        // fallback, so the custom icon shows even uninstalled.
        "macromuse".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // The bundled 64px tray icon, converted to the ARGB32 pixmap SNI
        // expects. Embedded in the binary, so it shows even before the
        // icon files are installed to the icon theme.
        crate::icons::tray_pixmap()
    }

    fn title(&self) -> String {
        "MacroMuse".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: "macromuse".into(),
            icon_pixmap: crate::icons::tray_pixmap(),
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
