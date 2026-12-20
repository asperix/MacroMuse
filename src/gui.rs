//! The eframe/egui graphical interface: left slide-out menu with
//! Macros / Hotkeys / Settings tabs, a bottom bar with the stop-all toggle,
//! and a right-hand "add building block" list in the macro editor.

use crate::model::{self, Action, Device, Hotkey, Macro};
use crate::settings::{self, Settings};
use crate::state::{AppState, MacroRecordState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// What the closing of the GUI window means for the whole process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowOutcome {
    /// Quit MacroMuse completely.
    Quit,
    /// Keep running in the system tray with NO window at all.
    HideToTray,
}

/// Why the "hidden in tray" wait in the main loop ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HiddenWake {
    Show,
    Quit,
}

/// UI state preserved across close-to-tray → show cycles.
///
/// On Wayland a window cannot be hidden programmatically, so closing to the
/// tray DESTROYS the window (which also removes it from the taskbar —
/// exactly what we want). The event loop, egui context and all UI state are
/// gone afterwards; this struct parks whatever is worth keeping until the
/// tray icon recreates the window.
#[derive(Clone, Default)]
pub struct UiMemory {
    pub window_size: Option<[f32; 2]>,
    pub maximized: bool,
    pub tab: Option<Tab>,
    pub selected_macro: Option<String>,
    pub loaded_macro: Option<String>,
    pub edited: Option<Macro>,
    pub renaming: bool,
    pub rename_buf: String,
    pub selected_hotkey: Option<String>,
    pub loaded_hotkey: Option<String>,
    pub edited_hk: Option<Hotkey>,
    pub hk_renaming: bool,
    pub hk_rename_buf: String,
}

/// Cross-thread signals between the tray / second instance / signal handlers
/// and the GUI window sessions in the main loop.
#[derive(Clone)]
pub struct GuiFlags {
    /// Real-quit request (tray Quit, SIGTERM/SIGINT, autotest): the next
    /// window close exits the process; while hidden it ends the tray wait.
    pub quit: Arc<AtomicBool>,
    /// Show/raise request (tray Show, second launch, autotest): while the
    /// window is hidden it is recreated; while open it is focused.
    pub restore: Arc<AtomicBool>,
    /// What the in-flight window close means for the process (set by the
    /// GUI when the close request is seen, read by the main loop).
    outcome: Arc<Mutex<Option<WindowOutcome>>>,
    /// Wake-up flag + condvar for the main loop while hidden in the tray.
    wake: Arc<(Mutex<bool>, Condvar)>,
    /// UI state parked between window sessions.
    pub ui: Arc<Mutex<UiMemory>>,
    /// Set by the autotest driver to simulate pressing the ✕ button.
    pub autotest_close: Arc<AtomicBool>,
    /// Best-effort handle to wake the GUI from other threads. Only helps
    /// while the window is actually rendering — a minimized Wayland window
    /// receives no frame callbacks and cannot be woken at all. The hidden
    /// state is therefore driven from outside the GUI: KWin restores the
    /// window (kwin.rs) and the quit watcher shuts the app down
    /// (quit_fallback_watcher in main.rs). This handle stays for the
    /// autotest driver and as a harmless best-effort nudge.
    wake_gui: Arc<Mutex<Option<egui::Context>>>,
}

impl GuiFlags {
    pub fn new() -> Self {
        GuiFlags {
            quit: Arc::new(AtomicBool::new(false)),
            restore: Arc::new(AtomicBool::new(false)),
            outcome: Arc::new(Mutex::new(None)),
            wake: Arc::new((Mutex::new(false), Condvar::new())),
            ui: Arc::new(Mutex::new(UiMemory::default())),
            autotest_close: Arc::new(AtomicBool::new(false)),
            wake_gui: Arc::new(Mutex::new(None)),
        }
    }

    /// Register the live egui context (called by MuseApp::new).
    pub fn set_wake_gui(&self, ctx: egui::Context) {
        *self.wake_gui.lock().unwrap_or_else(|p| p.into_inner()) = Some(ctx);
    }

    /// Force the GUI to run one update() pass even though a minimized
    /// window gets no frame callbacks. No-op when no window is open.
    pub fn wake_gui_now(&self) {
        if let Some(ctx) = self.wake_gui.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            ctx.request_repaint();
        }
    }

    /// Record what the current window close means (called by the GUI).
    pub fn set_outcome(&self, o: WindowOutcome) {
        *self.outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(o);
    }

    /// Read + clear the recorded outcome.
    pub fn take_outcome(&self) -> Option<WindowOutcome> {
        self.outcome
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Forget any recorded outcome (called before opening a window).
    pub fn clear_outcome(&self) {
        self.take_outcome();
    }

    /// Wake the main loop while it waits hidden in the tray.
    pub fn wake_main(&self) {
        let (flag, cvar) = &*self.wake;
        let mut f = flag.lock().unwrap_or_else(|p| p.into_inner());
        *f = true;
        cvar.notify_all();
    }

    /// Block while the app has no window (hidden in the system tray) until
    /// Show or Quit is requested. The atomic flags are also polled, so a
    /// notify that raced with a flag store is never lost.
    pub fn wait_hidden(&self, poll: Duration) -> HiddenWake {
        loop {
            if self.quit.load(Ordering::SeqCst) {
                return HiddenWake::Quit;
            }
            if self.restore.swap(false, Ordering::SeqCst) {
                return HiddenWake::Show;
            }
            let (flag, cvar) = &*self.wake;
            let guard = cvar
                .wait_timeout_while(
                    flag.lock().unwrap_or_else(|p| p.into_inner()),
                    poll,
                    |awake| !*awake,
                )
                .unwrap_or_else(|p| p.into_inner());
            let mut awake = guard.0;
            if *awake {
                *awake = false;
                drop(awake);
                if self.quit.load(Ordering::SeqCst) {
                    return HiddenWake::Quit;
                }
                if self.restore.swap(false, Ordering::SeqCst) {
                    return HiddenWake::Show;
                }
            }
        }
    }
}

/// Accent colour used for selections and highlights in both themes.
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x5b, 0x6b, 0xd5);
const ACCENT_HOVER: egui::Color32 = egui::Color32::from_rgb(0x6f, 0x7e, 0xe0);
const WARN: egui::Color32 = egui::Color32::from_rgb(0xe6, 0xb4, 0x50);

// ---------------------------------------------------------------------------
// Painted icons: the up/down/delete buttons are drawn as vector shapes with
// egui's painter, so they never depend on font glyph coverage (no tofu).
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, PartialEq)]
pub enum IconKind {
    Up,
    Down,
    Delete,
}

/// A checkbox that always paints a dark box (never blinding in light mode),
/// with a painted check mark — no font glyphs involved.
struct DarkCheckbox<'a> {
    checked: &'a mut bool,
    text: egui::WidgetText,
}

impl<'a> DarkCheckbox<'a> {
    fn new(checked: &'a mut bool, text: impl Into<egui::WidgetText>) -> Self {
        DarkCheckbox { checked, text: text.into() }
    }
}

impl egui::Widget for DarkCheckbox<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let galley = self
            .text
            .clone()
            .into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                ui.available_width(),
                egui::TextStyle::Button,
            );
        let box_size = 16.0_f32;
        let spacing = ui.spacing().icon_spacing;
        let size = egui::vec2(
            box_size + spacing + galley.size().x,
            box_size.max(galley.size().y),
        );
        let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Checkbox,
                true,
                *self.checked,
                galley.text().to_string(),
            )
        });
        if resp.clicked() {
            *self.checked = !*self.checked;
            resp.mark_changed();
        }
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left(), rect.center().y - box_size / 2.0),
            egui::vec2(box_size, box_size),
        );
        let fill = if *self.checked {
            ACCENT
        } else {
            egui::Color32::from_rgb(0x5d, 0x62, 0x70)
        };
        ui.painter().rect_filled(box_rect, 3.0, fill);
        ui.painter().rect_stroke(
            box_rect,
            3.0,
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(0x7a, 0x7f, 0x8c)),
        );
        if *self.checked {
            let c = box_rect.center();
            let s = box_size * 0.26;
            let stroke = egui::Stroke::new(2.0_f32, egui::Color32::WHITE);
            ui.painter().line_segment(
                [egui::pos2(c.x - s, c.y), egui::pos2(c.x - s * 0.2, c.y + s * 0.8)],
                stroke,
            );
            ui.painter().line_segment(
                [egui::pos2(c.x - s * 0.2, c.y + s * 0.8), egui::pos2(c.x + s, c.y - s * 0.8)],
                stroke,
            );
        }
        let text_pos = egui::pos2(box_rect.right() + spacing, rect.center().y - galley.size().y / 2.0);
        let text_color = ui.style().interact(&resp).text_color();
        ui.painter().galley(text_pos, galley, text_color);
        resp
    }
}

/// Show combo popup contents inside a taller scroll area so many options are
/// visible at once (egui's default clips short lists).
fn combo_list<R>(
    ui: &mut egui::Ui,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    egui::ScrollArea::vertical()
        .max_height(320.0)
        .auto_shrink([false, true])
        .show(ui, add_contents)
        .inner
}

/// A small painted icon button. Returns true when clicked (only when enabled).
fn icon_button(ui: &mut egui::Ui, kind: IconKind, tooltip: &str, enabled: bool) -> bool {
    let size = egui::vec2(26.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let visuals = ui.style().interact(&resp).clone();
    let bg = if resp.hovered() {
        ui.visuals().widgets.hovered.weak_bg_fill
    } else {
        ui.visuals().widgets.inactive.weak_bg_fill
    };
    let fg = if enabled {
        visuals.fg_stroke.color
    } else {
        ui.visuals().weak_text_color()
    };
    ui.painter().rect_filled(rect.expand(1.0), 4.0, bg);
    let c = rect.center();
    let r = rect.width() * 0.28;
    match kind {
        IconKind::Up => {
            let pts = vec![
                egui::pos2(c.x, c.y - r),
                egui::pos2(c.x - r, c.y + r * 0.7),
                egui::pos2(c.x + r, c.y + r * 0.7),
            ];
            ui.painter()
                .add(egui::Shape::convex_polygon(pts, fg, egui::Stroke::NONE));
        }
        IconKind::Down => {
            let pts = vec![
                egui::pos2(c.x, c.y + r),
                egui::pos2(c.x - r, c.y - r * 0.7),
                egui::pos2(c.x + r, c.y - r * 0.7),
            ];
            ui.painter()
                .add(egui::Shape::convex_polygon(pts, fg, egui::Stroke::NONE));
        }
        IconKind::Delete => {
            let stroke = egui::Stroke::new(2.0_f32, fg);
            ui.painter()
                .line_segment([egui::pos2(c.x - r, c.y - r), egui::pos2(c.x + r, c.y + r)], stroke);
            ui.painter()
                .line_segment([egui::pos2(c.x + r, c.y - r), egui::pos2(c.x - r, c.y + r)], stroke);
        }
    }
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip)
    });
    enabled && resp.clicked()
}

