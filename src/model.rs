//! Data model for macros and hotkeys, plus on-disk (plain text) serialization
//! and human readable names for keys / mouse buttons.

/// Which physical device class an input belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Device {
    Keyboard,
    Mouse,
}

impl Device {
    pub fn label(self) -> &'static str {
        match self {
            Device::Keyboard => "Keyboard",
            Device::Mouse => "Mouse",
        }
    }
}

/// One building block inside a macro.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    /// Sleep for N milliseconds before the next action.
    Delay(u64),
    /// Press a mouse button down.
    MouseDown(u16),
    /// Release a mouse button.
    MouseUp(u16),
    /// Press a keyboard key down.
    KeyDown(u16),
    /// Release a keyboard key.
    KeyUp(u16),
}

impl Action {
    /// Serialize one action to a text line (without newline).
    pub fn to_line(self) -> String {
        match self {
            Action::Delay(ms) => format!("delay {ms}"),
            Action::MouseDown(c) => format!("mouse_down 0x{c:X}"),
            Action::MouseUp(c) => format!("mouse_up 0x{c:X}"),
            Action::KeyDown(c) => format!("key_down 0x{c:X}"),
            Action::KeyUp(c) => format!("key_up 0x{c:X}"),
        }
    }

    pub fn parse_line(line: &str) -> Option<Action> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut it = line.split_whitespace();
        let kw = it.next()?;
        let code = |s: Option<&str>| -> Option<u16> {
            let s = s?;
            if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                u16::from_str_radix(h, 16).ok()
            } else {
                s.parse::<u16>().ok()
            }
        };
        match kw {
            "delay" => it.next()?.parse::<u64>().ok().map(Action::Delay),
            "mouse_down" => code(it.next()).map(Action::MouseDown),
            "mouse_up" => code(it.next()).map(Action::MouseUp),
            "key_down" => code(it.next()).map(Action::KeyDown),
            "key_up" => code(it.next()).map(Action::KeyUp),
            _ => None,
        }
    }
}

/// A macro: its actions plus a per-macro minimum press duration.
#[derive(Clone)]
pub struct Macro {
    pub actions: Vec<Action>,
    /// Minimum press duration for injected keys/buttons in ms. Games that
    /// read input once per frame miss shorter presses. 0 disables.
    pub min_press_ms: u64,
}

/// Default used when a macro file does not specify `min_press`.
const DEFAULT_MIN_PRESS: u64 = 20;

impl Default for Macro {
    fn default() -> Self {
        Macro {
            actions: Vec::new(),
            min_press_ms: DEFAULT_MIN_PRESS,
        }
    }
}

impl Macro {
    pub fn to_text(&self) -> String {
        let mut s = String::from("# MacroMuse macro file\n");
        // Always written so the setting is visible and editable in the file.
        s.push_str(&format!("min_press {}\n", self.min_press_ms));
        for a in &self.actions {
            s.push_str(&a.to_line());
            s.push('\n');
        }
        s
    }

    pub fn parse(text: &str) -> Macro {
        let mut m = Macro {
            actions: Vec::new(),
            min_press_ms: DEFAULT_MIN_PRESS,
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("min_press ") {
                m.min_press_ms = rest.trim().parse().unwrap_or(m.min_press_ms);
                continue;
            }
            if let Some(a) = Action::parse_line(line) {
                m.actions.push(a);
            }
        }
        m
    }
}

/// A hotkey binding: trigger -> macro.
#[derive(Clone)]
pub struct Hotkey {
    pub device: Device,
    pub code: u16,
    /// File name (with .txt) of the macro to run, as stored in ~/.MacroMuse/Macros.
    pub macro_file: String,
    /// Re-run the macro while the trigger is held down.
    pub repeat: bool,
    /// Delay in ms between repetitions (only used when `repeat` is set).
    pub repeat_delay_ms: u64,
    /// Whether the delay between repetitions is used at all
    /// (only relevant when `repeat` is set).
    pub use_delay: bool,
    /// Toggle-on-press mode: pressing the hotkey starts repeating the macro,
    /// pressing it again stops. Mutually exclusive with `repeat`.
    pub toggle: bool,
    /// Whether this hotkey is active (inactive ones never fire).
    pub enabled: bool,
    /// Fire when the trigger is released instead of when it is pressed.
    pub on_release: bool,
}

impl Default for Hotkey {
    fn default() -> Self {
        Hotkey {
            device: Device::Keyboard,
            code: 0x3B, // F1
            macro_file: String::new(),
            repeat: false,
            toggle: false,
            repeat_delay_ms: 100,
            use_delay: true,
            enabled: true,
            on_release: false,
        }
    }
}

