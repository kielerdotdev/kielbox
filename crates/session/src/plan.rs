//! Turning a [`SessionProfile`] into an ordered backend list per feature.
//!
//! [`plan`] is a pure function: the same profile always gives the same plan, which is what
//! the recorded fixtures in `tests/profiles/` assert. Callers then try the backends in order
//! (capture initialises each one; hotkeys walks the in-process strategies and offers the
//! rest as generators).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::profile::{Desktop, Os, Sandbox, SessionProfile, SessionType};

/// The deprecated capture override, kept as an alias of `KIELBOX_BACKEND_CAPTURE`.
pub const LEGACY_CAPTURE_VAR: &str = "SSX_BACKEND";

/// A feature whose backend is chosen per session.
///
/// To add one: add a variant, a backend enum implementing [`Backend`], a field in [`Plan`]
/// and its planner, then record the expected order in the `tests/profiles/` fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    /// Screenshots and frame capture (`platform`).
    Capture,
    /// Global hotkeys (`hotkeys`).
    Hotkeys,
}

impl Feature {
    /// Every feature.
    pub const ALL: [Feature; 2] = [Feature::Capture, Feature::Hotkeys];

    /// The `KIELBOX_BACKEND_<FEATURE>` override variable.
    pub const fn env_var(self) -> &'static str {
        match self {
            Feature::Capture => "KIELBOX_BACKEND_CAPTURE",
            Feature::Hotkeys => "KIELBOX_BACKEND_HOTKEYS",
        }
    }
}

/// A backend identifier with stable names, as accepted by the override variables.
pub trait Backend: Copy + Eq + Sized + 'static {
    /// Every backend, in documentation order.
    const ALL: &'static [Self];
    /// Stable lowercase name.
    fn name(self) -> &'static str;
    /// Parses a name or alias (case-insensitive, surrounding space ignored).
    fn from_name(s: &str) -> Option<Self>;
}

/// The capture backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBackendKind {
    /// Windows Graphics Capture / DXGI / GDI.
    Windows,
    /// Direct Wayland screencopy protocols (sway, Hyprland, other wlroots compositors).
    Wayland,
    /// `xdg-desktop-portal` and `KWin` `ScreenShot2` (GNOME, KDE Plasma).
    Portal,
    /// X11 (`GetImage` + MIT-SHM).
    X11,
}

impl CaptureBackendKind {
    /// Stable lowercase name, as accepted by `KIELBOX_BACKEND_CAPTURE`.
    pub const fn name(self) -> &'static str {
        match self {
            CaptureBackendKind::Windows => "windows",
            CaptureBackendKind::Wayland => "wayland",
            CaptureBackendKind::Portal => "portal",
            CaptureBackendKind::X11 => "x11",
        }
    }

    /// Parses a `KIELBOX_BACKEND_CAPTURE` / `SSX_BACKEND` value.
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" => Some(CaptureBackendKind::Windows),
            "wayland" | "wlr" => Some(CaptureBackendKind::Wayland),
            "portal" | "gnome" | "kde" => Some(CaptureBackendKind::Portal),
            "x11" | "xorg" => Some(CaptureBackendKind::X11),
            _ => None,
        }
    }
}

impl Backend for CaptureBackendKind {
    const ALL: &'static [Self] = &[
        CaptureBackendKind::Windows,
        CaptureBackendKind::Wayland,
        CaptureBackendKind::Portal,
        CaptureBackendKind::X11,
    ];
    fn name(self) -> &'static str {
        CaptureBackendKind::name(self)
    }
    fn from_name(s: &str) -> Option<Self> {
        CaptureBackendKind::from_name(s)
    }
}

impl fmt::Display for CaptureBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One way of getting global hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HotkeyStrategy {
    /// Grab keys in-process with the `global-hotkey` crate.
    GlobalHotkey,
    /// The XDG `GlobalShortcuts` portal (in-process; needs a portal that implements it).
    Portal,
    /// Generate a sway `bindsym` include file.
    SwayConfig,
    /// Generate a Hyprland `bind = ` source file.
    HyprlandConfig,
    /// Register GNOME custom keybindings through `gsettings`.
    GnomeGsettings,
    /// Register KDE command shortcuts (`.desktop` + `kglobalshortcutsrc`).
    KdeShortcuts,
    /// Nothing can be automated; tell the user to bind CLI commands themselves.
    CliOnly,
}