/// Apply the colour theme + slightly larger text/spacing everywhere.
pub fn apply_theme(ctx: &egui::Context, light: bool) {
    ctx.style_mut(|style| {
        // Text sizes.
        style.text_styles = [
            (egui::TextStyle::Heading, egui::FontId::proportional(20.0)),
            (egui::TextStyle::Body, egui::FontId::proportional(15.0)),
            (egui::TextStyle::Button, egui::FontId::proportional(15.0)),
            (egui::TextStyle::Small, egui::FontId::proportional(14.0)),
            (egui::TextStyle::Monospace, egui::FontId::monospace(14.0)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        style.spacing.combo_width = 200.0;

        let mut v = if light {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        if light {
            // A gentle, paper-like light theme (not pure white).
            v.panel_fill = egui::Color32::from_rgb(0xe4, 0xe6, 0xec);
            v.window_fill = egui::Color32::from_rgb(0xdc, 0xde, 0xe5);
            v.extreme_bg_color = egui::Color32::from_rgb(0xf0, 0xf1, 0xf5);
            v.override_text_color = Some(egui::Color32::from_rgb(0x2b, 0x2c, 0x33));
            v.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(0xd2, 0xd4, 0xdc);
            v.widgets.noninteractive.weak_bg_fill = egui::Color32::from_rgb(0xd8, 0xda, 0xe1);
            v.widgets.noninteractive.fg_stroke.color = egui::Color32::from_rgb(0x2b, 0x2c, 0x33);
            v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0xd5, 0xd7, 0xdf);
            v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0xcb, 0xce, 0xd8);
            v.widgets.hovered.bg_fill = ACCENT_HOVER;
            v.widgets.active.bg_fill = ACCENT;
        } else {
            v.panel_fill = egui::Color32::from_rgb(0x1e, 0x20, 0x29);
            v.window_fill = egui::Color32::from_rgb(0x24, 0x26, 0x31);
            v.extreme_bg_color = egui::Color32::from_rgb(0x16, 0x17, 0x1e);
            v.override_text_color = Some(egui::Color32::from_rgb(0xe7, 0xe8, 0xef));
            // Softer, less harsh widget colours.
            v.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(0x2a, 0x2d, 0x38);
            v.widgets.noninteractive.weak_bg_fill = egui::Color32::from_rgb(0x24, 0x26, 0x31);
            v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(0x2c, 0x2f, 0x3b);
            v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(0x35, 0x39, 0x48);
            v.widgets.hovered.bg_fill = ACCENT_HOVER;
            v.widgets.active.bg_fill = ACCENT;
        }
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = egui::Stroke::new(1.0_f32, ACCENT_HOVER);
        v.widgets.hovered.fg_stroke.color = if light {
            egui::Color32::from_rgb(0x22, 0x23, 0x2a)
        } else {
            egui::Color32::WHITE
        };
        style.visuals = v;
    });
}

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Tab {
    Macros,
    Hotkeys,
    Settings,
}

/// Where a freshly recorded key press should be written to.
#[derive(Clone, PartialEq)]
enum RecordTarget {
    MacroAction(usize),
    HotkeyTrigger,
}

pub struct MuseApp {
    state: Arc<AppState>,
    ctx: egui::Context,
    tab: Tab,
    settings: Settings,
    flags: GuiFlags,

    // ---- Macros tab ----
    macro_files: Vec<String>,
    selected_macro: Option<String>,
    /// Which macro file the `edited` buffer was loaded from. When this drifts
    /// from `selected_macro` (user picked another entry) we reload.
    loaded_macro: Option<String>,
    edited: Macro,
    renaming: bool,
    rename_buf: String,
    /// Whole-macro recording in progress.
    macro_recording: bool,
    /// Whether macro recording captures delays.
    record_delays: bool,
    record_target: Option<RecordTarget>,
    /// When single-key recording was armed (to ignore the click on the
    /// record button itself).
    record_armed_at: Option<Instant>,


    // ---- Hotkeys tab ----
    hotkey_files: Vec<String>,
    /// Parsed hotkeys alongside their file names (for the list panel).
    hotkey_infos: Vec<(String, Hotkey)>,
    selected_hotkey: Option<String>,
    loaded_hotkey: Option<String>,
    edited_hk: Hotkey,
    hk_renaming: bool,
    hk_rename_buf: String,
    /// Hotkey edits apply automatically; this debounces the file write.
    hk_pending: Option<Instant>,
    /// Cached result of the input-permission self-check (Settings tab).
    perm_check: Option<Vec<(String, bool, String)>>,
    /// Drag-to-reorder state for macro building blocks.
    dragging_action: Option<usize>,
    /// Rects of the action rows from the previous frame (drag hit-testing).
    action_rects: Vec<egui::Rect>,
}

impl MuseApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        state: Arc<AppState>,
        settings: Settings,
        flags: GuiFlags,
    ) -> Self {
        Self::new_headless(cc.egui_ctx.clone(), flags, state, settings)
    }

    /// Constructor shared by the real app and the headless tests.
    fn new_headless(
        ctx: egui::Context,
        flags: GuiFlags,
        state: Arc<AppState>,
        settings: Settings,
    ) -> Self {
        let mut app = MuseApp {
            state,
            ctx,
            tab: Tab::Macros,
            settings,
            flags,
            macro_files: Vec::new(),
            selected_macro: None,
            loaded_macro: None,
            edited: Macro::default(),
            renaming: false,
            rename_buf: String::new(),
            macro_recording: false,
            record_delays: false,
            record_target: None,
            record_armed_at: None,
            hotkey_files: Vec::new(),
            hotkey_infos: Vec::new(),
            selected_hotkey: None,
            loaded_hotkey: None,
            edited_hk: Hotkey::default(),
            hk_renaming: false,
            hk_rename_buf: String::new(),
            hk_pending: None,
            perm_check: None,
            dragging_action: None,
            action_rects: Vec::new(),
        };
        // Restore what the previous window session parked: close-to-tray
        // destroys the window, so this is how the UI survives hide/show
        // cycles (draft edits, open tabs, selections).
        {
            let mem = crate::state::lock(&app.flags.ui).clone();
            if let Some(t) = mem.tab {
                app.tab = t;
            }
            app.selected_macro = mem.selected_macro;
            app.loaded_macro = mem.loaded_macro;
            if let Some(edited) = mem.edited {
                app.edited = edited;
            }
            app.renaming = mem.renaming;
            app.rename_buf = mem.rename_buf;
            app.selected_hotkey = mem.selected_hotkey;
            app.loaded_hotkey = mem.loaded_hotkey;
            if let Some(hk) = mem.edited_hk {
                app.edited_hk = hk;
            }
            app.hk_renaming = mem.hk_renaming;
            app.hk_rename_buf = mem.hk_rename_buf;
        }
        // Register the context so tray/signal threads can wake the GUI even
        // while the window is minimized (no frame callbacks on Wayland).
        app.flags.set_wake_gui(app.ctx.clone());
        app
    }

    fn refresh_lists(&mut self) {
        self.macro_files = crate::paths::list_txt_files(&crate::paths::macros_dir());
        self.hotkey_files = crate::paths::list_txt_files(&crate::paths::hotkeys_dir());
        self.hotkey_infos = self
            .hotkey_files
            .iter()
            .map(|name| {
                let text = std::fs::read_to_string(crate::paths::hotkeys_dir().join(name))
                    .unwrap_or_default();
                (name.clone(), Hotkey::parse(&text))
            })
            .collect();
    }

    /// Flip the `active` toggle of a hotkey file and push it to the engine.
    fn set_hotkey_active(&mut self, name: &str, active: bool) {
        let p = crate::paths::hotkeys_dir().join(name);
        if let Ok(text) = std::fs::read_to_string(&p) {
            let mut hk = Hotkey::parse(&text);
            hk.enabled = active;
            match crate::paths::fs_write_atomic(&p, &hk.to_text()) {
                Ok(_) => {
                    crate::log_info!(
                        "hotkey '{}' {}",
                        name,
                        if active { "activated" } else { "deactivated" }
                    );
                    self.sync_hotkeys_to_engine();
                }
                Err(e) => crate::log_error!("failed to update hotkey '{}': {e}", name),
            }
        }
    }

    // ---- selection helpers ------------------------------------------------

    fn select_macro(&mut self, name: Option<String>) {
        self.selected_macro = name.clone();
        self.loaded_macro = name;
        self.renaming = false;
        self.edited = self
            .selected_macro
            .as_ref()
            .map(|n| {
                let p = crate::paths::macros_dir().join(n);
                Macro::parse(&std::fs::read_to_string(p).unwrap_or_default())
            })
            .unwrap_or_default();
    }

    fn sync_macro_selection(&mut self) {
        if self.selected_macro != self.loaded_macro {
            self.select_macro(self.selected_macro.clone());
        }
    }

    fn select_hotkey(&mut self, name: Option<String>) {
        self.selected_hotkey = name.clone();
        self.loaded_hotkey = name;
        self.hk_renaming = false;
        self.edited_hk = self
            .selected_hotkey
            .as_ref()
            .map(|n| {
                let p = crate::paths::hotkeys_dir().join(n);
                Hotkey::parse(&std::fs::read_to_string(p).unwrap_or_default())
            })
            .unwrap_or_default();
    }

    fn sync_hotkey_selection(&mut self) {
        if self.selected_hotkey != self.loaded_hotkey {
            // Flush pending edits to the file they belong to first.
            self.apply_hotkey();
            self.select_hotkey(self.selected_hotkey.clone());
        }
    }

    /// Mark the edited hotkey as changed; it is written to disk shortly
    /// after (debounced) and pushed to the engine — no Save button needed.
    fn mark_hotkey_changed(&mut self) {
        self.hk_pending = Some(Instant::now());
    }

    /// Write the edited hotkey to its file (if any edits are pending).
    fn apply_hotkey(&mut self) {
        if self.hk_pending.is_none() {
            return;
        }
        self.hk_pending = None;
        if let Some(name) = self.loaded_hotkey.clone() {
            let p = crate::paths::hotkeys_dir().join(&name);
            match crate::paths::fs_write_atomic(&p, &self.edited_hk.to_text()) {
                Ok(_) => {
                    crate::log_info!("applied hotkey '{}'", name);
                    self.sync_hotkeys_to_engine();
                }
                Err(e) => crate::log_error!("failed to save hotkey '{}': {e}", name),
            }
        }
    }

    // ---- saved-state comparison -------------------------------------------

    /// True when the edited macro differs from the file on disk.
    fn macro_differs(&self) -> bool {
        self.selected_macro.as_ref().is_some_and(|n| {
            let on_disk = Macro::parse(
                &std::fs::read_to_string(crate::paths::macros_dir().join(n))
                    .unwrap_or_default(),
            );
            on_disk.actions != self.edited.actions
                || on_disk.min_press_ms != self.edited.min_press_ms
        })
    }

    // ---- file actions -------------------------------------------------------

    fn save_macro(&mut self) {
        if let Some(name) = &self.selected_macro {
            let p = crate::paths::macros_dir().join(name);
            match crate::paths::fs_write_atomic(&p, &self.edited.to_text()) {
                Ok(_) => crate::log_info!("saved macro '{}'", name),
                Err(e) => crate::log_error!("failed to save macro '{}': {e}", name),
            }
        }
    }

    fn create_macro(&mut self) {
        let base = "New macro";
        let mut name = format!("{base}.txt");
        let mut n = 2;
        while crate::paths::macros_dir().join(&name).exists() {
            name = format!("{base} ({n}).txt");
            n += 1;
        }
        match std::fs::write(crate::paths::macros_dir().join(&name), Macro::default().to_text()) {
            Ok(_) => {
                crate::log_info!("created macro '{}'", name);
                self.refresh_lists();
                self.select_macro(Some(name));
            }
            Err(e) => crate::log_error!("failed to create macro: {e}"),
        }
    }

    fn delete_macro(&mut self, name: &str) {
        match std::fs::remove_file(crate::paths::macros_dir().join(name)) {
            Ok(_) => crate::log_info!("deleted macro '{}'", name),
            Err(e) => crate::log_error!("failed to delete macro '{}': {e}", name),
        }
        self.refresh_lists();
        if self.selected_macro.as_deref() == Some(name) {
            self.select_macro(None);
        }
    }

    /// Rename a macro file and keep hotkeys that reference it in sync.
    fn rename_macro(&mut self, old: &str, new: &str) {
        let new = if new.to_lowercase().ends_with(".txt") {
            new.to_string()
        } else {
            format!("{new}.txt")
        };
        if new.is_empty() || new == old {
            return;
        }
        let from = crate::paths::macros_dir().join(old);
        let to = crate::paths::macros_dir().join(&new);
        match std::fs::rename(&from, &to) {
            Ok(_) => {
                crate::log_info!("renamed macro '{}' -> '{}'", old, new);
                // Update hotkeys that pointed at the old file name.
                let mut changed = false;
                for hk_name in self.hotkey_files.clone() {
                    let p = crate::paths::hotkeys_dir().join(&hk_name);
                    if let Ok(text) = std::fs::read_to_string(&p) {
                        let mut hk = Hotkey::parse(&text);
                        if hk.macro_file == old {
                            hk.macro_file = new.clone();
                            let _ = crate::paths::fs_write_atomic(&p, &hk.to_text());
                            changed = true;
                        }
                    }
                }
                if changed {
                    self.sync_hotkeys_to_engine();
                }
            }
            Err(e) => crate::log_error!("failed to rename macro '{}': {e}", old),
        }
        self.refresh_lists();
        if self.selected_macro.as_deref() == Some(old) {
            self.loaded_macro = None; // force reload under the new name
            self.selected_macro = Some(new);
        }
        self.renaming = false;
    }

    /// Reload every hotkey file and hand the list to the engine.
    fn sync_hotkeys_to_engine(&self) {
        let mut hks = Vec::new();
        for name in crate::paths::list_txt_files(&crate::paths::hotkeys_dir()) {
            let p = crate::paths::hotkeys_dir().join(&name);
            if let Ok(text) = std::fs::read_to_string(&p) {
                hks.push(Hotkey::parse(&text));
            }
        }
        crate::log_info!("engine hotkey list updated: {} hotkey(s)", hks.len());
        *crate::state::lock(&self.state.hotkeys) = hks;
        self.state
            .hotkeys_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn create_hotkey(&mut self) {
        let base = "New hotkey";
        let mut name = format!("{base}.txt");
        let mut n = 2;
        while crate::paths::hotkeys_dir().join(&name).exists() {
            name = format!("{base} ({n}).txt");
            n += 1;
        }
        match std::fs::write(
            crate::paths::hotkeys_dir().join(&name),
            Hotkey::default().to_text(),
        ) {
            Ok(_) => {
                crate::log_info!("created hotkey '{}'", name);
                self.refresh_lists();
                self.select_hotkey(Some(name));
                self.sync_hotkeys_to_engine();
            }
            Err(e) => crate::log_error!("failed to create hotkey: {e}"),
        }
    }

    fn delete_hotkey(&mut self, name: &str) {
        match std::fs::remove_file(crate::paths::hotkeys_dir().join(name)) {
            Ok(_) => crate::log_info!("deleted hotkey '{}'", name),
            Err(e) => crate::log_error!("failed to delete hotkey '{}': {e}", name),
        }
        self.refresh_lists();
        if self.selected_hotkey.as_deref() == Some(name) {
            self.select_hotkey(None);
        }
        self.sync_hotkeys_to_engine();
    }

    fn rename_hotkey(&mut self, old: &str, new: &str) {
        let new = if new.to_lowercase().ends_with(".txt") {
            new.to_string()
        } else {
            format!("{new}.txt")
        };
        if new.is_empty() || new == old {
            return;
        }
        match std::fs::rename(
            crate::paths::hotkeys_dir().join(old),
            crate::paths::hotkeys_dir().join(&new),
        ) {
            Ok(_) => crate::log_info!("renamed hotkey '{}' -> '{}'", old, new),
            Err(e) => crate::log_error!("failed to rename hotkey '{}': {e}", old),
        }
        self.refresh_lists();
        if self.selected_hotkey.as_deref() == Some(old) {
            self.loaded_hotkey = None;
            self.selected_hotkey = Some(new);
        }
        self.hk_renaming = false;
        self.sync_hotkeys_to_engine();
    }

    // ---- recording ----------------------------------------------------------

    /// Start listening for the next key/button press (single field).
    fn start_recording(&mut self, target: RecordTarget) {
        self.state.request_record();
        self.record_target = Some(target);
        self.record_armed_at = Some(Instant::now());
        crate::log_info!("recording started");
    }

    /// Start recording a whole macro (presses, releases and optional delays).
    fn start_macro_recording(&mut self, record_delays: bool) {
        *crate::state::lock(&self.state.macro_record) = Some(MacroRecordState {
            record_delays,
            actions: Vec::new(),
            last: None,
        });
        self.macro_recording = true;
        self.record_armed_at = Some(Instant::now());
        self.edited.actions.clear();
        self.record_target = None;
        crate::log_info!(
            "macro recording started (delays: {})",
            if record_delays { "on" } else { "off" }
        );
    }

    fn stop_macro_recording(&mut self, reason: &str) {
        self.state.macro_record_stop.store(false, std::sync::atomic::Ordering::SeqCst);
        *crate::state::lock(&self.state.macro_record) = None;
        self.macro_recording = false;
        crate::log_info!("macro recording stopped ({reason})");
    }

    /// Check whether a single-key recording finished this frame and apply it.
    fn poll_recording(&mut self) {
        // Esc pressed during macro recording -> stop.
        if self.macro_recording
            && self
                .state
                .macro_record_stop
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.stop_macro_recording("Esc pressed");
            return;
        }
        if self.record_target.is_none() {
            return;
        }
        if let Some((device, code)) = self.state.take_record_result() {
            let target = self.record_target.take();
            if code == model::KEY_ESC {
                self.record_armed_at = None;
                crate::log_info!("recording cancelled (Esc)");
                return;
            }
            // The click on the ⏺ Record button itself can arrive as the first
            // captured mouse press — ignore it and keep listening for the
            // key/button the user actually wants.
            if let Some(armed) = self.record_armed_at {
                if device == Device::Mouse && armed.elapsed() < std::time::Duration::from_millis(400)
                {
                    crate::log_info!("ignored the record button's own click; still recording");
                    self.state.request_record();
                    self.record_target = target;
                    return;
                }
            }
            self.record_armed_at = None;
            match target {
                Some(RecordTarget::MacroAction(i)) => {
                    if let Some(a) = self.edited.actions.get_mut(i) {
                        *a = match (*a, device) {
                            (Action::MouseDown(_), _) => Action::MouseDown(code),
                            (Action::MouseUp(_), _) => Action::MouseUp(code),
                            _ => {
                                if device == Device::Mouse {
                                    Action::MouseDown(code)
                                } else {
                                    Action::KeyDown(code)
                                }
                            }
                        };
                    }
                }
                Some(RecordTarget::HotkeyTrigger) => {
                    self.edited_hk.device = device;
                    self.edited_hk.code = code;
                    self.mark_hotkey_changed();
                }
                None => {}
            }
        }
    }

    fn open_folder(&self, path: &std::path::Path, what: &str) {
        match std::process::Command::new("xdg-open").arg(path).spawn() {
            Ok(_) => crate::log_info!("opened {} in file browser ({what})", path.display()),
            Err(e) => crate::log_error!("failed to open file browser: {e}"),
        }
    }
}

