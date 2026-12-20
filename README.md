# MacroMuse

A keyboard & mouse macro program for **Fedora Linux** and **KDE Plasma** (works
on both Wayland and X11), written in Rust.

Input is injected through the kernel's **uinput** interface — MacroMuse creates
a virtual input device at the kernel level, so every generated key press and
mouse click registers in *any* program, including games, exactly like real
hardware input. Hotkeys are captured by reading your physical devices directly
(`/dev/input`), so they work system-wide, in any focused window.

![layout] left slide-out menu → **Macros · Hotkeys · Settings**

---

## Features

### Macros
- Dropdown list of all macros in `~/.MacroMuse/Macros`
- **New macro** / **Rename** / **Delete**
- Macro editor with these building blocks:
  - **Delay** in ms before executing the next action
  - **Press down mouse button** (dropdown + ⏺ record button)
  - **Release mouse button** (dropdown + ⏺ record button)
  - **Press down keyboard key** (dropdown + ⏺ record button)
  - **Release key** (dropdown + ⏺ record button)
- **Save** button writes the macro to its `.txt` file
- Record buttons capture the *next* physical key press / mouse button press
  (press **Esc** to cancel a recording)

### Hotkeys
- Dropdown list of all hotkeys in `~/.MacroMuse/Hotkeys`
- **New hotkey** / **Rename** / **Delete**
- Parameters:
  - **Hotkey trigger** — pick from dropdowns (keyboard / mouse) or record any
    key or mouse button
  - **Macro to run** — dropdown of your macros
  - **Active** — per-hotkey toggle in the right-hand list; inactive hotkeys
    never fire (handy to disable one temporarily without deleting it)
- **Changes apply automatically** — hotkey edits are saved to the file and
  pushed to the engine right away (no Save button). If the window is hidden
  to the tray, simply running `macromuse` again brings it back.
  - **Repeat while held** — keeps running the macro as long as you hold the
    trigger
  - **Toggle on press** — pressing the hotkey starts repeating the macro;
    pressing it again stops (mutually exclusive with repeat-while-held)
  - **Use delay between repeats** — when on, waits the configured delay
    between repetitions; when off, the runs are back-to-back
  - **Delay between repeats** — milliseconds between repetitions
  - **Run on release** — fire the macro when you let go instead of on press

### Settings
- **Run on startup** — creates/removes an XDG autostart entry
  (`~/.config/autostart/macromuse.desktop`)
- **Close to tray** — the ✕ button hides the window completely (nothing
  stays in the taskbar) while MacroMuse keeps running in the system tray.
  Left-click the tray icon (or right-click → *Show MacroMuse*) to bring
  the window back; the menu also has *Quit*. Starting MacroMuse again
  (e.g. double-clicking a desktop icon) also brings the window back.
  On KDE Plasma this is done through KWin's own scripting interface
  (`~/.MacroMuse/kwin-hide.js` / `kwin-show.js`): the window is minimized
  and removed from the taskbar by the compositor, so it comes back with
  all its UI state intact. On non-KDE compositors the window can only be
  minimized (its taskbar entry stays) — a warning is logged once.
- **Light mode** — switch between the dark and light colour themes
- **Debug logging** — extra diagnostic lines (window/tray lifecycle,
  signals) in the log files
- **Engine info** — live status: devices monitored, virtual injection
  devices, loaded hotkeys, pause state
- **Open ~/.MacroMuse** — opens the data folder in your file browser

### Logging
While running, MacroMuse writes everything useful to
`~/.MacroMuse/Logs/Log_(dd-mm-yyyy)_(N).txt`, where N counts the log files
created on that date. A new file is started automatically each day.
*(Slashes cannot be used in file names, so the date is written as dd-mm-yyyy.)*
Crashes are logged too: panics are written with their source location and
message before the program exits.

For deeper diagnostics start with `macromuse --debug` (or tick *Debug
logging* in Settings): every window open/close, tray command and signal is
then written to the log as well.

---

## Building (Fedora)

```bash
# 1. Toolchain + build dependencies
sudo dnf install -y rust cargo dbus-devel pkgconf-pkg-config gcc

# 2. Build (RAM-aware)
cd MacroMuse
./install.sh          # builds with a safe number of parallel jobs

# ...or build manually. On machines with limited RAM, limit the parallel
# jobs or the compiler can eat all your memory and freeze the desktop:
cargo build --release -j 2

# 3. Binary is at target/release/macromuse
./target/release/macromuse
```

