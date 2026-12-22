//! Scrolling capture: pick a region or window on the frozen screen, then scroll it and
//! stitch the frames into one tall screenshot (`screenshot::scrolling`). The capture runs
//! on a file job; progress is shared through atomics and Esc (anywhere) or the Capture
//! page button cancels it. Kielbox hides while it runs so it never covers the region or
//! catches the synthetic scroll input.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::Duration;

use toolkit::services::scrolling::{
    self as scrolling, RegionScroller, ScrollMethod, ScrollSettings, StitchOptions,
};

use crate::preferences::ScrollingPreferences;
use crate::rune_theme::{self as theme, Btn, icons};
use crate::rune_ui::{JobResult, NoticeKind, State as AppState};

/// Time for Kielbox (and later the picker overlay) to leave the screen before capturing.
const HIDE_DELAY: Duration = Duration::from_millis(200);
/// Regions shorter than this leave too few rows to match frames reliably.
const MIN_HEIGHT: u32 = 64;

const SELECTING: u8 = 0;
const CAPTURING: u8 = 1;

/// The running scrolling capture, if any.
#[derive(Default)]
pub(crate) struct Scrolling {
    run: Option<Arc<Shared>>,
}

impl Scrolling {
    pub(crate) fn busy(&self) -> bool {
        self.run.is_some()
    }
}

#[derive(Default)]
struct Shared {
    cancel: AtomicBool,
    phase: AtomicU8,
    frames: AtomicU32,
    height: AtomicU32,
}

/// What the job produced.
pub(crate) enum Outcome {
    Saved {
        path: std::path::PathBuf,
        consent: Option<crate::rune_uploads::CaptureConsent>,
        partial: bool,
        truncated: bool,
        height: u32,
        open: bool,
    },
    Cancelled,
}

fn settings(p: &ScrollingPreferences) -> (ScrollSettings, StitchOptions) {
    let method = ScrollMethod::from_key(&p.method).unwrap_or_default();
    let scroll = ScrollSettings {
        method,
        settle: Duration::from_millis(u64::from(p.settle_ms.clamp(0, 5_000))),
        ..ScrollSettings::default()
    };
    let stitch = StitchOptions {
        max_frames: p.max_frames.clamp(2, 200),
        scroll_to_top: p.scroll_to_top,
        ..StitchOptions::default()
    };
    (scroll, stitch)
}

/// Starts a scrolling capture: hide Kielbox, pick on the frozen screen, scroll and stitch.
pub(crate) fn start(s: &mut AppState) {
    if !s.require(crate::features::Feature::Screenshots) {
        return;
    }
    if s.scrolling.busy() {
        return;
    }
    if s.screenshot_pending
        || s.capture.picking
        || crate::rune_shot::shutdown_blocked()
    {
        s.notice = "Finish or cancel the current capture first.".into();
        return;
    }
    let (scroll, stitch) = settings(&s.preferences.scrolling);
    let open = s.preferences.scrolling.open_editor;
    let folder = s.preferences.folder.clone();
    let consent = crate::rune_uploads::capture_consent(s);
    let shared = Arc::new(Shared::default());
    let job = shared.clone();
    let wake = s.wake.clone();
    if let Some(handle) = &s.handle {
        handle.hide();
    }
    let started = s.try_feature_job(crate::features::Feature::Screenshots, move || {
        let result = run(&job, &wake, scroll, stitch).and_then(|capture| {
            let Some(capture) = capture else { return Ok(Outcome::Cancelled) };
            let path = crate::rune_tools::save_screenshot(&folder, &capture.frame)?;
            Ok(Outcome::Saved {
                path,
                consent,
                partial: capture.partial,
                truncated: capture.truncated,
                height: capture.frame.height(),
                open,
            })
        });
        Ok(JobResult::ScrollingFinished(result))
    });
    if started {
        s.scrolling.run = Some(shared);
    } else if let Some(handle) = &s.handle {
        handle.open();
    }
}

/// Asks the running capture to stop; it reports `Cancelled`.
pub(crate) fn cancel(s: &mut AppState) {
    if let Some(run) = &s.scrolling.run {
        run.cancel.store(true, Ordering::Relaxed);
    }
}