impl HotkeyStrategy {
    /// `true` for strategies that grab keys inside the process, `false` for the ones that
    /// produce desktop configuration.
    pub const fn is_in_process(self) -> bool {
        matches!(self, HotkeyStrategy::GlobalHotkey | HotkeyStrategy::Portal)
    }

    /// Stable name, as accepted by `KIELBOX_BACKEND_HOTKEYS`.
    pub const fn name(self) -> &'static str {
        match self {
            HotkeyStrategy::GlobalHotkey => "global-hotkey",
            HotkeyStrategy::Portal => "portal",
            HotkeyStrategy::SwayConfig => "sway-config",
            HotkeyStrategy::HyprlandConfig => "hyprland-config",
            HotkeyStrategy::GnomeGsettings => "gnome-gsettings",
            HotkeyStrategy::KdeShortcuts => "kde-shortcuts",
            HotkeyStrategy::CliOnly => "cli-only",
        }
    }

    /// Parses a `KIELBOX_BACKEND_HOTKEYS` value.
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "global-hotkey" | "global" | "grab" => Some(HotkeyStrategy::GlobalHotkey),
            "portal" => Some(HotkeyStrategy::Portal),
            "sway-config" | "sway" => Some(HotkeyStrategy::SwayConfig),
            "hyprland-config" | "hyprland" => Some(HotkeyStrategy::HyprlandConfig),
            "gnome-gsettings" | "gnome" | "gsettings" => Some(HotkeyStrategy::GnomeGsettings),
            "kde-shortcuts" | "kde" => Some(HotkeyStrategy::KdeShortcuts),
            "cli-only" | "cli" | "none" => Some(HotkeyStrategy::CliOnly),
            _ => None,
        }
    }
}

impl Backend for HotkeyStrategy {
    const ALL: &'static [Self] = &[
        HotkeyStrategy::GlobalHotkey,
        HotkeyStrategy::Portal,
        HotkeyStrategy::SwayConfig,
        HotkeyStrategy::HyprlandConfig,
        HotkeyStrategy::GnomeGsettings,
        HotkeyStrategy::KdeShortcuts,
        HotkeyStrategy::CliOnly,
    ];
    fn name(self) -> &'static str {
        HotkeyStrategy::name(self)
    }
    fn from_name(s: &str) -> Option<Self> {
        HotkeyStrategy::from_name(s)
    }
}

impl fmt::Display for HotkeyStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The ordered backends for one feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeaturePlan<B> {
    /// Backends to try, best first. Empty when [`FeaturePlan::error`] is set.
    pub backends: Vec<B>,
    /// The override that chose `backends` (`KIELBOX_BACKEND_CAPTURE`, `SSX_BACKEND`,
    /// `caller` for an explicit flag), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overridden_by: Option<String>,
    /// Why nothing can be planned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Warnings worth logging (deprecated variables, ignored overrides, probe findings).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl<B> FeaturePlan<B> {
    fn of(backends: Vec<B>) -> Self {
        Self {
            backends,
            overridden_by: None,
            error: None,
            notes: Vec::new(),
        }
    }

    fn error(message: String) -> Self {
        Self {
            backends: Vec::new(),
            overridden_by: None,
            error: Some(message),
            notes: Vec::new(),
        }
    }

    /// The backends, or the planning error.
    pub fn result(&self) -> Result<&[B], &str> {
        match &self.error {
            Some(e) => Err(e),
            None => Ok(&self.backends),
        }
    }
}

/// The plan for every feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// Capture backends.
    pub capture: FeaturePlan<CaptureBackendKind>,
    /// Hotkey strategies.
    pub hotkeys: FeaturePlan<HotkeyStrategy>,
}

/// Plans every feature for `profile`, honouring the override variables in `profile.env`.
pub fn plan(profile: &SessionProfile) -> Plan {
    Plan {
        capture: plan_capture(profile, None),
        hotkeys: plan_hotkeys(profile),
    }
}

/// Parses a comma-separated override list; duplicates are dropped.
fn parse_override<B: Backend>(value: &str) -> Result<Vec<B>, ()> {
    let mut out = Vec::new();
    for part in value.split(',') {
        let b = B::from_name(part).ok_or(())?;
        if !out.contains(&b) {
            out.push(b);
        }
    }
    Ok(out)
}