**Testing with `cargo run`:** installation is not required — but make sure
no old instance is running first (`pkill macromuse`). `cargo run` refuses to
start (and prints a **STALE BUILD WARNING**) if the running MacroMuse came
from a different binary. The window title shows the version of the build you
are actually using.

**Note on build freezes:** compiling this project's dependencies uses a lot
of memory. If a `cargo build` ever makes your system unresponsive, reboot,
then build with fewer parallel jobs (`-j 1` or `-j 2`). The bundled
`install.sh` picks a safe number automatically. Build artifacts live in
`target/` and can grow to several GB — `cargo clean` or `rm -rf target`
removes them.

Or simply run the bundled installer, which does all of the above and puts the
binary in `~/.local/bin`:

```bash
./install.sh
```

### Versions & updating (the reliable way)

The version lives in exactly one place — `Cargo.toml` — and every binary
also carries a **build stamp** (compile time) injected by `build.rs`. You
can always identify a binary exactly:

```bash
macromuse --version      # e.g. "MacroMuse 1.3.1 (build 2026-12-20 15:02 UTC)"
```

The same line is written to the log at startup, shown in Settings, and in
the tray tooltip. To finish a build properly use the release script — it
bumps the version, verifies the bump, builds, runs the test suite and
checks that the binary itself reports the new version:

```bash
./release.sh             # bump patch (1.3.0 -> 1.3.1), build, test, verify
./release.sh minor       # 1.3.1 -> 1.4.0
./release.sh 2.0.0       # explicit version
./release.sh --no-bump   # rebuild + test + verify the current version
./release.sh --install   # additionally copy to ~/.local/bin
```

Updating is safe while an old MacroMuse is running: launching a build with
a different version or path automatically stops the old instance
(gracefully — held keys are released) and takes over.

## Permissions (required for input injection)

Reading your physical keyboard/mouse and creating the virtual device requires
access to `/dev/input/*` and `/dev/uinput`:

```bash
# add yourself to the 'input' group, then log out and back in
sudo usermod -aG input $USER

# make sure /dev/uinput is usable by the input group (usually already is on Fedora)
echo 'KERNEL=="uinput", MODE="0660", GROUP="input"' | sudo tee /etc/udev/rules.d/85-macromuse.rules
sudo udevadm control --reload-rules && sudo udevadm trigger
```

If permissions are missing, the app still starts and shows the problem in the
status bar, on the Settings tab and in the log — hotkeys and recording work,
but macros cannot inject input until you fix the group membership.

---

## Data files

Everything lives in `~/.MacroMuse/`:

```
~/.MacroMuse/
├── Macros/       one .txt file per macro
├── Hotkeys/      one .txt file per hotkey
├── Logs/         Log_(dd-mm-yyyy)_(N).txt
└── settings.txt  simple key=value settings
```

### Macro file format (`Macros/My macro.txt`)

Plain text, one action per line. `#` starts a comment.

```
# MacroMuse macro file
# min_press 50        (optional: minimum press duration in ms, default 20)
delay 250
mouse_down 0x110
delay 50
mouse_up 0x110
key_down 0x1E
key_up 0x1E
```

- `delay <ms>`
- `mouse_down 0xNN` / `mouse_up 0xNN` — linux `BTN_*` codes (0x110 left,
  0x111 right, 0x112 middle, 0x113 back, 0x114 forward)
- `key_down 0xNN` / `key_up 0xNN` — linux `KEY_*` codes (standard Linux
  input-event-codes.h values)

### Hotkey file format (`Hotkeys/My hotkey.txt`)

```
# MacroMuse hotkey file
kind keyboard          # keyboard | mouse
trigger 0x3B           # F1
macro My macro.txt
active true            # false = hotkey disabled
repeat false
use_delay true
repeat_delay 100
on_release false
```

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| Status bar says “No injection” | `/dev/uinput` not accessible — see Permissions above |
| Hotkey does nothing | Make sure the hotkey is **saved**, has a macro assigned, and the macro file exists |
| Macro runs but nothing happens | Check the log; likely the injection permission issue |
| Keys end up “stuck down” | A macro pressed a key without releasing it — add the matching release action (or re-press and release the key physically) |
| Clicking ✕ minimizes but the taskbar entry stays | KWin scripting was unavailable (non-KDE compositor, or the call failed). Check the log for the `KWin scripting not available` warning; on Plasma make sure `busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting isScriptLoaded s ~/.MacroMuse/kwin-hide.js` returns true |
| Can't find the tray icon | Plasma may hide new tray icons — click the arrow in the system tray, or set the MacroMuse icon to “Always visible” in Plasma's System Tray settings |
| Clicks land in the wrong place | Make sure only one MacroMuse is running (`pgrep macromuse`) |
| Clicks/keys ignored in a specific game | Raise **Minimum press duration** for that macro (try 30–50 ms). Games that read input once per frame can miss very short presses |
| Left click stopped working system-wide | This was caused by an older version leaving a virtual mouse button held. It is now auto-released. If it ever happens again, `pkill macromuse` releases everything instantly (or just reboot) |
| "MacroMuse is already running" (same version) | That's intended: the running instance shows its window instead of starting a second copy |
| I rebuilt MacroMuse but the old version is still running | Just start the new binary — it automatically replaces the old instance (graceful stop, then takeover). The startup log and `macromuse --version` always tell you exactly which build is running |
| Hotkeys behave strangely / old macros still fire | A stale MacroMuse instance is likely running: `pkill macromuse`, then start the new build. The window title shows the version |
| Recording says “nothing captured” | Settings → Engine must show ≥ 1 monitored device and an alive engine thread. If devices is 0: `sudo usermod -aG input $USER`, log out/in |