impl MuseApp {
    /// Park the UI state so the next window session (after close-to-tray)
    /// reopens exactly where the user left off.
    fn stash_ui(&mut self) {
        let mut mem = crate::state::lock(&self.flags.ui);
        mem.tab = Some(self.tab);
        mem.selected_macro = self.selected_macro.clone();
        mem.loaded_macro = self.loaded_macro.clone();
        mem.edited = Some(self.edited.clone());
        mem.renaming = self.renaming;
        mem.rename_buf = self.rename_buf.clone();
        mem.selected_hotkey = self.selected_hotkey.clone();
        mem.loaded_hotkey = self.loaded_hotkey.clone();
        mem.edited_hk = Some(self.edited_hk.clone());
        mem.hk_renaming = self.hk_renaming;
        mem.hk_rename_buf = self.hk_rename_buf.clone();
    }

    /// Follow the window geometry so the next window session can reopen
    /// with the same size (Wayland ignores programmatic placement, but the
    /// size is honoured).
    fn track_window_size(&mut self, ctx: &egui::Context) {
        let (mut rect, mut max) = (None, false);
        ctx.input(|i| {
            let vp = i.viewport();
            rect = vp.inner_rect;
            max = vp.maximized.unwrap_or(false);
        });
        if let Some(r) = rect {
            if r.width() > 50.0 && r.height() > 50.0 {
                let mut mem = crate::state::lock(&self.flags.ui);
                let size = [r.width(), r.height()];
                if mem.window_size != Some(size) || mem.maximized != max {
                    mem.window_size = Some(size);
                    mem.maximized = max;
                }
            }
        }
    }

    /// The ✕ button was pressed (or a close was otherwise requested).
    /// eframe 0.28 has no on_close_event hook, so this is polled from
    /// update(): we record what this close means for the process and then
    /// The ✕ button was pressed (or the desktop asked to close the window).
    ///
    /// With close-to-tray ON the window must NOT be destroyed: eframe 0.28
    /// caches the winit event loop in a thread-local, winit 0.29 refuses to
    /// ever create another event loop, so a destroyed Wayland window stays
    /// as a frozen zombie and its connection cannot be cleaned up without
    /// poisoning any later session. Instead we CANCEL the close, minimize,
    /// and let KWin (compositor-side scripting) drop the taskbar entry —
    /// the window object, its UI state and the Wayland connection all stay
    /// alive and healthy. The tray icon brings it back.
    ///
    /// With close-to-tray OFF (or a real quit pending) the window is
    /// allowed to close and the process exits.
    fn on_close_requested(&mut self) {
        // A sticky outcome (e.g. tray Quit arrived first) always wins.
        let quit_now = self.flags.quit.load(Ordering::SeqCst)
            || self.flags.take_outcome() == Some(WindowOutcome::Quit);
        if quit_now || !self.settings.close_to_tray {
            // INFO level on purpose: the close decision is the one trace we
            // must always see in user-supplied logs.
            crate::log_info!(
                "close requested → Quit (close_to_tray={})",
                self.settings.close_to_tray
            );
            self.stash_ui();
            self.flags.set_outcome(WindowOutcome::Quit);
            // Deliberately NOT sending CancelClose: the window is destroyed
            // and the process exits.
            return;
        }
        crate::log_info!(
            "close requested → hide to tray (cancel close, KWin skipTaskbar + minimize)"
        );
        self.stash_ui();
        self.flags.set_outcome(WindowOutcome::HideToTray);
        // Keep the window (cancel the close), then vanish from the screen
        // and the taskbar — entirely compositor-side, in one KWin script.
        // (winit's own Minimized() is deliberately NOT used: the client-side
        // minimize races the scripted property writes, and after the first
        // hide/show cycle the taskbar stopped honouring skipTaskbar set from
        // the wrong side of that race.) If KWin scripting is unavailable the
        // close still cannot proceed — stay open and say so.
        self.ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        crate::kwin::hide_window();
    }
}