impl Hotkey {
    pub fn to_text(&self) -> String {
        format!(
            "# MacroMuse hotkey file\nkind {}\ntrigger 0x{:X}\nmacro {}\nactive {}\nrepeat {}\ntoggle {}\nuse_delay {}\nrepeat_delay {}\non_release {}\n",
            if self.device == Device::Keyboard { "keyboard" } else { "mouse" },
            self.code,
            self.macro_file,
            self.enabled,
            self.repeat,
            self.toggle,
            self.use_delay,
            self.repeat_delay_ms,
            self.on_release,
        )
    }

    pub fn parse(text: &str) -> Hotkey {
        let mut hk = Hotkey::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.splitn(2, ' ');
            let key = it.next().unwrap_or("");
            let val = it.next().unwrap_or("").trim();
            match key {
                "kind" => {
                    if val.eq_ignore_ascii_case("mouse") {
                        hk.device = Device::Mouse;
                    } else {
                        hk.device = Device::Keyboard;
                    }
                }
                "trigger" => {
                    if let Some(h) = val.strip_prefix("0x").or_else(|| val.strip_prefix("0X")) {
                        hk.code = u16::from_str_radix(h, 16).unwrap_or(hk.code);
                    } else {
                        hk.code = val.parse().unwrap_or(hk.code);
                    }
                }
                "macro" => hk.macro_file = val.to_string(),
                "repeat" => hk.repeat = val.eq_ignore_ascii_case("true") || val == "1",
                "toggle" => hk.toggle = val.eq_ignore_ascii_case("true") || val == "1",
                "active" => hk.enabled = val.eq_ignore_ascii_case("true") || val == "1",
                "use_delay" => hk.use_delay = val.eq_ignore_ascii_case("true") || val == "1",
                "repeat_delay" => hk.repeat_delay_ms = val.parse().unwrap_or(hk.repeat_delay_ms),
                "on_release" => hk.on_release = val.eq_ignore_ascii_case("true") || val == "1",
                _ => {}
            }
        }
        hk
    }

    pub fn trigger_name(&self) -> String {
        match self.device {
            Device::Mouse => mouse_name(self.code).to_string(),
            Device::Keyboard => key_name(self.code).to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Human readable names (Linux input-event-codes.h ABI values)
// ---------------------------------------------------------------------------

/// Curated list of keyboard keys shown in dropdowns: (linux keycode, label).
pub const COMMON_KEYS: &[(u16, &str)] = &[
    (0x01, "Esc"),
    (0x02, "1"), (0x03, "2"), (0x04, "3"), (0x05, "4"), (0x06, "5"),
    (0x07, "6"), (0x08, "7"), (0x09, "8"), (0x0A, "9"), (0x0B, "0"),
    (0x0C, "-"), (0x0D, "="), (0x0E, "Backspace"),
    (0x0F, "Tab"),
    (0x10, "Q"), (0x11, "W"), (0x12, "E"), (0x13, "R"), (0x14, "T"),
    (0x15, "Y"), (0x16, "U"), (0x17, "I"), (0x18, "O"), (0x19, "P"),
    (0x1A, "["), (0x1B, "]"), (0x1C, "Enter"), (0x1D, "Left Ctrl"),
    (0x1E, "A"), (0x1F, "S"), (0x20, "D"), (0x21, "F"), (0x22, "G"),
    (0x23, "H"), (0x24, "J"), (0x25, "K"), (0x26, "L"),
    (0x27, ";"), (0x28, "'"), (0x29, "`"), (0x2A, "Left Shift"), (0x2B, "\\"),
    (0x2C, "Z"), (0x2D, "X"), (0x2E, "C"), (0x2F, "V"), (0x30, "B"),
    (0x31, "N"), (0x32, "M"), (0x33, ","), (0x34, "."), (0x35, "/"),
    (0x36, "Right Shift"), (0x38, "Left Alt"), (0x39, "Space"),
    (0x3A, "Caps Lock"),
    (0x3B, "F1"), (0x3C, "F2"), (0x3D, "F3"), (0x3E, "F4"),
    (0x3F, "F5"), (0x3F + 1, "F6"), (0x41, "F7"), (0x42, "F8"),
    (0x43, "F9"), (0x44, "F10"), (0x57, "F11"), (0x58, "F12"),
    (0x46, "Scroll Lock"), (0x47, "Num Lock"),
    (0x4A, "Keypad -"), (0x4E, "Keypad +"), (0x53, "Keypad ."),
    (0x52, "Keypad 0"), (0x4F, "Keypad 1"), (0x50, "Keypad 2"), (0x51, "Keypad 3"),
    (0x4B, "Keypad 4"), (0x4C, "Keypad 5"), (0x4D, "Keypad 6"),
    (0x48, "Keypad 8"), (0x49, "Keypad 9"), (0x54, "Keypad /"),
    (0x5B, "Left Super"), (0x5C, "Right Super"), (0x5D, "Menu"),
    (0x61, "Right Ctrl"), (0x64, "Right Alt"),
    (0x66, "Home"), (0x67, "Up"), (0x68, "Down"), (0x69, "Left"), (0x6A, "Right"),
    (0x6B, "End"), (0x6C, "Page Up"), (0x6D, "Page Down"),
    (0x6E, "Insert"), (0x6F, "Delete"),
    (0x63, "Print Screen"), (0x77, "Pause"),
    (0x71, "Mute"), (0x72, "Volume Down"), (0x73, "Volume Up"),
    (0xA2, "Next Track"), (0xA3, "Play/Pause"), (0xA4, "Previous Track"),
    (0xA5, "Stop"),
];

/// Mouse buttons shown in dropdowns: (linux BTN_* code, label).
pub const MOUSE_BUTTONS: &[(u16, &str)] = &[
    (0x110, "Left button"),
    (0x111, "Right button"),
    (0x112, "Middle button"),
    (0x113, "Side / Back"),
    (0x114, "Extra / Forward"),
];

pub fn key_name(code: u16) -> &'static str {
    COMMON_KEYS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, n)| *n)
        .unwrap_or("Key")
}

