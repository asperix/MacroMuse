//! MacroMuse — keyboard & mouse macro program for Fedora Linux / KDE Plasma.
//!
//! Process layout:
//!
//!   • the input engine, the tray icon and the signal handlers are
//!     long-lived background components that never depend on the GUI;
//!   • the GUI window is a *session*: closing it destroys only the window.
//!     With "close to system tray" enabled the process keeps running with
//!     no window at all (nothing in the taskbar) until the tray icon
//!     recreates it. Destroying the window is the only reliable hide on
//!     Wayland — winit's `set_visible` is a no-op there and a minimized
//!     window can never be restored programmatically.
//!
//! Version reliability:
//!   • every binary carries the version from Cargo.toml plus a build stamp
//!     injected by build.rs (`macromuse --version`, the startup log, the
//!     Settings tab and the tray tooltip all show it);
//!   • launching a different build than the running one REPLACES the old
//!     instance (graceful SIGTERM + takeover), so a freshly built binary
//!     always becomes the running one — a stale instance can never linger.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod gui;
mod icons;
mod kwin;
mod logging;
mod model;
mod paths;
mod settings;
mod state;
mod tray;
mod version;

use gui::WindowOutcome;
use settings::Settings;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Set when SIGUSR1 arrives (a second launch asked to show the window).
static SHOW_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set when SIGTERM / SIGINT arrives (logout, Ctrl-C, `kill`, or a newer
/// build taking over this instance).
static TERM_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn usr1_show_handler(_sig: libc::c_int) {
    SHOW_FLAG.store(true, Ordering::SeqCst);
}

extern "C" fn term_handler(_sig: libc::c_int) {
    // Async-signal-safe: only touch atomics here. A watcher thread performs
    // the actual graceful shutdown (releasing held keys) off the signal
    // stack.
    TERM_FLAG.store(true, Ordering::SeqCst);
}

/// Identity of a running instance as recorded in the lock file.
struct RunningInstance {
    pid: i32,
    exe: String,
    version: String,
}

fn read_running_instance() -> Option<RunningInstance> {
    let text = std::fs::read_to_string(paths::base_dir().join("macromuse.lock")).ok()?;
    let mut it = text.trim().splitn(3, ' ');
    let pid = it.next()?.parse::<i32>().ok()?;
    let exe = it.next().unwrap_or("").to_string();
    let version = it.next().unwrap_or("").to_string();
    Some(RunningInstance { pid, exe, version })
}

fn pid_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// If another MacroMuse instance is running, ask it to show its window.
fn signal_running_instance() {
    if let Some(r) = read_running_instance() {
        unsafe {
            libc::kill(r.pid, libc::SIGUSR1);
        }
    }
}

fn write_lock(mut lock_file: std::fs::File) {
    use std::io::Write;
    // Truncate first: the file may hold a longer line from a previous
    // instance, and a plain overwrite would leave a stale tail that
    // corrupts the version field.
    let _ = lock_file.set_len(0);
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let _ = lock_file.write_all(
        format!(
            "{} {} {}",
            std::process::id(),
            exe,
            version::semver()
        )
        .as_bytes(),
    );
    // Keep the lock file handle for the whole process lifetime (flock).
    std::mem::forget(lock_file);
}

/// Handle the single-instance lock. Returns true when this process may
/// continue starting up.
///
/// • same build already running → ask it to show its window, don't start.
/// • a DIFFERENT build running (old version / old path) → terminate it
///   gracefully and take over, so a newly built binary ALWAYS becomes the
///   running one.
fn resolve_single_instance() -> bool {
    let my_exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let my_version = version::semver().to_string();

    match paths::acquire_single_instance() {
        Ok(Some(lock_file)) => {
            write_lock(lock_file);
            return true;
        }
        Ok(None) => {} // lock held by someone else — decide below
        Err(e) => {
            log_warn!("could not create single-instance lock: {e} (continuing)");
            return true;
        }
    }

    let Some(r) = read_running_instance() else {
        log_warn!("instance lock held but unreadable — refusing to start");
        eprintln!(
            "MacroMuse is already running, but I cannot tell which build.\n\
             If this is wrong:  pkill macromuse"
        );
        return false;
    };

    let same_build = r.exe == my_exe && r.version == my_version;
    if same_build {
        log_info!(
            "same build (v{}) already running (pid {}) — showing its window",
            r.version,
            r.pid
        );
        signal_running_instance();
        eprintln!(
            "MacroMuse v{} is already running — asked it to show its window.",
            r.version
        );
        return false;
    }

    // A different build is running: replace it so the NEW binary wins.
    let old_label = if r.version.is_empty() {
        "an older version".to_string()
    } else {
        format!("v{}", r.version)
    };
    log_info!(
        "replacing the running instance: pid {} ({}, exe {}) → this build v{} ({})",
        r.pid,
        old_label,
        r.exe,
        my_version,
        my_exe
    );
    eprintln!(
        "MacroMuse {old_label} is already running — replacing it with this build (v{my_version})."
    );
    unsafe {
        libc::kill(r.pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(r.pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if pid_alive(r.pid) {
        log_warn!("old instance did not exit within 3 s — sending SIGKILL");
        unsafe {
            libc::kill(r.pid, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    match paths::acquire_single_instance() {
        Ok(Some(lock_file)) => {
            write_lock(lock_file);
            log_info!("instance lock acquired — this build is now the running MacroMuse");
            true
        }
        Ok(None) => {
            log_error!("instance lock still held after replacing the old instance");
            eprintln!("Could not start: the old MacroMuse would not exit. Run: pkill macromuse");
            false
        }
        Err(e) => {
            log_error!("instance lock error after replacing the old instance: {e}");
            eprintln!("Could not start: {e}");
            false
        }
    }
}

/// Centralized shutdown: stops the engine, gives running macro runners a
/// moment to release any keys/buttons they hold, and lets the OS tear down
/// every other thread (tray, signal bridge) with the process. Called from
/// every exit path — window close, tray Quit, termination signal.
fn begin_shutdown(state: &std::sync::Arc<state::AppState>) {
    state.shutdown.store(true, Ordering::SeqCst);
    // Wait (max 400 ms) for the engine loop to exit; macro runners abort
    // within ~10 ms of the flag and their Drop guards release held keys.
    let deadline = Instant::now() + Duration::from_millis(400);
    while !state.shutdown_done.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !state.shutdown_done.load(Ordering::SeqCst) {
        crate::logging::log("WARN", "engine did not confirm shutdown in time — exiting anyway");
    }
    crate::logging::log("INFO", "all MacroMuse components stopped");
}

fn help_text() -> String {
    format!(
        "MacroMuse v{} — keyboard & mouse macros\n\n\
         Usage: macromuse [OPTIONS]\n\n\
         (no options)    start MacroMuse (or show the window of the running one)\n\
         --tray          used by the login autostart entry: honor the\n\
                         launch-hidden-to-tray setting\n\
         --version, -V   print version + build stamp and exit\n\
         --debug         verbose logging to ~/.MacroMuse/Logs\n\
         --autotest S    run automated scenario S (closetray | quit) and exit\n\
         --help, -h      this help",
        version::semver()
    )
}

/// AUTOTEST-level log lines: easy to grep for in end-to-end verification.
fn atest(msg: &str) {
    crate::logging::log("AUTOTEST", msg);
}

/// Scripted end-to-end scenarios used by `--autotest`. They drive the same
/// code paths a user triggers (close button, tray menu) so the whole
/// hide/show/quit lifecycle can be verified without touching the mouse.
///
/// "closetray2" waits for trigger FILES (polls every 100 ms) instead of
/// fixed delays, so a test driver can verify each stage visually before
/// moving on: touching /tmp/mm-step1 simulates ✕, /tmp/mm-step2 the tray
/// Show, /tmp/mm-step3 the tray Quit.
fn autotest_run(scenario: &str, flags: Arc<gui::GuiFlags>, tray_tx: std::sync::mpsc::Sender<tray::TrayCmd>) {
    use tray::TrayCmd;
    let sleep = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
    let wait_for = |path: &str| {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !std::path::Path::new(path).exists() {
            if Instant::now() > deadline {
                atest(&format!("gave up waiting for trigger file {path}"));
                return;
            }
            sleep(100);
        }
        let _ = std::fs::remove_file(path);
    };
    match scenario {
        "closetray" => {
            atest("window should be visible now — simulating ✕ in 2.5 s");
            sleep(2500);
            atest("simulating the ✕ (close) button — window must vanish from the taskbar");
            flags.autotest_close.store(true, Ordering::SeqCst);
            flags.wake_gui_now();
            sleep(5500);
            atest("window should be GONE now — sending TrayCmd::Show (simulates tray click)");
            let _ = tray_tx.send(TrayCmd::Show);
            sleep(5000);
            atest("window should be BACK now — sending TrayCmd::Quit to finish");
            let _ = tray_tx.send(TrayCmd::Quit);
        }
        "closetray2" => {
            atest("stage 0: window should be visible — waiting for /tmp/mm-step1");
            wait_for("/tmp/mm-step1");
            atest("simulating the ✕ (close) button — window must vanish from the taskbar");
            flags.autotest_close.store(true, Ordering::SeqCst);
            flags.wake_gui_now();
            atest("stage 1: window should be GONE — waiting for /tmp/mm-step2");
            wait_for("/tmp/mm-step2");
            atest("sending TrayCmd::Show (simulates tray icon click / menu)");
            let _ = tray_tx.send(TrayCmd::Show);
            atest("stage 2: window should be BACK — waiting for /tmp/mm-step3");
            wait_for("/tmp/mm-step3");
            atest("sending TrayCmd::Quit to finish");
            let _ = tray_tx.send(TrayCmd::Quit);
        }
        "quit" => {
            atest("window should be visible — sending TrayCmd::Quit in 2 s");
            sleep(2000);
            let _ = tray_tx.send(TrayCmd::Quit);
        }
        "closetray3" => {
            // Two full hide→show cycles: proves the KWin scripting path is
            // repeatable (skipTaskbar + minimize toggled twice per window).
            atest("cycle 1: window visible — waiting for /tmp/mm-step1 (hide)");
            wait_for("/tmp/mm-step1");
            atest("simulating ✕ — window must vanish from the taskbar");
            flags.autotest_close.store(true, Ordering::SeqCst);
            flags.wake_gui_now();
            atest("cycle 1 hidden — waiting for /tmp/mm-step2 (show)");
            wait_for("/tmp/mm-step2");
            atest("sending TrayCmd::Show");
            let _ = tray_tx.send(TrayCmd::Show);
            atest("cycle 2: window should be back — waiting for /tmp/mm-step4 (hide)");
            wait_for("/tmp/mm-step4");
            atest("simulating ✕ again");
            flags.autotest_close.store(true, Ordering::SeqCst);
            flags.wake_gui_now();
            atest("cycle 2 hidden — waiting for /tmp/mm-step5 (show)");
            wait_for("/tmp/mm-step5");
            atest("sending TrayCmd::Show again");
            let _ = tray_tx.send(TrayCmd::Show);
            atest("window should be back — waiting for /tmp/mm-step3 (quit)");
            wait_for("/tmp/mm-step3");
            atest("sending TrayCmd::Quit to finish");
            let _ = tray_tx.send(TrayCmd::Quit);
        }
        other => {
            atest(&format!(
                "unknown scenario '{other}' (closetray | closetray2 | closetray3 | quit)"
            ));
        }
    }
}

/// One blocking GUI session: opens the window and returns when it closes,
/// together with what the close means for the process.
fn run_window_once(
    state: &Arc<state::AppState>,
    settings: &Settings,
    flags: Arc<gui::GuiFlags>,
    session: usize,
) -> WindowOutcome {
    let (size, maximized) = {
        let mem = crate::state::lock(&flags.ui);
        (mem.window_size, mem.maximized)
    };
    let mut vb = egui::ViewportBuilder::default()
        .with_min_inner_size([640.0, 440.0])
        .with_inner_size(size.unwrap_or([1020.0, 680.0]));
    if maximized {
        vb = vb.with_maximized(true);
    }
    // Always set a Wayland app_id / X11 WM_CLASS. WITHOUT this, winit sends
    // an EMPTY app_id — KWin then records resourceClass="" and (a) the
    // taskbar entry cannot be controlled by class and (b) KWin-scripting
    // probes that match on class find nothing (this exact bug made
    // close-to-tray fail for real launches while test launches with
    // MM_TEST_APP_ID worked). MM_TEST_APP_ID still overrides for tests.
    let app_id = std::env::var("MM_TEST_APP_ID").unwrap_or_else(|_| "macromuse".into());
    vb = vb.with_app_id(app_id);
    // The program icon (title bar on X11, fallback on Wayland where the
    // taskbar/menu icon comes from the installed desktop entry instead).
    if let Some(icon) = crate::icons::app_icon_egui() {
        vb = vb.with_icon(icon);
    }
    // Snapshot-free by design: the window is never destroyed while the
    // process lives (see gui::on_close_requested + kwin.rs), so there is no
    // zombie to clean up and no connection to shut down.
    let options = eframe::NativeOptions {
        viewport: vb,
        ..Default::default()
    };
    flags.clear_outcome();
    crate::debug_log!(
        "window session #{session} opening (size {size:?}, maximized {maximized})"
    );
    let app_state = state.clone();
    let app_settings = settings.clone();
    // GuiFlags is cheap to clone (every field is an Arc).
    let app_flags = (*flags).clone();
    let title = format!("MacroMuse v{}", version::semver());
    let res = eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            gui::apply_theme(&cc.egui_ctx, app_settings.light_mode);
            Ok(Box::new(gui::MuseApp::new(
                cc,
                app_state,
                app_settings,
                app_flags,
            )))
        }),
    );
    if let Err(e) = res {
        log_error!("GUI session #{session} failed to start: {e}");
        return WindowOutcome::Quit;
    }
    let outcome = flags.take_outcome().unwrap_or_else(|| {
        log_warn!("window session #{session} ended without a recorded outcome — treating as quit");
        WindowOutcome::Quit
    });
    // A quit request that raced with the close always wins over hide-to-tray.
    if flags.quit.load(Ordering::SeqCst) {
        return WindowOutcome::Quit;
    }
    crate::debug_log!("window session #{session} ended \u{2192} {outcome:?}");
    outcome
}

/// Quit insurance: a minimized Wayland window receives no frame callbacks,
/// so eframe's update() — where the quit flag is consumed — can stay idle
/// forever. This watcher gives the GUI a short grace period to close
/// gracefully (works whenever the window is actually rendering); if the
/// process is still alive after that (window hidden in the tray), it
/// performs the graceful engine shutdown here and exits.
fn quit_fallback_watcher(shared: std::sync::Arc<state::AppState>) {
    std::thread::Builder::new()
        .name("quit-fallback".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            if !shared.shutdown_done.load(Ordering::SeqCst) {
                log_info!(
                    "GUI did not consume the quit (window hidden in the tray) — \
                     shutting down from the watcher"
                );
                begin_shutdown(&shared);
                // _exit, not exit: the engine is stopped and held keys are
                // released; a plain exit(0) would run atexit handlers while
                // the main thread is still inside the live eframe event loop
                // (the window is minimized, so run_native never returned) —
                // and one of those handlers deadlocks. The kernel cleans up
                // everything else (sockets, D-Bus name → tray icon gone).
                // SAFETY: deliberate immediate termination; all graceful
                // work above has already completed.
                unsafe { libc::_exit(0) };
            }
        })
        .ok();
}

fn main() {
    // ---- command line ---------------------------------------------------
    let mut debug = false;
    let mut autotest: Option<String> = None;
    // Set only by the login autostart entry: "this launch may stay hidden".
    // Launching from the application menu or a desktop link passes no flag,
    // so the window opens every time — even with launch_hidden enabled.
    let mut autostart_launch = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" | "version" => {
                println!("{}", version::full());
                return;
            }
            "--debug" => debug = true,
            "--tray" => autostart_launch = true,
            "--autotest" => match args.next() {
                Some(s) => autotest = Some(s),
                None => {
                    eprintln!("--autotest needs a scenario name (closetray | closetray2 | closetray3 | quit)");
                    return;
                }
            },
            "--help" | "-h" | "help" => {
                println!("{}", help_text());
                return;
            }
            other => {
                eprintln!("Unknown argument: {other}\n\n{}", help_text());
                return;
            }
        }
    }
    logging::set_debug(debug);

    // Data directories must exist before anything else uses them.
    paths::ensure_dirs();
    logging::init();

    // KWin helper scripts (taskbar hiding on Plasma) — must exist long
    // before the user presses the close button.
    kwin::init();

    // ---- single instance (with old-build takeover) ------------------------
    if !resolve_single_instance() {
        return;
    }

    // Log panics (with location + message) before the default stderr output,
    // so crashes always leave a trace in ~/.MacroMuse/Logs.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown location".to_string());
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic payload".to_string()
        };
        crate::logging::log("PANIC", &format!("at {loc}: {msg}"));
        default_hook(info);
    }));

    let my_exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "?".into());
    log_info!("starting: {}", version::full());
    log_info!("pid {}, exe {}", std::process::id(), my_exe);
    // The binary's own mtime instantly exposes a stale binary, even if
    // something above the version machinery ever goes wrong.
    if let Ok(md) = std::fs::metadata(&my_exe) {
        if let Ok(mtime) = md.modified() {
            log_info!("binary mtime: {:?}", mtime);
        }
    }
    log_info!("data folder: {}", paths::base_dir().display());

    // Keep the stored setting in sync with reality (e.g. if the user removed
    // the autostart .desktop file manually, reflect that in the checkbox).
    let mut settings = Settings::load();
    if debug {
        settings.debug = true;
    }
    // Keep an existing autostart entry in step with launch_hidden (entries
    // from older versions lack the --tray marker the session loop now
    // expects for a hidden start). NOTE: intentionally the ONLY desktop-
    // related thing the app writes — menu entries/icons come from install.sh,
    // never from launching the program.
    settings::sync_autostart_flag(settings.launch_hidden);
    // The settings.txt debug flag must reach the LOGGER too — before this,
    // only the --debug CLI flag enabled DEBUG-level lines, so a user with
    // debug=true in settings.txt silently lost every close/restore trace.
    logging::set_debug(debug || settings.debug);
    settings.run_on_startup = settings::autostart_enabled();
    settings.save();
    // Autotest scenarios drive the ✕ → tray cycle regardless of the user's
    // stored preference. Flip AFTER save(): the test must never rewrite the
    // user's settings.txt.
    let mut settings = settings;
    if autotest.is_some() {
        settings.close_to_tray = true;
    }
    log_info!(
        "settings: run_on_startup={} launch_hidden={} close_to_tray={} debug={}",
        settings.run_on_startup,
        settings.launch_hidden,
        settings.close_to_tray,
        settings.debug
    );
    if debug {
        crate::logging::log(
            "DEBUG",
            "verbose logging is ON (--debug flag or settings.txt debug=true)",
        );
    }

    // Load initial hotkey list and hand it to the engine.
    let mut hotkeys = Vec::new();
    for name in paths::list_txt_files(&paths::hotkeys_dir()) {
        let p = paths::hotkeys_dir().join(&name);
        match std::fs::read_to_string(&p) {
            Ok(text) => {
                let hk = model::Hotkey::parse(&text);
                if hk.macro_file.is_empty() {
                    log_warn!("hotkey '{name}' has no macro assigned");
                }
                hotkeys.push(hk);
            }
            Err(e) => log_error!("cannot read hotkey '{name}': {e}"),
        }
    }
    log_info!("loaded {} hotkey(s)", hotkeys.len());

    let shared = Arc::new(state::AppState::new(hotkeys));

    // Signal handlers: SIGUSR1 = show window, SIGTERM/SIGINT = graceful quit.
    unsafe {
        libc::signal(
            libc::SIGUSR1,
            usr1_show_handler as extern "C" fn(libc::c_int) as usize,
        );
        libc::signal(libc::SIGTERM, term_handler as extern "C" fn(libc::c_int) as usize);
        libc::signal(libc::SIGINT, term_handler as extern "C" fn(libc::c_int) as usize);
    }

    // Engine starts with version 0 sentinel -> reads the list on first loop.
    shared
        .hotkeys_version
        .store(0, Ordering::SeqCst);
    engine::spawn(shared.clone());

    // Cross-thread plumbing: every external event (tray, signals, autotest)
    // is funneled through GuiFlags into the GUI session loop.
    let flags = Arc::new(gui::GuiFlags::new());

    // Tray: icon + menu (Show / Quit), fully independent of any window.
    let (tray_tx, tray_rx) = std::sync::mpsc::channel::<tray::TrayCmd>();
    // A spare sender for the autotest driver (mpsc allows many senders),
    // taken BEFORE the original is moved into the tray service.
    let tray_tx_autotest = tray_tx.clone();
    tray::spawn_tray(tray_tx);

    // Tray menu commands → flags.
    {
        let flags = flags.clone();
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("tray-events".into())
            .spawn(move || {
                while let Ok(cmd) = tray_rx.recv() {
                    crate::debug_log!("tray command: {cmd:?}");
                    match cmd {
                        tray::TrayCmd::Show => {
                            flags.restore.store(true, Ordering::SeqCst);
                            flags.wake_main();
                            // The GUI cannot unfreeze itself while the
                            // window is minimized (no Wayland frame
                            // callbacks = no update() passes), so KWin
                            // restores the window directly; once frames
                            // flow again the GUI consumes the flag.
                            crate::kwin::show_window();
                        }
                        tray::TrayCmd::Quit => {
                            flags.quit.store(true, Ordering::SeqCst);
                            flags.wake_main();
                            flags.wake_gui_now();
                            quit_fallback_watcher(shared.clone());
                        }
                    }
                }
                log_warn!("tray event channel closed");
            })
            .ok();
    }

    // Signals → flags (SIGUSR1 = show, SIGTERM/SIGINT = graceful quit).
    {
        let flags = flags.clone();
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("signal-bridge".into())
            .spawn(move || loop {
                if SHOW_FLAG.swap(false, Ordering::SeqCst) {
                    log_info!("show request received (second launch / SIGUSR1)");
                    flags.restore.store(true, Ordering::SeqCst);
                    flags.wake_main();
                    crate::kwin::show_window();
                }
                if TERM_FLAG.swap(false, Ordering::SeqCst) {
                    log_info!("termination signal received — shutting down gracefully");
                    flags.quit.store(true, Ordering::SeqCst);
                    flags.wake_main();
                    flags.wake_gui_now();
                    quit_fallback_watcher(shared.clone());
                }
                std::thread::sleep(Duration::from_millis(120));
            })
            .ok();
    }

    // Autotest driver (only with --autotest).
    if let Some(scenario) = autotest.clone() {
        // The closetray scenarios exercise the ✕ path, which requires the
        // close-to-tray option to be on for this run.
        if scenario == "closetray" || scenario == "closetray2" {
            settings.close_to_tray = true;
            crate::logging::log(
                "AUTOTEST",
                "closetray scenario: close_to_tray forced ON for this run",
            );
        }
        let flags = flags.clone();
        std::thread::Builder::new()
            .name("autotest".into())
            .spawn(move || autotest_run(&scenario, flags, tray_tx_autotest))
            .ok();
    }

    // ---- GUI session loop -------------------------------------------------
    // One window for the whole process lifetime. "Close to tray" does NOT
    // destroy the window: it cancels the close, minimizes, and asks KWin to
    // drop the taskbar entry (see gui::on_close_requested + kwin.rs).
    // Destroying the window is not viable here: eframe 0.28 caches the
    // winit event loop in a thread-local and winit 0.29 forbids creating
    // another one ("EventLoop can't be recreated"), so a closed window
    // leaves a frozen zombie on Wayland, and shutting its connection down
    // poisons the reused event loop for any later session.
    let mut session = 0usize;
    loop {
        session += 1;
        // "Launch hidden to tray": only an autostart launch may start
        // windowless, and only when the setting asks for it. A launch from
        // the application menu or a desktop link always opens the window.
        if session == 1 && autostart_launch && settings.launch_hidden {
            log_info!("launching hidden to tray (no window until you open it)");
            match flags.wait_hidden(Duration::from_millis(250)) {
                gui::HiddenWake::Show => {
                    log_info!("show requested — opening the window");
                    continue;
                }
                gui::HiddenWake::Quit => {
                    log_info!("quit requested while in the tray");
                    break;
                }
            }
        }
        let outcome = run_window_once(&shared, &settings, flags.clone(), session);
        match outcome {
            WindowOutcome::Quit => {
                log_info!("window closed — quitting MacroMuse");
                break;
            }
            WindowOutcome::HideToTray => {
                log_info!(
                    "window closed — running in the system tray \
                     (no taskbar entry; icon in the panel tray)"
                );
                match flags.wait_hidden(Duration::from_millis(250)) {
                    gui::HiddenWake::Show => {
                        log_info!("show requested — reopening the window");
                    }
                    gui::HiddenWake::Quit => {
                        log_info!("quit requested while in the tray");
                        break;
                    }
                }
            }
        }
    }

    begin_shutdown(&shared);
    log_info!("MacroMuse {} exited", version::semver());
}
