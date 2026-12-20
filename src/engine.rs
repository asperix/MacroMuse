//! Background engine: listens on all evdev input devices, injects events
//! through kernel-level uinput virtual devices, executes macros and
//! fulfils "record next key press" requests.
//!
//! Injection happens via uinput (virtual input devices at the kernel level),
//! so the generated input is seen by every application on the system — X11,
//! KDE Plasma Wayland, games, anything that reads input. The keyboard and
//! mouse are separate virtual devices with a clean pointer role for the
//! mouse, so injected clicks land at the cursor position globally, not in
//! the focused window.
//!
//! Stability measures in here:
//! - every macro run releases any key/button it left held — even if it ends
//!   abnormally or its thread panics (Drop guard) — so the desktop can never
//!   be left with a stuck virtual mouse button ("dead" left click);
//! - sleeps are interruptible, so "Stop all macros" and shutdown act
//!   instantly, even in the middle of a long delay;
//! - all shared mutexes are poison-tolerant: one panic cannot cascade;
//! - the hotkey list is only re-read when the GUI changes it (versioned),
//!   keeping the engine loop allocation-free while you're playing.

use crate::model::{self, Action, Device, Hotkey, Macro};
use crate::paths;
use crate::state::{self, AppState};
use evdev::uinput::VirtualDeviceBuilder;
use evdev::{
    AttributeSet, Device as EvDevice, EventType, InputEvent, InputId, Key, PropType,
    RelativeAxisType,
};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const DEVICE_DIR: &str = "/dev/input";
/// Hotkeys whose macro is currently being executed, keyed by
/// (trigger code, macro file) so list edits can't confuse the tracker.
type ActiveSet = Arc<Mutex<HashSet<(u16, String)>>>;
/// Codes currently held down by the running macro (for the release guard).
type HeldList = Arc<Mutex<Vec<u16>>>;

static WARNED_NO_INJECT: AtomicBool = AtomicBool::new(false);

pub fn spawn(state: Arc<AppState>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("input-engine".into())
        .spawn(move || run(state))
        .expect("failed to spawn input engine thread")
}

/// The two virtual devices we inject through. Splitting keyboard and mouse
/// into two devices gives libinput/KWin a clean device role for each, which
/// makes injected clicks land at the cursor position globally instead of
/// being routed into the focused window like key events.
struct VirtualDevices {
    kbd: Mutex<evdev::uinput::VirtualDevice>,
    mouse: Mutex<evdev::uinput::VirtualDevice>,
}

fn create_kbd() -> std::io::Result<evdev::uinput::VirtualDevice> {
    let mut keys: AttributeSet<Key> = AttributeSet::new();
    for code in 1..=0xFFu16 {
        keys.insert(Key::new(code)); // plain keyboard keys
    }
    VirtualDeviceBuilder::new()?
        .name("MacroMuse Virtual Keyboard")
        .input_id(InputId::new(evdev::BusType::BUS_USB, 0x1234, 0x5678, 1))
        .with_keys(&keys)?
        .build()
}

fn create_mouse() -> std::io::Result<evdev::uinput::VirtualDevice> {
    let mut keys: AttributeSet<Key> = AttributeSet::new();
    for code in 0x110..=0x117u16 {
        keys.insert(Key::new(code)); // BTN_LEFT .. BTN_TASK (mouse buttons)
    }
    let mut rels: AttributeSet<RelativeAxisType> = AttributeSet::new();
    for code in [0u16, 1, 6, 8, 11, 12] {
        // REL_X, REL_Y, REL_HWHEEL, REL_WHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES
        rels.insert(RelativeAxisType(code));
    }
    let mut props: AttributeSet<PropType> = AttributeSet::new();
    props.insert(PropType::POINTER);
    let mut dev = VirtualDeviceBuilder::new()?
        .name("MacroMuse Virtual Mouse")
        .input_id(InputId::new(evdev::BusType::BUS_USB, 0x1234, 0x5679, 1))
        .with_properties(&props)?
        .with_keys(&keys)?
        .with_relative_axes(&rels)?
        .build()?;
    // 1 px down-and-back jiggle so every compositor attaches the virtual
    // pointer to the on-screen cursor from the very first click.
    let _ = dev.emit(&[
        InputEvent::new(EventType::RELATIVE, 0, 1),
        InputEvent::new(EventType::RELATIVE, 0, -1),
    ]);
    Ok(dev)
}

fn set_nonblocking(fd: i32) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn open_devices(
    open_paths: &mut HashSet<PathBuf>,
    warned: &mut HashSet<PathBuf>,
) -> Vec<(PathBuf, EvDevice)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(DEVICE_DIR) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let is_event = path
            .file_name()
            .map(|n| n.to_string_lossy().starts_with("event"))
            .unwrap_or(false);
        if !is_event || open_paths.contains(&path) {
            continue;
        }
        match EvDevice::open(&path) {
            Ok(dev) => {
                let name = dev.name().unwrap_or("").to_string();
                if name.to_lowercase().contains("macromuse") {
                    // Never listen to our own virtual devices (avoid self-trigger loops).
                    continue;
                }
                set_nonblocking(dev.as_raw_fd());
                open_paths.insert(path.clone());
                warned.remove(&path);
                out.push((path, dev));
            }
            Err(e) => {
                // Warn only once per device path to avoid log spam on rescans.
                if warned.insert(path.clone()) {
                    crate::log_warn!("could not open {}: {e}", path.display());
                }
            }
        }
    }
    out
}

