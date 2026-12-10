//! The environment variables session detection reads, as one snapshot.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Placeholder written over user-specific values by [`Env::redacted`].
pub const REDACTED: &str = "<redacted>";

/// The environment variables detection and planning read. Empty values count as unset.
///
/// Serialized with the variable names as keys, so a recorded profile reads like the
/// environment it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Env {
    /// `XDG_CURRENT_DESKTOP` (colon-separated, e.g. `ubuntu:GNOME`).
    #[serde(
        rename = "XDG_CURRENT_DESKTOP",
        skip_serializing_if = "Option::is_none"
    )]
    pub xdg_current_desktop: Option<String>,
    /// `XDG_SESSION_TYPE` (`x11`, `wayland`, `tty`).
    #[serde(rename = "XDG_SESSION_TYPE", skip_serializing_if = "Option::is_none")]
    pub xdg_session_type: Option<String>,
    /// `WAYLAND_DISPLAY`.
    #[serde(rename = "WAYLAND_DISPLAY", skip_serializing_if = "Option::is_none")]
    pub wayland_display: Option<String>,
    /// `DISPLAY`.
    #[serde(rename = "DISPLAY", skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// `SWAYSOCK`.
    #[serde(rename = "SWAYSOCK", skip_serializing_if = "Option::is_none")]
    pub swaysock: Option<String>,
    /// `HYPRLAND_INSTANCE_SIGNATURE`.
    #[serde(
        rename = "HYPRLAND_INSTANCE_SIGNATURE",
        skip_serializing_if = "Option::is_none"
    )]
    pub hyprland_instance_signature: Option<String>,
    /// `FLATPAK_ID` (set inside a Flatpak sandbox).
    #[serde(rename = "FLATPAK_ID", skip_serializing_if = "Option::is_none")]
    pub flatpak_id: Option<String>,
    /// `container` (`flatpak` inside a Flatpak sandbox, also set by other container tools).
    #[serde(rename = "container", skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// `SNAP_NAME` (set inside a Snap).
    #[serde(rename = "SNAP_NAME", skip_serializing_if = "Option::is_none")]
    pub snap_name: Option<String>,
    /// `KIELBOX_BACKEND_CAPTURE`: capture backend override.
    #[serde(
        rename = "KIELBOX_BACKEND_CAPTURE",
        skip_serializing_if = "Option::is_none"
    )]
    pub backend_capture: Option<String>,
    /// `KIELBOX_BACKEND_HOTKEYS`: hotkey strategy override.
    #[serde(
        rename = "KIELBOX_BACKEND_HOTKEYS",
        skip_serializing_if = "Option::is_none"
    )]
    pub backend_hotkeys: Option<String>,
    /// `SSX_BACKEND`: deprecated alias of `KIELBOX_BACKEND_CAPTURE`.
    #[serde(rename = "SSX_BACKEND", skip_serializing_if = "Option::is_none")]
    pub ssx_backend: Option<String>,
}