fn names<B: Backend>() -> String {
    B::ALL
        .iter()
        .map(|b| b.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Capture backend order. `preferred` (an explicit `--backend` flag) beats every variable.
///
/// A Wayland session never falls back to X11: `XWayland` only shows X clients, so an X11
/// "screenshot" there would silently miss native windows. Unlike [`SessionProfile::session_type`],
/// any `WAYLAND_DISPLAY` counts as Wayland here, even with `XDG_SESSION_TYPE=x11`.
pub fn plan_capture(
    profile: &SessionProfile,
    preferred: Option<CaptureBackendKind>,
) -> FeaturePlan<CaptureBackendKind> {
    let env = &profile.env;
    if let Some(p) = preferred {
        return FeaturePlan {
            overridden_by: Some("caller".into()),
            ..FeaturePlan::of(vec![p])
        };
    }
    if let Some((var, value)) = env.capture_override() {
        let mut plan = match parse_override::<CaptureBackendKind>(value) {
            Ok(list) => FeaturePlan::of(list),
            Err(()) => FeaturePlan::error(format!(
                "{var}={value:?} is not one of: {}",
                names::<CaptureBackendKind>()
            )),
        };
        plan.overridden_by = Some(var.into());
        if var == LEGACY_CAPTURE_VAR {
            plan.notes.push(format!(
                "{LEGACY_CAPTURE_VAR} is deprecated; use {}",
                Feature::Capture.env_var()
            ));
        } else if env.ssx_backend.is_some() {
            plan.notes.push(format!(
                "{LEGACY_CAPTURE_VAR} is ignored because {var} is set"
            ));
        }
        return plan;
    }
    if profile.os == Os::Windows {
        return FeaturePlan::of(vec![CaptureBackendKind::Windows]);
    }
    let wayland = env.wayland_display.is_some()
        || env
            .xdg_session_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("wayland"));
    if wayland {
        // wlroots compositors first (silent, no prompt); otherwise GNOME/KDE via portal.
        let mut plan = FeaturePlan::of(vec![
            CaptureBackendKind::Wayland,
            CaptureBackendKind::Portal,
        ]);
        if profile.capabilities.wayland_screencopy() == Some(false) {
            plan.notes.push(
                "the compositor advertises no screencopy protocol; the wayland backend will \
                 fail and the portal is used"
                    .into(),
            );
        }
        if profile.capabilities.portal("Screenshot") == Some(false) {
            plan.notes
                .push("the desktop portal has no Screenshot interface".into());
        }
        return plan;
    }
    if env.display.is_some() {
        return FeaturePlan::of(vec![CaptureBackendKind::X11]);
    }
    FeaturePlan::error(
        "no graphical session found: neither WAYLAND_DISPLAY nor DISPLAY is set".into(),
    )
}

/// Hotkey strategy order.
///
/// * **Windows, macOS, X11**: `global-hotkey` grabs keys directly. Works on GNOME/KDE/etc.
///   *on X11* too.
/// * **sway**: no in-app grabbing and `xdg-desktop-portal-wlr` has no `GlobalShortcuts`, so
///   only a `bindsym` include file works.
/// * **Hyprland**: `xdg-desktop-portal-hyprland` implements `GlobalShortcuts`, but only as a
///   target for `bind = ..., global, appid:name` lines the user must write anyway, so a
///   generated `bind = ..., exec, ...` file is the more direct answer.
/// * **GNOME (Wayland)**: GNOME 48+ implements the portal; older versions do not, and then
///   the `gsettings` custom-keybindings route works on every version.
/// * **KDE Plasma (Wayland)**: Plasma implements the portal; the fallback is a KDE
///   "command shortcut" (`.desktop` file + `kglobalshortcutsrc`).
/// * **Other Wayland desktops**: the portal if it exists, otherwise the user binds CLI
///   commands in their own compositor.
///
/// An unparsable `KIELBOX_BACKEND_HOTKEYS` is ignored with a note, since hotkeys always
/// have the CLI fallback.
pub fn plan_hotkeys(profile: &SessionProfile) -> FeaturePlan<HotkeyStrategy> {
    use HotkeyStrategy::{CliOnly, Portal};
    let mut ignored = None;
    if let Some(value) = &profile.env.backend_hotkeys {
        let var = Feature::Hotkeys.env_var();
        match parse_override::<HotkeyStrategy>(value) {
            Ok(list) => {
                return FeaturePlan {
                    overridden_by: Some(var.into()),
                    ..FeaturePlan::of(list)
                };
            }
            Err(()) => {
                ignored = Some(format!(
                    "{var}={value:?} ignored: not a list of {}",
                    names::<HotkeyStrategy>()
                ));
            }
        }
    }
    let mut plan = FeaturePlan::of(detected_hotkeys(profile));
    plan.notes.extend(ignored);
    if profile.sandbox != Sandbox::None
        && plan
            .backends
            .iter()
            .any(|s| !s.is_in_process() && *s != CliOnly)
    {
        plan.notes.push(
            "generated bindings run outside the sandbox: the bound command must reach the \
             sandboxed app (flatpak run / snap run)"
                .into(),
        );
    }
    if plan.backends.contains(&Portal)
        && profile.capabilities.portal("GlobalShortcuts") == Some(false)
    {
        plan.notes
            .push("the desktop portal has no GlobalShortcuts interface".into());
    }
    plan
}

fn detected_hotkeys(profile: &SessionProfile) -> Vec<HotkeyStrategy> {
    use HotkeyStrategy::{
        CliOnly, GlobalHotkey, GnomeGsettings, HyprlandConfig, KdeShortcuts, Portal, SwayConfig,
    };
    if profile.os != Os::Linux {
        return vec![GlobalHotkey];
    }
    let (desktop, session) = (profile.desktop, profile.session_type);
    let mut candidates = match session {
        SessionType::X11 => vec![GlobalHotkey],
        SessionType::Wayland => match desktop {
            Desktop::Sway => vec![SwayConfig],
            Desktop::Hyprland => vec![HyprlandConfig],
            Desktop::Gnome => vec![Portal, GnomeGsettings],
            Desktop::Kde => vec![Portal, KdeShortcuts],
            _ => vec![Portal, CliOnly],
        },
        SessionType::Unknown => match desktop {
            // A compositor's own variables are proof enough even without session vars.
            Desktop::Sway => vec![SwayConfig],
            Desktop::Hyprland => vec![HyprlandConfig],
            _ => vec![CliOnly],
        },
    };
    // Config-based fallbacks are also useful on X11 GNOME/KDE, e.g. when the user prefers
    // the desktop's own shortcut settings page over an app grabbing keys.
    if session == SessionType::X11 {
        match desktop {
            Desktop::Gnome => candidates.push(GnomeGsettings),
            Desktop::Kde => candidates.push(KdeShortcuts),
            _ => {}
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use CaptureBackendKind as C;

    fn linux(pairs: &[(&str, &str)]) -> SessionProfile {
        SessionProfile::from_env(Os::Linux, Env::from_pairs(pairs.iter().copied()))
    }

    // Ported from `platform`'s inline tests (formerly `platform::detect::tests`).

    #[test]
    fn wayland_session_prefers_wlroots_then_portal_and_never_x11() {
        // XWayland is always present alongside.
        let p = linux(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]);
        assert_eq!(
            plan_capture(&p, None).result().unwrap(),
            [C::Wayland, C::Portal]
        );
        let p = linux(&[("XDG_SESSION_TYPE", "Wayland")]);
        assert_eq!(
            plan_capture(&p, None).result().unwrap(),
            [C::Wayland, C::Portal]
        );
        // Capture treats any WAYLAND_DISPLAY as Wayland, even under XDG_SESSION_TYPE=x11.
        let p = linux(&[
            ("XDG_SESSION_TYPE", "x11"),
            ("WAYLAND_DISPLAY", "w"),
            ("DISPLAY", ":0"),
        ]);
        assert_eq!(
            plan_capture(&p, None).result().unwrap(),
            [C::Wayland, C::Portal]
        );
    }

    #[test]
    fn x11_session_uses_x11() {
        assert_eq!(
            plan_capture(&linux(&[("DISPLAY", ":0")]), None)
                .result()
                .unwrap(),
            [C::X11]
        );
    }

    #[test]
    fn no_session_is_a_helpful_error() {
        let plan = plan_capture(&linux(&[]), None);
        let err = plan.result().unwrap_err();
        assert!(
            err.contains("WAYLAND_DISPLAY") && err.contains("DISPLAY"),
            "{err}"
        );
        // macOS has no capture backend yet and takes the same path.
        let mac = SessionProfile::from_env(Os::MacOs, Env::default());
        assert!(plan_capture(&mac, None).result().is_err());
    }

    #[test]
    fn override_wins_and_is_validated() {
        let p = linux(&[("WAYLAND_DISPLAY", "w"), ("SSX_BACKEND", "X11")]);
        let plan = plan_capture(&p, None);
        assert_eq!(plan.result().unwrap(), [C::X11]);
        assert_eq!(plan.overridden_by.as_deref(), Some("SSX_BACKEND"));
        assert!(plan.notes[0].contains("deprecated"), "{:?}", plan.notes);
        let p = linux(&[("SSX_BACKEND", "nope")]);
        assert!(
            plan_capture(&p, None)
                .result()
                .unwrap_err()
                .contains("SSX_BACKEND")
        );
        // Overrides apply on Windows too (and then fail to initialise there).
        let w = SessionProfile::from_env(Os::Windows, Env::from_pairs([("SSX_BACKEND", "x11")]));
        assert_eq!(plan_capture(&w, None).result().unwrap(), [C::X11]);
    }

    #[test]
    fn new_override_variable_and_precedence() {
        let p = linux(&[
            ("WAYLAND_DISPLAY", "w"),
            ("SSX_BACKEND", "x11"),
            ("KIELBOX_BACKEND_CAPTURE", "portal, wayland,portal"),
        ]);
        let plan = plan_capture(&p, None);
        assert_eq!(plan.result().unwrap(), [C::Portal, C::Wayland]);
        assert_eq!(
            plan.overridden_by.as_deref(),
            Some("KIELBOX_BACKEND_CAPTURE")
        );
        assert!(plan.notes[0].contains("ignored"));
        let bad = linux(&[("KIELBOX_BACKEND_CAPTURE", "gdi")]);
        assert!(
            plan_capture(&bad, None)
                .result()
                .unwrap_err()
                .contains("KIELBOX_BACKEND_CAPTURE")
        );
        // An explicit flag beats both variables.
        let plan = plan_capture(&p, Some(C::X11));
        assert_eq!(
            (plan.backends, plan.overridden_by.as_deref()),
            (vec![C::X11], Some("caller"))
        );
    }

    #[test]
    fn names_round_trip() {
        for k in CaptureBackendKind::ALL {
            assert_eq!(CaptureBackendKind::from_name(k.name()), Some(*k));
        }
        assert_eq!(CaptureBackendKind::from_name("  KDE "), Some(C::Portal));
        for s in HotkeyStrategy::ALL {
            assert_eq!(HotkeyStrategy::from_name(s.name()), Some(*s));
            // Serde names and override names agree.
            assert_eq!(serde_json::to_value(s).unwrap(), s.name());
        }
        for k in CaptureBackendKind::ALL {
            assert_eq!(serde_json::to_value(k).unwrap(), k.name());
        }
    }

    #[test]
    fn windows_always_uses_the_windows_backend() {
        let w = SessionProfile::from_env(Os::Windows, Env::default());
        assert_eq!(plan_capture(&w, None).result().unwrap(), [C::Windows]);
    }

    #[test]
    fn hotkey_override_and_invalid_override() {
        use HotkeyStrategy::{CliOnly, GlobalHotkey};
        let p = linux(&[
            ("XDG_SESSION_TYPE", "x11"),
            ("KIELBOX_BACKEND_HOTKEYS", "cli"),
        ]);
        let plan = plan_hotkeys(&p);
        assert_eq!(plan.backends, [CliOnly]);
        assert_eq!(
            plan.overridden_by.as_deref(),
            Some("KIELBOX_BACKEND_HOTKEYS")
        );
        let p = linux(&[
            ("XDG_SESSION_TYPE", "x11"),
            ("KIELBOX_BACKEND_HOTKEYS", "magic"),
        ]);
        let plan = plan_hotkeys(&p);
        assert_eq!(plan.backends, [GlobalHotkey]);
        assert!(plan.notes[0].contains("ignored"), "{:?}", plan.notes);
    }

    #[test]
    fn wlroots_desktops_plan_like_other_wayland_desktops() {
        let p = linux(&[
            ("XDG_CURRENT_DESKTOP", "river"),
            ("XDG_SESSION_TYPE", "wayland"),
        ]);
        assert_eq!(p.desktop, Desktop::Wlroots);
        assert_eq!(
            plan_hotkeys(&p).backends,
            [HotkeyStrategy::Portal, HotkeyStrategy::CliOnly]
        );
    }
}
