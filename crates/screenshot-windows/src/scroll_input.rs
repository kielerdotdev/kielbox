//! Synthetic scroll input for scrolling capture: mouse wheel, `WM_VSCROLL` or Page Down,
//! aimed at one point on the desktop (the centre of the captured region).

use screenshot::scrolling::ScrollMethod;
use screenshot::{CaptureError, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    GetAsyncKeyState, KEYEVENTF_KEYUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_CONTROL,
    VK_ESCAPE, VK_HOME, VK_NEXT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, SB_LINEDOWN, SB_TOP, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetCursorPos, SetForegroundWindow, WHEEL_DELTA, WM_VSCROLL, WindowFromPoint,
};

const NAME: &str = "windows-scroll";
/// `WM_VSCROLL` lines per wheel notch, matching the Windows default wheel setting.
const LINES_PER_NOTCH: u32 = 3;

/// Sends scroll input at one desktop point (physical pixels). The cursor position before
/// the first wheel event is restored on drop.
#[derive(Debug)]
pub struct ScrollInput {
    point: POINT,
    method: ScrollMethod,
    restore: Option<POINT>,
}

impl ScrollInput {
    pub fn new(x: i32, y: i32, method: ScrollMethod) -> Self {
        Self { point: POINT { x, y }, method, restore: None }
    }

    /// Scrolls down by `notches` wheel notches (wheel), `notches` × 3 lines (messages), or
    /// one page (Page Down; `notches` is ignored).
    pub fn step(&mut self, notches: u32) -> Result<()> {
        let notches = notches.max(1);
        match self.method {
            ScrollMethod::MouseWheel => self.wheel(-i32::try_from(notches.min(100)).unwrap_or(100)),
            ScrollMethod::ScrollMessage => {
                let hwnd = self.target()?;
                for _ in 0..notches * LINES_PER_NOTCH {
                    send_vscroll(hwnd, SB_LINEDOWN.0)?;
                }
                Ok(())
            }
            ScrollMethod::PageDown => {
                self.focus()?;
                keys(&[VK_NEXT])
            }
        }
    }

    /// One burst towards the top: many wheel notches up, `SB_TOP`, or Ctrl+Home. A wheel
    /// burst may not reach the top of a long page; callers repeat until the region stops
    /// changing.
    pub fn towards_top(&mut self) -> Result<()> {
        match self.method {
            ScrollMethod::MouseWheel => self.wheel(60),
            ScrollMethod::ScrollMessage => send_vscroll(self.target()?, SB_TOP.0),
            ScrollMethod::PageDown => {
                self.focus()?;
                keys(&[VK_CONTROL, VK_HOME])
            }
        }
    }

    fn wheel(&mut self, notches: i32) -> Result<()> {
        if self.restore.is_none() {
            let mut was = POINT::default();
            // SAFETY: plain Win32 call with a valid out pointer.
            if unsafe { GetCursorPos(&raw mut was) }.is_ok() {
                self.restore = Some(was);
            }
        }
        // SAFETY: plain Win32 call.
        unsafe { SetCursorPos(self.point.x, self.point.y) }
            .map_err(|e| CaptureError::backend(NAME, format!("could not move the pointer: {e}")))?;
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    // Wheel data is a signed count of WHEEL_DELTA units in a u32 field.
                    mouseData: (notches * WHEEL_DELTA.cast_signed()).cast_unsigned(),
                    dwFlags: MOUSEEVENTF_WHEEL,
                    ..Default::default()
                },
            },
        };
        send(&[input])
    }

    /// The control under the point (deepest child window).
    fn target(&self) -> Result<HWND> {
        // SAFETY: plain Win32 call.
        let hwnd = unsafe { WindowFromPoint(self.point) };
        if hwnd.is_invalid() {
            return Err(CaptureError::backend(NAME, "no window under the scrolling region"));
        }
        Ok(hwnd)
    }

    /// Brings the top-level window under the point to the foreground so keys reach it.
    fn focus(&self) -> Result<()> {
        let hwnd = self.target()?;
        // SAFETY: plain Win32 calls on a window handle that may have closed meanwhile;
        // both tolerate stale handles.
        unsafe {
            let root = GetAncestor(hwnd, GA_ROOT);
            let _ = SetForegroundWindow(if root.is_invalid() { hwnd } else { root });
        }
        Ok(())
    }
}

impl Drop for ScrollInput {
    fn drop(&mut self) {
        if let Some(p) = self.restore {
            // SAFETY: plain Win32 call.
            let _ = unsafe { SetCursorPos(p.x, p.y) };
        }
    }
}

/// Notices Escape pressed anywhere (the scrolled application has the focus, not Kielbox),
/// so a running scrolling capture can be cancelled from the keyboard.
#[derive(Debug)]
pub struct EscapeWatch(());

impl EscapeWatch {
    /// Starts watching; a press before this call is ignored.
    pub fn new() -> Self {
        // SAFETY: plain Win32 call; the first read clears the "pressed since" bit.
        let _ = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) };
        Self(())
    }

    /// Escape is down, or was pressed since the previous call.
    pub fn pressed(&self) -> bool {
        // SAFETY: plain Win32 call.
        let state = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) }.cast_unsigned();
        state & 0x8001 != 0
    }
}

impl Default for EscapeWatch {
    fn default() -> Self {
        Self::new()
    }
}

fn send_vscroll(hwnd: HWND, command: i32) -> Result<()> {
    let mut result = 0usize;
    // SAFETY: WM_VSCROLL with a null scroll-bar handle targets the window's own scroll bar.
    // The timeout keeps a hung application from blocking the capture worker.
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_VSCROLL,
            WPARAM(command as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            500,
            Some(&raw mut result),
        )
    };
    if ok.0 == 0 {
        return Err(CaptureError::backend(NAME, "the window did not answer the scroll message"));
    }
    Ok(())
}

/// Presses `chord` in order, then releases it in reverse.
fn keys(chord: &[VIRTUAL_KEY]) -> Result<()> {
    let key = |vk: VIRTUAL_KEY, up: bool| {
        // Home and Page Down are extended keys on the navigation cluster.
        let mut flags = if vk == VK_CONTROL { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_EXTENDEDKEY };
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } },
        }
    };
    let inputs: Vec<INPUT> = chord
        .iter()
        .map(|&vk| key(vk, false))
        .chain(chord.iter().rev().map(|&vk| key(vk, true)))
        .collect();
    send(&inputs)
}

fn send(inputs: &[INPUT]) -> Result<()> {
    // SAFETY: `inputs` is a valid slice of initialised INPUT structures.
    let sent = unsafe { SendInput(inputs, i32::try_from(size_of::<INPUT>()).expect("INPUT size fits i32")) };
    if sent as usize != inputs.len() {
        return Err(CaptureError::backend(
            NAME,
            "Windows blocked the synthetic scroll input (is an elevated window in front?)",
        ));
    }
    Ok(())
}
