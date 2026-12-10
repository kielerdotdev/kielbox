//! What kind of desktop session this is, detected once.

use serde::{Deserialize, Serialize};

use crate::env::Env;

/// The operating system family, separate from `cfg!` so detection can be tested for any OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    /// Microsoft Windows.
    Windows,
    /// macOS.
    MacOs,
    /// Linux and other Unixes.
    Linux,
}

impl Os {
    /// The OS this binary was compiled for.
    pub const fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// A desktop environment or compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Desktop {
    /// GNOME Shell (Mutter).
    Gnome,
    /// KDE Plasma (`KWin`).
    Kde,
    /// sway.
    Sway,
    /// Hyprland.
    Hyprland,
    /// niri.
    Niri,
    /// COSMIC.
    Cosmic,
    /// Xfce.
    Xfce,
    /// Another wlroots compositor (river, Wayfire, labwc, dwl, hikari).
    Wlroots,
    /// Cinnamon, MATE, `LXQt`, Budgie or anything else.
    Other,
    /// Not a desktop session (Windows, macOS, or nothing set).
    Unknown,
}

impl Desktop {
    /// Human-readable name.
    pub const fn label(self) -> &'static str {
        match self {
            Desktop::Gnome => "GNOME",
            Desktop::Kde => "KDE Plasma",
            Desktop::Sway => "sway",
            Desktop::Hyprland => "Hyprland",
            Desktop::Niri => "niri",
            Desktop::Cosmic => "COSMIC",
            Desktop::Xfce => "Xfce",
            Desktop::Wlroots => "wlroots",
            Desktop::Other => "other",
            Desktop::Unknown => "unknown",
        }
    }
}

/// X11 or Wayland.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionType {
    /// An X11 session.
    X11,
    /// A Wayland session.
    Wayland,
    /// Neither could be determined (also Windows, macOS, tty, ssh).
    Unknown,
}

/// The sandbox the process runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sandbox {
    /// Not sandboxed.
    None,
    /// Flatpak (`FLATPAK_ID` or `container=flatpak`).
    Flatpak,
    /// Snap (`SNAP_NAME`).
    Snap,
}

/// Facts only a running system can tell. `None` means "not probed" (the default: runtime
/// selection never probes, it initialises backends in order instead).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capabilities {
    /// Interfaces the Wayland compositor advertises (`zwlr_screencopy_manager_v1`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wayland_globals: Option<Vec<String>>,
    /// `org.freedesktop.portal.*` interfaces the desktop portal exposes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portals: Option<Vec<String>>,
}

impl Capabilities {
    /// Whether the compositor advertises a screen-copy protocol ordinary clients can use.
    /// `None` when not probed.
    pub fn wayland_screencopy(&self) -> Option<bool> {
        self.wayland_globals.as_ref().map(|g| {
            g.iter().any(|i| {
                i == "zwlr_screencopy_manager_v1" || i == "ext_image_copy_capture_manager_v1"
            })
        })
    }

    /// Whether the portal exposes `interface` (short name such as `GlobalShortcuts`).
    /// `None` when not probed.
    pub fn portal(&self, interface: &str) -> Option<bool> {
        self.portals.as_ref().map(|p| {
            p.iter().any(|i| {
                i == interface || i.strip_prefix("org.freedesktop.portal.") == Some(interface)
            })
        })
    }
}

/// Everything detection knows about the session. Build it once with [`SessionProfile::detect`]
/// (or [`SessionProfile::from_env`] for tests) and hand it to [`crate::plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionProfile {
    /// Operating system.
    pub os: Os,
    /// X11, Wayland or unknown.
    pub session_type: SessionType,
    /// Desktop environment or compositor.
    pub desktop: Desktop,
    /// Flatpak, Snap or none.
    pub sandbox: Sandbox,
    /// The environment variables this was derived from.
    pub env: Env,
    /// Probed capabilities (empty unless something probed them).
    #[serde(default)]
    pub capabilities: Capabilities,
}

impl SessionProfile {
    /// Detects the current process's session from its environment. No probes run.
    pub fn detect() -> Self {
        Self::from_env(Os::current(), Env::from_env())
    }

