//! Scrolling capture of a desktop region: a [`ScrollTarget`] that captures through a
//! [`ScreenSource`] and scrolls with synthetic input at the centre of the region.
//!
//! Only Windows has an input implementation. On other platforms [`RegionScroller::new`]
//! fails with a "not supported yet" error, so callers can offer the action and explain.

use std::time::Duration;

use image_types::{Frame, Rect};
use screenshot::scrolling::{ScrollMethod, ScrollTarget};
use screenshot::{CaptureError, CaptureOptions, Result};

use crate::ScreenSource;

/// Wheel-up bursts tried at most when scrolling to the top with the mouse wheel.
const TOP_BURSTS: u32 = 15;

/// How the region is scrolled between captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollSettings {
    pub method: ScrollMethod,
    /// Wait after each scroll before capturing, for smooth scrolling and lazy content.
    pub settle: Duration,
    /// Wheel notches per step (three lines each with scroll messages). Page Down ignores it.
    pub notches: u32,
}

impl Default for ScrollSettings {
    fn default() -> Self {
        Self { method: ScrollMethod::MouseWheel, settle: Duration::from_millis(250), notches: 3 }
    }
}

/// `true` when [`RegionScroller`] can scroll on this platform.
pub const fn supported() -> bool {
    cfg!(windows)
}

/// Captures `region` (virtual-desktop pixels) and scrolls whatever is under its centre.
#[derive(Debug)]
pub struct RegionScroller<'a> {
    source: &'a ScreenSource,
    region: Rect,
    settings: ScrollSettings,
    input: native::Input,
}

impl<'a> RegionScroller<'a> {
    pub fn new(source: &'a ScreenSource, region: Rect, settings: ScrollSettings) -> Result<Self> {
        if region.is_empty() {
            return Err(CaptureError::InvalidRegion(region));
        }
        let centre = (
            region.x.saturating_add((region.width / 2).cast_signed()),
            region.y.saturating_add((region.height / 2).cast_signed()),
        );
        let input = native::Input::new(centre, settings.method)?;
        Ok(Self { source, region, settings, input })
    }

    fn settle(&self) {
        std::thread::sleep(self.settings.settle);
    }
}

impl ScrollTarget for RegionScroller<'_> {
    fn capture(&mut self) -> Result<Frame> {
        self.source.capture_region(self.region, &CaptureOptions::default())
    }

    fn scroll(&mut self) -> Result<()> {
        self.input.step(self.settings.notches)?;
        self.settle();
        Ok(())
    }

    fn scroll_to_top(&mut self) -> Result<()> {
        let mut last: Option<Frame> = None;
        for _ in 0..TOP_BURSTS {
            self.input.towards_top()?;
            self.settle();
            if self.settings.method != ScrollMethod::MouseWheel {
                // SB_TOP and Ctrl+Home jump straight to the top.
                return Ok(());
            }
            let frame = self.capture()?;
            if last.as_ref().is_some_and(|l| l.data() == frame.data()) {
                break;
            }
            last = Some(frame);
        }
        Ok(())
    }
}

#[cfg(windows)]
mod native {
    use super::{Result, ScrollMethod};

    #[derive(Debug)]
    pub(super) struct Input(screenshot_windows::ScrollInput);

    impl Input {
        #[allow(clippy::unnecessary_wraps, reason = "matches the fallible non-Windows stub")]
        pub(super) fn new((x, y): (i32, i32), method: ScrollMethod) -> Result<Self> {
            Ok(Self(screenshot_windows::ScrollInput::new(x, y, method)))
        }
        pub(super) fn step(&mut self, notches: u32) -> Result<()> {
            self.0.step(notches)
        }
        pub(super) fn towards_top(&mut self) -> Result<()> {
            self.0.towards_top()
        }
    }
}

#[cfg(not(windows))]
mod native {
    use super::{CaptureError, Result, ScrollMethod};

    fn unsupported() -> CaptureError {
        CaptureError::backend(
            std::env::consts::OS,
            "scrolling capture is not supported yet on this platform (Windows only)",
        )
    }

    #[derive(Debug)]
    pub(super) enum Input {}

    impl Input {
        pub(super) fn new(_centre: (i32, i32), _method: ScrollMethod) -> Result<Self> {
            Err(unsupported())
        }
        pub(super) fn step(&mut self, _notches: u32) -> Result<()> {
            match *self {}
        }
        pub(super) fn towards_top(&mut self) -> Result<()> {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn other_platforms_report_not_supported_yet() {
        let source = ScreenSource::new(Box::new(NoBackend), hdr::TonemapSettings::default());
        let err = RegionScroller::new(&source, Rect::new(0, 0, 10, 10), ScrollSettings::default())
            .expect_err("unsupported");
        assert!(err.to_string().contains("not supported yet"), "{err}");
        assert!(!supported());
    }

    #[test]
    fn empty_regions_are_rejected() {
        let source = ScreenSource::new(Box::new(NoBackend), hdr::TonemapSettings::default());
        let err = RegionScroller::new(&source, Rect::new(0, 0, 0, 10), ScrollSettings::default())
            .expect_err("empty");
        assert!(matches!(err, CaptureError::InvalidRegion(_)));
    }

    #[derive(Debug)]
    struct NoBackend;

    impl screenshot::CaptureBackend for NoBackend {
        fn name(&self) -> &'static str {
            "none"
        }
        fn capabilities(&self) -> screenshot::Capabilities {
            screenshot::Capabilities::default()
        }
        fn monitors(&self) -> Result<Vec<image_types::Monitor>> {
            Ok(Vec::new())
        }
        fn capture_monitor(&self, id: &str, _: &CaptureOptions) -> Result<Frame> {
            Err(CaptureError::NotFound(id.into()))
        }
    }
}
