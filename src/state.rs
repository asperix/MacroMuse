//! Shared state between the GUI thread and the background input engine.

use crate::model::{Action, Device, Hotkey};
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// Poison-tolerant mutex lock: if any thread panicked while holding a lock,
/// every later `lock().unwrap()` would panic too and cascade through the
/// whole program. This recovers the data instead, so a single panic can
/// never take down the engine.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Debug)]
pub struct EngineStatus {
    pub running: bool,
    pub message: String,
}

/// Live state while a whole macro is being recorded.
pub struct MacroRecordState {
    /// Whether pauses between inputs are captured as `Delay` actions.
    pub record_delays: bool,
    /// Actions captured so far (mirrored into the GUI editor live).
    pub actions: Vec<Action>,
    /// Time of the last recorded input (for delay computation).
    pub last: Option<Instant>,
}

/// State shared between the GUI and the input/injection engine.
pub struct AppState {
    /// A "record next key press" request is pending in the engine.
    pub record_requested: Mutex<bool>,
    /// Result of the last recording: (device, code). Esc is returned as
    /// (Keyboard, 0x01) and treated as "cancel" by the GUI.
    pub record_result: Mutex<Option<(Device, u16)>>,
    /// Whole-macro recording state (None = idle).
    pub macro_record: Mutex<Option<MacroRecordState>>,
    /// Set by the engine when the user presses Esc during macro recording.
    pub macro_record_stop: AtomicBool,
    /// When false, all macros & hotkeys are paused (the "stop all" toggle).
    pub all_enabled: AtomicBool,
    /// Number of physical input devices the engine is monitoring.
    pub devices_monitored: std::sync::atomic::AtomicUsize,
    /// True when the virtual keyboard + mouse injection devices are ready.
    pub virtual_devices_ok: std::sync::atomic::AtomicBool,
    /// All currently held keys/buttons (linux event codes).
    pub pressed: Mutex<HashSet<u16>>,
    /// Hotkey bindings the engine reacts to (kept in sync by the GUI).
    pub hotkeys: Mutex<Vec<Hotkey>>,
    /// Toggle-mode hotkeys currently switched on, keyed (code, macro file).
    pub toggled_on: Mutex<HashSet<(u16, String)>>,
    /// Macros currently running, as (trigger, macro file) — shown live in
    /// the left panel.
    pub running: Mutex<Vec<(String, String)>>,
    /// the user that the engine is receiving their key presses.
 /// Bumped by the GUI whenever the hotkey list changes, so the engine can
    /// re-read it without cloning the list many times per second.
    pub hotkeys_version: std::sync::atomic::AtomicU64,
    /// Human readable engine status for the status bar / settings page.
    pub engine_status: Mutex<EngineStatus>,
    /// Last time the engine loop ticked (heartbeat; GUI shows a warning if
    /// this goes stale — that would mean the engine thread is not running).
    pub engine_heartbeat: Mutex<Instant>,
    /// Most recent hotkey trigger and what happened (shown in the bottom
    /// bar so a silent failure is impossible to miss).
    pub last_trigger: Mutex<Option<(Instant, String)>>,
    /// Set when the app wants the engine thread to stop.
    pub shutdown: AtomicBool,
    /// Set by the engine when its loop has actually exited.
    pub shutdown_done: AtomicBool,
}

impl AppState {
    pub fn new(hotkeys: Vec<Hotkey>) -> Self {
        AppState {
            record_requested: Mutex::new(false),
            record_result: Mutex::new(None),
            macro_record: Mutex::new(None),
            macro_record_stop: AtomicBool::new(false),
            all_enabled: AtomicBool::new(true),
            devices_monitored: std::sync::atomic::AtomicUsize::new(0),
            virtual_devices_ok: std::sync::atomic::AtomicBool::new(false),
            pressed: Mutex::new(HashSet::new()),
            hotkeys: Mutex::new(hotkeys),
            toggled_on: Mutex::new(HashSet::new()),
            running: Mutex::new(Vec::new()),
            hotkeys_version: std::sync::atomic::AtomicU64::new(1),
            engine_status: Mutex::new(EngineStatus {
                running: false,
                message: "Starting…".into(),
            }),
            engine_heartbeat: Mutex::new(Instant::now()),
            last_trigger: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            shutdown_done: AtomicBool::new(false),
        }
    }

    /// Ask the engine to capture the next key press / mouse button press.
    pub fn request_record(&self) {
        *lock(&self.record_result) = None;
        *lock(&self.record_requested) = true;
    }

    /// Poll for a finished recording.
    pub fn take_record_result(&self) -> Option<(Device, u16)> {
        lock(&self.record_result).take()
    }

    /// Record a hotkey trigger failure (shown in the left panel for 6 s).
    pub fn set_last_trigger(&self, message: impl Into<String>) {
        *self.last_trigger.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((Instant::now(), message.into()));
    }

    /// The last trigger failure if it is younger than 6 seconds.
    pub fn recent_trigger_error(&self) -> Option<String> {
        let guard = self.last_trigger.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .as_ref()
            .filter(|(t, _)| t.elapsed().as_secs() < 6)
            .map(|(_, m)| m.clone())
    }

    /// Seconds since the engine last ticked.
    pub fn engine_heartbeat_age_secs(&self) -> u64 {
        self.engine_heartbeat.lock().unwrap_or_else(|p| p.into_inner()).elapsed().as_secs()
    }

    pub fn set_status(&self, running: bool, message: impl Into<String>) {
        let mut s = lock(&self.engine_status);
        s.running = running;
        s.message = message.into();
    }
}