impl eframe::App for MuseApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // --- quit request (tray menu / SIGTERM/SIGINT / autotest) ----------
        if self.flags.quit.swap(false, Ordering::SeqCst) {
            crate::log_info!("quit requested — closing the window for real");
            // Sticky, so the close frame below cannot misread it as a
            // close-to-tray close.
            self.flags.set_outcome(WindowOutcome::Quit);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // --- show/raise request while the window is open -------------------
        if self.flags.restore.swap(false, Ordering::SeqCst) {
            // The window already exists: try to un-minimize + raise it.
            // Raising is not permitted on Wayland, so this is best effort
            // (it does work after a manual minimize on X11 sessions).
            crate::log_info!("show requested — un-minimizing the window");
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            // Wayland: winit cannot unminimize — KWin (compositor) can.
            crate::kwin::show_window();
        }
        // --- autotest: simulate pressing the ✕ button ----------------------
        if self.flags.autotest_close.swap(false, Ordering::SeqCst) {
            crate::logging::log("AUTOTEST", "simulating the close (✕) button");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // --- ✕ close button -----------------------------------------------
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested {
            self.on_close_requested();
        }
        // Remember the window geometry for the next window session.
        self.track_window_size(ctx);

        self.refresh_lists();
        self.poll_recording();

        // Apply pending hotkey edits (debounced so drags write once).
        if let Some(t) = self.hk_pending {
            if t.elapsed() >= std::time::Duration::from_millis(300) {
                self.apply_hotkey();
            }
        }

        // Left slide-out menu ------------------------------------------------
        egui::SidePanel::left("nav_panel")
            .exact_width(195.0)
            .resizable(false)
            .show(ctx, |ui| {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.heading(
                        egui::RichText::new(concat!("MacroMuse v", env!("CARGO_PKG_VERSION")))
                            .strong(),
                    );
                });
                ui.add_space(10.0);
                ui.separator();

                for (tab, label) in [
                    (Tab::Macros, "Macros"),
                    (Tab::Hotkeys, "Hotkeys"),
                    (Tab::Settings, "Settings"),
                ] {
                    ui.add_space(4.0);
                    let selected = self.tab == tab;
                    let text = egui::RichText::new(label).size(16.0);
                    if ui
                        .add_sized(
                            [ui.available_width() - 16.0, 30.0],
                            egui::SelectableLabel::new(selected, text),
                        )
                        .clicked()
                    {
                        self.tab = tab;
                        self.renaming = false;
                        self.hk_renaming = false;
                    }
                }

                // Live list of currently running macros (bottom of the panel).
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(8.0);
                    if let Some(err) = self.state.recent_trigger_error() {
                        ui.label(
                            egui::RichText::new(&err)
                                .small()
                                .color(egui::Color32::from_rgb(0xd9, 0x53, 0x4f)),
                        );
                    }
                    let running = crate::state::lock(&self.state.running).clone();
                    if !running.is_empty() {
                        ui.label(
                            egui::RichText::new("Running macros")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(0x53, 0xc4, 0x6e)),
                        );
                        for (trigger, macro_name) in running {
                            ui.label(
                                egui::RichText::new(format!(
                                    "● {} → {}",
                                    trigger,
                                    macro_name.trim_end_matches(".txt")
                                ))
                                .small(),
                            );
                        }
                        ui.add_space(4.0);
                        ui.separator();
                    }
                });
            });

        // Bottom bar: stop-all toggle + engine status ------------------------
        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.0);
                let paused = !self.state.all_enabled.load(std::sync::atomic::Ordering::SeqCst);
                let mut want_paused = paused;
                if ui
                    .add(DarkCheckbox::new(
                        &mut want_paused,
                        egui::RichText::new("Stop all macros & hotkeys").strong(),
                    ))
                    .on_hover_text(
                        "When ticked, no hotkeys fire and any running macro stops \
                         at its next step. Untick to resume.",
                    )
                    .changed()
                {
                    self.state
                        .all_enabled
                        .store(!want_paused, std::sync::atomic::Ordering::SeqCst);
                    if want_paused {
                        crate::log_info!("all macros & hotkeys STOPPED by user");
                    } else {
                        crate::log_info!("macros & hotkeys resumed by user");
                    }
                }
                if paused {
                    ui.label(
                        egui::RichText::new("— macros are stopped —")
                            .color(WARN)
                            .strong(),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    let status = crate::state::lock(&self.state.engine_status).clone();
                    let (word, color) = if status.running {
                        ("running", egui::Color32::from_rgb(0x53, 0xc4, 0x6e))
                    } else {
                        ("problem", egui::Color32::from_rgb(0xd9, 0x53, 0x4f))
                    };
                    ui.label(egui::RichText::new(&status.message).small().weak());
                    ui.label(egui::RichText::new(word).small().color(color));
                });
            });
            ui.add_space(4.0);
        });

        // Main content ---------------------------------------------------------
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Macros => self.ui_macros(ui),
            Tab::Hotkeys => self.ui_hotkeys(ui),
            Tab::Settings => self.ui_settings(ui),
        });

        // Keep polling while recording so the UI stays live.
        if self.macro_recording || self.record_target.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
}