impl Env {
    /// Reads the real process environment.
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Builds an environment from `(name, value)` pairs (test fixtures).
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let map: HashMap<&str, &str> = pairs.into_iter().collect();
        Self::from_lookup(|k| map.get(k).map(|v| (*v).to_owned()))
    }

    /// Builds an environment from a lookup function.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |k: &str| get(k).filter(|v| !v.is_empty());
        Self {
            xdg_current_desktop: non_empty("XDG_CURRENT_DESKTOP"),
            xdg_session_type: non_empty("XDG_SESSION_TYPE"),
            wayland_display: non_empty("WAYLAND_DISPLAY"),
            display: non_empty("DISPLAY"),
            swaysock: non_empty("SWAYSOCK"),
            hyprland_instance_signature: non_empty("HYPRLAND_INSTANCE_SIGNATURE"),
            flatpak_id: non_empty("FLATPAK_ID"),
            container: non_empty("container"),
            snap_name: non_empty("SNAP_NAME"),
            backend_capture: non_empty(crate::Feature::Capture.env_var()),
            backend_hotkeys: non_empty(crate::Feature::Hotkeys.env_var()),
            ssx_backend: non_empty(crate::plan::LEGACY_CAPTURE_VAR),
        }
    }

    /// The capture override in effect and the variable it came from:
    /// `KIELBOX_BACKEND_CAPTURE` wins over the deprecated `SSX_BACKEND`.
    pub fn capture_override(&self) -> Option<(&'static str, &str)> {
        if let Some(v) = &self.backend_capture {
            Some((crate::Feature::Capture.env_var(), v))
        } else {
            self.ssx_backend
                .as_deref()
                .map(|v| (crate::plan::LEGACY_CAPTURE_VAR, v))
        }
    }

    /// A copy safe to share: socket paths, display names and instance signatures become
    /// [`REDACTED`] (planning only checks whether they are set). Desktop names, the
    /// session type, the Flatpak/Snap app name and well-formed overrides are kept.
    pub fn redacted(&self) -> Self {
        const OVERRIDE: &str = " ,-_";
        let hide = |v: &Option<String>| v.as_ref().map(|_| REDACTED.to_owned());
        // Names are kept only while they look like names; anything else typed there is
        // not ours to publish.
        let name = |v: &Option<String>, extra: &str| {
            v.as_ref().map(|s| {
                if s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
                {
                    s.clone()
                } else {
                    REDACTED.to_owned()
                }
            })
        };
        Self {
            xdg_current_desktop: name(&self.xdg_current_desktop, ":-_"),
            xdg_session_type: name(&self.xdg_session_type, "-_"),
            wayland_display: hide(&self.wayland_display),
            display: hide(&self.display),
            swaysock: hide(&self.swaysock),
            hyprland_instance_signature: hide(&self.hyprland_instance_signature),
            flatpak_id: name(&self.flatpak_id, "._-"),
            container: name(&self.container, "._-"),
            snap_name: name(&self.snap_name, "._-"),
            backend_capture: name(&self.backend_capture, OVERRIDE),
            backend_hotkeys: name(&self.backend_hotkeys, OVERRIDE),
            ssx_backend: name(&self.ssx_backend, OVERRIDE),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_values_count_as_unset() {
        let e = Env::from_pairs([
            ("DISPLAY", ""),
            ("SWAYSOCK", ""),
            ("XDG_SESSION_TYPE", "x11"),
        ]);
        assert_eq!(e.display, None);
        assert_eq!(e.swaysock, None);
        assert_eq!(e.xdg_session_type.as_deref(), Some("x11"));
    }

    #[test]
    fn kielbox_capture_override_wins_over_legacy() {
        let e = Env::from_pairs([
            ("SSX_BACKEND", "x11"),
            ("KIELBOX_BACKEND_CAPTURE", "portal"),
        ]);
        assert_eq!(
            e.capture_override(),
            Some(("KIELBOX_BACKEND_CAPTURE", "portal"))
        );
        let e = Env::from_pairs([("SSX_BACKEND", "x11")]);
        assert_eq!(e.capture_override(), Some(("SSX_BACKEND", "x11")));
        assert_eq!(Env::default().capture_override(), None);
    }

    #[test]
    fn redaction_hides_user_values_and_keeps_names() {
        let e = Env::from_pairs([
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("WAYLAND_DISPLAY", "/home/alice/wayland-0"),
            ("DISPLAY", "alice-laptop:0"),
            ("SWAYSOCK", "/run/user/1000/sway-ipc.1000.42.sock"),
            ("HYPRLAND_INSTANCE_SIGNATURE", "abc_123"),
            ("FLATPAK_ID", "dev.kieler.Kielbox"),
            ("KIELBOX_BACKEND_CAPTURE", "/home/alice/x"),
            ("SSX_BACKEND", "portal"),
        ])
        .redacted();
        assert_eq!(e.xdg_current_desktop.as_deref(), Some("ubuntu:GNOME"));
        assert_eq!(e.xdg_session_type.as_deref(), Some("wayland"));
        for v in [
            &e.wayland_display,
            &e.display,
            &e.swaysock,
            &e.hyprland_instance_signature,
        ] {
            assert_eq!(v.as_deref(), Some(REDACTED));
        }
        assert_eq!(e.flatpak_id.as_deref(), Some("dev.kieler.Kielbox"));
        assert_eq!(e.backend_capture.as_deref(), Some(REDACTED));
        assert_eq!(e.ssx_backend.as_deref(), Some("portal"));
        let json = serde_json::to_string(&e).unwrap();
        assert!(!json.contains("alice") && !json.contains("1000"), "{json}");
    }
}
