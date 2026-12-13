//! Frozen-screen utilities on the `screenshot-overlay`: the screen ruler and the screen
//! colour picker. Each freezes the desktop, runs the overlay in its mode on a job thread and
//! copies the result to the clipboard; a picked colour is also handed to the Color picker
//! utility, which shows its other notations.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::rune_ui::{JobResult, State as AppState};
use screenshot_overlay::{Measurement, PickedColor};

/// Clipboard text and notice for a picked colour.
pub(crate) fn color_texts(color: &PickedColor) -> (String, String) {
    let [r, g, b] = color.rgb;
    let hex = color.hex().to_uppercase();
    let notice = format!(
        "Copied {hex} (RGB {r}, {g}, {b}) from {}, {}.",
        color.point.x, color.point.y
    );
    (hex, notice)
}

/// Clipboard text and notice for a ruler measurement.
pub(crate) fn measurement_texts(m: &Measurement) -> (String, String) {
    let text = m.summary();
    let notice = format!("Copied {text}.");
    (text, notice)
}

/// Freezes the desktop and runs the overlay in `mode`. Blocks until the user finishes.
#[cfg(windows)]
fn run_overlay(
    mode: screenshot_overlay::SelectMode,
) -> Result<screenshot_overlay::OverlayOutcome, String> {
    let capturer = toolkit::services::ScreenCapturer::detect(
        None,
        toolkit::services::LastRegionStore::none(),
    );
    let desktop = capturer
        .with(|source| source.capture_desktop(&Default::default()))
        .map_err(|e| e.to_string())?;
    let monitors = capturer.monitors().unwrap_or_default();
    let input = screenshot_overlay::OverlayInput {
        desktop,
        monitors,
        windows: vec![],
        options: screenshot_overlay::OverlayOptions {
            mode,
            // Colours must look exactly as sampled; the ruler only dims a little so its
            // rectangle stands out.
            dim: if mode == screenshot_overlay::SelectMode::Ruler { 0.2 } else { 0.0 },
            snap_to_windows: false,
            allow_color_pick: false,
            ..Default::default()
        },
    };
    screenshot_overlay::select(input).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn copy_text(text: &str) -> Result<(), String> {
    use toolkit::core::workflow::Clipboard;
    toolkit::services::SystemClipboard::new(Default::default())
        .set_text(text)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Measure on the frozen screen; the measurement goes to the clipboard.
pub fn ruler(s: &mut AppState) {
    #[cfg(windows)]
    s.feature_job(crate::features::Feature::Utilities, || match run_overlay(screenshot_overlay::SelectMode::Ruler)? {
        screenshot_overlay::OverlayOutcome::Measured(m) => {
            let (text, notice) = measurement_texts(&m);
            copy_text(&text)
                .map(|()| JobResult::Notice(notice))
                .map_err(|e| format!("Measured {text}, but copying failed: {e}"))
        }
        _ => Ok(JobResult::Quiet),
    });
    #[cfg(not(windows))]
    {
        s.notice = "The screen ruler is available on Windows.".into();
    }
}

/// Pick a pixel from the frozen screen. The hex value goes to the clipboard and into the
/// Color picker utility (opened if needed), which lists the other notations.
pub fn pick_color(s: &mut AppState) {
    crate::rune_tools::open_tool(s, toolkit::utilities::Tool::Color);
    #[cfg(windows)]
    {
        let ticket = s.tools.capture_ticket();
        let app = s.handle.clone();
        s.feature_job(crate::features::Feature::Utilities, move || match run_overlay(screenshot_overlay::SelectMode::ColorPicker)? {
            screenshot_overlay::OverlayOutcome::ColorPicked(color) => {
                let (hex, notice) = color_texts(&color);
                if let Some(app) = app {
                    let value = hex.clone();
                    app.update(move |s, _| {
                        let wake = s.wake.clone();
                        s.tools.show_picked_color(ticket, value, wake);
                    });
                }
                copy_text(&hex)
                    .map(|()| JobResult::Notice(notice))
                    .map_err(|e| format!("Picked {hex}, but copying failed: {e}"))
            }
            _ => Ok(JobResult::Quiet),
        });
    }
    #[cfg(not(windows))]
    {
        s.notice = "Screen color picking is available on Windows.".into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenshot_overlay::MeasureKind;
    use toolkit::types::{Point, Rect};

    #[test]
    fn colour_and_measurement_texts() {
        let color = PickedColor { point: Point::new(-5, 12), rgb: [0x0a, 0xff, 0x00] };
        let (clip, notice) = color_texts(&color);
        assert_eq!(clip, "#0AFF00");
        assert_eq!(notice, "Copied #0AFF00 (RGB 10, 255, 0) from -5, 12.");
        let m = Measurement {
            rect: Rect::new(0, 0, 3, 4),
            start: Point::new(0, 0),
            end: Point::new(3, 4),
            kind: MeasureKind::Drag,
        };
        let (clip, notice) = measurement_texts(&m);
        assert_eq!(clip, "3 x 4 px, diagonal 5.0 px, angle -53.1°");
        assert_eq!(notice, format!("Copied {clip}."));
    }
}