/// How a running macro decides to keep going.
#[derive(Clone, Copy, PartialEq)]
enum RunMode {
    /// Play once.
    Once,
    /// Repeat while the trigger is physically held.
    WhileHeld,
    /// Repeat until the hotkey is pressed again (toggled off).
    Toggle,
}

/// Sleep in small slices, aborting early when macros are stopped, the app is
/// shutting down, or the run's condition ended. Returns false when aborted.
fn sleep_interruptible(
    state: &AppState,
    total: Duration,
    key: &(u16, String),
    mode: RunMode,
) -> bool {
    let step = Duration::from_millis(10);
    let mut left = total;
    while left > Duration::ZERO {
        if !keep_running(state, key, mode) {
            return false;
        }
        let s = left.min(step);
        thread::sleep(s);
        left = left.saturating_sub(s);
    }
    keep_running(state, key, mode)
}

/// The live condition for a run: stop-all, shutdown, and mode-specific end.
fn keep_running(state: &AppState, key: &(u16, String), mode: RunMode) -> bool {
    if state.shutdown.load(Ordering::SeqCst) || !state.all_enabled.load(Ordering::SeqCst) {
        return false;
    }
    match mode {
        RunMode::Once => true,
        RunMode::WhileHeld => {
            let held = state.pressed.lock().unwrap_or_else(|p| p.into_inner()).contains(&key.0);
            held
        }
        RunMode::Toggle => {
            let on = state
                .toggled_on
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(key);
            on
        }
    }
}

/// Released every key/button the macro left held — on normal end, on stop,
/// AND when the runner thread panics (Drop runs during unwinding).
struct HeldGuard {
    held: HeldList,
    devs: Option<Arc<VirtualDevices>>,
}

impl Drop for HeldGuard {
    fn drop(&mut self) {
        let codes: Vec<u16> = state::lock(&self.held).drain(..).collect();
        if codes.is_empty() {
            return;
        }
        if let Some(devs) = &self.devs {
            for code in codes {
                let ev = InputEvent::new(EventType::KEY, code, 0);
                let result = if model::is_mouse_code(code) {
                    state::lock(&devs.mouse).emit(&[ev])
                } else {
                    state::lock(&devs.kbd).emit(&[ev])
                };
                if let Err(e) = result {
                    crate::log_error!("auto-release of 0x{code:02X} failed: {e}");
                }
            }
            crate::log_warn!(
                "macro ended with key(s)/button(s) still held — released automatically \
                 (add the matching release action to the macro to hold them on purpose)"
            );
        }
    }
}

