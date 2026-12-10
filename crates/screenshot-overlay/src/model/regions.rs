//! Region-capture helpers shared by every overlay that selects on a frozen desktop: this
//! crate's [`SelectionModel`](super::SelectionModel) and the desktop app's inline (Rune)
//! overlay.
//!
//! * Window snapping: [`local_snap_targets`] and [`snap_target_at`] over the platform's
//!   `snap_targets()` list (front to back, nested targets innermost first).
//! * Multi-region selection: [`bounding`], [`outside`] (what to dim), [`coverage_mask`] and
//!   [`apply_coverage_rgba8`] (the output is the bounding box; pixels outside every region
//!   become [`REGION_FILL`] or another fill colour).
//! * [`KeyboardCursor`]: the pre-selection arrow-key cursor (1 px, Shift 10 px) whose
//!   Space/Enter starts and ends a pixel-exact rectangle.
//!
//! All of it is integer, windowing-free and unit tested.

use image_types::{Point, Rect, WindowInfo};

use super::geometry::{rect_from_edges, subtract};

/// Default fill for the parts of a multi-region capture outside every region: transparent.
pub const REGION_FILL: [u8; 4] = [0, 0, 0, 0];

/// Snap targets translated from virtual-desktop pixels into a desktop whose top-left pixel is
/// `desktop.origin()`, as rectangles local to that desktop (origin `(0, 0)`) and clipped to it.
/// Minimized and fully off-desktop entries are dropped; order (front to back, innermost first)
/// is kept, so [`snap_target_at`] still finds the deepest target.
pub fn local_snap_targets(windows: &[WindowInfo], desktop: Rect) -> Vec<Rect> {
    let local = Rect::new(0, 0, desktop.width, desktop.height);
    windows
        .iter()
        .filter(|w| !w.minimized)
        .filter_map(|w| {
            let r = w.rect;
            let moved = rect_from_edges(
                i64::from(r.x) - i64::from(desktop.x),
                i64::from(r.y) - i64::from(desktop.y),
                r.right() - i64::from(desktop.x),
                r.bottom() - i64::from(desktop.y),
            );
            moved.intersect(local).filter(|r| !r.is_empty())
        })
        .collect()
}

/// The first target containing `p`: with the platform order that is the front-most window's
/// innermost child control, client area or frame under the pointer.
pub fn snap_target_at(targets: &[Rect], p: Point) -> Option<Rect> {
    targets.iter().copied().find(|r| r.contains(p))
}

/// Bounding box of the non-empty regions.
pub fn bounding(regions: &[Rect]) -> Option<Rect> {
    Rect::bounding(regions.iter().copied().filter(|r| !r.is_empty()))
}

/// The parts of `bounds` outside every region, as disjoint rectangles (what an overlay dims).
pub fn outside(bounds: Rect, regions: &[Rect]) -> Vec<Rect> {
    let mut rest = vec![bounds];
    for r in regions.iter().filter(|r| !r.is_empty()) {
        rest = rest.into_iter().flat_map(|piece| subtract(piece, *r)).collect();
    }
    rest
}

/// Row-major coverage of `size` output pixels showing `bbox` (255 inside a region, 0
/// outside). `size` may differ from the bounding box (a scaled crop): region edges are scaled
/// with it and rounded to the nearest pixel, so adjacent regions never leave a gap.
pub fn coverage_mask(regions: &[Rect], bbox: Rect, size: (u32, u32)) -> Vec<u8> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let mut out = vec![0u8; w * h];
    if bbox.is_empty() || w == 0 || h == 0 {
        return out;
    }
    let sx = size.0 as f64 / f64::from(bbox.width);
    let sy = size.1 as f64 / f64::from(bbox.height);
    let to_out = |v: i64, origin: i32, scale: f64, max: usize| -> usize {
        (((v - i64::from(origin)) as f64 * scale).round().max(0.0) as usize).min(max)
    };
    for r in regions.iter().filter_map(|r| r.intersect(bbox)) {
        let (x0, x1) = (to_out(i64::from(r.x), bbox.x, sx, w), to_out(r.right(), bbox.x, sx, w));
        let (y0, y1) = (to_out(i64::from(r.y), bbox.y, sy, h), to_out(r.bottom(), bbox.y, sy, h));
        for row in y0..y1 {
            out[row * w + x0..row * w + x1].fill(255);
        }
    }
    out
}

