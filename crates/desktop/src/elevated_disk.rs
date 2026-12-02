use crate::{rune_theme as theme, rune_tools, rune_ui::State};
use std::{io, os::windows::ffi::OsStrExt, sync::OnceLock};
use windows::{
    Win32::{
        Foundation::ERROR_CANCELLED,
        Storage::FileSystem::GetLogicalDrives,
        UI::{
            Shell::{IsUserAnAdmin, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{PCWSTR, w},
};

pub const ARG: &str = "--elevated-disk-usage";

pub fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe { IsUserAnAdmin().as_bool() })
}

pub fn launch() -> io::Result<()> {
    let exe: Vec<u16> = std::env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let args: Vec<u16> = ARG.encode_utf16().chain(Some(0)).collect();
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut execute) } {
        Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        result => result.map_err(io::Error::other),
    }
}

pub fn run() {
    if !is_elevated() {
        return;
    }
    // Use the disk view without starting the main app's services or loading its preferences.
    let spec = rune::AppSpec::<State> {
        min_size: Some((760.0, 540.0)),
        setup: Some(|state, wake| state.wake = wake),
        poll: Some(|state, _, _| state.disk.poll()),
        ..rune::AppSpec::new(
            "Disk usage (Administrator)",
            (1000.0, 720.0),
            || {
                let mut state = State::with_headless(true);
                let mask = unsafe { GetLogicalDrives() };
                state.disk.drives = Some(
                    (0..26)
                        .filter(|&bit| mask & (1 << bit) != 0)
                        .map(|bit| format!("{}:\\", char::from(b'A' + bit)))
                        .collect(),
                );
                state
            },
            |state, cx| {
                cx.foreground(theme::c(theme::T1));
                rune::col()
                    .w_full()
                    .h_full()
                    .fill(theme::c(theme::BG))
                    .child(rune_tools::disk_view(state))
            },
        )
    };
    rune::App::new(spec).args([]).run();
}