/// Handles the job result on the UI thread.
pub(crate) fn finished(s: &mut AppState, outcome: Result<Outcome, String>) {
    s.scrolling.run = None;
    if let Some(handle) = &s.handle {
        handle.open();
    }
    match outcome {
        Ok(Outcome::Saved { path, consent, partial, truncated, height, open }) => {
            s.finalized_capture(path.clone(), consent);
            let mut message = format!("{} ({height} px tall).", crate::recordings::saved_message(&path));
            if partial {
                message.push_str(" Some frames did not line up; check the seams.");
            }
            if truncated {
                message.push_str(" The height limit cut it short.");
            }
            s.notify(if partial { NoticeKind::Error } else { NoticeKind::Success }, message);
            if open {
                s.open(path);
            }
        }
        Ok(Outcome::Cancelled) => s.notify(NoticeKind::Success, "Scrolling capture cancelled."),
        Err(error) => s.notify(NoticeKind::Error, error),
    }
}

/// Clears a run whose job ended without reporting (a panicked worker).
pub(crate) fn job_lost(s: &mut AppState) -> bool {
    if s.scrolling.run.take().is_some() {
        if let Some(handle) = &s.handle {
            handle.open();
        }
        return true;
    }
    false
}

/// The worker: `Ok(None)` when the user cancelled.
fn run(
    shared: &Shared,
    wake: &rune::Waker,
    scroll: ScrollSettings,
    stitch: StitchOptions,
) -> Result<Option<scrolling::ScrollCapture>, String> {
    std::thread::sleep(HIDE_DELAY);
    let capturer =
        toolkit::services::ScreenCapturer::detect(None, toolkit::services::LastRegionStore::none());
    let monitors = capturer.monitors().map_err(|e| e.to_string())?;
    let desktop = capturer
        .with(|source| source.capture_desktop(&Default::default()))
        .map_err(|e| e.to_string())?;
    let windows = capturer.with(|source| source.snap_targets()).unwrap_or_default();
    let input = screenshot_overlay::OverlayInput {
        desktop,
        monitors: monitors.clone(),
        windows,
        options: screenshot_overlay::OverlayOptions {
            show_loupe: false,
            dim: 0.35,
            mode: screenshot_overlay::SelectMode::Rect,
            allow_color_pick: false,
            ..Default::default()
        },
    };
    let picked = match screenshot_overlay::select(input).map_err(|e| e.to_string())? {
        screenshot_overlay::OverlayOutcome::Selected(selection) => selection.rect,
        screenshot_overlay::OverlayOutcome::Window(window) => window.rect,
        _ => return Ok(None),
    };
    let rects: Vec<_> = monitors.iter().map(|m| m.rect).collect();
    let region = crate::screencast_layout::clip_region(picked, &rects)
        .map(|(_, region)| region)
        .filter(|r| r.height >= MIN_HEIGHT && r.width >= MIN_HEIGHT)
        .ok_or_else(|| {
            format!("Choose a region of at least {MIN_HEIGHT} × {MIN_HEIGHT} pixels on one display.")
        })?;
    if shared.cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    // Let the overlay leave the screen.
    std::thread::sleep(HIDE_DELAY);
    shared.phase.store(CAPTURING, Ordering::Relaxed);
    wake();
    let escape = screenshot_windows::EscapeWatch::new();
    let captured = capturer
        .with(|source| {
            let mut target = RegionScroller::new(source, region, scroll)?;
            Ok(scrolling::capture_scrolling(&mut target, stitch, |progress| {
                shared.frames.store(progress.frames, Ordering::Relaxed);
                shared.height.store(progress.height, Ordering::Relaxed);
                wake();
                if shared.cancel.load(Ordering::Relaxed) || escape.pressed() {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            }))
        })
        .map_err(|e| e.to_string())?;
    match captured {
        Ok(capture) => Ok(Some(capture)),
        Err(screenshot::CaptureError::Cancelled) => Ok(None),
        Err(error) => Err(format!("Scrolling capture failed: {error}")),
    }
}

/// The Capture page button: starts a scrolling capture, or stops the running one.
pub(crate) fn button(s: &AppState) -> rune::El {
    if s.scrolling.run.is_some() {
        Btn::new("scrolling-cancel", "Cancel")
            .variant(theme::Variant::Rec)
            .wide()
            .on(|s, _| cancel(s))
            .build()
    } else {
        Btn::new("scrolling-start", "Scrolling")
            .icon(&icons::SCROLLING)
            .wide()
            .on(|s, _| start(s))
            .build()
            .help("Scrolls a region or window and stitches one tall screenshot")
    }
}

/// What the running capture is doing.
pub(crate) fn status(s: &AppState) -> Option<String> {
    let run = s.scrolling.run.as_ref()?;
    Some(if run.phase.load(Ordering::Relaxed) == SELECTING {
        "Choose a region or window on the frozen screen. Esc cancels.".into()
    } else {
        format!(
            "Capturing: {} frames, {} px. Press Esc or Cancel to stop.",
            run.frames.load(Ordering::Relaxed),
            run.height.load(Ordering::Relaxed)
        )
    })
}

/// The options, in Settings > Capture.
pub(crate) fn options(s: &AppState) -> rune::El {
    let p = &s.preferences.scrolling;
    let method = ScrollMethod::from_key(&p.method).unwrap_or_default();
    let flip = |key: &'static str, title: &str, on: bool, field: fn(&mut ScrollingPreferences) -> &mut bool| {
        theme::switch(key, title, on, move |s, _| {
            let on = field(&mut s.preferences.scrolling);
            *on = !*on;
            s.save_preferences();
        })
    };
    rune::col()
        .w_full()
        .child(theme::setting(
            "Scroll with",
            Some("Wheel suits most apps. Try Messages for older apps, or Page Down when neither scrolls."),
            theme::segmented(
                "scrolling-method",
                "Scroll with",
                ScrollMethod::ALL
                    .iter()
                    .map(|m| (short_label(*m).to_string(), *m == method))
                    .collect(),
                |s, i| {
                    s.preferences.scrolling.method = ScrollMethod::ALL[i].key().into();
                    s.save_preferences();
                },
            ),
            false,
        ))
        .child(theme::setting(
            "Wait after each scroll",
            Some("Raise this for apps that scroll smoothly or load as you scroll"),
            choices(
                "scrolling-settle",
                "Wait after each scroll",
                &ScrollingPreferences::SETTLE_CHOICES,
                p.settle_ms,
                |n| if n < 1000 { format!("{n} ms") } else { format!("{} s", n / 1000) },
                |s, n| s.preferences.scrolling.settle_ms = n,
            ),
            false,
        ))
        .child(theme::setting(
            "Longest capture",
            Some("How many screens to stitch before stopping"),
            choices(
                "scrolling-frames",
                "Longest capture",
                &ScrollingPreferences::FRAME_CHOICES,
                p.max_frames,
                |n| n.to_string(),
                |s, n| s.preferences.scrolling.max_frames = n,
            ),
            false,
        ))
        .child(theme::setting(
            "Start from the top",
            Some("Scrolls to the top before the first screen"),
            flip("scrolling-top", "Start from the top", p.scroll_to_top, |p| &mut p.scroll_to_top),
            false,
        ))
        .child(theme::setting(
            "Open in the editor afterwards",
            None,
            flip("scrolling-editor", "Open in the editor afterwards", p.open_editor, |p| &mut p.open_editor),
            true,
        ))
}