// ---------------------------------------------------------------------------
// Macros tab
// ---------------------------------------------------------------------------
impl MuseApp {
    fn ui_macros(&mut self, ui: &mut egui::Ui) {
        self.sync_macro_selection();
        ui.heading("Macros");
        ui.add_space(6.0);

        // File selector row (wraps on narrow windows) -------------------------
        ui.horizontal_wrapped(|ui| {
            let selected = self
                .selected_macro
                .clone()
                .unwrap_or_else(|| "— select a macro —".into());
            egui::ComboBox::from_id_source("macro_select")
                .width(260.0)
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    combo_list(ui, |ui| {
                        if self.macro_files.is_empty() {
                            ui.label(egui::RichText::new("No macros yet").weak());
                        }
                        for name in self.macro_files.clone() {
                            ui.selectable_value(
                                &mut self.selected_macro,
                                Some(name.clone()),
                                name.clone(),
                            );
                        }
                    });
                });
            if ui.button("+ New macro").clicked() {
                self.create_macro();
            }
            if let Some(name) = self.selected_macro.clone() {
                if ui.button("Rename").clicked() {
                    self.renaming = !self.renaming;
                    self.rename_buf = name.trim_end_matches(".txt").to_string();
                }
                if ui.button("Delete").clicked() {
                    self.delete_macro(&name);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Open macros folder")
                    .on_hover_text("Open ~/.MacroMuse/Macros in the file browser")
                    .clicked()
                {
                    let dir = crate::paths::macros_dir();
                    self.open_folder(&dir, "macros");
                }
            });
        });

        // Reload immediately if the selection changed in the dropdown above.
        self.sync_macro_selection();

        if self.renaming {
            if let Some(name) = self.selected_macro.clone() {
                ui.horizontal(|ui| {
                    ui.label("New name:");
                    let resp = ui.text_edit_singleline(&mut self.rename_buf);
                    if ui.button("Apply").clicked()
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let new_name = self.rename_buf.clone();
                        self.rename_macro(&name, &new_name);
                    }
                    if ui.button("Cancel").clicked() {
                        self.renaming = false;
                    }
                });
            }
        }

        ui.add_space(8.0);
        ui.separator();

        let Some(selected_name) = self.selected_macro.clone() else {
            ui.add_space(20.0);
            ui.label(
                egui::RichText::new(
                    "Select a macro above, or press the + New macro button to create one.",
                )
                .weak(),
            );
            return;
        };

        // Recording hint (only for per-action recordings started here)
        if matches!(self.record_target, Some(RecordTarget::MacroAction(_))) {
            ui.add(egui::Label::new(
                egui::RichText::new("Recording — press any key or mouse button now… (Esc to cancel)")
                    .strong(),
            ));
            if let Some(armed) = self.record_armed_at {
                if armed.elapsed() >= std::time::Duration::from_secs(5) {
                    ui.label(
                        egui::RichText::new(
                            "Note: still nothing captured — see Settings → Engine.",
                        )
                        .color(WARN),
                    );
                }
            }
            ui.add_space(4.0);
        }

        // Right-hand panel: record macro + add building blocks ----------------
        let recording = self.macro_recording;
        egui::SidePanel::right("macro_tools_panel")
            .resizable(true)
            .default_width(225.0)
            .width_range(180.0..=330.0)
            .show_inside(ui, |ui| {
                ui.add_space(4.0);
                ui.heading(egui::RichText::new("Record").size(17.0));
                ui.add_space(2.0);
                if !recording {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button("Record macro")
                            .on_hover_text(
                                "Record everything you press and release into this macro. \
                                 Press Esc or the stop button to finish.",
                            )
                            .clicked()
                        {
                            self.start_macro_recording(self.record_delays);
                        }
                    });
                    ui.add(DarkCheckbox::new(&mut self.record_delays, "Record delays"))
                        .on_hover_text(
                            "Also record the pauses between your inputs as Delay blocks",
                        );
                } else {
                    ui.label(
                        egui::RichText::new("Recording…")
                            .color(WARN)
                            .strong(),
                    );
                    if ui.button("Stop recording").clicked() {
                        self.stop_macro_recording("stop button");
                    }
                    ui.label(
                        egui::RichText::new("(or press Esc)")
                            .small()
                            .weak(),
                    );
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.heading(egui::RichText::new("Add building block").size(17.0));
                ui.add_space(2.0);
                let blocks = [
                    ("Delay (ms)", "Wait before the next action", 0usize),
                    ("Press down mouse button", "Click a mouse button down", 1),
                    ("Release mouse button", "Release a mouse button", 2),
                    ("Press down keyboard key", "Press a key down", 3),
                    ("Release keyboard key", "Release a keyboard key", 4),
                ];
                for (label, tip, k) in blocks {
                    if ui
                        .add_enabled(
                            !recording,
                            egui::Button::new(label).min_size(egui::vec2(
                                ui.available_width(),
                                26.0,
                            )),
                        )
                        .on_hover_text(tip)
                        .clicked()
                    {
                        let new_action = match k {
                            0 => Action::Delay(100),
                            1 => Action::MouseDown(0x110),
                            2 => Action::MouseUp(0x110),
                            3 => Action::KeyDown(0x1E),
                            _ => Action::KeyUp(0x1E),
                        };
                        self.edited.actions.push(new_action);
                    }
                }
            });

        // Action list -----------------------------------------------------------
        egui::ScrollArea::vertical().show(ui, |ui| {

            // Live preview while a macro recording is running.
            if self.macro_recording {
                let live = {
                    let guard = crate::state::lock(&self.state.macro_record);
                    guard.as_ref().map(|r| r.actions.clone())
                };
                if let Some(live) = live {
                    if self.edited.actions != live {
                        self.edited.actions = live;
                    }
                }
            }

            let actions_len = self.edited.actions.len();
            if actions_len == 0 {
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new(
                        "This macro is empty — use the panel on the right to add building \
                         blocks, or record a macro.",
                    )
                    .weak(),
                );
            }
            let mut remove: Option<usize> = None;
            let mut row_rects: Vec<egui::Rect> = Vec::new();
            // End a drag when the mouse button is released.
            if self.dragging_action.is_some() && !ui.input(|i| i.pointer.primary_down()) {
                self.dragging_action = None;
            }
            for i in 0..actions_len {
                let row = ui.horizontal_wrapped(|ui| {
                    // Drag handle: painted grip dots.
                    let (grip_rect, grip) =
                        ui.allocate_exact_size(egui::vec2(12.0, 20.0), egui::Sense::drag());
                    let fg = if self.dragging_action == Some(i) {
                        ACCENT
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    for dy in [-6.0_f32, -2.0, 2.0, 6.0] {
                        for dx in [-3.0_f32, 3.0] {
                            ui.painter().circle_filled(
                                egui::pos2(grip_rect.center().x + dx, grip_rect.center().y + dy),
                                1.3,
                                fg,
                            );
                        }
                    }
                                        // NOTE: do not rely on drag_started() — egui can apply
                    // the press→drag transition after this frame's widget
                    // pass, so the edge would be missed. Claim the drag from
                    // `dragged()` instead (it stays true while dragging).
                    if self.dragging_action.is_none() && grip.dragged() {
                        self.dragging_action = Some(i);
                    }
                    ui.monospace(format!("{:>2}.", i + 1));
                    self.ui_action_row(ui, i);
                    if icon_button(ui, IconKind::Up, "Move up", i > 0) {
                        self.edited.actions.swap(i - 1, i);
                    }
                    if icon_button(ui, IconKind::Down, "Move down", i + 1 < actions_len) {
                        self.edited.actions.swap(i, i + 1);
                    }
                    if icon_button(ui, IconKind::Delete, "Remove this action", true) {
                        // Collect and apply AFTER the loop: mutating the list
                        // while later rows still render would index past the
                        // end and crash.
                        remove = Some(i);
                    }
                });
                row_rects.push(row.response.rect);
                if self.dragging_action == Some(i) {
                    ui.painter().rect_stroke(
                        row.response.rect,
                        4.0,
                        egui::Stroke::new(1.5_f32, ACCENT),
                    );
                }
                ui.add_space(2.0);
            }
            // Drop-target detection uses the PREVIOUS frame's row rects.
            // Dropping ON a row places the block at that row's position;
            // dropping BELOW the last row moves it to the end.
            if let Some(drag_i) = self.dragging_action {
                let pointer = ui.input(|i| i.pointer.latest_pos());
                if let Some(pos) = pointer {
                    let mut target: Option<usize> = None;
                    for (j, r) in self.action_rects.iter().enumerate() {
                        if r.contains(pos) {
                            if j != drag_i {
                                target = Some(j);
                            }
                            break;
                        }
                    }
                    if target.is_none() {
                        if let Some(last) = self.action_rects.last() {
                            if pos.y > last.bottom() && drag_i != actions_len - 1 {
                                target = Some(actions_len - 1);
                            }
                        }
                    }
                    if let Some(j) = target {
                        let moved = self.edited.actions.remove(drag_i);
                        // Post-removal index: dragging down lands after the
                        // target row, dragging up lands before it.
                        self.edited.actions.insert(j, moved);
                        self.dragging_action = Some(j);
                    }
                }
            }
            self.action_rects = row_rects;
            if let Some(i) = remove {
                self.edited.actions.remove(i);
                self.dragging_action = None;
                crate::log_info!("removed action {} from editor", i + 1);
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(4.0);

            // Per-macro reliability setting ---------------------------------
            ui.horizontal(|ui| {
                ui.label("Minimum press duration:");
                let mut mp = self.edited.min_press_ms;
                if ui
                    .add(
                        egui::DragValue::new(&mut mp)
                            .speed(1.0)
                            .range(0..=500)
                            .suffix(" ms"),
                    )
                    .on_hover_text(
                        "How long injected key/button presses are held down at minimum. \
                         Games that read input once per frame (Unity, etc.) can miss \
                         shorter presses. 20 ms is a good default; 0 disables this. \
                         Saved with this macro.",
                    )
                    .changed()
                {
                    self.edited.min_press_ms = mp;
                    crate::log_info!(
                        "macro '{}' min press duration set to {} ms",
                        selected_name,
                        mp
                    );
                }
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(4.0);

            // Save row -----------------------------------------------------------
            let differs = self.macro_differs();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(differs, egui::Button::new("Save macro"))
                    .on_hover_text(if differs {
                        "Write the macro to its file"
                    } else {
                        "No changes to save"
                    })
                    .clicked()
                {
                    self.save_macro();
                }
                if differs {
                    ui.label(egui::RichText::new("Unsaved changes").weak().italics());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(14.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "File: ~/.MacroMuse/Macros/{selected_name}"
                        ))
                        .small()
                        .weak(),
                    );
                });
            });
        });
    }

    /// Draw the editor widgets for action `i`.
    fn ui_action_row(&mut self, ui: &mut egui::Ui, i: usize) {
        let recording_this = self.record_target == Some(RecordTarget::MacroAction(i));
        let action = self.edited.actions[i];
        match action {
            Action::Delay(_) => {
                ui.label("Delay:");
                let mut ms = match self.edited.actions[i] {
                    Action::Delay(ms) => ms,
                    _ => 0,
                };
                let w = ui.add(
                    egui::DragValue::new(&mut ms)
                        .speed(10.0)
                        .range(0..=3_600_000)
                        .suffix(" ms"),
                );
                if w.changed() {
                    self.edited.actions[i] = Action::Delay(ms);
                }
            }
            Action::MouseDown(code) | Action::MouseUp(code) => {
                let is_down = matches!(self.edited.actions[i], Action::MouseDown(_));
                ui.label(if is_down { "Mouse down:" } else { "Mouse up:" });
                let mut sel = code;
                egui::ComboBox::from_id_source(format!("mb_{i}"))
                    .selected_text(model::event_name(Device::Mouse, code))
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        combo_list(ui, |ui| {
                            let mut options: Vec<(u16, String)> = model::MOUSE_BUTTONS
                                .iter()
                                .map(|(c, n)| (*c, n.to_string()))
                                .collect();
                            if !options.iter().any(|(c, _)| *c == code) {
                                options.push((code, model::event_name(Device::Mouse, code)));
                            }
                            for (c, n) in options {
                                ui.selectable_value(&mut sel, c, n);
                            }
                        });
                    });
                if sel != code {
                    self.edited.actions[i] = if is_down {
                        Action::MouseDown(sel)
                    } else {
                        Action::MouseUp(sel)
                    };
                }
                let label = if recording_this { "…" } else { "Record" };
                if ui
                    .small_button(label)
                    .on_hover_text("Record: press any mouse button and it will be used here")
                    .clicked()
                {
                    self.start_recording(RecordTarget::MacroAction(i));
                }
            }
            Action::KeyDown(code) | Action::KeyUp(code) => {
                let is_down = matches!(self.edited.actions[i], Action::KeyDown(_));
                ui.label(if is_down { "Key down:" } else { "Key up:" });
                let mut sel = code;
                egui::ComboBox::from_id_source(format!("kb_{i}"))
                    .selected_text(model::event_name(Device::Keyboard, code))
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        combo_list(ui, |ui| {
                            let mut options: Vec<(u16, String)> = model::COMMON_KEYS
                                .iter()
                                .map(|(c, n)| (*c, n.to_string()))
                                .collect();
                            if !options.iter().any(|(c, _)| *c == code) {
                                options.push((code, model::event_name(Device::Keyboard, code)));
                            }
                            for (c, n) in options {
                                ui.selectable_value(&mut sel, c, n);
                            }
                        });
                    });
                if sel != code {
                    self.edited.actions[i] = if is_down {
                        Action::KeyDown(sel)
                    } else {
                        Action::KeyUp(sel)
                    };
                }
                let label = if recording_this { "…" } else { "Record" };
                if ui
                    .small_button(label)
                    .on_hover_text("Record: press any keyboard key and it will be used here")
                    .clicked()
                {
                    self.start_recording(RecordTarget::MacroAction(i));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Hotkeys tab
// ---------------------------------------------------------------------------
impl MuseApp {
    fn ui_hotkeys(&mut self, ui: &mut egui::Ui) {
        self.sync_hotkey_selection();
        ui.heading("Hotkeys");
        ui.add_space(6.0);

        // Toolbar row (wraps on narrow windows) -------------------------------
        ui.horizontal_wrapped(|ui| {
            if ui.button("+ New hotkey").clicked() {
                self.create_hotkey();
            }
            if let Some(name) = self.selected_hotkey.clone() {
                if ui.button("Rename").clicked() {
                    self.hk_renaming = !self.hk_renaming;
                    self.hk_rename_buf = name.trim_end_matches(".txt").to_string();
                }
                if ui.button("Delete").clicked() {
                    self.delete_hotkey(&name);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Open hotkeys folder")
                    .on_hover_text("Open ~/.MacroMuse/Hotkeys in the file browser")
                    .clicked()
                {
                    let dir = crate::paths::hotkeys_dir();
                    self.open_folder(&dir, "hotkeys");
                }
            });
        });

        // Right-hand panel: scrollable list of hotkeys with active toggles ----
        egui::SidePanel::right("hotkey_list_panel")
            .resizable(true)
            .default_width(250.0)
            .width_range(190.0..=340.0)
            .show_inside(ui, |ui| {
                ui.add_space(4.0);
                ui.heading(egui::RichText::new("Your hotkeys").size(16.0));
                ui.add_space(2.0);
                if self.hotkey_infos.is_empty() {
                    ui.label(
                        egui::RichText::new("No hotkeys yet — press the + New hotkey button.")
                            .weak(),
                    );
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (name, info) in self.hotkey_infos.clone() {
                        let selected = self.selected_hotkey.as_deref() == Some(name.as_str());
                        ui.horizontal(|ui| {
                            // Active toggle: flips the file + engine immediately.
                            let mut active = info.enabled;
                            if ui
                                .add(DarkCheckbox::new(&mut active, ""))
                                .on_hover_text(if active {
                                    "Active — untick to disable this hotkey"
                                } else {
                                    "Inactive — tick to enable this hotkey"
                                })
                                .changed()
                                && active != info.enabled
                            {
                                self.set_hotkey_active(&name, active);
                            }
                            // Only show the trigger when it is a known
                            // key/button (avoids "- Button" noise).
                            let trig = match info.device {
                                Device::Mouse => {
                                    let n = model::mouse_name(info.code);
                                    if n == "Button" { None } else { Some(n.to_string()) }
                                }
                                Device::Keyboard => {
                                    let n = model::key_name(info.code);
                                    if n == "Key" { None } else { Some(n.to_string()) }
                                }
                            };
                            let mut label = name.trim_end_matches(".txt").to_string();
                            if let Some(t) = &trig {
                                label.push_str(&format!(" - {t}"));
                            }
                            if !info.enabled {
                                label.push_str(" (off)");
                            }
                            let row_resp = ui.selectable_label(selected, &label)
                                .on_hover_text(format!(
                                    "Trigger: {} · macro: {}",
                                    trig.as_deref().unwrap_or("unknown"),
                                    if info.macro_file.is_empty() { "none" } else { &info.macro_file }
                                ));
                            row_resp.context_menu(|ui| {
                                if ui.button("Rename").clicked() {
                                    self.hk_renaming = true;
                                    self.hk_rename_buf =
                                        name.trim_end_matches(".txt").to_string();
                                    ui.close_menu();
                                }
                                if ui.button("Delete").clicked() {
                                    let name = name.clone();
                                    ui.close_menu();
                                    self.delete_hotkey(&name);
                                }
                            });
                            if row_resp.clicked() {
                                self.selected_hotkey = Some(name.clone());
                            }
                        });
                    }
                });
            });

        // Reload immediately if the selection changed in the list above.
        self.sync_hotkey_selection();

        if self.hk_renaming {
            if let Some(name) = self.selected_hotkey.clone() {
                ui.horizontal(|ui| {
                    ui.label("New name:");
                    let resp = ui.text_edit_singleline(&mut self.hk_rename_buf);
                    if ui.button("Apply").clicked()
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let new_name = self.hk_rename_buf.clone();
                        self.rename_hotkey(&name, &new_name);
                    }
                    if ui.button("Cancel").clicked() {
                        self.hk_renaming = false;
                    }
                });
            }
        }

        ui.add_space(8.0);
        ui.separator();

        let Some(selected_name) = self.selected_hotkey.clone() else {
            ui.add_space(20.0);
            ui.label(
                egui::RichText::new(
                    "Select a hotkey from the list, or press the + New hotkey button to create one.",
                )
                .weak(),
            );
            return;
        };

        if self.record_target == Some(RecordTarget::HotkeyTrigger) {
            ui.add(egui::Label::new(
                egui::RichText::new("Recording — press any key or mouse button now… (Esc to cancel)")
                    .strong(),
            ));
            if let Some(armed) = self.record_armed_at {
                if armed.elapsed() >= std::time::Duration::from_secs(5) {
                    ui.label(
                        egui::RichText::new(
                            "Note: still nothing captured. If this persists, check \
                             Settings → Engine: “Physical input devices monitored” \
                             must be at least 1, and the engine thread must be alive.",
                        )
                        .color(WARN),
                    );
                }
            }
            ui.add_space(4.0);
        }

        egui::ScrollArea::both()
            .id_source("hk_params_scroll")
            .show(ui, |ui| {
            let hk = self.edited_hk.clone();
            egui::Grid::new("hotkey_params")
                .num_columns(2)
                .spacing([12.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Hotkey:");
                    ui.horizontal_wrapped(|ui| {
                        let recording = self.record_target == Some(RecordTarget::HotkeyTrigger);
                        let mut dev = hk.device;
                        egui::ComboBox::from_id_source("hk_device")
                            .width(105.0)
                            .selected_text(dev.label())
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut dev, Device::Keyboard, "Keyboard");
                                ui.selectable_value(&mut dev, Device::Mouse, "Mouse");
                            });
                        if dev != hk.device {
                            self.edited_hk.device = dev;
                            self.mark_hotkey_changed();
                        }
                        let mut sel = hk.code;
                        egui::ComboBox::from_id_source("hk_code")
                            .width(140.0)
                            .selected_text(model::event_name(dev, hk.code))
                            .show_ui(ui, |ui| {
                                combo_list(ui, |ui| {
                                    let mut options: Vec<(u16, String)> = if dev == Device::Mouse {
                                        model::MOUSE_BUTTONS
                                            .iter()
                                            .map(|(c, n)| (*c, n.to_string()))
                                            .collect()
                                    } else {
                                        model::COMMON_KEYS
                                            .iter()
                                            .map(|(c, n)| (*c, n.to_string()))
                                            .collect()
                                    };
                                    if !options.iter().any(|(c, _)| *c == hk.code) {
                                        options.push((hk.code, model::event_name(dev, hk.code)));
                                    }
                                    for (c, n) in options {
                                        ui.selectable_value(&mut sel, c, n);
                                    }
                                });
                            });
                        if sel != hk.code {
                            self.edited_hk.code = sel;
                            self.mark_hotkey_changed();
                        }
                        let label = if recording {
                            "Recording…"
                        } else {
                            "Record"
                        };
                        if ui
                            .button(label)
                            .on_hover_text(
                                "Record: press any key or mouse button and it becomes the hotkey",
                            )
                            .clicked()
                        {
                            self.start_recording(RecordTarget::HotkeyTrigger);
                        }
                    });
                    ui.end_row();

                    ui.label("Run macro:");
                    ui.horizontal_wrapped(|ui| {
                        let mut chosen = self.edited_hk.macro_file.clone();
                        let display = if chosen.is_empty() {
                            "— none —".to_string()
                        } else {
                            chosen.clone()
                        };
                        egui::ComboBox::from_id_source("hk_macro")
                            .width(200.0)
                            .selected_text(display)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut chosen, String::new(), "— none —");
                                for name in self.macro_files.clone() {
                                    ui.selectable_value(&mut chosen, name.clone(), name.clone());
                                }
                            });
                        if chosen != self.edited_hk.macro_file {
                            self.edited_hk.macro_file = chosen;
                            self.mark_hotkey_changed();
                        }
                        // Warn when the selected macro file no longer exists.
                        if !self.edited_hk.macro_file.is_empty()
                            && !self.macro_files.contains(&self.edited_hk.macro_file)
                        {
                            ui.label(
                                egui::RichText::new(format!(
                                    "⚠ '{}' not found",
                                    self.edited_hk.macro_file
                                ))
                                .color(WARN),
                            );
                        }
                    });
                    ui.end_row();

                    ui.label("Trigger mode:")
                        .on_hover_text("How the macro behaves when the hotkey is used");
                    ui.vertical(|ui| {
                        let mut once = !self.edited_hk.repeat && !self.edited_hk.toggle;
                        let mut rep = self.edited_hk.repeat;
                        let mut tgl = self.edited_hk.toggle;

                        if ui
                            .add(DarkCheckbox::new(&mut once, "Play once"))
                            .on_hover_text("Run the macro once per press")
                            .changed()
                            && once
                        {
                            self.edited_hk.repeat = false;
                            self.edited_hk.toggle = false;
                            self.mark_hotkey_changed();
                        }
                        if ui
                            .add(DarkCheckbox::new(&mut rep, "Repeat while held"))
                            .on_hover_text(
                                "Keep running the macro for as long as the hotkey is held",
                            )
                            .changed()
                        {
                            self.edited_hk.repeat = rep;
                            if rep {
                                self.edited_hk.toggle = false;
                            } else if !self.edited_hk.toggle {
                                // Unchecking the active mode reverts to play-once.
                                self.edited_hk.repeat = true;
                            }
                            self.mark_hotkey_changed();
                        }
                        if ui
                            .add(DarkCheckbox::new(&mut tgl, "Toggle on press"))
                            .on_hover_text(
                                "Pressing the hotkey starts repeating the macro; \
                                 pressing it again stops",
                            )
                            .changed()
                        {
                            self.edited_hk.toggle = tgl;
                            if tgl {
                                self.edited_hk.repeat = false;
                            } else if !self.edited_hk.repeat {
                                self.edited_hk.toggle = true;
                            }
                            self.mark_hotkey_changed();
                        }
                    });
                    ui.end_row();

                    ui.label("Delay between repeats:");
                    ui.horizontal_wrapped(|ui| {
                        let mut ud = self.edited_hk.use_delay;
                        if ui
                            .add_enabled(
                                (self.edited_hk.repeat || self.edited_hk.toggle)
                                    && self.edited_hk.use_delay,
                                DarkCheckbox::new(&mut ud, "use delay"),
                            )
                            .on_hover_text(
                                "When on: pause the set delay between runs. When off: repeat back-to-back.",
                            )
                            .changed()
                        {
                            self.edited_hk.use_delay = ud;
                            self.mark_hotkey_changed();
                        }
                        ui.add_enabled(
                            (self.edited_hk.repeat || self.edited_hk.toggle)
                                && self.edited_hk.use_delay,
                            egui::DragValue::new(&mut self.edited_hk.repeat_delay_ms)
                                .speed(10.0)
                                .range(1..=3_600_000)
                                .suffix(" ms"),
                        );
                    });
                    ui.end_row();

                    ui.label("Run on release:");
                    let mut or = self.edited_hk.on_release;
                    if ui.add(DarkCheckbox::new(&mut or, "instead of on press")).changed() {
                        self.edited_hk.on_release = or;
                        self.mark_hotkey_changed();
                    }
                    ui.end_row();
                });

            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(format!(
                    "Changes apply automatically · File: ~/.MacroMuse/Hotkeys/{selected_name}"
                ))
                .small()
                .weak(),
            );

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(4.0);
            ui.collapsing("How hotkeys work", |ui| {
                ui.label("A hotkey runs one of your macros whenever you press its trigger key or mouse button.");
                ui.add_space(6.0);
                ui.label(egui::RichText::new("The options explained:").strong());
                ui.label("• Hotkey — the key or mouse button that fires the macro. Use the dropdowns or press Record and then the key/button you want.");
                ui.label("• Run macro — which macro starts when the hotkey fires.");
                ui.label("• Repeat while held — the macro runs over and over for as long as you hold the trigger, instead of once per press.");
                ui.label("• Use delay between repeats — with repeat on: tick to pause the set delay between runs, untick to run back-to-back.");
                ui.label("• Delay between repeats — how long to wait between runs, in milliseconds.");
                ui.label("• Run on release — the macro only starts when you let go of the trigger instead of when you press it.");
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "Note: the trigger itself still reaches the focused application — MacroMuse never grabs your keys. Use the \"Stop all macros & hotkeys\" toggle in the bottom bar to pause everything at once.",
                    )
                    .weak(),
                );
            });
        });
    }
}

