//! Working out which hotkey mechanism suits the running desktop.
//!
//! Detection is shared with capture: the `session` crate turns an environment snapshot into a
//! [`SessionProfile`] and plans an *ordered list* of [`Strategy`] candidates, best first
//! (see `session::plan_hotkeys` for the per-desktop reasoning). This module keeps the
//! hotkey-facing names. Detection cannot know things only a running system can tell (does
//! this GNOME's portal implement GlobalShortcuts? is `gsettings` installed?), so the
//! in-process candidates are probed at runtime by [`crate::open_best_manager`], and the
//! generator candidates are offered to the user as explicit actions.
//!
//! `KIELBOX_BACKEND_HOTKEYS=<strategy>[,<strategy>...]` overrides the order (names:
//! `global-hotkey`, `portal`, `sway-config`, `hyprland-config`, `gnome-gsettings`,
//! `kde-shortcuts`, `cli-only`).

pub use session::{
    Desktop, Env as Environment, HotkeyStrategy as Strategy, Os as Platform, SessionProfile,
    SessionType, detect_desktop, detect_session,
};

/// The result of [`detect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// The desktop found.
    pub desktop: Desktop,
    /// The session type found.
    pub session: SessionType,
    /// Strategies in order of preference.
    pub candidates: Vec<Strategy>,
    /// Planner warnings (ignored override, sandbox caveats).
    pub notes: Vec<String>,
}

impl Detection {
    /// The best strategy.
    pub fn primary(&self) -> Strategy {
        self.candidates.first().copied().unwrap_or(Strategy::CliOnly)
    }
}

/// Chooses hotkey strategies for `env` on `platform`.
pub fn detect(env: &Environment, platform: Platform) -> Detection {
    detect_profile(&SessionProfile::from_env(platform, env.clone()))
}

