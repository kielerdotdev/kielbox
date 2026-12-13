//! Scrolling capture: pick a region or window on the frozen screen, then scroll it and
//! stitch the frames into one tall screenshot (`screenshot::scrolling`). The capture runs
//! on a file job; progress is shared through atomics and Esc (anywhere) or the Capture
//! page button cancels it. Kielbox hides while it runs so it never covers the region or
//! catches the synthetic scroll input.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::Duration;

use rune::row;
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
        || s.selected_region.is_some()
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
            let mut message = format!("Scrolling capture ({height} px) saved to {}.", path.display());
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

/// The Capture page section: start/cancel, progress and settings.
pub(crate) fn section(s: &AppState) -> rune::El {
    let p = &s.preferences.scrolling;
    let run = s.scrolling.run.as_ref();
    let status = match run {
        Some(run) if run.phase.load(Ordering::Relaxed) == SELECTING => {
            "Choose a region or window on the frozen screen. Esc cancels.".to_string()
        }
        Some(run) => format!(
            "Capturing: {} frames, {} px. Press Esc or Cancel to stop.",
            run.frames.load(Ordering::Relaxed),
            run.height.load(Ordering::Relaxed)
        ),
        None => "Scrolls the chosen region or window and stitches one tall screenshot. \
                 Kielbox hides while it runs; Esc cancels."
            .into(),
    };
    let method = ScrollMethod::from_key(&p.method).unwrap_or_default();
    rune::col()
        .w_full()
        .gap(12.0)
        .child(theme::h2("Scrolling capture"))
        .child(
            row().w_full().gap(8.0).child(match run {
                Some(_) => Btn::new("scrolling-cancel", "Cancel scrolling capture")
                    .variant(theme::Variant::Rec)
                    .wide()
                    .on(|s, _| cancel(s))
                    .build(),
                None => Btn::new("scrolling-start", "Scrolling capture")
                    .icon(&icons::REGION)
                    .wide()
                    .on(|s, _| start(s))
                    .build(),
            }),
        )
        .child(theme::small(status).wrap().w_full().min_w(0.0))
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(theme::small("Scroll with").grow(1.0))
                .child(theme::segmented(
                    "scrolling-method",
                    "Scroll input",
                    ScrollMethod::ALL
                        .iter()
                        .map(|m| (short_label(*m).to_string(), *m == method))
                        .collect(),
                    |s, i| {
                        s.preferences.scrolling.method = ScrollMethod::ALL[i].key().into();
                        s.save_preferences();
                    },
                )),
        )
        .child(choice_row(
            "scrolling-settle",
            "Settle delay",
            &ScrollingPreferences::SETTLE_CHOICES,
            p.settle_ms,
            |n| format!("{n} ms"),
            |s, n| s.preferences.scrolling.settle_ms = n,
        ))
        .child(choice_row(
            "scrolling-frames",
            "Max frames",
            &ScrollingPreferences::FRAME_CHOICES,
            p.max_frames,
            |n| n.to_string(),
            |s, n| s.preferences.scrolling.max_frames = n,
        ))
        .child(theme::switch_line("scrolling-top", "Scroll to top first", p.scroll_to_top, |s, _| {
            s.preferences.scrolling.scroll_to_top = !s.preferences.scrolling.scroll_to_top;
            s.save_preferences();
        }))
        .child(theme::switch_line("scrolling-editor", "Open in editor", p.open_editor, |s, _| {
            s.preferences.scrolling.open_editor = !s.preferences.scrolling.open_editor;
            s.save_preferences();
        }))
        .child(
            theme::small(
                "Wheel suits most apps; scroll messages suit classic controls; Page Down focuses \
                 the window first. Raise the settle delay for smooth scrolling or lazy pages.",
            )
            .wrap()
            .w_full()
            .min_w(0.0),
        )
}

fn short_label(method: ScrollMethod) -> &'static str {
    match method {
        ScrollMethod::MouseWheel => "Wheel",
        ScrollMethod::ScrollMessage => "Messages",
        ScrollMethod::PageDown => "Page Down",
    }
}

fn choice_row(
    key: &'static str,
    title: &'static str,
    choices: &'static [u32],
    current: u32,
    label: impl Fn(u32) -> String,
    set: impl Fn(&mut AppState, u32) + Clone + 'static,
) -> rune::El {
    row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(theme::small(title).grow(1.0))
        .child(theme::segmented(
            key,
            title,
            choices.iter().map(|&n| (label(n), n == current)).collect(),
            move |s, i| {
                set(s, choices[i]);
                s.save_preferences();
            },
        ))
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