fn run(state: Arc<AppState>) {
    // --- virtual (injection) devices ------------------------------------
    let vdev: Option<Arc<VirtualDevices>> = match (create_kbd(), create_mouse()) {
        (Ok(kbd), Ok(mouse)) => {
            crate::log_info!("virtual keyboard + mouse devices created");
            state.virtual_devices_ok.store(true, Ordering::SeqCst);
            Some(Arc::new(VirtualDevices {
                kbd: Mutex::new(kbd),
                mouse: Mutex::new(mouse),
            }))
        }
        (kbd, mouse) => {
            let e1 = kbd.err().map(|e| e.to_string()).unwrap_or_default();
            let e2 = mouse.err().map(|e| e.to_string()).unwrap_or_default();
            crate::log_error!(
                "could not create virtual input devices (keyboard: {e1}; mouse: {e2}). \
                 Check /dev/uinput permissions (add yourself to the 'input' group). \
                 Hotkeys and recording still work, but macros cannot inject input."
            );
            None
        }
    };

    // --- physical device listeners --------------------------------------
    crate::paths::log_input_environment();

    let mut open_paths: HashSet<PathBuf> = HashSet::new();
    let mut warned: HashSet<PathBuf> = HashSet::new();
    let mut devices = open_devices(&mut open_paths, &mut warned);
    crate::log_info!("monitoring {} physical input device(s)", devices.len());
    for (_, dev) in &devices {
        crate::log_info!("  input device: {}", dev.name().unwrap_or("?"));
    }
    if devices.is_empty() {
        if !std::path::Path::new("/dev/input").exists() {
            crate::log_error!(
                "NO input devices: /dev/input is not visible to this process at all — \
                 you are running from inside a sandbox (e.g. an app's built-in terminal). \
                 Run MacroMuse from a normal system terminal (Konsole / GNOME Terminal)."
            );
        } else {
            crate::log_error!(
                "NO input devices could be opened! Hotkeys and recording CANNOT work. \
                 Fix permissions (add yourself to the 'input' group and log out/in): \
                 sudo usermod -aG input $USER — or check the open errors above."
            );
        }
    }
    state
        .devices_monitored
        .store(devices.len(), Ordering::SeqCst);
    state.set_status(
        vdev.is_some(),
        format!(
            "{} · {} device(s) monitored",
            if vdev.is_some() { "Running" } else { "No injection" },
            devices.len()
        ),
    );

    let active: ActiveSet = Arc::new(Mutex::new(HashSet::new()));
    let mut prev_pressed: HashSet<u16> = HashSet::new();
    let mut last_scan = Instant::now();

    // Hotkey list cache: only re-read when the GUI bumps the version.
    let mut hk_version: u64 = u64::MAX;
    let mut hk_cache: Vec<Hotkey> = Vec::new();

    loop {
        if state.shutdown.load(Ordering::SeqCst) {
            crate::log_info!("engine shutting down");
            state.shutdown_done.store(true, Ordering::SeqCst);
            break;
        }

        let mut had_events = false;

        // Poll every device; drop devices that disappear or error — and
        // CRITICALLY, forget their path so the periodic rescan re-opens them
        // (a transient error, suspend/resume or USB hiccup must never
        // permanently silence a device).
        let mut errored_paths: Vec<PathBuf> = Vec::new();
        devices.retain_mut(|(path, dev)| match dev.fetch_events() {
            Ok(events) => {
                for ev in events {
                    had_events = true;
                    process_event(&state, ev);
                }
                true
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => true,
            Err(e) => {
                crate::log_warn!(
                    "device {} stopped responding ({e}) — will try to re-open it",
                    path.file_name().unwrap_or_default().to_string_lossy()
                );
                errored_paths.push(path.clone());
                false
            }
        });
        for p in errored_paths {
            open_paths.remove(&p);
        }

        // Rescan for newly plugged devices every 2 seconds.
        if last_scan.elapsed() >= Duration::from_secs(2) {
            last_scan = Instant::now();
            let new_devices = open_devices(&mut open_paths, &mut warned);
            if !new_devices.is_empty() {
                crate::log_info!("{} new input device(s) detected", new_devices.len());
                devices.extend(new_devices);
            }
            let prev = state.devices_monitored.swap(devices.len(), Ordering::SeqCst);
            if prev != devices.len() {
                crate::log_info!("now monitoring {} physical input device(s)", devices.len());
                state.set_status(
                    vdev.is_some(),
                    format!(
                        "{} · {} device(s) monitored",
                        if vdev.is_some() { "Running" } else { "No injection" },
                        devices.len()
                    ),
                );
            }
        }

        // --- hotkey dispatch --------------------------------------------
        // (skipped while a whole macro is being recorded, and when paused)
        let recording = state::lock(&state.macro_record).is_some();
        let pressed: HashSet<u16> = state::lock(&state.pressed).clone();
        if !recording {
            let mut cache_pair = (hk_version, hk_cache);
            dispatch_hotkeys(
                &state,
                &pressed,
                &mut prev_pressed,
                &mut cache_pair,
                &vdev,
                &active,
            );
            hk_version = cache_pair.0;
            hk_cache = cache_pair.1;
        }
        // Always refresh the snapshot so no stale press/release transition
        // can fire after (or during) a macro recording.
        prev_pressed = pressed;

        // Heartbeat: proves the engine thread is alive (shown in Settings).
        {
            let mut hb = state::lock(&state.engine_heartbeat);
            if hb.elapsed() >= Duration::from_secs(1) {
                *hb = Instant::now();
            }
        }

        // 3 ms idle latency when quiet; a small backoff during event storms
        // so the loop never spins flat-out.
        thread::sleep(if had_events {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(3)
        });
    }
}

/// Evaluate press/release edges for every hotkey and start/stop runs.
/// `cache` is (version, list) so the engine only re-reads on change.
fn dispatch_hotkeys(
    state: &Arc<AppState>,
    pressed: &HashSet<u16>,
    prev_pressed: &mut HashSet<u16>,
    cache: &mut (u64, Vec<Hotkey>),
    vdev: &Option<Arc<VirtualDevices>>,
    active: &ActiveSet,
) {
    let (hk_version, hk_cache) = cache;
    let version = state.hotkeys_version.load(Ordering::SeqCst);
    if version != *hk_version {
        *hk_version = version;
        *hk_cache = state::lock(&state.hotkeys).clone();
        crate::log_info!("engine hotkey list updated: {} hotkey(s)", hk_cache.len());
        // Deleting (or disabling) a hotkey also cancels any run of it
        // and clears its toggle state.
        state::lock(active).retain(|key| {
            hk_cache
                .iter()
                .any(|h| h.enabled && (h.code, h.macro_file.clone()) == *key)
        });
        state::lock(&state.toggled_on).retain(|key| {
            hk_cache
                .iter()
                .any(|h| h.enabled && h.toggle && (h.code, h.macro_file.clone()) == *key)
        });
    }
    for hk in hk_cache.iter() {
        if !hk.enabled {
            continue; // inactive hotkeys never fire
        }
        let now = pressed.contains(&hk.code);
        let before = prev_pressed.contains(&hk.code);
        // Toggle always triggers on key DOWN; other modes respect
        // the "run on release" option.
        let edge = if hk.toggle {
            now && !before
        } else {
            (now && !before && !hk.on_release) || (!now && before && hk.on_release)
        };
        if hk.toggle {
            // Toggle-on-press: flip the switch on the edge; starting
            // is handled here, stopping happens inside the runner.
            if edge {
                let key = (hk.code, hk.macro_file.clone());
                let turned_on = {
                    let mut t = state::lock(&state.toggled_on);
                    if t.contains(&key) {
                        t.remove(&key);
                        false
                    } else {
                        t.insert(key.clone());
                        true
                    }
                };
                if turned_on {
                    let started = trigger(hk, state, vdev.clone(), active);
                    if !started {
                        // A previous run was still finishing: revert so
                        // the toggle state matches reality.
                        state::lock(&state.toggled_on).remove(&key);
                        crate::log_warn!(
                            "hotkey {} toggle ON refused (previous run still finishing)",
                            hk.trigger_name()
                        );
                    } else {
                        crate::log_info!(
                            "hotkey {} toggled ON -> macro '{}'",
                            hk.trigger_name(),
                            hk.macro_file
                        );
                    }
                } else {
                    crate::log_info!("hotkey {} toggled OFF", hk.trigger_name());
                }
            }
        } else if now && !before {
            if !hk.on_release {
                trigger(hk, state, vdev.clone(), active);
            }
        } else if !now && before {
            if hk.on_release {
                trigger(hk, state, vdev.clone(), active);
            }
            state::lock(active).remove(&(hk.code, hk.macro_file.clone()));
        }
    }
    // Refresh the snapshot so no stale transition fires later.
    *prev_pressed = pressed.clone();
}

/// One event from a physical device.
fn process_event(state: &AppState, ev: InputEvent) {
    if ev.event_type() != EventType::KEY {
        return;
    }
    let code = ev.code();
    let value = ev.value();

    // Single-key recorder request takes priority: capture the next *press*.
    {
        let mut req = state::lock(&state.record_requested);
        if *req && value == 1 {
            *req = false;
            let device = model::device_of_code(code);
            *state::lock(&state.record_result) = Some((device, code));
            crate::log_info!("recorded input: {} 0x{code:02X}", device.label());
            return;
        }
    }

    // Whole-macro recording: capture presses and releases (and delays).
    {
        let mut rec_guard = state::lock(&state.macro_record);
        if let Some(rec) = rec_guard.as_mut() {
            if code == model::KEY_ESC && value == 1 {
                // Esc ends the recording (Esc itself is not recorded).
                state
                    .macro_record_stop
                    .store(true, Ordering::SeqCst);
                return;
            }
            if value == 2 {
                // Keyboard auto-repeat: ignore.
                return;
            }
            let now = Instant::now();
            if rec.record_delays {
                if let Some(t) = rec.last {
                    let ms = now.duration_since(t).as_millis() as u64;
                    if ms >= 10 {
                        rec.actions.push(Action::Delay(ms));
                    }
                }
            }
            rec.last = Some(now);
            let action = match (model::device_of_code(code), value != 0) {
                (Device::Mouse, true) => Action::MouseDown(code),
                (Device::Mouse, false) => Action::MouseUp(code),
                (Device::Keyboard, true) => Action::KeyDown(code),
                (Device::Keyboard, false) => Action::KeyUp(code),
            };
            rec.actions.push(action);
            // Keep the held-keys set fresh even while recording.
            {
                let mut pressed = state::lock(&state.pressed);
                if value != 0 {
                    pressed.insert(code);
                } else {
                    pressed.remove(&code);
                }
            }
            return; // hotkeys never fire while recording a macro
        }
    }

    // Track held keys/buttons.
    {
        let mut pressed = state::lock(&state.pressed);
        if value != 0 {
            pressed.insert(code);
        } else {
            pressed.remove(&code);
        }
    }

}

fn trigger(
    hk: &Hotkey,
    state: &Arc<AppState>,
    vdev: Option<Arc<VirtualDevices>>,
    active: &ActiveSet,
) -> bool {
    // The "stop all macros & hotkeys" toggle pauses everything.
    if !state.all_enabled.load(Ordering::SeqCst) {
        return false;
    }
    let key = (hk.code, hk.macro_file.clone());
    {
        let mut act = state::lock(active);
        if act.contains(&key) {
            return false; // previous run of this hotkey still going
        }
        act.insert(key.clone());
    }
    let state = state.clone();
    let active_in = active.clone();
    let hk = hk.clone();
    let key_err = key.clone();
    // Resolve the macro path NOW, in the dispatcher's context — the spawned
    // runner must never depend on mutable global state.
    let macro_path = paths::macros_dir().join(&hk.macro_file);
    let res = thread::Builder::new()
        .name("macro-runner".into())
        .spawn(move || {
            crate::log_info!(
                "hotkey {} triggered -> macro '{}'",
                hk.trigger_name(),
                hk.macro_file
            );
            // The guard releases anything the macro left held — even on panic.
            let held: HeldList = Arc::new(Mutex::new(Vec::new()));
            let guard = HeldGuard {
                held: held.clone(),
                devs: vdev.clone(),
            };
            let mut last_seen_version = state.hotkeys_version.load(Ordering::SeqCst);
            if vdev.is_none() {
                state.set_last_trigger(format!(
                    "{} → '{}' CANNOT INJECT (virtual devices unavailable — see log)",
                    hk.trigger_name(),
                    hk.macro_file
                ));
            }
            #[cfg(test)] eprintln!("DBG runner: pushing running (thread {:?} tid={})", std::thread::current().name().unwrap_or("?"), unsafe { libc::gettid() });
            state::lock(&state.running).push((hk.trigger_name(), hk.macro_file.clone()));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_macro(&state, vdev.as_ref(), &hk, &held, &mut last_seen_version, macro_path);
            }));
            if let Err(payload) = result {
                crate::log_error!(
                    "macro runner PANICKED while running '{}': {}",
                    hk.macro_file,
                    panic_message(&payload)
                );
            }
            drop(guard); // release held keys on normal end AND on panic
            state::lock(&active_in).remove(&key);
            state::lock(&state.running).retain(|(t, m)| {
                !(t == &hk.trigger_name() && m == &hk.macro_file)
            });
        });
    if let Err(e) = res {
        #[cfg(test)] eprintln!("DBG trigger: SPAWN FAILED: {e}");
        crate::log_error!("failed to spawn macro runner: {e}");
        state::lock(active).remove(&key_err);
        return false;
    }
    #[cfg(test)] eprintln!("DBG trigger: spawned");
    true
}

