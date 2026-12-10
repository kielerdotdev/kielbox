//! `ShareX` hotkeys (.NET `System.Windows.Forms.Keys`) to Kielbox accelerators.
//!
//! `ShareX` stores a hotkey as a `Keys` value: either the flag names `Newtonsoft` writes
//! (`"D4, Shift, Control"`, key first, modifiers after) or the raw number (key code in the
//! low 16 bits, `Shift` = `0x1_0000`, `Control` = `0x2_0000`, `Alt` = `0x4_0000`). The Windows
//! key is a separate `Win` flag. The result is in the canonical form of
//! [`workflows::settings::Hotkey`] (`Ctrl+Shift+4`).

use serde_json::Value;
use workflows::settings::Hotkey;

const SHIFT: u64 = 0x1_0000;
const CONTROL: u64 = 0x2_0000;
const ALT: u64 = 0x4_0000;

/// Key-code names `Keys` uses, and the Kielbox spelling. Aliases share a code.
const NAMED: &[(&str, u64, &str)] = &[
    ("Back", 8, "Backspace"),
    ("Tab", 9, "Tab"),
    ("Return", 13, "Enter"),
    ("Enter", 13, "Enter"),
    ("Pause", 19, "Pause"),
    ("Escape", 27, "Escape"),
    ("Space", 32, "Space"),
    ("PageUp", 33, "PageUp"),
    ("Prior", 33, "PageUp"),
    ("PageDown", 34, "PageDown"),
    ("Next", 34, "PageDown"),
    ("End", 35, "End"),
    ("Home", 36, "Home"),
    ("Left", 37, "Left"),
    ("Up", 38, "Up"),
    ("Right", 39, "Right"),
    ("Down", 40, "Down"),
    ("PrintScreen", 44, "PrintScreen"),
    ("Snapshot", 44, "PrintScreen"),
    ("Insert", 45, "Insert"),
    ("Delete", 46, "Delete"),
    ("Scroll", 145, "ScrollLock"),
    ("OemSemicolon", 186, "Semicolon"),
    ("Oem1", 186, "Semicolon"),
    ("Oemplus", 187, "Plus"),
    ("Oemcomma", 188, "Comma"),
    ("OemMinus", 189, "Minus"),
    ("OemPeriod", 190, "Period"),
    ("OemQuestion", 191, "Slash"),
    ("Oem2", 191, "Slash"),
    ("Oemtilde", 192, "Backquote"),
    ("Oem3", 192, "Backquote"),
    ("OemOpenBrackets", 219, "BracketLeft"),
    ("Oem4", 219, "BracketLeft"),
    ("OemPipe", 220, "Backslash"),
    ("Oem5", 220, "Backslash"),
    ("OemCloseBrackets", 221, "BracketRight"),
    ("Oem6", 221, "BracketRight"),
    ("OemQuotes", 222, "Quote"),
    ("Oem7", 222, "Quote"),
];

fn key_from_name(name: &str) -> Option<String> {
    if let Some((_, _, k)) = NAMED.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(name)) {
        return Some((*k).to_owned());
    }
    let b = name.as_bytes();
    match b {
        [c] if c.is_ascii_alphabetic() => Some(name.to_ascii_uppercase()),
        [b'D', d] if d.is_ascii_digit() => Some((*d as char).to_string()),
        _ => {
            if let Some(n) = name
                .strip_prefix("NumPad")
                .and_then(|d| d.parse::<u8>().ok())
                && n <= 9
            {
                return Some(format!("Numpad{n}"));
            }
            name.strip_prefix('F')
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|n| (1..=24).contains(n))
                .map(|n| format!("F{n}"))
        }
    }
}

fn key_from_code(code: u64) -> Option<String> {
    match code {
        65..=90 => Some(char::from(u8::try_from(code).ok()?).to_string()),
        48..=57 => Some((code - 48).to_string()),
        96..=105 => Some(format!("Numpad{}", code - 96)),
        112..=135 => Some(format!("F{}", code - 111)),
        _ => NAMED
            .iter()
            .find(|(_, c, _)| *c == code)
            .map(|(_, _, k)| (*k).to_owned()),
    }
}

