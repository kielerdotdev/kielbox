//! Direct-protocol Wayland capture for wlroots-family compositors (sway, Hyprland, …).
//!
//! [`WaylandCapture`] implements [`screenshot::CaptureBackend`] on top of the two
//! screen-copy protocols compositors expose to ordinary clients:
//!
//! 1. `ext-image-copy-capture-v1` (+ `ext-image-capture-source-v1`), the standard
//!    protocol, preferred when advertised;
//! 2. `wlr-screencopy-unstable-v1`, supported by every wlroots compositor for years.
//!
//! GNOME and KDE expose neither to ordinary clients; [`WaylandCapture::detect`] then fails
//! with [`screenshot::CaptureError::NoBackend`] pointing at the portal backend
//! (`screenshot-portal`), which this crate deliberately does not reimplement.
//!
//! Window enumeration has no Wayland protocol with geometry, so it comes from the
//! compositor's own IPC: sway (i3-ipc over `$SWAYSOCK`) and Hyprland (`.socket.sock`).
//! See `docs/wayland-coordinates.md` for the coordinate model (logical layout vs physical
//! pixels) and its consequences for mixed-DPI setups.
//!
//! The crate is empty on non-Linux targets so that the workspace builds everywhere.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod coords;
#[cfg(target_os = "linux")]
mod format;
#[cfg(target_os = "linux")]
mod hyprland;
#[cfg(target_os = "linux")]
mod ipc;
#[cfg(target_os = "linux")]
mod resample;
#[cfg(target_os = "linux")]
mod sway;
#[cfg(target_os = "linux")]
mod transform;
#[cfg(target_os = "linux")]
mod wl;

#[cfg(target_os = "linux")]
pub use backend::{Config, OutputInfo, Protocol, WaylandCapture};
#[cfg(target_os = "linux")]
pub use ipc::Ipc;
#[cfg(target_os = "linux")]
pub use transform::Transform;
#[cfg(target_os = "linux")]
pub use wl::Target;

/// The interface names the compositor at `target` advertises, sorted and deduplicated
/// (session diagnostics). Connects, lists the globals and disconnects; binds nothing that
/// changes compositor state.
#[cfg(target_os = "linux")]
pub fn advertised_globals(target: &Target, timeout: std::time::Duration) -> screenshot::Result<Vec<String>> {
    let s = wl::Session::open(target, timeout)?;
    let mut names: Vec<String> = s.state.globals.iter().map(|g| g.interface.clone()).collect();
    names.sort();
    names.dedup();
    Ok(names)
}