/// Chooses hotkey strategies for an already detected profile.
pub fn detect_profile(profile: &SessionProfile) -> Detection {
    let plan = session::plan_hotkeys(profile);
    Detection {
        desktop: profile.desktop,
        session: profile.session_type,
        candidates: plan.backends,
        notes: plan.notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Strategy::*;

    fn case(pairs: &[(&str, &str)]) -> Detection {
        detect(&Environment::from_pairs(pairs.iter().copied()), Platform::Linux)
    }

    #[test]
    fn detection_matrix() {
        #[rustfmt::skip]
        type Case<'a> = (&'a [(&'a str, &'a str)], Desktop, SessionType, &'a [Strategy]);
        let matrix: &[Case<'_>] = &[
            // X11 everywhere: the crate can grab keys.
            (
                &[("XDG_CURRENT_DESKTOP", "XFCE"), ("XDG_SESSION_TYPE", "x11"), ("DISPLAY", ":0")],
                Desktop::Xfce,
                SessionType::X11,
                &[GlobalHotkey],
            ),
            (
                &[
                    ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
                    ("XDG_SESSION_TYPE", "x11"),
                    ("DISPLAY", ":0"),
                ],
                Desktop::Gnome,
                SessionType::X11,
                &[GlobalHotkey, GnomeGsettings],
            ),
            (
                &[("XDG_CURRENT_DESKTOP", "KDE"), ("XDG_SESSION_TYPE", "x11"), ("DISPLAY", ":0")],
                Desktop::Kde,
                SessionType::X11,
                &[GlobalHotkey, KdeShortcuts],
            ),
            // Wayland desktops.
            (
                &[
                    ("XDG_CURRENT_DESKTOP", "GNOME"),
                    ("XDG_SESSION_TYPE", "wayland"),
                    ("WAYLAND_DISPLAY", "wayland-0"),
                    ("DISPLAY", ":0"),
                ],
                Desktop::Gnome,
                SessionType::Wayland,
                &[Portal, GnomeGsettings],
            ),
            (
                &[("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"), ("XDG_SESSION_TYPE", "wayland")],
                Desktop::Gnome,
                SessionType::Wayland,
                &[Portal, GnomeGsettings],
            ),
            (
                &[("XDG_CURRENT_DESKTOP", "KDE"), ("XDG_SESSION_TYPE", "wayland")],
                Desktop::Kde,
                SessionType::Wayland,
                &[Portal, KdeShortcuts],
            ),
            (
                &[
                    ("XDG_CURRENT_DESKTOP", "sway"),
                    ("XDG_SESSION_TYPE", "wayland"),
                    ("SWAYSOCK", "/run/user/1000/sway-ipc.sock"),
                ],
                Desktop::Sway,
                SessionType::Wayland,
                &[SwayConfig],
            ),
            (
                &[("XDG_SESSION_TYPE", "wayland"), ("SWAYSOCK", "/run/x")],
                Desktop::Sway,
                SessionType::Wayland,
                &[SwayConfig],
            ),
            (
                &[
                    ("XDG_CURRENT_DESKTOP", "Hyprland"),
                    ("XDG_SESSION_TYPE", "wayland"),
                    ("HYPRLAND_INSTANCE_SIGNATURE", "abc_123"),
                ],
                Desktop::Hyprland,
                SessionType::Wayland,
                &[HyprlandConfig],
            ),
            (
                &[("XDG_SESSION_TYPE", "wayland"), ("HYPRLAND_INSTANCE_SIGNATURE", "abc")],
                Desktop::Hyprland,
                SessionType::Wayland,
                &[HyprlandConfig],
            ),
            (
                &[("XDG_CURRENT_DESKTOP", "niri"), ("XDG_SESSION_TYPE", "wayland")],
                Desktop::Niri,
                SessionType::Wayland,
                &[Portal, CliOnly],
            ),
            (
                &[("XDG_CURRENT_DESKTOP", "COSMIC"), ("XDG_SESSION_TYPE", "wayland")],
                Desktop::Cosmic,
                SessionType::Wayland,
                &[Portal, CliOnly],
            ),
            (
                &[("XDG_CURRENT_DESKTOP", "X-Cinnamon"), ("XDG_SESSION_TYPE", "wayland")],
                Desktop::Other,
                SessionType::Wayland,
                &[Portal, CliOnly],
            ),
            // Missing session type: fall back to display variables.
            (
                &[
                    ("XDG_CURRENT_DESKTOP", "GNOME"),
                    ("WAYLAND_DISPLAY", "wayland-0"),
                    ("DISPLAY", ":0"),
                ],
                Desktop::Gnome,
                SessionType::Wayland,
                &[Portal, GnomeGsettings],
            ),
            (&[("DISPLAY", ":1")], Desktop::Unknown, SessionType::X11, &[GlobalHotkey]),
            // Compositor variables without session info (e.g. launched from a service).
            (&[("SWAYSOCK", "/s")], Desktop::Sway, SessionType::Unknown, &[SwayConfig]),
            (
                &[("HYPRLAND_INSTANCE_SIGNATURE", "x")],
                Desktop::Hyprland,
                SessionType::Unknown,
                &[HyprlandConfig],
            ),
            // Nothing at all (ssh, tty, container).
            (&[], Desktop::Unknown, SessionType::Unknown, &[CliOnly]),
            (&[("XDG_SESSION_TYPE", "tty")], Desktop::Unknown, SessionType::Unknown, &[CliOnly]),
            // Empty values count as unset.
            (
                &[("XDG_CURRENT_DESKTOP", ""), ("DISPLAY", ""), ("SWAYSOCK", "")],
                Desktop::Unknown,
                SessionType::Unknown,
                &[CliOnly],
            ),
            // Session type wins over leftover compositor variables.
            (
                &[("XDG_SESSION_TYPE", "x11"), ("DISPLAY", ":0"), ("SWAYSOCK", "/stale")],
                Desktop::Sway,
                SessionType::X11,
                &[GlobalHotkey],
            ),
            // Case-insensitive.
            (
                &[("XDG_CURRENT_DESKTOP", "kde"), ("XDG_SESSION_TYPE", "WAYLAND")],
                Desktop::Kde,
                SessionType::Wayland,
                &[Portal, KdeShortcuts],
            ),
        ];
        for (pairs, desktop, session, want) in matrix {
            let d = case(pairs);
            assert_eq!((d.desktop, d.session), (*desktop, *session), "{pairs:?}");
            assert_eq!(d.candidates, *want, "{pairs:?}");
            assert_eq!(d.primary(), want[0]);
        }
    }

    #[test]
    fn windows_and_macos_always_use_the_crate() {
        for p in [Platform::Windows, Platform::MacOs] {
            let d = detect(&Environment::default(), p);
            assert_eq!(d.candidates, vec![GlobalHotkey]);
        }
    }

    #[test]
    fn in_process_flag() {
        assert!(GlobalHotkey.is_in_process() && Portal.is_in_process());
        for s in [SwayConfig, HyprlandConfig, GnomeGsettings, KdeShortcuts, CliOnly] {
            assert!(!s.is_in_process());
        }
    }
}