    /// Derives a profile from an environment snapshot on `os`.
    pub fn from_env(os: Os, env: Env) -> Self {
        let (desktop, session_type) = if os == Os::Linux {
            (detect_desktop(&env), detect_session(&env))
        } else {
            (Desktop::Unknown, SessionType::Unknown)
        };
        Self {
            os,
            session_type,
            desktop,
            sandbox: detect_sandbox(&env),
            env,
            capabilities: Capabilities::default(),
        }
    }

    /// A copy safe to attach to a bug report (see [`Env::redacted`]).
    pub fn redacted(&self) -> Self {
        Self {
            env: self.env.redacted(),
            ..self.clone()
        }
    }
}

/// Identifies the desktop from the environment.
pub fn detect_desktop(env: &Env) -> Desktop {
    let tokens: Vec<String> = env
        .xdg_current_desktop
        .as_deref()
        .unwrap_or("")
        .split(':')
        .map(str::to_ascii_lowercase)
        .collect();
    let has = |name: &str| tokens.iter().any(|t| t == name);
    if env.swaysock.is_some() || has("sway") {
        Desktop::Sway
    } else if env.hyprland_instance_signature.is_some() || has("hyprland") {
        Desktop::Hyprland
    } else if has("kde") || has("plasma") {
        Desktop::Kde
    } else if has("gnome") || has("gnome-classic") || has("ubuntu") || has("unity") {
        Desktop::Gnome
    } else if has("niri") {
        Desktop::Niri
    } else if has("cosmic") {
        Desktop::Cosmic
    } else if has("xfce") {
        Desktop::Xfce
    } else if ["river", "wayfire", "labwc", "dwl", "hikari", "wlroots"]
        .iter()
        .any(|n| has(n))
    {
        Desktop::Wlroots
    } else if tokens.iter().all(String::is_empty) {
        Desktop::Unknown
    } else {
        Desktop::Other
    }
}

/// Identifies the session type: `XDG_SESSION_TYPE` first, then the display variables.
pub fn detect_session(env: &Env) -> SessionType {
    match env
        .xdg_session_type
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("x11") => SessionType::X11,
        Some("wayland") => SessionType::Wayland,
        _ if env.wayland_display.is_some() => SessionType::Wayland,
        _ if env.display.is_some() => SessionType::X11,
        _ => SessionType::Unknown,
    }
}

/// Identifies the sandbox from the environment.
pub fn detect_sandbox(env: &Env) -> Sandbox {
    if env.flatpak_id.is_some() || env.container.as_deref() == Some("flatpak") {
        Sandbox::Flatpak
    } else if env.snap_name.is_some() {
        Sandbox::Snap
    } else {
        Sandbox::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_linux_has_no_desktop_session() {
        let env = Env::from_pairs([
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CURRENT_DESKTOP", "KDE"),
        ]);
        for os in [Os::Windows, Os::MacOs] {
            let p = SessionProfile::from_env(os, env.clone());
            assert_eq!(
                (p.desktop, p.session_type),
                (Desktop::Unknown, SessionType::Unknown)
            );
        }
    }

    #[test]
    fn wlroots_compositors_and_sandboxes() {
        for d in ["river", "Wayfire", "labwc"] {
            assert_eq!(
                detect_desktop(&Env::from_pairs([("XDG_CURRENT_DESKTOP", d)])),
                Desktop::Wlroots
            );
        }
        assert_eq!(
            detect_sandbox(&Env::from_pairs([("FLATPAK_ID", "a.b")])),
            Sandbox::Flatpak
        );
        assert_eq!(
            detect_sandbox(&Env::from_pairs([("container", "flatpak")])),
            Sandbox::Flatpak
        );
        assert_eq!(
            detect_sandbox(&Env::from_pairs([("container", "podman")])),
            Sandbox::None
        );
        assert_eq!(
            detect_sandbox(&Env::from_pairs([("SNAP_NAME", "kielbox")])),
            Sandbox::Snap
        );
    }

    #[test]
    fn capability_queries() {
        let mut c = Capabilities::default();
        assert_eq!(c.wayland_screencopy(), None);
        assert_eq!(c.portal("GlobalShortcuts"), None);
        c.wayland_globals = Some(vec![
            "wl_shm".into(),
            "ext_image_copy_capture_manager_v1".into(),
        ]);
        c.portals = Some(vec!["org.freedesktop.portal.Screenshot".into()]);
        assert_eq!(c.wayland_screencopy(), Some(true));
        assert_eq!(c.portal("Screenshot"), Some(true));
        assert_eq!(c.portal("GlobalShortcuts"), Some(false));
    }
}
