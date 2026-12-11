//! Choosing a capture backend for the current session.

use screenshot::{CaptureBackend, CaptureError};
use session::SessionProfile;

/// The capture backends, defined in `session` so the planner can name them.
pub use session::CaptureBackendKind as BackendKind;

/// One backend that was tried during detection.
#[derive(Debug)]
pub struct Attempt {
    pub kind: BackendKind,
    /// `Ok` if it initialised, otherwise why not.
    pub result: Result<(), String>,
}

/// The outcome of [`detect_backend`].
#[derive(Debug)]
pub struct Detected {
    pub kind: BackendKind,
    pub backend: Box<dyn CaptureBackend>,
    /// Every candidate tried, in order, including the one that won.
    pub attempts: Vec<Attempt>,
}

/// Candidate order for a session (see [`session::plan_capture`]), with planning errors as
/// [`CaptureError::NoBackend`] and planner notes logged as warnings.
pub(crate) fn candidates(
    profile: &SessionProfile,
    preferred: Option<BackendKind>,
) -> Result<Vec<BackendKind>, CaptureError> {
    let plan = session::plan_capture(profile, preferred);
    for note in &plan.notes {
        tracing::warn!("{note}");
    }
    plan.result().map(<[_]>::to_vec).map_err(|e| CaptureError::NoBackend(e.to_owned()))
}

/// Picks and initialises the capture backend for this session.
///
/// `KIELBOX_BACKEND_CAPTURE=windows|wayland|portal|x11` (or a comma-separated order) forces
/// the candidates; `SSX_BACKEND` is a deprecated alias. Otherwise: Windows uses the Windows
/// backend; a Wayland session tries direct wlroots protocols and then the desktop portal
/// (GNOME/KDE); an X11 session uses X11. `preferred` overrides the environment variables.
pub fn detect_backend(preferred: Option<BackendKind>) -> Result<Detected, CaptureError> {
    detect_backend_for(&SessionProfile::detect(), preferred)
}

/// [`detect_backend`] for an already detected profile.
pub fn detect_backend_for(
    profile: &SessionProfile,
    preferred: Option<BackendKind>,
) -> Result<Detected, CaptureError> {
    let order = candidates(profile, preferred)?;
    let mut attempts = Vec::new();
    for kind in order {
        match init(kind) {
            Ok(backend) => {
                attempts.push(Attempt { kind, result: Ok(()) });
                tracing::info!(backend = backend.name(), "capture backend selected");
                return Ok(Detected { kind, backend, attempts });
            }
            Err(e) => {
                tracing::debug!(%kind, error = %e, "capture backend unavailable");
                attempts.push(Attempt { kind, result: Err(e.to_string()) });
            }
        }
    }
    let why = attempts
        .iter()
        .map(|a| format!("{}: {}", a.kind, a.result.as_ref().err().map_or("ok", String::as_str)))
        .collect::<Vec<_>>()
        .join("; ");
    Err(CaptureError::NoBackend(why))
}

/// Fills in the capabilities only a live session can tell: on Linux with `WAYLAND_DISPLAY`
/// set, the interfaces the compositor advertises. Connects and disconnects; changes nothing.
/// Failures leave the field unset (not probed). Portal interfaces are not probed yet.
pub fn probe_capabilities(profile: &mut SessionProfile) {
    #[cfg(target_os = "linux")]
    if profile.env.wayland_display.is_some() {
        match screenshot_wayland::advertised_globals(
            &screenshot_wayland::Target::Env,
            std::time::Duration::from_secs(2),
        ) {
            Ok(globals) => profile.capabilities.wayland_globals = Some(globals),
            Err(e) => tracing::debug!(error = %e, "could not list Wayland globals"),
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = profile;
}

fn init(kind: BackendKind) -> Result<Box<dyn CaptureBackend>, CaptureError> {
    match kind {
        #[cfg(windows)]
        BackendKind::Windows => Ok(Box::new(screenshot_windows::WindowsCapture::new()?)),
        #[cfg(target_os = "linux")]
        BackendKind::Wayland => Ok(Box::new(screenshot_wayland::WaylandCapture::detect()?)),
        #[cfg(target_os = "linux")]
        BackendKind::Portal => Ok(Box::new(screenshot_portal::PortalCapture::detect()?)),
        #[cfg(target_os = "linux")]
        BackendKind::X11 => Ok(Box::new(screenshot_x11::X11Capture::with_config(
            screenshot_x11::X11Config::default(),
        )?)),
        #[allow(unreachable_patterns)] // every arm above is cfg-gated
        other => Err(CaptureError::NoBackend(format!(
            "the {other} backend is not available on this operating system"
        ))),
    }
}

#[cfg(test)]
mod tests {
    // The planning rules (and their former tables) live in `session::plan`; these check that
    // platform maps them onto `CaptureError` unchanged.
    use super::*;
    use session::{Env, Os};

    fn linux(pairs: &[(&str, &str)]) -> SessionProfile {
        SessionProfile::from_env(Os::Linux, Env::from_pairs(pairs.iter().copied()))
    }

    #[test]
    fn wayland_session_prefers_wlroots_then_portal_and_never_x11() {
        let p = linux(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]);
        assert_eq!(candidates(&p, None).unwrap(), [BackendKind::Wayland, BackendKind::Portal]);
        let p = linux(&[("XDG_SESSION_TYPE", "Wayland")]);
        assert_eq!(candidates(&p, None).unwrap(), [BackendKind::Wayland, BackendKind::Portal]);
    }

    #[test]
    fn x11_session_uses_x11() {
        assert_eq!(candidates(&linux(&[("DISPLAY", ":0")]), None).unwrap(), [BackendKind::X11]);
    }

    #[test]
    fn no_session_is_a_helpful_error() {
        let err = candidates(&linux(&[]), None).unwrap_err();
        assert!(matches!(err, CaptureError::NoBackend(_)));
        let err = err.to_string();
        assert!(err.contains("WAYLAND_DISPLAY") && err.contains("DISPLAY"), "{err}");
    }

    #[test]
    fn override_wins_and_is_validated() {
        let p = linux(&[("WAYLAND_DISPLAY", "w"), ("SSX_BACKEND", "X11")]);
        assert_eq!(candidates(&p, None).unwrap(), [BackendKind::X11]);
        let p = linux(&[("SSX_BACKEND", "nope")]);
        assert!(candidates(&p, None).unwrap_err().to_string().contains("SSX_BACKEND"));
        let p = linux(&[("KIELBOX_BACKEND_CAPTURE", "portal"), ("SSX_BACKEND", "x11")]);
        assert_eq!(candidates(&p, None).unwrap(), [BackendKind::Portal]);
        // `preferred` beats both variables.
        assert_eq!(candidates(&p, Some(BackendKind::Wayland)).unwrap(), [BackendKind::Wayland]);
    }

    #[test]
    fn names_round_trip() {
        for k in [BackendKind::Windows, BackendKind::Wayland, BackendKind::Portal, BackendKind::X11]
        {
            assert_eq!(BackendKind::from_name(k.name()), Some(k));
        }
        assert_eq!(BackendKind::from_name("  KDE "), Some(BackendKind::Portal));
    }

    #[test]
    fn windows_always_uses_the_windows_backend() {
        let p = SessionProfile::from_env(Os::Windows, Env::default());
        assert_eq!(candidates(&p, None).unwrap(), [BackendKind::Windows]);
    }
}