/// Execute a macro file, optionally repeating while the trigger is held.
fn run_macro(
    state: &AppState,
    vdev: Option<&Arc<VirtualDevices>>,
    hk: &Hotkey,
    held: &HeldList,
    last_seen_version: &mut u64,
    macro_path: PathBuf,
) {
    let key = (hk.code, hk.macro_file.clone());
    let mode = if hk.toggle {
        RunMode::Toggle
    } else if hk.repeat {
        RunMode::WhileHeld
    } else {
        RunMode::Once
    };
    let path = macro_path;
    // Time of each press in this run, so we can enforce a minimum press
    // duration (games polling input once per frame miss shorter presses).
    let mut press_times: HashMap<u16, Instant> = HashMap::new();
    let mut logged = false;
    let mut first_iteration = true;
    loop {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                crate::log_error!("cannot read macro '{}': {e}", hk.macro_file);
                state.set_last_trigger(format!(
                    "{} → '{}' MISSING (macro file not found)",
                    hk.trigger_name(),
                    hk.macro_file
                ));
                #[cfg(test)] eprintln!("DBG rmacro exit #0");
                return;
            }
        };
        // A toggle-mode hotkey that is currently switched off must not run.
        if mode == RunMode::Toggle && !keep_running(state, &key, mode) {
            #[cfg(test)] eprintln!("DBG rmacro exit #1");
            return;
        }
        let parsed = Macro::parse(&text);
        let min_press = parsed.min_press_ms;
        let actions = parsed.actions;
        if actions.is_empty() {
            crate::log_warn!("macro '{}' is empty", hk.macro_file);
            state.set_last_trigger(format!(
                "{} → '{}' is empty (add building blocks and save)",
                hk.trigger_name(),
                hk.macro_file
            ));
            #[cfg(test)] eprintln!("DBG rmacro exit #2");
            return;
        }
        if !logged {
            logged = true;
            crate::log_info!(
                "running macro '{}' ({} action(s), min press {} ms{})",
                hk.macro_file,
                actions.len(),
                min_press,
                if hk.repeat { ", repeat while held" } else { "" }
            );
        }
        for a in &actions {
            // Stop instantly on shutdown or the stop-all toggle.
            if state.shutdown.load(Ordering::SeqCst) || !state.all_enabled.load(Ordering::SeqCst)
            {
                #[cfg(test)] eprintln!("DBG rmacro exit #3");
                return;
            }
            // While repeating, the trigger must stay held — but a quick tap
            // always plays the macro once (the release often lands before the
            // runner's first check, which must NOT silence the macro).
            // If the hotkey list changed, make sure this hotkey still exists
            // and is enabled — otherwise abort (deleting a hotkey must stop
            // it immediately, even mid-run).
            let v = state.hotkeys_version.load(Ordering::SeqCst);
            if v != *last_seen_version {
                *last_seen_version = v;
                let still_there = state::lock(&state.hotkeys).iter().any(|h| {
                    h.enabled && h.code == hk.code && h.macro_file == hk.macro_file
                });
                if !still_there {
                    crate::log_info!(
                        "macro '{}' aborted: its hotkey was deleted or disabled",
                        hk.macro_file
                    );
                    #[cfg(test)] eprintln!("DBG rmacro exit #4");
                    return;
                }
            }
            if hk.repeat && !first_iteration && !still_held(state, hk.code) {
                #[cfg(test)] eprintln!("DBG rmacro exit #5");
                return;
            }
            if !exec_action(state, vdev, *a, &mut press_times, min_press, held, &key, mode) {
                return; // aborted inside a sleep (stop-all / shutdown)
            }
        }
        first_iteration = false;
        if mode == RunMode::Once {
            #[cfg(test)] eprintln!("DBG rmacro exit #6");
            return;
        }
        if !hk.use_delay {
            // Back-to-back repetition with a small floor so we can never
            // flood the compositor with thousands of events per second.
            if !sleep_interruptible(state, Duration::from_millis(5), &key, mode) {
                #[cfg(test)] eprintln!("DBG rmacro exit #7");
                return;
            }
        } else {
            // Wait the repeat delay (interruptible, watching the trigger).
            let mut waited = 0u64;
            while waited < hk.repeat_delay_ms.max(1) {
                if !keep_running(state, &key, mode) {
                    #[cfg(test)] eprintln!("DBG rmacro exit #8");
                    return;
                }
                if !sleep_interruptible(state, Duration::from_millis(10), &key, mode) {
                    #[cfg(test)] eprintln!("DBG rmacro exit #9");
                    return;
                }
                waited += 10;
            }
        }
    }
}

