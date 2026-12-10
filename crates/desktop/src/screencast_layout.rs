//! Platform-neutral decisions for the quick screencast: what can be recorded,
//! the countdown setting and where the recording HUD sits around the target.
//!
//! Geometry inputs are virtual-desktop physical pixels (the capture backends'
//! space). HUD outputs are points relative to the top-left of the display that
//! contains the target, which is the space Rune overlays are placed in when
//! they target that display.
use toolkit::types::Rect;

/// Countdown lengths offered before a screencast starts.
pub const COUNTDOWN_CHOICES: [u32; 4] = [0, 3, 5, 10];
pub const DEFAULT_COUNTDOWN_SECONDS: u32 = 3;

/// Saved values outside the offered choices fall back to the default.
pub fn normalize_countdown(seconds: u32) -> u32 {
    if COUNTDOWN_CHOICES.contains(&seconds) {
        seconds
    } else {
        DEFAULT_COUNTDOWN_SECONDS
    }
}

/// Whole seconds left to show, rounded up so "1" stays until the start.
pub fn countdown_label(remaining: std::time::Duration) -> u32 {
    remaining.as_millis().div_ceil(1000) as u32
}

/// Smallest region the recorder accepts, in pixels per side.
pub const MIN_REGION: u32 = 16;

/// Windows Graphics Capture records one display. A region is recorded from the
/// display it overlaps most and cropped to the part on it (as the source does),
/// so the HUD outlines exactly what will be in the file.
/// Returns the display index and the clipped region.
pub fn clip_region(region: Rect, displays: &[Rect]) -> Option<(usize, Rect)> {
    displays
        .iter()
        .enumerate()
        .filter_map(|(index, display)| display.intersect(region).map(|part| (index, part)))
        .max_by_key(|(_, part)| u64::from(part.width) * u64::from(part.height))
        .filter(|(_, part)| part.width >= MIN_REGION && part.height >= MIN_REGION)
}

/// The display a target sits on and the scale its points use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    /// Display bounds in desktop pixels.
    pub rect: Rect,
    /// Pixels per point.
    pub scale: f32,
}

/// A rectangle in display-local points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Points {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Display {
    fn scale(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        }
    }
    /// Converts a desktop-pixel rectangle into this display's points.
    pub fn local(&self, r: Rect) -> Points {
        let k = self.scale();
        Points {
            x: (r.x - self.rect.x) as f32 / k,
            y: (r.y - self.rect.y) as f32 / k,
            w: r.width as f32 / k,
            h: r.height as f32 / k,
        }
    }
    fn size(&self) -> (f32, f32) {
        let k = self.scale();
        (self.rect.width as f32 / k, self.rect.height as f32 / k)
    }
}

/// Outline thickness and its distance from the recorded pixels, in points.
pub const OUTLINE: f32 = 2.0;
pub const OUTLINE_GAP: f32 = 1.0;

/// The click-through frame overlay: where it sits, the outline bars inside it
/// (relative to the overlay) and the target rectangle inside it (for the
/// countdown number). Bars are drawn only where they fit *outside* the target
/// on its display, so the outline never appears in the recording.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameLayout {
    pub overlay: Points,
    pub target: Points,
    pub bars: Vec<Points>,
}

pub fn frame_layout(target: Rect, display: Display, outline: bool) -> FrameLayout {
    let t = display.local(target);
    let (dw, dh) = display.size();
    let pad = if outline { OUTLINE + OUTLINE_GAP } else { 0.0 };
    let left = (t.x - pad).max(0.0);
    let top = (t.y - pad).max(0.0);
    let right = (t.x + t.w + pad).min(dw);
    let bottom = (t.y + t.h + pad).min(dh);
    let overlay = Points { x: left, y: top, w: (right - left).max(0.0), h: (bottom - top).max(0.0) };
    let inner = Points { x: t.x - left, y: t.y - top, w: t.w, h: t.h };
    let mut bars = Vec::new();
    if outline {
        let room = OUTLINE + OUTLINE_GAP - 0.01;
        let (x0, y0) = (inner.x - pad, inner.y - pad);
        let (w, h) = (inner.w + 2.0 * pad, inner.h + 2.0 * pad);
        if inner.y >= room {
            bars.push(Points { x: x0, y: y0, w, h: OUTLINE });
        }
        if overlay.h - inner.y - inner.h >= room {
            bars.push(Points { x: x0, y: y0 + h - OUTLINE, w, h: OUTLINE });
        }
        if inner.x >= room {
            bars.push(Points { x: x0, y: y0, w: OUTLINE, h });
        }
        if overlay.w - inner.x - inner.w >= room {
            bars.push(Points { x: x0 + w - OUTLINE, y: y0, w: OUTLINE, h });
        }
        // Clip bars to the overlay: corners that run off the display.
        for bar in &mut bars {
            let (r, b) = ((bar.x + bar.w).min(overlay.w), (bar.y + bar.h).min(overlay.h));
            bar.x = bar.x.max(0.0);
            bar.y = bar.y.max(0.0);
            bar.w = (r - bar.x).max(0.0);
            bar.h = (b - bar.y).max(0.0);
        }
    }
    FrameLayout { overlay, target: inner, bars }
}

