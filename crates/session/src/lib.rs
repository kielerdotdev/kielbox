//! Desktop-session detection, done once, and the per-feature backend plan derived from it.
//!
//! 1. [`SessionProfile::detect`] reads the environment into a [`SessionProfile`]: OS,
//!    X11/Wayland, desktop or compositor, Flatpak/Snap sandbox and the raw variables.
//!    Capabilities that need a live session (Wayland globals, portal interfaces) are
//!    [`Capabilities`] and stay unset unless a caller probes them (`platform::probe_capabilities`).
//! 2. [`plan`] turns a profile into an ordered backend list per [`Feature`]. It is pure, so
//!    recorded profiles (`tests/profiles/*.json`) replay to the same plan in tests.
//! 3. [`ProfileExport`] is the shareable JSON form (`--diagnose --export-profile`), with
//!    user-specific values redacted. The fixtures use the same format.
//!
//! Overrides: `KIELBOX_BACKEND_CAPTURE` and `KIELBOX_BACKEND_HOTKEYS` take a backend name
//! or a comma-separated ordered list. `SSX_BACKEND` still works as a deprecated alias of
//! `KIELBOX_BACKEND_CAPTURE`.
//!
//! This crate has no backend, UI or runtime dependencies, so `platform` (capture path),
//! `hotkeys`, the CLI and the desktop app can all share it.

#![forbid(unsafe_code)]

mod env;
mod plan;
mod profile;

use serde::{Deserialize, Serialize};

pub use env::{Env, REDACTED};
pub use plan::{
    Backend, CaptureBackendKind, Feature, FeaturePlan, HotkeyStrategy, LEGACY_CAPTURE_VAR, Plan,
    plan, plan_capture, plan_hotkeys,
};
pub use profile::{
    Capabilities, Desktop, Os, Sandbox, SessionProfile, SessionType, detect_desktop,
    detect_sandbox, detect_session,
};

/// Version of the [`ProfileExport`] format.
pub const PROFILE_SCHEMA: u32 = 1;

/// A redacted profile with the plan it produces: the `--export-profile` output and the
/// format of the recorded fixtures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileExport {
    /// [`PROFILE_SCHEMA`].
    pub schema: u32,
    /// Free-form note (fixtures say which machine they came from). Never filled in by export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// The redacted profile.
    pub profile: SessionProfile,
    /// The plan for `profile`.
    pub plan: Plan,
}

impl ProfileExport {
    /// Redacts `profile` and plans it.
    pub fn new(profile: &SessionProfile) -> Self {
        let profile = profile.redacted();
        let plan = plan(&profile);
        Self {
            schema: PROFILE_SCHEMA,
            comment: None,
            profile,
            plan,
        }
    }

    /// Pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a profile always serializes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_round_trips_and_redacts() {
        let env = Env::from_pairs([
            ("XDG_CURRENT_DESKTOP", "sway"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("SWAYSOCK", "/run/user/1000/sway-ipc.1000.7.sock"),
        ]);
        let export = ProfileExport::new(&SessionProfile::from_env(Os::Linux, env));
        let json = export.to_json();
        assert!(!json.contains("/run/user"), "{json}");
        let back: ProfileExport = serde_json::from_str(&json).unwrap();
        assert_eq!(back, export);
        assert_eq!(plan(&back.profile), export.plan);
        assert_eq!(export.plan.hotkeys.backends, [HotkeyStrategy::SwayConfig]);
    }
}