fn still_held(state: &AppState, code: u16) -> bool {
    state::lock(&state.pressed).contains(&code)
}

/// Execute one action. Returns false when aborted inside a sleep.
fn exec_action(
    state: &AppState,
    vdev: Option<&Arc<VirtualDevices>>,
    action: Action,
    press_times: &mut HashMap<u16, Instant>,
    min_press_ms: u64,
    held: &HeldList,
    key: &(u16, String),
    mode: RunMode,
) -> bool {
    match action {
        Action::Delay(ms) => sleep_interruptible(state, Duration::from_millis(ms), key, mode),
        Action::KeyDown(code) => {
            inject(vdev, code, 1);
            press_times.insert(code, Instant::now());
            let mut h = state::lock(held);
            if !h.contains(&code) {
                h.push(code);
            }
            true
        }
        Action::KeyUp(code) => {
            if !wait_min_press(state, press_times, code, min_press_ms, key, mode) {
                return false;
            }
            inject(vdev, code, 0);
            state::lock(held).retain(|&c| c != code);
            true
        }
        Action::MouseDown(code) => {
            inject(vdev, code, 1);
            press_times.insert(code, Instant::now());
            let mut h = state::lock(held);
            if !h.contains(&code) {
                h.push(code);
            }
            true
        }
        Action::MouseUp(code) => {
            if !wait_min_press(state, press_times, code, min_press_ms, key, mode) {
                return false;
            }
            inject(vdev, code, 0);
            state::lock(held).retain(|&c| c != code);
            true
        }
    }
}