/// Replaces every pixel of a tightly packed 8-bit, 4-channel image (`stride` bytes per row)
/// whose `mask` entry is zero with `fill`, given in the image's own channel order.
/// Returns `false`, changing nothing, when the mask does not cover the image.
pub fn apply_coverage_rgba8(
    data: &mut [u8],
    width: u32,
    height: u32,
    stride: usize,
    mask: &[u8],
    fill: [u8; 4],
) -> bool {
    let (w, h) = (width as usize, height as usize);
    if mask.len() != w * h || stride < w * 4 || data.len() < stride * h.saturating_sub(1) + w * 4 {
        return false;
    }
    for y in 0..h {
        let row = &mut data[y * stride..y * stride + w * 4];
        for (px, m) in row.chunks_exact_mut(4).zip(&mask[y * w..(y + 1) * w]) {
            if *m == 0 {
                px.copy_from_slice(&fill);
            }
        }
    }
    true
}

/// What [`KeyboardCursor::toggle`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorToggle {
    /// No cursor yet: nothing happened.
    Ignored,
    /// A rectangle is now anchored at the cursor.
    Started,
    /// The rectangle ended here (it may be empty if the cursor never moved).
    Finished(Rect),
}

/// An overlay-owned cursor the arrow keys move before anything is selected (the OS pointer is
/// never warped). It lives on pixel *corners*: `x` runs from `bounds.x` to `bounds.right()`
/// inclusive, so a keyboard rectangle can include the last pixel column and row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyboardCursor {
    pos: Option<Point>,
    anchor: Option<Point>,
    keyboard: bool,
}

impl KeyboardCursor {
    /// Arrow step: 1 px, 10 px with Shift.
    pub const fn step(shift: bool) -> i32 {
        if shift { 10 } else { 1 }
    }

    /// The cursor position, once the pointer or an arrow key has placed it.
    pub fn position(&self) -> Option<Point> {
        self.pos
    }

    /// The cursor was last placed with the arrow keys (draw it: there is no OS pointer there).
    pub fn is_keyboard(&self) -> bool {
        self.keyboard && self.pos.is_some()
    }

    /// A keyboard rectangle is anchored and follows the cursor.
    pub fn dragging(&self) -> bool {
        self.anchor.is_some()
    }

    /// The pointer moved here: arrows continue from it. Ignored while a keyboard rectangle is
    /// being made, so a bumped mouse cannot change it.
    pub fn follow_pointer(&mut self, p: Point) {
        if self.anchor.is_none() {
            self.pos = Some(p);
            self.keyboard = false;
        }
    }

    /// Moves the cursor by `(dx, dy)` inside `bounds`. Before anything placed it, it starts in
    /// the middle of `bounds`.
    pub fn nudge(&mut self, dx: i32, dy: i32, bounds: Rect) {
        let start = self.pos.unwrap_or_else(|| {
            Point::new(
                (i64::from(bounds.x) + i64::from(bounds.width) / 2) as i32,
                (i64::from(bounds.y) + i64::from(bounds.height) / 2) as i32,
            )
        });
        let clamp = |v: i32, d: i32, lo: i32, hi: i64| -> i32 {
            (i64::from(v) + i64::from(d)).clamp(i64::from(lo), hi.max(i64::from(lo))) as i32
        };
        self.pos = Some(Point::new(
            clamp(start.x, dx, bounds.x, bounds.right()),
            clamp(start.y, dy, bounds.y, bounds.bottom()),
        ));
        self.keyboard = true;
    }

    /// Space/Enter: anchor a rectangle at the cursor, or end the anchored one.
    pub fn toggle(&mut self) -> CursorToggle {
        match (self.anchor.take(), self.pos) {
            (_, None) => CursorToggle::Ignored,
            (Some(anchor), Some(pos)) => CursorToggle::Finished(Self::span(anchor, pos)),
            (None, Some(pos)) => {
                self.anchor = Some(pos);
                CursorToggle::Started
            }
        }
    }

    /// The rectangle between the anchor and the cursor while [`Self::dragging`].
    pub fn rect(&self) -> Option<Rect> {
        Some(Self::span(self.anchor?, self.pos?))
    }

    /// Drops an anchored rectangle (a pointer press took over).
    pub fn cancel(&mut self) {
        self.anchor = None;
    }