// ---------------------------------------------------------------------------
// Settings tab
// ---------------------------------------------------------------------------
impl MuseApp {
    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_source("settings_scroll")
            .show(ui, |ui| self.ui_settings_inner(ui));
    }

    fn ui_settings_inner(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.add_space(8.0);

        egui::Grid::new("settings_grid")
            .num_columns(2)
            .spacing([14.0, 12.0])
            .show(ui, |ui| {
                ui.label("Run on startup:");
                let mut auto = self.settings.run_on_startup;
                if ui
                    .add(DarkCheckbox::new(&mut auto, "start MacroMuse when you log in"))
                    .changed()
                {
                    self.settings.run_on_startup = auto;
                    match settings::set_autostart(auto, self.settings.launch_hidden) {
                        Ok(_) => {
                            // Reflect what actually happened on disk.
                            self.settings.run_on_startup = settings::autostart_enabled();
                        }
                        Err(e) => crate::log_error!("failed to update autostart: {e}"),
                    }
                    self.settings.save();
                }
                ui.end_row();

                // Launch hidden — only meaningful together with autostart;
                // greyed out (and cleared) when autostart is off.
                ui.label("Startup window:");
                let mut hidden = self.settings.launch_hidden && self.settings.run_on_startup;
                let hidden_cb = ui.add_enabled(
                    self.settings.run_on_startup,
                    DarkCheckbox::new(&mut hidden, "launch hidden to the system tray"),
                )
                .on_hover_text(
                    "When on (and “Run on startup” is on): MacroMuse starts with NO window — \
                     only the tray icon. Open it from the tray whenever you need it.",
                );
                if hidden_cb.changed() {
                    self.settings.launch_hidden = hidden;
                    if !self.settings.run_on_startup {
                        self.settings.launch_hidden = false;
                    }
                    self.settings.save();
                    crate::log_info!("launch_hidden = {}", self.settings.launch_hidden);
                }
                ui.end_row();

                ui.label("Close button behaviour:");
                let mut tray = self.settings.close_to_tray;
                if ui
                    .add(DarkCheckbox::new(&mut tray, "close to system tray instead of exiting"))
                    .on_hover_text(
                        "When on: the ✕ button closes the MacroMuse window completely — \
                         nothing stays in the taskbar — while MacroMuse keeps running in the \
                         system tray. Left-click the tray icon (or use its menu) to bring \
                         the window back.",
                    )
                    .changed()
                {
                    self.settings.close_to_tray = tray;
                    self.settings.save();
                    crate::log_info!("close_to_tray = {tray}");
                }
                ui.end_row();

                ui.label("Theme:");
                let mut light = self.settings.light_mode;
                if ui
                    .add(DarkCheckbox::new(&mut light, "light mode"))
                    .on_hover_text("Switch between the dark and light colour themes")
                    .changed()
                {
                    self.settings.light_mode = light;
                    self.settings.save();
                    apply_theme(&self.ctx.clone(), light);
                    crate::log_info!("theme = {}", if light { "light" } else { "dark" });
                }
                ui.end_row();

                ui.label("Diagnostics:");
                let mut dbg = self.settings.debug;
                if ui
                    .add(DarkCheckbox::new(
                        &mut dbg,
                        "debug logging (extra detail in ~/.MacroMuse/Logs)",
                    ))
                    .on_hover_text(
                        "Writes detailed diagnostics (window lifecycle, tray events, signals) \
                         to the log files. Useful when something does not behave as expected.",
                    )
                    .changed()
                {
                    self.settings.debug = dbg;
                    crate::logging::set_debug(dbg);
                    self.settings.save();
                    crate::log_info!("debug logging = {dbg}");
                }
                ui.end_row();

                ui.label("Data folder:");
                if ui.button("Open ~/.MacroMuse").clicked() {
                    let dir = crate::paths::base_dir();
                    self.open_folder(&dir, "data");
                }
                ui.end_row();

                ui.label("Version:");
                ui.label(format!(
                    "v{} (build {})",
                    crate::version::semver(),
                    crate::version::build_stamp()
                ));
                ui.end_row();
            });

        ui.add_space(14.0);
        ui.separator();
        ui.add_space(6.0);

        ui.heading(egui::RichText::new("Engine").size(18.0));
        ui.add_space(4.0);
        let status = crate::state::lock(&self.state.engine_status).clone();
        if status.running {
            ui.label(
                egui::RichText::new(format!("Status: {}", status.message))
                    .color(egui::Color32::from_rgb(0x53, 0xc4, 0x6e)),
            );
        } else {
            ui.label(egui::RichText::new(format!("Status: {}", status.message)).color(WARN));
        }
        let devices = self
            .state
            .devices_monitored
            .load(std::sync::atomic::Ordering::SeqCst);
        let vdev_ok = self
            .state
            .virtual_devices_ok
            .load(std::sync::atomic::Ordering::SeqCst);
        let hks = crate::state::lock(&self.state.hotkeys);
        let total_hks = hks.len();
        let active_hks = hks.iter().filter(|h| h.enabled).count();
        let paused = !self
            .state
            .all_enabled
            .load(std::sync::atomic::Ordering::SeqCst);
        let recording = crate::state::lock(&self.state.macro_record).is_some();
        drop(hks);
        let hb_age = self.state.engine_heartbeat_age_secs();
        egui::Grid::new("engine_info_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label("Physical input devices monitored:");
                ui.label(format!("{devices}"));
                ui.end_row();
                ui.label("Virtual injection devices:");
                ui.label(if vdev_ok {
                    "keyboard + mouse ready".to_string()
                } else {
                    "unavailable — injection disabled (see permissions help)"
                        .to_string()
                });
                ui.end_row();
                ui.label("Hotkeys loaded:");
                ui.label(format!("{total_hks} ({active_hks} active)"));
                ui.end_row();
                ui.label("Macros & hotkeys:");
                ui.label(if paused {
                    egui::RichText::new("stopped by user").color(WARN)
                } else {
                    egui::RichText::new("running")
                });
                ui.end_row();
                ui.label("Macro recording:");
                ui.label(if recording { "in progress" } else { "idle" });
                ui.end_row();
                ui.label("Engine thread:");
                ui.label(if hb_age < 5 {
                    "alive".to_string()
                } else {
                    format!("NOT RESPONDING for {hb_age}s — restart MacroMuse")
                });
                ui.end_row();
            });
        ui.add_space(6.0);

        // Permission self-check ---------------------------------------------
        ui.horizontal(|ui| {
            if ui.button("Check input permissions").clicked() {
                self.perm_check = Some(crate::paths::check_input_permissions());
                crate::log_info!("input permission self-check executed");
            }
            if self.state.devices_monitored.load(std::sync::atomic::Ordering::SeqCst) == 0
                && self.perm_check.is_none()
            {
                ui.label(
                    egui::RichText::new(
                        "No devices monitored — run this check: the first row is decisive. \
                         If it fails, this program was launched from a sandboxed terminal.",
                    )
                    .color(WARN),
                );
            }
        });
        if let Some(rows) = &self.perm_check {
            egui::Grid::new("perm_check_grid")
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for (what, ok, hint) in rows {
                        let (mark, color) = if *ok {
                            ("OK", egui::Color32::from_rgb(0x53, 0xc4, 0x6e))
                        } else {
                            ("FAIL", WARN)
                        };
                        ui.label(egui::RichText::new(mark).strong().color(color));
                        ui.vertical(|ui| {
                            ui.label(what);
                            if !ok {
                                ui.label(egui::RichText::new(hint).small().weak());
                            }
                        });
                        ui.end_row();
                    }
                });
        }

        ui.collapsing("Permissions help (Fedora / KDE Plasma)", |ui| {
            ui.label(
                "MacroMuse reads your real keyboard/mouse via /dev/input and injects \
                 events through the kernel's /dev/uinput. If the engine shows an error, \
                 add yourself to the 'input' group and log out and back in:\n\n  \
                 sudo usermod -aG input $USER\n\n\
                 Optionally allow uinput for the group with a udev rule:\n\n  \
                 echo 'KERNEL==\"uinput\", MODE=\"0660\", GROUP=\"input\"' | \
                 sudo tee /etc/udev/rules.d/85-macromuse.rules\n\n\
                 See the README shipped with MacroMuse for full details.",
            );
        });
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!("Logs: {}", crate::paths::logs_dir().display()))
                .small()
                .weak(),
        );
    }
}