/// Ensure a press lasts at least `min_press_ms` so frame-based games
/// (Unity, etc.) reliably see it. Returns false when aborted.
fn wait_min_press(
    state: &AppState,
    press_times: &mut HashMap<u16, Instant>,
    code: u16,
    min_press_ms: u64,
    key: &(u16, String),
    mode: RunMode,
) -> bool {
    if min_press_ms == 0 {
        return true;
    }
    if let Some(t) = press_times.remove(&code) {
        let min_duration = Duration::from_millis(min_press_ms);
        let remaining = min_duration
            .checked_sub(t.elapsed())
            .unwrap_or(Duration::ZERO);
        if !remaining.is_zero() {
            return sleep_interruptible(state, remaining, key, mode);
        }
    }
    true
}

fn inject(vdev: Option<&Arc<VirtualDevices>>, code: u16, value: i32) {
    let Some(devs) = vdev else {
        if !WARNED_NO_INJECT.swap(true, Ordering::Relaxed) {
            crate::log_error!("cannot inject: virtual input devices unavailable");
        }
        return;
    };
    let is_mouse = model::is_mouse_code(code);
    let ev = InputEvent::new(EventType::KEY, code, value);
    let result = if is_mouse {
        state::lock(&devs.mouse).emit(&[ev])
    } else {
        state::lock(&devs.kbd).emit(&[ev])
    };
    if let Err(e) = result {
        crate::log_error!("injection failed: {e}");
    }
}