/// Converts a `HotkeyInfo`. `Ok(None)` means "no hotkey" (`None`, `0` or missing). The error
/// says why a set hotkey cannot be represented.
pub fn convert(value: Option<&Value>, win: bool) -> Result<Option<String>, String> {
    let mut mods: Vec<&str> = Vec::new();
    let key = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => {
            let raw = n
                .as_u64()
                .ok_or_else(|| format!("hotkey value {n} is not a key code"))?;
            let code = raw & 0xFFFF;
            if code == 0 {
                return Ok(None);
            }
            for (bit, name) in [(CONTROL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift")] {
                if raw & bit != 0 {
                    mods.push(name);
                }
            }
            key_from_code(code)
                .ok_or_else(|| format!("key code {code} has no Kielbox equivalent"))?
        }
        Some(Value::String(s)) => {
            let mut key = None;
            for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                match part {
                    "None" => {}
                    "Control" => mods.push("Ctrl"),
                    "Shift" => mods.push("Shift"),
                    "Alt" => mods.push("Alt"),
                    other => {
                        let k = key_from_name(other)
                            .ok_or_else(|| format!("key {other:?} has no Kielbox equivalent"))?;
                        if key.replace(k).is_some() {
                            return Err(format!("{s:?} names more than one key"));
                        }
                    }
                }
            }
            match key {
                Some(k) => k,
                None if mods.is_empty() => return Ok(None),
                None => return Err(format!("{s:?} has modifiers but no key")),
            }
        }
        Some(other) => return Err(format!("hotkey value {other} is not understood")),
    };
    if win {
        mods.push("Super");
    }
    let text = mods
        .into_iter()
        .chain(std::iter::once(key.as_str()))
        .collect::<Vec<_>>()
        .join("+");
    let parsed: Hotkey = text
        .parse()
        .map_err(|e: workflows::settings::HotkeyError| e.to_string())?;
    Ok(Some(parsed.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn conv(v: Value, win: bool) -> Result<Option<String>, String> {
        convert(Some(&v), win)
    }

    #[test]
    fn flag_strings() {
        assert_eq!(
            conv(json!("PrintScreen"), false).unwrap().as_deref(),
            Some("PrintScreen")
        );
        assert_eq!(
            conv(json!("PrintScreen, Shift, Control"), false)
                .unwrap()
                .as_deref(),
            Some("Ctrl+Shift+PrintScreen")
        );
        assert_eq!(
            conv(json!("D4, Shift, Control"), false).unwrap().as_deref(),
            Some("Ctrl+Shift+4")
        );
        assert_eq!(
            conv(json!("Snapshot, Alt"), false).unwrap().as_deref(),
            Some("Alt+PrintScreen")
        );
        assert_eq!(
            conv(json!("NumPad7, Control"), false).unwrap().as_deref(),
            Some("Ctrl+Numpad7")
        );
        assert_eq!(
            conv(json!("F13"), true).unwrap().as_deref(),
            Some("Super+F13")
        );
        assert_eq!(
            conv(json!("Oemtilde, Control"), false).unwrap().as_deref(),
            Some("Ctrl+Backquote")
        );
        assert_eq!(conv(json!("None"), false).unwrap(), None);
        assert_eq!(convert(None, false).unwrap(), None);
    }

    #[test]
    fn numeric_values() {
        // Keys.Control | Keys.Shift | Keys.D4
        assert_eq!(
            conv(json!(0x3_0034), false).unwrap().as_deref(),
            Some("Ctrl+Shift+4")
        );
        // Keys.Alt | Keys.PrintScreen
        assert_eq!(
            conv(json!(0x4_002C), false).unwrap().as_deref(),
            Some("Alt+PrintScreen")
        );
        assert_eq!(conv(json!(65), false).unwrap().as_deref(), Some("A"));
        assert_eq!(conv(json!(0), false).unwrap(), None);
    }

    #[test]
    fn unsupported_keys_are_reported() {
        assert!(
            conv(json!("VolumeUp"), false)
                .unwrap_err()
                .contains("VolumeUp")
        );
        assert!(
            conv(json!("Control"), false)
                .unwrap_err()
                .contains("no key")
        );
        assert!(conv(json!(0x2_00AF), false).is_err(), "VolumeUp key code");
    }
}