fn short_label(method: ScrollMethod) -> &'static str {
    match method {
        ScrollMethod::MouseWheel => "Wheel",
        ScrollMethod::ScrollMessage => "Messages",
        ScrollMethod::PageDown => "Page Down",
    }
}

fn choices(
    key: &'static str,
    title: &'static str,
    choices: &'static [u32],
    current: u32,
    label: impl Fn(u32) -> String,
    set: impl Fn(&mut AppState, u32) + Clone + 'static,
) -> rune::El {
    theme::segmented(
        key,
        title,
        choices.iter().map(|&n| (label(n), n == current)).collect(),
        move |s, i| {
            set(s, choices[i]);
            s.save_preferences();
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_map_to_clamped_settings() {
        let prefs = ScrollingPreferences {
            max_frames: 1,
            settle_ms: 60_000,
            method: "page-down".into(),
            scroll_to_top: true,
            open_editor: false,
        };
        let (scroll, stitch) = settings(&prefs);
        assert_eq!(scroll.method, ScrollMethod::PageDown);
        assert_eq!(scroll.settle, Duration::from_secs(5));
        assert_eq!(stitch.max_frames, 2);
        assert!(stitch.scroll_to_top);
        let (scroll, _) = settings(&ScrollingPreferences { method: "bogus".into(), ..Default::default() });
        assert_eq!(scroll.method, ScrollMethod::MouseWheel);
        assert_eq!(scroll.settle, Duration::from_millis(250));
    }
}