/// Extract a readable message from a panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Macro;

    /// A hotkey set to "repeat while held" must still play the macro once
    /// when the user taps the trigger quickly (release processed before the
    /// runner's first check). Regression test: this used to do nothing.
    // --- dispatch tests with synthetic evdev events --------------------

    fn key_event(code: u16, value: i32) -> InputEvent {
        InputEvent::new(EventType::KEY, code, value)
    }

    fn write_spamw_macro() {
        let mut m = Macro::default();
        // key_down W, delay 30, key_up W — a normal "spam W" macro.
        m.actions = vec![
            Action::KeyDown(0x11),
            Action::Delay(30),
            Action::KeyUp(0x11),
        ];
        std::fs::write(
            crate::paths::macros_dir().join("spamw.txt"),
            m.to_text(),
        )
        .unwrap();
    }

    fn dispatch_once(
        state: &Arc<AppState>,
        prev_pressed: &mut HashSet<u16>,
        cache: &mut (u64, Vec<Hotkey>),
    ) {
        let pressed = state::lock(&state.pressed).clone();
        dispatch_hotkeys(state, &pressed, prev_pressed, cache, &None, &default_active());
    }

    fn default_active() -> ActiveSet {
        Arc::new(Mutex::new(HashSet::new()))
    }

    fn poll_until<F: Fn() -> bool>(f: F, ms: u64) -> bool {
        for _ in 0..(ms / 10) {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        f()
    }

    /// THE reported bug, reproduced with synthetic events: pressing and
    /// HOLDING a keyboard trigger must fire the hotkey, keep the macro
    /// running while held (through autorepeat value=2 events), and stop
    /// shortly after release.
    #[test]
    fn keyboard_hold_lifecycle_via_dispatch() {
        let _guard = crate::paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-disp-{}", std::process::id()));
        crate::paths::set_base_dir_override(Some(dir.clone()));
        crate::paths::ensure_dirs();
        #[cfg(test)] eprintln!(
            "DBG keyboard: override={:?} macros_dir={:?}",
            dir,
            crate::paths::macros_dir()
        );
        write_spamw_macro();

        let hotkey = Hotkey {
            device: Device::Keyboard,
            code: 0x3E, // F5
            macro_file: "spamw.txt".into(),
            repeat: true,
            toggle: false,
            repeat_delay_ms: 30,
            use_delay: true,
            enabled: true,
            on_release: false,
        };
        // Mirror the real app: state list populated, engine cache in sync.
        let state = Arc::new(AppState::new(vec![hotkey.clone()]));
        let mut prev: HashSet<u16> = HashSet::new();
        let mut cache = (
            state.hotkeys_version.load(Ordering::SeqCst),
            vec![hotkey.clone()],
        );

        // 1. Press F5 (physical press event arrives).
        process_event(&state, key_event(0x3E, 1));
        dispatch_once(&state, &mut prev, &mut cache);
        assert!(
            poll_until(|| !state::lock(&state.running).is_empty(), 1000),
            "pressing the keyboard trigger must start the macro"
        );

        // 2. Autorepeat (value=2) events while holding must NOT re-trigger
        //    (only one running entry) and must NOT stop the run.
        for _ in 0..5 {
            process_event(&state, key_event(0x3E, 2));
            dispatch_once(&state, &mut prev, &mut cache);
        }
        assert_eq!(
            state::lock(&state.running).len(),
            1,
            "autorepeat must not spawn extra runners"
        );

        // 3. Release F5: the runner stops soon after.
        process_event(&state, key_event(0x3E, 0));
        dispatch_once(&state, &mut prev, &mut cache);
        assert!(
            poll_until(|| state::lock(&state.running).is_empty(), 1500),
            "releasing the trigger must stop the macro"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same hold scenario for a MOUSE-button trigger (regression:
    /// reportedly worked while keyboard did not).
    #[test]
    fn mouse_hold_lifecycle_via_dispatch() {
        let _guard = crate::paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-disp2-{}", std::process::id()));
        crate::paths::set_base_dir_override(Some(dir.clone()));
        crate::paths::ensure_dirs();
        #[cfg(test)] eprintln!(
            "DBG keyboard: override={:?} macros_dir={:?}",
            dir,
            crate::paths::macros_dir()
        );
        write_spamw_macro();

        let hotkey = Hotkey {
            device: Device::Mouse,
            code: 0x110, // left button
            macro_file: "spamw.txt".into(),
            repeat: true,
            toggle: false,
            repeat_delay_ms: 30,
            use_delay: true,
            enabled: true,
            on_release: false,
        };
        let state = Arc::new(AppState::new(vec![hotkey.clone()]));
        let mut prev: HashSet<u16> = HashSet::new();
        let mut cache = (
            state.hotkeys_version.load(Ordering::SeqCst),
            vec![hotkey.clone()],
        );

        process_event(&state, key_event(0x110, 1)); // button down
        dispatch_once(&state, &mut prev, &mut cache);
        assert!(
            poll_until(|| !state::lock(&state.running).is_empty(), 1000),
            "pressing the mouse trigger must start the macro"
        );
        process_event(&state, key_event(0x110, 0)); // button up
        dispatch_once(&state, &mut prev, &mut cache);
        assert!(
            poll_until(|| state::lock(&state.running).is_empty(), 1500),
            "releasing the trigger must stop the macro"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_mode_runs_until_toggled_off() {
        let _guard = crate::paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-eng-tgl-{}", std::process::id()));
        crate::paths::set_base_dir_override(Some(dir.clone()));
        crate::paths::ensure_dirs();

        let mut m = Macro::default();
        m.actions = vec![Action::KeyDown(0x11), Action::KeyUp(0x11)];
        std::fs::write(crate::paths::macros_dir().join("spamw.txt"), m.to_text()).unwrap();

        let hk = Hotkey {
            device: Device::Keyboard,
            code: 0x11,
            macro_file: "spamw.txt".into(),
            repeat: false,
            toggle: true,
            repeat_delay_ms: 50,
            use_delay: true,
            enabled: true,
            on_release: false,
        };

        let state = Arc::new(AppState::new(vec![]));
        let held: HeldList = Arc::new(Mutex::new(Vec::new()));
        let mut last_seen = state.hotkeys_version.load(Ordering::SeqCst);

        // Toggle is OFF: nothing runs.
        let macro_path = crate::paths::macros_dir().join("spamw.txt");
        run_macro(&state, None, &hk, &held, &mut last_seen, macro_path);
        assert!(held.lock().unwrap().is_empty(), "toggle OFF must not run");

        // Toggle ON (in another thread, like the real runner): runs until we
        // toggle it off again.
        let key = (hk.code, hk.macro_file.clone());
        state::lock(&state.toggled_on).insert(key.clone());
        let state2 = state.clone();
        let held2 = held.clone();
        let runner = std::thread::spawn(move || {
            #[cfg(test)] eprintln!("DBG runner: entered (tid={})", unsafe { libc::gettid() });
            let mut ls = state2.hotkeys_version.load(Ordering::SeqCst);
            let mp = crate::paths::macros_dir().join("spamw.txt");
            run_macro(&state2, None, &hk, &held2, &mut ls, mp);
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !runner.is_finished(),
            "toggle ON must keep the macro running"
        );
        // Toggle OFF: the runner must stop on its own.
        state::lock(&state.toggled_on).remove(&key);
        runner.join().expect("runner must exit after toggle off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Holding a KEYBOARD trigger must keep a repeat macro running (same
    /// path as mouse triggers — pressed-set driven).
    #[test]
    fn whileheld_keyboard_trigger_keeps_running() {
        let _guard = crate::paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-eng-hold-{}", std::process::id()));
        crate::paths::set_base_dir_override(Some(dir.clone()));
        crate::paths::ensure_dirs();

        let mut m = Macro::default();
        m.actions = vec![Action::KeyDown(0x11), Action::KeyUp(0x11)];
        std::fs::write(crate::paths::macros_dir().join("spamw.txt"), m.to_text()).unwrap();

        let hk = Hotkey {
            device: Device::Keyboard,
            code: 0x2C, // Z held as the trigger
            macro_file: "spamw.txt".into(),
            repeat: true,
            toggle: false,
            repeat_delay_ms: 30,
            use_delay: true,
            enabled: true,
            on_release: false,
        };

        let state = Arc::new(AppState::new(vec![]));
        // The user is holding Z:
        state
            .pressed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(0x2C);

        let held: HeldList = Arc::new(Mutex::new(Vec::new()));
        let state2 = state.clone();
        let held2 = held.clone();
        let runner = std::thread::spawn(move || {
            let mut ls = state2.hotkeys_version.load(Ordering::SeqCst);
            let macro_path = crate::paths::macros_dir().join("spamw.txt");
            run_macro(&state2, None, &hk, &held2, &mut ls, macro_path);
        });

        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !runner.is_finished(),
            "holding a keyboard trigger must keep the repeat macro running"
        );

        // Releasing the trigger stops the macro.
        state
            .pressed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&0x2C);
        runner.join().expect("runner must stop after release");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeat_macro_plays_once_on_fast_tap() {
        let _guard = crate::paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::path::PathBuf::from("/tmp").join(format!("mm-eng-{}", std::process::id()));
        crate::paths::set_base_dir_override(Some(dir.clone()));
        crate::paths::ensure_dirs();

        // Spam-W macro: hold W (deliberately without key_up so the run is
        // observable via the held list).
        let mut m = Macro::default();
        m.actions = vec![Action::KeyDown(0x11)];
        std::fs::write(
            crate::paths::macros_dir().join("spamw.txt"),
            m.to_text(),
        )
        .unwrap();

        let hk = Hotkey {
            device: Device::Keyboard,
            code: 0x11,
            macro_file: "spamw.txt".into(),
            repeat: true,
            toggle: false,
            repeat_delay_ms: 100,
            use_delay: true,
            enabled: true,
            on_release: false,
        };

        // No physical devices needed: pressed is EMPTY, i.e. the trigger was
        // already released by the time the runner starts (fast tap).
        let state = Arc::new(AppState::new(vec![]));
        let held: HeldList = Arc::new(Mutex::new(Vec::new()));
        let mut last_seen = state.hotkeys_version.load(Ordering::SeqCst);

        let macro_path = crate::paths::macros_dir().join("spamw.txt");
        run_macro(&state, None, &hk, &held, &mut last_seen, macro_path);

        assert!(
            held.lock().unwrap().contains(&0x11),
            "a tapped repeat hotkey must still execute the macro once"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
