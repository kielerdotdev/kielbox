//! Thread-owned Win32 global shortcuts.
use std::{cell::Cell, collections::HashMap, sync::mpsc, thread};
use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::{GetCurrentProcessId, GetCurrentThreadId}},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
            VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP,
            MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY, WM_QUIT,
        },
    },
};

pub const ACTIONS: [&str; 7] = [
    "Toggle instant replay",
    "Save replay",
    "Start / stop recording",
    "Capture region",
    "Capture entire screen",
    "Capture active window",
    "Record video / stop screencast",
];
#[derive(Clone, Debug)]
pub struct Status {
    pub registered: bool,
    pub detail: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Chord {
    modifiers: u32,
    key: u32,
}
const SNIPPING_SHORTCUT: Chord = Chord {
    modifiers: 8 | 4,
    key: b'S' as u32,
};

const SET_BINDING_CAPTURE: u32 = WM_APP + 1;
const BINDING_CAPTURED: u32 = WM_APP + 2;
const RELEASE_BINDING_HOOK: u32 = WM_APP + 3;
const ESCAPE: u32 = 0x1b;

thread_local! {
    static SNIPPING_HOTKEY_ID: Cell<usize> = const { Cell::new(0) };
    static BINDING_ROW: Cell<usize> = const { Cell::new(0) };
    static CONSUMED_KEY: Cell<Option<u32>> = const { Cell::new(None) };
}

fn install_keyboard_hook() -> windows::core::Result<windows::Win32::UI::WindowsAndMessaging::HHOOK> {
    unsafe {
        let module = GetModuleHandleW(windows::core::PCWSTR::null())?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), Some(module.into()), 0)
    }
}

fn current_modifiers() -> u32 {
    let down = |key| unsafe { GetAsyncKeyState(key) < 0 };
    u32::from(down(VK_MENU.0.into()))
        | u32::from(down(VK_CONTROL.0.into())) << 1
        | u32::from(down(VK_SHIFT.0.into())) << 2
        | u32::from(down(VK_LWIN.0.into()) || down(VK_RWIN.0.into())) << 3
}