    fn span(a: Point, b: Point) -> Rect {
        rect_from_edges(i64::from(a.x), i64::from(a.y), i64::from(b.x), i64::from(b.y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(r: Rect, minimized: bool) -> WindowInfo {
        WindowInfo {
            id: String::new(),
            title: String::new(),
            app_name: None,
            rect: r,
            minimized,
            focused: false,
        }
    }

    #[test]
    fn snap_targets_become_desktop_local_and_keep_innermost_first() {
        let desktop = Rect::new(-100, -50, 400, 300);
        let targets = local_snap_targets(
            &[
                win(Rect::new(-80, -40, 20, 10), false), // child control
                win(Rect::new(-90, -45, 100, 60), false), // client area
                win(Rect::new(-120, -60, 140, 90), false), // frame, sticks out top-left
                win(Rect::new(0, 0, 50, 50), true),       // minimized
                win(Rect::new(1000, 0, 50, 50), false),   // off the desktop
            ],
            desktop,
        );
        assert_eq!(
            targets,
            vec![Rect::new(20, 10, 20, 10), Rect::new(10, 5, 100, 60), Rect::new(0, 0, 120, 80)]
        );
        assert_eq!(snap_target_at(&targets, Point::new(25, 12)), Some(targets[0]));
        assert_eq!(snap_target_at(&targets, Point::new(50, 40)), Some(targets[1]));
        assert_eq!(snap_target_at(&targets, Point::new(5, 2)), Some(targets[2]));
        assert_eq!(snap_target_at(&targets, Point::new(300, 200)), None);
    }

    #[test]
    fn outside_and_bounding_cover_multi_regions_exactly() {
        let bounds = Rect::new(0, 0, 100, 80);
        let regions = [Rect::new(10, 10, 20, 20), Rect::new(25, 25, 30, 10), Rect::default()];
        assert_eq!(bounding(&regions), Some(Rect::new(10, 10, 45, 25)));
        let dim = outside(bounds, &regions);
        let dimmed: u64 = dim.iter().map(|r| r.area()).sum();
        // 400 + 300 - overlap (5 x 5).
        assert_eq!(dimmed, 100 * 80 - (400 + 300 - 25));
        for r in &dim {
            for region in &regions[..2] {
                assert!(r.intersect(*region).is_none(), "{r:?} dims part of {region:?}");
            }
        }
        assert_eq!(outside(bounds, &[]), vec![bounds]);
        assert_eq!(bounding(&[]), None);
    }

    #[test]
    fn coverage_mask_marks_regions_and_scales_with_the_output() {
        let regions = [Rect::new(10, 10, 2, 1), Rect::new(13, 11, 1, 1)];
        let bbox = bounding(&regions).unwrap();
        assert_eq!(bbox, Rect::new(10, 10, 4, 2));
        assert_eq!(coverage_mask(&regions, bbox, (4, 2)), vec![255, 255, 0, 0, 0, 0, 0, 255]);
        let doubled = coverage_mask(&regions, bbox, (8, 4));
        assert_eq!(&doubled[..8], &[255, 255, 255, 255, 0, 0, 0, 0]);
        assert_eq!(&doubled[16..24], &[0, 0, 0, 0, 0, 0, 255, 255]);
        assert!(coverage_mask(&regions, Rect::default(), (4, 2)).iter().all(|m| *m == 0));
    }

    #[test]
    fn apply_coverage_fills_unselected_pixels_and_rejects_bad_masks() {
        // 2x2 image with one padding pixel per row.
        let mut data = vec![9u8; 12 * 2];
        assert!(apply_coverage_rgba8(&mut data, 2, 2, 12, &[255, 0, 0, 255], [1, 2, 3, 4]));
        assert_eq!(&data[0..8], &[9, 9, 9, 9, 1, 2, 3, 4]);
        assert_eq!(&data[8..12], &[9, 9, 9, 9], "padding untouched");
        assert_eq!(&data[12..20], &[1, 2, 3, 4, 9, 9, 9, 9]);
        let before = data.clone();
        assert!(!apply_coverage_rgba8(&mut data, 2, 2, 12, &[0; 3], REGION_FILL));
        assert_eq!(data, before);
    }

    #[test]
    fn keyboard_cursor_moves_by_step_and_makes_pixel_exact_rects() {
        let bounds = Rect::new(0, 0, 100, 50);
        let mut c = KeyboardCursor::default();
        assert_eq!(c.toggle(), CursorToggle::Ignored, "nothing placed the cursor yet");
        c.nudge(KeyboardCursor::step(false), 0, bounds);
        assert_eq!(c.position(), Some(Point::new(51, 25)), "starts in the middle");
        assert!(c.is_keyboard());
        assert_eq!(c.toggle(), CursorToggle::Started);
        c.nudge(-KeyboardCursor::step(true), 0, bounds);
        c.nudge(0, KeyboardCursor::step(true) * 10, bounds);
        assert_eq!(c.rect(), Some(Rect::new(41, 25, 10, 25)), "clamped to the bottom edge");
        c.follow_pointer(Point::new(0, 0));
        assert_eq!(c.position(), Some(Point::new(41, 50)), "pointer ignored while dragging");
        assert_eq!(c.toggle(), CursorToggle::Finished(Rect::new(41, 25, 10, 25)));
        assert!(!c.dragging());
        c.follow_pointer(Point::new(3, 4));
        assert!(!c.is_keyboard());
        c.nudge(-10, -10, bounds);
        assert_eq!(c.position(), Some(Point::new(0, 0)));
        c.nudge(500, 500, bounds);
        assert_eq!(c.position(), Some(Point::new(100, 50)), "corner coordinates reach the edge");
        assert_eq!(c.toggle(), CursorToggle::Started);
        c.cancel();
        assert_eq!(c.rect(), None);
    }
}