// ---------------------------------------------------------------------------
// Headless UI tests: run the real UI code through a real egui::Context.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod gui_tests {
    use super::*;
    use crate::model::Action;
    use crate::paths::TEST_LOCK;
    use crate::state::AppState;
    use std::time::Instant;

    fn frame(app: &mut MuseApp) {
        let ctx = app.ctx.clone();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| match app.tab {
                Tab::Macros => app.ui_macros(ui),
                Tab::Hotkeys => app.ui_hotkeys(ui),
                Tab::Settings => app.ui_settings(ui),
            });
        });
    }

    fn test_app(dir: &std::path::Path) -> MuseApp {
        crate::paths::set_base_dir_override(Some(dir.to_path_buf()));
        crate::paths::ensure_dirs();
        let ctx = egui::Context::default();
        MuseApp::new_headless(
            ctx,
            GuiFlags::new(),
            std::sync::Arc::new(AppState::new(vec![])),
            Settings::default(),
        )
    }

    /// The data dir is process-global (via MACROMUSE_HOME), so the tests
    /// must not run concurrently.

    #[test]
    fn selecting_saved_macro_loads_its_actions() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-macro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);

        // Write two macros with different content.
        let mut m1 = Macro::default();
        m1.actions = vec![Action::Delay(111)];
        std::fs::write(crate::paths::macros_dir().join("m1.txt"), m1.to_text()).unwrap();
        let mut m2 = Macro::default();
        m2.actions = vec![Action::KeyDown(0x26), Action::KeyUp(0x26)];
        std::fs::write(crate::paths::macros_dir().join("m2.txt"), m2.to_text()).unwrap();
        app.refresh_lists();

        // Simulate selecting "m1.txt" in the dropdown and rendering a frame.
        app.selected_macro = Some("m1.txt".into());
        frame(&mut app);
        assert_eq!(app.loaded_macro.as_deref(), Some("m1.txt"));
        assert_eq!(app.edited.actions, vec![Action::Delay(111)]);
        assert!(!app.macro_differs());

        // Selecting the other one must swap the loaded parameters.
        app.selected_macro = Some("m2.txt".into());
        frame(&mut app);
        assert_eq!(
            app.edited.actions,
            vec![Action::KeyDown(0x26), Action::KeyUp(0x26)]
        );

        // Deselecting shows the empty editor.
        app.selected_macro = None;
        frame(&mut app);
        assert!(app.edited.actions.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn selecting_saved_hotkey_loads_its_parameters() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-hotkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);

        let hk = Hotkey {
            device: Device::Mouse,
            code: 0x113,
            macro_file: String::new(),
            repeat: true,
            toggle: false,
            repeat_delay_ms: 250,
            use_delay: false,
            enabled: true,
            on_release: true,
        };
        std::fs::write(crate::paths::hotkeys_dir().join("h1.txt"), hk.to_text()).unwrap();
        app.refresh_lists();

        app.selected_hotkey = Some("h1.txt".into());
        app.tab = Tab::Hotkeys;
        frame(&mut app);
        assert_eq!(app.edited_hk.device, Device::Mouse);
        assert_eq!(app.edited_hk.code, 0x113);
        assert!(app.edited_hk.repeat);
        assert!(!app.edited_hk.use_delay);
        assert!(app.edited_hk.enabled);
        assert_eq!(app.edited_hk.repeat_delay_ms, 250);
        assert!(app.edited_hk.on_release);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkey_edits_apply_automatically() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-hkauto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);

        let hk = Hotkey { device: Device::Keyboard, code: 0x3B, macro_file: String::new(), repeat: false, toggle: false, repeat_delay_ms: 100, use_delay: true, enabled: true, on_release: false };
        std::fs::write(crate::paths::hotkeys_dir().join("h1.txt"), hk.to_text()).unwrap();
        app.refresh_lists();
        app.selected_hotkey = Some("h1.txt".into());
        app.tab = Tab::Hotkeys;
        frame(&mut app);
        assert_eq!(app.edited_hk.code, 0x3B);

        // User edits the trigger: pending until the debounce elapses.
        app.edited_hk.code = 0x3C;
        app.mark_hotkey_changed();
        let f = crate::paths::hotkeys_dir().join("h1.txt");
        assert!(std::fs::read_to_string(&f).unwrap().contains("0x3B")); // not yet written

        // Debounce elapsed -> applied to file and engine.
        app.hk_pending = Some(Instant::now() - std::time::Duration::from_millis(400));
        app.apply_hotkey();
        let on_disk = std::fs::read_to_string(&f).unwrap();
        assert!(on_disk.contains("0x3C"));
        assert_eq!(crate::state::lock(&app.state.hotkeys)[0].code, 0x3C);
        assert!(app.hk_pending.is_none());

        // Switching the selection flushes pending edits to the OLD file first.
        app.edited_hk.code = 0x3D;
        app.mark_hotkey_changed();
        app.selected_hotkey = None;
        frame(&mut app); // sync runs -> flush + reload
        let on_disk = std::fs::read_to_string(&f).unwrap();
        assert!(on_disk.contains("0x3D"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsaved_changes_reflect_real_file_content() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);

        let mut m = Macro::default();
        m.actions = vec![Action::Delay(100)];
        std::fs::write(crate::paths::macros_dir().join("m.txt"), m.to_text()).unwrap();
        app.refresh_lists();
        app.selected_macro = Some("m.txt".into());
        app.tab = Tab::Macros;
        frame(&mut app);
        assert!(!app.macro_differs(), "freshly loaded macro must not be dirty");

        // Change the delay: differs from disk now.
        app.edited.actions[0] = Action::Delay(500);
        assert!(app.macro_differs());

        // Saving clears it again.
        app.save_macro();
        assert!(!app.macro_differs());

        // Setting it back to the original also clears it.
        app.edited.actions[0] = Action::Delay(500);
        std::fs::write(crate::paths::macros_dir().join("m.txt"), app.edited.to_text()).unwrap();
        app.edited.actions[0] = Action::Delay(500);
        assert!(!app.macro_differs());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_applies_to_hotkey_trigger() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);

        // The engine reports a recorded mouse side button.
        app.record_target = Some(RecordTarget::HotkeyTrigger);
        *crate::state::lock(&app.state.record_result) = Some((Device::Mouse, 0x113));
        app.poll_recording();
        assert_eq!(app.edited_hk.device, Device::Mouse);
        assert_eq!(app.edited_hk.code, 0x113);
        assert!(app.record_target.is_none());

        // Esc cancels without changing anything.
        app.record_target = Some(RecordTarget::HotkeyTrigger);
        *crate::state::lock(&app.state.record_result) = Some((Device::Keyboard, model::KEY_ESC));
        app.poll_recording();
        assert_eq!(app.edited_hk.code, 0x113); // unchanged
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_applies_to_macro_action() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-rec2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);
        app.edited.actions = vec![Action::MouseDown(0x110)];

        // Recording a mouse button on a mouse-down block keeps the block type.
        app.record_target = Some(RecordTarget::MacroAction(0));
        *crate::state::lock(&app.state.record_result) = Some((Device::Mouse, 0x114));
        app.poll_recording();
        assert_eq!(app.edited.actions[0], Action::MouseDown(0x114));

        // Recording a keyboard key on a mouse-up block keeps the block type
        // (the building block defines press/release; the record button only
        // chooses which key/button).
        app.edited.actions = vec![Action::MouseUp(0x111)];
        app.record_target = Some(RecordTarget::MacroAction(0));
        *crate::state::lock(&app.state.record_result) = Some((Device::Keyboard, 0x26));
        app.poll_recording();
        assert_eq!(app.edited.actions[0], Action::MouseUp(0x26));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn macro_recording_lifecycle() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-recmac-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);

        // Recording happens inside a selected macro (real usage).
        let m = Macro::default();
        std::fs::write(crate::paths::macros_dir().join("m.txt"), m.to_text()).unwrap();
        app.refresh_lists();
        app.selected_macro = Some("m.txt".into());
        app.tab = Tab::Macros;

        // Start recording with delays on.
        app.start_macro_recording(true);
        assert!(app.macro_recording);

        // Simulate the engine capturing: key down, 150 ms pause, key up.
        {
            let mut rec = app.state.macro_record.lock().unwrap();
            let rec = rec.as_mut().unwrap();
            rec.last = Some(Instant::now() - std::time::Duration::from_millis(150));
            rec.actions.push(Action::KeyDown(0x1E));
            rec.actions.push(Action::Delay(150));
            rec.actions.push(Action::KeyUp(0x1E));
        }

        // A frame mirrors the captured actions into the editor.
        frame(&mut app);
        assert_eq!(app.edited.actions.len(), 3);

        // Engine signals Esc -> recording stops, actions stay for saving.
        app.state.macro_record_stop.store(true, std::sync::atomic::Ordering::SeqCst);
        app.poll_recording();
        assert!(!app.macro_recording);
        assert!(app.state.macro_record.lock().unwrap().is_none());
        assert_eq!(app.edited.actions.len(), 3);
        assert!(app.macro_differs());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Close-to-tray ON: the ✕ must be CANCELLED — the window stays alive
    /// (destroying it would leave a zombie on Wayland; see kwin.rs), gets
    /// minimized, and KWin drops its taskbar entry. The outcome is recorded
    /// as HideToTray for logging/external observers, but the process never
    /// leaves the GUI loop.
    #[test]
    fn close_with_tray_option_parks_in_tray() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!(
            "macromuse-test-mm-close-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);
        app.settings.close_to_tray = true;

        let input = || {
            let mut viewports = egui::ViewportIdMap::default();
            viewports.insert(
                egui::ViewportId::ROOT,
                egui::ViewportInfo {
                    events: vec![egui::ViewportEvent::Close],
                    ..Default::default()
                },
            );
            egui::RawInput {
                viewports,
                ..Default::default()
            }
        };

        let ctx = app.ctx.clone();
        let out = ctx.run(input(), |ctx| {
            let close = ctx.input(|i| i.viewport().close_requested());
            if close {
                app.on_close_requested();
            }
        });
        let cmds = &out.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            cmds.contains(&egui::ViewportCommand::CancelClose),
            "close-to-tray must keep the window alive (CancelClose): {cmds:?}"
        );
        assert!(
            !cmds.contains(&egui::ViewportCommand::Close),
            "close-to-tray must not close the window: {cmds:?}"
        );
        assert_eq!(
            app.flags.take_outcome(),
            Some(WindowOutcome::HideToTray),
            "✕ with close-to-tray on must park the process in the tray"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Close-to-tray OFF: the ✕ quits the whole application.
    #[test]
    fn close_without_tray_option_records_quit() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp")
            .join(format!("macromuse-test-mm-quit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);
        app.settings.close_to_tray = false;
        app.on_close_requested();
        assert_eq!(
            app.flags.take_outcome(),
            Some(WindowOutcome::Quit),
            "✕ with close-to-tray off must quit"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An explicit Quit (tray menu / SIGTERM) must win over close-to-tray:
    /// the process may not keep lingering in the tray after Quit.
    #[test]
    fn quit_request_overrides_close_to_tray() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp")
            .join(format!("macromuse-test-mm-q-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);
        app.settings.close_to_tray = true;
        app.flags.quit.store(true, Ordering::SeqCst);
        app.on_close_requested();
        assert_eq!(
            app.flags.take_outcome(),
            Some(WindowOutcome::Quit),
            "Quit must not be swallowed by close-to-tray"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Closing to the tray destroys the window — the UI state (open tab,
    /// selections, draft macro/hotkey edits) must survive into the next
    /// window session via GuiFlags::ui.
    #[test]
    fn ui_memory_survives_window_recreation() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp")
            .join(format!("macromuse-test-mm-mem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let flags = GuiFlags::new();
        let mut app = MuseApp::new_headless(
            egui::Context::default(),
            flags.clone(),
            std::sync::Arc::new(AppState::new(vec![])),
            Settings::default(),
        );
        app.tab = Tab::Hotkeys;
        app.selected_macro = Some("draft.txt".into());
        app.loaded_macro = Some("draft.txt".into());
        app.edited.actions = vec![Action::Delay(1234)];
        app.selected_hotkey = Some("hk.txt".into());
        app.stash_ui();

        // A brand-new window session (as after close-to-tray → show).
        let app2 = MuseApp::new_headless(
            egui::Context::default(),
            flags,
            std::sync::Arc::new(AppState::new(vec![])),
            Settings::default(),
        );
        assert_eq!(app2.tab, Tab::Hotkeys, "open tab must survive");
        assert_eq!(app2.selected_macro.as_deref(), Some("draft.txt"));
        assert_eq!(app2.loaded_macro.as_deref(), Some("draft.txt"));
        assert_eq!(
            app2.edited.actions,
            vec![Action::Delay(1234)],
            "draft macro edits must survive"
        );
        assert_eq!(app2.selected_hotkey.as_deref(), Some("hk.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn drag_block_to_bottom_reorders() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-drag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);
        // The macro must exist on disk: selecting loads it from the file.
        let mut m = Macro::default();
        m.actions = vec![Action::Delay(1), Action::Delay(2), Action::Delay(3)];
        std::fs::write(crate::paths::macros_dir().join("drag.txt"), m.to_text()).unwrap();
        app.refresh_lists();
        app.selected_macro = Some("drag.txt".into());
        app.tab = Tab::Macros;
        frame(&mut app); // populate action_rects

        let ctx = app.ctx.clone();
        let rects = app.action_rects.clone();
        assert!(rects.len() == 3, "rects must be captured, got {}", rects.len());

        let handle = |r: &egui::Rect| egui::pos2(r.left() + 6.0, r.center().y);
        let press = |pos: egui::Pos2| egui::RawInput {
            events: vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        let move_to = |pos: egui::Pos2| egui::RawInput {
            events: vec![egui::Event::PointerMoved(pos)],
            ..Default::default()
        };
        let release = |pos: egui::Pos2| egui::RawInput {
            events: vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };

        // Press the grip of block 1 and wiggle to start the drag. egui needs
        // the pointer position known (hover) before the press registers.
        let start = handle(&rects[0]);
        let _ = ctx.run(move_to(start), |_ctx| frame(&mut app));
        let _ = ctx.run(press(start), |_ctx| frame(&mut app));
        let (_pp, _pd, _po) = ctx.input(|i| {
            (
                i.pointer.latest_pos(),
                i.pointer.primary_down(),
                i.pointer.press_origin(),
            )
        });

        let _ = ctx.run(
            move_to(egui::pos2(start.x + 12.0, start.y + 12.0)),
            |_ctx| frame(&mut app),
        );

        assert_eq!(app.dragging_action, Some(0), "drag must be active");

        // Drag below the last row (drop zone) over several frames.
        let last = rects[2];
        let below = egui::pos2(last.center().x, last.bottom() + 30.0);
        for _ in 0..3 {
            let _ = ctx.run(move_to(below), |_ctx| frame(&mut app));

        }
        // Release.
        let _ = ctx.run(release(below), |_ctx| frame(&mut app));
        let _ = ctx.run(egui::RawInput::default(), |_ctx| frame(&mut app));

        assert_eq!(
            app.edited.actions,
            vec![Action::Delay(2), Action::Delay(3), Action::Delay(1)],
            "dragging block 1 to the bottom must move it to the end"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rendering_empty_tabs_does_not_panic() {
        // Poison-tolerant: a panic in one test must not cascade into
        // spurious failures for every other test.
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-test-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = test_app(&dir);
        app.refresh_lists();
        for tab in [Tab::Macros, Tab::Hotkeys, Tab::Settings] {
            app.tab = tab;
            frame(&mut app);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