fn app_has_focus() -> bool {
    let mut process = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        process == GetCurrentProcessId()
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let up = key.flags.contains(LLKHF_UP);
        if CONSUMED_KEY.get() == Some(key.vkCode) {
            if up {
                CONSUMED_KEY.set(None);
                release_capture_hook();
            }
            return LRESULT(1);
        }

        let row = BINDING_ROW.get();
        let snipping_id = SNIPPING_HOTKEY_ID.get();
        // Some keyboards send only a release for Print Screen.
        let capture = row != 0 && (!up || key.vkCode == 0x2c)
            && !is_modifier(key.vkCode) && app_has_focus();
        let message = if capture {
            let modifiers = current_modifiers();
            if key.vkCode == 0x09 && modifiers & (1 | 8) != 0 {
                None // Let Alt+Tab and Win+Tab switch away from Kielbox.
            } else {
                let packed = (modifiers << 16) | key.vkCode;
                Some((BINDING_CAPTURED, row, packed as isize))
            }
        } else if !up && !key.flags.contains(LLKHF_INJECTED)
            && snipping_id != 0 && key.vkCode == SNIPPING_SHORTCUT.key
            && current_modifiers() == SNIPPING_SHORTCUT.modifiers
        {
            Some((WM_HOTKEY, snipping_id, 0))
        } else {
            None
        };
        if let Some((message, id, data)) = message
            && CONSUMED_KEY.get().is_none()
            && unsafe { PostThreadMessageW(GetCurrentThreadId(), message, WPARAM(id), LPARAM(data)) }.is_ok()
        {
            if message == BINDING_CAPTURED {
                BINDING_ROW.set(0);
            }
            if up || key.vkCode == 0x13 {
                // Pause can arrive without a matching key-up event.
                release_capture_hook();
            } else {
                CONSUMED_KEY.set(Some(key.vkCode));
            }
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn release_capture_hook() {
    if SNIPPING_HOTKEY_ID.get() == 0 && BINDING_ROW.get() == 0 {
        let _ = unsafe {
            PostThreadMessageW(GetCurrentThreadId(), RELEASE_BINDING_HOOK, WPARAM(0), LPARAM(0))
        };
    }
}

fn is_modifier(key: u32) -> bool {
    matches!(key, 0x10..=0x12 | 0x5b..=0x5c | 0xa0..=0xa5)
}

const NAMED_KEYS: &[(&str, u32)] = &[
    ("PrintScreen", 0x2c), ("Space", 0x20), ("Insert", 0x2d), ("Delete", 0x2e),
    ("Home", 0x24), ("End", 0x23), ("PageUp", 0x21), ("PageDown", 0x22),
    ("Up", 0x26), ("Down", 0x28), ("Left", 0x25), ("Right", 0x27), ("Pause", 0x13),
];

fn parse(text: &str) -> Result<Option<Chord>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut modifiers = 0;
    let mut key = None;
    for part in text.split('+').map(|s| s.trim().to_ascii_lowercase()) {
        let modifier = match part.as_str() {
            "ctrl" | "control" => 2,
            "alt" => 1,
            "shift" => 4,
            "win" => 8,
            _ => 0,
        };
        if modifier != 0 {
            if modifiers & modifier != 0 {
                return Err("A modifier appears twice.".into());
            }
            modifiers |= modifier;
            continue;
        }
        let code = match part.as_str() {
            "print_screen" | "snapshot" => 0x2c,
            "page_up" => 0x21,
            "page_down" => 0x22,
            _ if part.len() == 1 && part.as_bytes()[0].is_ascii_alphanumeric() => {
                u32::from(part.as_bytes()[0].to_ascii_uppercase())
            }
            _ if part.starts_with('f') => {
                let n = part[1..]
                    .parse::<u32>()
                    .map_err(|_| "Choose a letter, number, function key or PrintScreen.")?;
                if !(1..=24).contains(&n) {
                    return Err("Function keys must be F1–F24.".into());
                }
                0x70 + n - 1
            }
            _ => NAMED_KEYS
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&part))
                .map(|&(_, code)| code)
                .ok_or("Choose a letter, number, function key or PrintScreen.")?,
        };
        if key.replace(code).is_some() {
            return Err("Use one key with Ctrl, Alt, Shift or Win.".into());
        }
    }
    let key = key.ok_or("Press a key as well as a modifier.")?;
    if key == 0x7b {
        return Err("F12 is reserved by Windows. Choose another key.".into());
    }
    if modifiers == 0 && !((0x70..=0x87).contains(&key) || key == 0x2c) {
        return Err("Add Ctrl, Alt, Shift or Win so normal typing keeps working.".into());
    }
    if (modifiers == 8 && matches!(key, 0x4c | 0x44)) || (modifiers == 1 && key == 0x73) {
        return Err("This shortcut is reserved by Windows. Choose another combination.".into());
    }
    Ok(Some(Chord { modifiers, key }))
}
pub fn validate(bindings: &[String; 7]) -> Result<(), String> {
    let mut seen = HashMap::new();
    for (i, text) in bindings.iter().enumerate() {
        if let Some(chord) = parse(text).map_err(|e| format!("{}: {e}", ACTIONS[i]))?
            && let Some(previous) = seen.insert(chord, i)
        {
            return Err(format!(
                "{text} is already assigned to {}.",
                ACTIONS[previous]
            ));
        }
    }
    Ok(())
}
pub fn quick_binding_conflicts(bindings: &[String; 7]) -> bool {
    let Ok(Some(quick)) = parse(&bindings[6]) else { return false; };
    bindings[..6].iter().any(|binding| parse(binding).ok().flatten() == Some(quick))
}
fn captured_binding(key: u32, modifiers: u32) -> Result<Option<String>, String> {
    if key == ESCAPE {
        return Ok(None);
    }
    let key = match key {
        0x30..=0x39 | 0x41..=0x5a => (key as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", key - 0x70 + 1),
        _ => NAMED_KEYS
            .iter()
            .find(|&&(_, code)| code == key)
            .map(|&(name, _)| name.to_owned())
            .ok_or("Choose a letter, number, function key or PrintScreen.")?,
    };
    binding_from_name(&key, modifiers).map(Some)
}

fn binding_from_name(key: &str, modifiers: u32) -> Result<String, String> {
    let mut binding = String::new();
    for (flag, name) in [(8, "Win+"), (2, "Ctrl+"), (1, "Alt+"), (4, "Shift+")] {
        if modifiers & flag != 0 {
            binding.push_str(name);
        }
    }
    binding.push_str(key);
    parse(&binding)?;
    Ok(binding)
}

pub fn binding_from_event(event: &rune::KeyEvent) -> Result<String, String> {
    let modifiers = u32::from(event.mods.alt)
        | u32::from(event.mods.ctrl) << 1
        | u32::from(event.mods.shift) << 2
        | u32::from(event.mods.logo) << 3;
    let key = match &event.key {
        rune::Key::PrintScreen => "PrintScreen".into(),
        rune::Key::Function(n) => format!("F{n}"),
        rune::Key::Command(c) => c.to_ascii_uppercase().to_string(),
        rune::Key::Text(text) if text == " " => "Space".into(),
        rune::Key::Text(text) => text.to_ascii_uppercase(),
        other => format!("{other:?}"),
    };
    binding_from_name(&key, modifiers)
}
pub enum Event {
    ToggleQuickRecord,
    ToggleReplay,
    SaveReplay,
    ToggleRecord,
    Screenshot(::toolkit::core::workflow::CaptureTarget),
    BindingCaptured(usize, Result<Option<String>, String>),
}
pub struct Hotkeys {
    pub events: mpsc::Receiver<Event>,
    pub statuses: Vec<Status>,
    thread_id: u32,
    worker: Option<thread::JoinHandle<()>>,
}
impl Hotkeys {
    pub fn capture_binding(&self, row: Option<usize>) -> windows::core::Result<()> {
        unsafe {
            PostThreadMessageW(
                self.thread_id,
                SET_BINDING_CAPTURE,
                WPARAM(row.map_or(0, |row| row + 1)),
                LPARAM(0),
            )
        }
    }


    pub fn start_with(bindings: &[String; 7]) -> anyhow::Result<Self> {
        validate(bindings).map_err(anyhow::Error::msg)?;
        let parsed = bindings
            .iter()
            .map(|b| parse(b).expect("validated chord"))
            .collect::<Vec<_>>();
        let (tx, events) = mpsc::sync_channel(16);
        let (ready, initialized) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("hotkeys".into())
            .spawn_traced(move || unsafe {
                // Create the message queue before publishing this thread's ID.
                let mut message = MSG::default();
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                let mut registered = Vec::new();
                let mut snipping_hook = None;
                let mut statuses = Vec::new();
                for (i, chord) in parsed.into_iter().enumerate() {
                    let Some(chord) = chord else {
                        statuses.push(Status { registered: false, detail: "Disabled".into() });
                        continue;
                    };
                    let id = i as i32 + 1;
                    if chord == SNIPPING_SHORTCUT {
                        match install_keyboard_hook() {
                            Ok(hook) => {
                                SNIPPING_HOTKEY_ID.set(id as usize);
                                snipping_hook = Some(hook);
                                statuses.push(Status { registered: true, detail: "Replaces the Snipping Tool shortcut while Kielbox runs".into() });
                            }
                            Err(error) => statuses.push(Status {
                                registered: false,
                                detail: format!("Windows could not activate Win+Shift+S: {error}"),
                            }),
                        }
                        continue;
                    }
                    match RegisterHotKey(None, id, HOT_KEY_MODIFIERS(chord.modifiers) | MOD_NOREPEAT, chord.key) {
                        Ok(()) => {
                            registered.push(id);
                            statuses.push(Status { registered: true, detail: "Available globally".into() });
                        }
                        Err(error) => statuses.push(Status {
                            registered: false,
                            detail: if error.code().0 as u32 == 0x8007_0581 {
                                "In use by Windows or another app. Click Rebind to change it.".into()
                            } else {
                                format!("Windows could not register this shortcut: {error}")
                            },
                        }),
                    }
                }
                if ready.send((GetCurrentThreadId(), statuses)).is_ok() {
                    loop {
                        if GetMessageW(&mut message, None, 0, 0).0 <= 0 { break; }
                        if message.message == SET_BINDING_CAPTURE {
                            let row = message.wParam.0;
                            if row != 0 && snipping_hook.is_none() {
                                match install_keyboard_hook() {
                                    Ok(hook) => snipping_hook = Some(hook),
                                    Err(error) => {
                                        let _ = tx.try_send(Event::BindingCaptured(row - 1, Err(format!("Windows could not capture shortcuts: {error}"))));
                                        continue;
                                    }
                                }
                            }
                            BINDING_ROW.set(row);
                        } else if message.message == BINDING_CAPTURED {
                            let packed = message.lParam.0 as u32;
                            let _ = tx.try_send(Event::BindingCaptured(
                                message.wParam.0 - 1,
                                captured_binding(packed & 0xffff, packed >> 16),
                            ));
                        } else if message.message == WM_HOTKEY {
                            let event = match message.wParam.0 {
                                1 => Event::ToggleReplay,
                                2 => Event::SaveReplay,
                                3 => Event::ToggleRecord,
                                4 => Event::Screenshot(::toolkit::core::workflow::CaptureTarget::Region),
                                5 => Event::Screenshot(::toolkit::core::workflow::CaptureTarget::Fullscreen),
                                6 => Event::Screenshot(::toolkit::core::workflow::CaptureTarget::Window),
                                7 => Event::ToggleQuickRecord,
                                _ => continue,
                            };
                            let _ = tx.try_send(event);
                        }
                        if matches!(message.message, SET_BINDING_CAPTURE | RELEASE_BINDING_HOOK)
                            && SNIPPING_HOTKEY_ID.get() == 0
                            && BINDING_ROW.get() == 0
                            && CONSUMED_KEY.get().is_none()
                            && let Some(hook) = snipping_hook.take()
                        {
                            let _ = UnhookWindowsHookEx(hook);
                        }
                    }
                }
                if let Some(hook) = snipping_hook {
                    let _ = UnhookWindowsHookEx(hook);
                }
                for id in registered { let _ = UnregisterHotKey(None, id); }
            })?;
        match initialized.recv() {
            Ok((thread_id, statuses)) => Ok(Self {
                events,
                statuses,
                thread_id,
                worker: Some(worker),
            }),
            Err(error) => {
                let _ = worker.join();
                Err(error.into())
            }
        }
    }
}
impl Drop for Hotkeys {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_disabled_are_valid() {
        let mut b = crate::preferences::default_hotkeys();
        assert!(validate(&b).is_ok());
        b[5].clear();
        assert!(validate(&b).is_ok());
    }
    #[test]
    fn duplicates_are_case_and_order_insensitive() {
        let mut b = crate::preferences::default_hotkeys();
        b[1] = "shift+CTRL+f9".into();
        assert!(validate(&b).unwrap_err().contains("already assigned"));
    }
    #[test]
    fn unsafe_or_ambiguous_shortcuts_are_rejected() {
        for value in [
            "A",
            "Ctrl",
            "Ctrl+Ctrl+A",
            "Ctrl+A+B",
            "F12",
            "Alt+F4",
            "Win+L",
            "Ctrl+???",
        ] {
            assert!(parse(value).is_err(), "{value}");
        }
    }
    #[test]
    fn captured_keys_round_trip_to_persisted_chords() {
        for (key, modifiers, expected) in [
            (0x78, 6, "Ctrl+Shift+F9"),
            (0x2c, 1, "Alt+PrintScreen"),
            (0x53, 12, "Win+Shift+S"),
        ] {
            let binding = captured_binding(key, modifiers).unwrap().unwrap();
            assert_eq!(binding, expected);
            assert_eq!(parse(&binding).unwrap(), Some(Chord { key, modifiers }));
        }
        assert_eq!(captured_binding(ESCAPE, 0).unwrap(), None);
        assert!(captured_binding(b'S'.into(), 0).is_err());
    }
    #[test]
    fn window_input_can_record_win_shift_s() {
        let binding = binding_from_event(&rune::KeyEvent {
            key: rune::Key::Text("S".into()),
            mods: rune::Mods { logo: true, shift: true, ..Default::default() },
        }).unwrap();
        assert_eq!(parse(&binding).unwrap(), Some(SNIPPING_SHORTCUT));
    }
    #[test]
    fn supported_keys_map_to_windows_values() {
        assert_eq!(parse("Win+Shift+S").unwrap(), Some(SNIPPING_SHORTCUT));
        assert_eq!(
            parse("Ctrl+Shift+F9").unwrap(),
            Some(Chord {
                modifiers: 6,
                key: 0x78
            })
        );
        assert_eq!(
            parse("Alt+PrintScreen").unwrap(),
            Some(Chord {
                modifiers: 1,
                key: 0x2c
            })
        );
        assert_eq!(
            parse("Ctrl+Page_Up").unwrap(),
            Some(Chord {
                modifiers: 2,
                key: 0x21
            })
        );
    }
}

use telemetry::ThreadBuilderExt as _;