## Uninstalling

```bash
cd MacroMuse && ./uninstall.sh        # removes binary + autostart entry
./uninstall.sh --full                 # also deletes ~/.MacroMuse data
```

The udev rule and the 'input' group membership are left in place (other
programs may need them); the script prints the commands to remove them.

## Stability measures

- **Single instance** — launching MacroMuse twice is impossible (a lock file
  in `~/.MacroMuse`); two engines would inject every click twice.
- **No stuck buttons** — if a macro ends (or is stopped, or its thread
  crashes) while still holding a key or mouse button down, the engine
  releases it automatically. The desktop can never be left with a
  permanently held virtual button ("dead" left click).
- **Instant stop** — "Stop all macros & hotkeys" and quitting act
  immediately, even in the middle of a long delay or a repeat loop.
- **Deletions take effect instantly** — deleting or disabling a hotkey
  cancels it in the engine immediately, even mid-run.
- **Engine heartbeat** — Settings shows whether the engine thread is alive;
  the window title shows the version so a stale instance is easy to spot.
- **Crash containment** — one panic can no longer cascade through the
  program: shared locks recover instead of poisoning, and macro-runner
  threads catch their own panics. Everything is written to the log first.
- **Safe file writes** — macros, hotkeys and settings are written via
  temp-file + rename, so a crash or power loss can never leave a half
  written file behind.
- **Log rotation** — log files roll over at 5 MB.

## Known limitations

- The hotkey itself is **not swallowed**: the key you bind still reaches the
  focused application (MacroMuse never grabs your devices, so it can never
  lock up your keyboard).
- Online games with anti-cheat may flag virtual input devices. Using macros
  where they are against the rules can get accounts banned — use responsibly.
- Mouse wheel scrolling and pointer movement are not macro building blocks
  (button press/release only, as specified).

## Development notes

- Run the test suite deterministically with `RUST_TEST_THREADS=1 cargo test`.
  (Some engine tests exercise timing-sensitive paths; parallel test threads
  can rarely cause false failures in constrained/sandboxed environments.)
- `MACROMUSE_HOME=<dir> cargo run` redirects the data folder (portable use).
- `macromuse --autotest closetray` runs a scripted close-to-tray cycle
  (simulated ✕, simulated tray Show, Quit) for end-to-end verification.
  `--autotest closetray2` waits for trigger files instead (`touch
  /tmp/mm-step1|2|3`), so each stage can be inspected before continuing.
- `MM_TEST_APP_ID=<name> macromuse …` gives the test instance its own
  Wayland app_id / X11 WM_CLASS, so it gets its own taskbar group and can
  be verified visually while the real MacroMuse runs next to it.
- `--debug` enables the DEBUG-level log lines (window lifecycle, tray
  commands, signals).

## Project layout

```
Cargo.toml
src/
├── main.rs      startup, wiring
├── gui.rs       the whole UI (side menu + 3 tabs)
├── engine.rs    evdev listener, uinput injection, hotkey/macro runner
├── model.rs     macro & hotkey model, serialization, key names
├── state.rs     shared GUI ⇄ engine state
├── settings.rs  settings + XDG autostart
├── logging.rs   log files
├── paths.rs     ~/.MacroMuse locations
└── tray.rs      Plasma system tray (ksni)
```
=======
A Macro program made specifically for Fedora with Kde Plasma on wayland.
Everything except these two paragraphs was written by glm-5.3-flash.
>>>>>>> d50c3cb3d7ce02f01c756f58614ec8d73c830652