/// Size of the floating controls, in points.
pub const CONTROLS: (f32, f32) = (236.0, 44.0);
const CONTROLS_GAP: f32 = 10.0;

/// Below the target when it fits on the display, else above it, else inside
/// its bottom edge (the controls are excluded from capture, so that is safe
/// too). Horizontally centred on the target and kept on the display.
pub fn controls_placement(target: Rect, display: Display) -> Points {
    let t = display.local(target);
    let (dw, dh) = display.size();
    let (w, h) = CONTROLS;
    let below = t.y + t.h + CONTROLS_GAP;
    let above = t.y - CONTROLS_GAP - h;
    let y = if below + h <= dh {
        below
    } else if above >= 0.0 {
        above
    } else {
        (t.y + t.h - CONTROLS_GAP - h).clamp(0.0, (dh - h).max(0.0))
    };
    let x = (t.x + t.w / 2.0 - w / 2.0).clamp(0.0, (dw - w).max(0.0));
    Points { x, y, w, h }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const PRIMARY: Display = Display { rect: Rect { x: 0, y: 0, width: 1920, height: 1080 }, scale: 1.0 };

    #[test]
    fn countdown_setting_accepts_only_offered_choices() {
        for seconds in COUNTDOWN_CHOICES {
            assert_eq!(normalize_countdown(seconds), seconds);
        }
        assert_eq!(normalize_countdown(7), DEFAULT_COUNTDOWN_SECONDS);
        assert_eq!(normalize_countdown(u32::MAX), DEFAULT_COUNTDOWN_SECONDS);
        assert_eq!(countdown_label(Duration::from_millis(2001)), 3);
        assert_eq!(countdown_label(Duration::from_millis(1000)), 1);
        assert_eq!(countdown_label(Duration::from_millis(1)), 1);
        assert_eq!(countdown_label(Duration::ZERO), 0);
    }

    #[test]
    fn regions_are_clipped_to_the_display_they_overlap_most() {
        let displays = [Rect::new(0, 0, 1920, 1080), Rect::new(1920, 0, 2560, 1440)];
        assert_eq!(
            clip_region(Rect::new(1800, 100, 400, 300), &displays),
            Some((1, Rect::new(1920, 100, 280, 300)))
        );
        assert_eq!(
            clip_region(Rect::new(10, 10, 100, 100), &displays),
            Some((0, Rect::new(10, 10, 100, 100)))
        );
        assert_eq!(clip_region(Rect::new(9000, 0, 100, 100), &displays), None);
        assert_eq!(clip_region(Rect::new(1910, 0, 20, 8), &displays), None);
    }

    #[test]
    fn outline_sits_outside_the_recorded_pixels() {
        let region = Rect::new(100, 200, 640, 360);
        let layout = frame_layout(region, PRIMARY, true);
        let pad = OUTLINE + OUTLINE_GAP;
        assert_eq!(layout.overlay, Points { x: 100.0 - pad, y: 200.0 - pad, w: 640.0 + 2.0 * pad, h: 360.0 + 2.0 * pad });
        assert_eq!(layout.target, Points { x: pad, y: pad, w: 640.0, h: 360.0 });
        assert_eq!(layout.bars.len(), 4);
        let t = layout.target;
        for bar in &layout.bars {
            let inside_x = bar.x < t.x + t.w && bar.x + bar.w > t.x;
            let inside_y = bar.y < t.y + t.h && bar.y + bar.h > t.y;
            assert!(!(inside_x && inside_y), "bar {bar:?} overlaps target {t:?}");
        }
    }

    #[test]
    fn outline_skips_display_edges_and_follows_display_scale() {
        // A region touching the left and top display edges keeps only two bars.
        let layout = frame_layout(Rect::new(0, 0, 400, 300), PRIMARY, true);
        assert_eq!(layout.overlay.x, 0.0);
        assert_eq!(layout.bars.len(), 2);
        // The whole display: no room for any bar.
        assert!(frame_layout(PRIMARY.rect, PRIMARY, true).bars.is_empty());
        // A 150% display to the right of the primary one.
        let display = Display { rect: Rect::new(1920, 0, 3840, 2160), scale: 1.5 };
        let layout = frame_layout(Rect::new(1920 + 300, 600, 900, 300), display, false);
        assert_eq!(layout.overlay, Points { x: 200.0, y: 400.0, w: 600.0, h: 200.0 });
        assert!(layout.bars.is_empty());
    }

    #[test]
    fn controls_go_below_then_above_then_inside_and_stay_on_the_display() {
        let (w, h) = CONTROLS;
        let below = controls_placement(Rect::new(800, 100, 320, 200), PRIMARY);
        assert_eq!((below.x, below.y), (960.0 - w / 2.0, 310.0));
        let above = controls_placement(Rect::new(800, 900, 320, 180), PRIMARY);
        assert_eq!(above.y, 900.0 - 10.0 - h);
        let inside = controls_placement(PRIMARY.rect, PRIMARY);
        assert_eq!(inside.y, 1080.0 - 10.0 - h);
        let edge = controls_placement(Rect::new(0, 100, 40, 40), PRIMARY);
        assert_eq!(edge.x, 0.0);
        let edge = controls_placement(Rect::new(1900, 100, 20, 40), PRIMARY);
        assert_eq!(edge.x, 1920.0 - w);
    }
}