pub fn mouse_name(code: u16) -> &'static str {
    MOUSE_BUTTONS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, n)| *n)
        .unwrap_or("Button")
}

pub fn event_name(device: Device, code: u16) -> String {
    match device {
        Device::Keyboard => {
            let n = key_name(code);
            if n == "Key" {
                format!("Key 0x{code:02X}")
            } else {
                n.to_string()
            }
        }
        Device::Mouse => {
            let n = mouse_name(code);
            if n == "Button" {
                format!("Button 0x{code:03X}")
            } else {
                n.to_string()
            }
        }
    }
}

/// True if a linux event code is in the BTN_* (mouse button) range.
pub fn is_mouse_code(code: u16) -> bool {
    (0x100..=0x2FF).contains(&code)
}

/// The device class a raw event code belongs to.
pub fn device_of_code(code: u16) -> Device {
    if is_mouse_code(code) {
        Device::Mouse
    } else {
        Device::Keyboard
    }
}

/// The Esc keycode — pressing it cancels a recording.
pub const KEY_ESC: u16 = 0x01;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_roundtrip() {
        let actions = [
            Action::Delay(250),
            Action::MouseDown(0x110),
            Action::MouseUp(0x111),
            Action::KeyDown(0x2A),
            Action::KeyUp(0x2A),
        ];
        let text = actions
            .iter()
            .map(|a| a.to_line())
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = Macro::parse(&text).actions;
        assert_eq!(parsed, actions);
    }

    #[test]
    fn macro_file_roundtrip() {
        let mut m = Macro::default();
        m.actions = vec![Action::Delay(100), Action::KeyDown(0x1E), Action::KeyUp(0x1E)];
        let parsed = Macro::parse(&m.to_text());
        assert_eq!(parsed.actions, m.actions);
    }

    #[test]
    fn macro_default_and_old_file_compat() {
        // New macros get the default min press duration.
        let m = Macro::default();
        assert_eq!(m.min_press_ms, 20);

        // A macro file without a min_press line (old format) parses to the
        // default. min_press is now always serialized so the setting is
        // visible in the file.
        let old_text = "# MacroMuse macro file\ndelay 250\nkey_down 0x1E\nkey_up 0x1E\n";
        let parsed = Macro::parse(old_text);
        assert_eq!(parsed.min_press_ms, 20);
        assert!(parsed.to_text().contains("min_press 20"));
        // Round-trip keeps the value.
        assert_eq!(Macro::parse(&parsed.to_text()).min_press_ms, 20);

        // A custom value round-trips.
        let mut m2 = Macro::parse(old_text);
        m2.min_press_ms = 50;
        assert!(m2.to_text().contains("min_press 50"));
        assert_eq!(Macro::parse(&m2.to_text()).min_press_ms, 50);
    }

    #[test]
    fn hotkey_roundtrip() {
        let hk = Hotkey {
            device: Device::Mouse,
            code: 0x113,
            macro_file: "clicker.txt".into(),
            repeat: true,
            toggle: false,
            repeat_delay_ms: 150,
            use_delay: false,
            enabled: false,
            on_release: false,
        };
        let parsed = Hotkey::parse(&hk.to_text());
        assert_eq!(parsed.device, Device::Mouse);
        assert_eq!(parsed.code, 0x113);
        assert_eq!(parsed.macro_file, "clicker.txt");
        assert!(parsed.repeat);
        assert!(!parsed.toggle);
        assert!(!parsed.use_delay);
        assert!(!parsed.enabled);
        assert_eq!(parsed.repeat_delay_ms, 150);
        assert!(!parsed.on_release);
    }
}
