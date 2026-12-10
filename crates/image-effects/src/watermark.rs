//! Text and image watermarks.
//!
//! This crate has no font engine, so the *pixels* of a watermark come from an
//! [`EffectResources`] implementation: [`BasicResources`] loads image files and refuses
//! text; the editor provides one that also shapes text with its bundled font. Placement and
//! compositing ([`place_watermark`]) are pure and live here.

use serde::{Deserialize, Serialize};
use image_types::{Frame, Point};

use crate::{BlendMode, FxError, ResizeFilter, Result, Rgba, check, composite_over, i32c, resize};

/// Where a watermark sits on the image (before its offset is applied).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    /// Top-left corner.
    TopLeft,
    /// Top edge, centred.
    Top,
    /// Top-right corner.
    TopRight,
    /// Left edge, centred.
    Left,
    /// Centre.
    Center,
    /// Right edge, centred.
    Right,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom edge, centred.
    Bottom,
    /// Bottom-right corner.
    #[default]
    BottomRight,
}

impl Anchor {
    /// Every anchor, row by row (for pickers).
    pub const ALL: [Anchor; 9] = [
        Anchor::TopLeft,
        Anchor::Top,
        Anchor::TopRight,
        Anchor::Left,
        Anchor::Center,
        Anchor::Right,
        Anchor::BottomLeft,
        Anchor::Bottom,
        Anchor::BottomRight,
    ];

    /// `(-1|0|1, -1|0|1)`: which side of each axis the anchor hugs.
    pub const fn sides(self) -> (i32, i32) {
        match self {
            Anchor::TopLeft => (-1, -1),
            Anchor::Top => (0, -1),
            Anchor::TopRight => (1, -1),
            Anchor::Left => (-1, 0),
            Anchor::Center => (0, 0),
            Anchor::Right => (1, 0),
            Anchor::BottomLeft => (-1, 1),
            Anchor::Bottom => (0, 1),
            Anchor::BottomRight => (1, 1),
        }
    }
}

/// Position, size and strength of a watermark.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatermarkPlacement {
    /// Anchor on the image.
    pub anchor: Anchor,
    /// Horizontal distance from the anchored edge, in pixels (positive moves inwards; ignored
    /// sign-wise for centred anchors, where it shifts right).
    pub offset_x: i32,
    /// Vertical distance from the anchored edge, in pixels (positive moves inwards).
    pub offset_y: i32,
    /// Opacity 0–1.
    pub opacity: f32,
    /// Size multiplier of the watermark artwork (1 = natural size).
    pub scale: f32,
}

impl Default for WatermarkPlacement {
    fn default() -> Self {
        Self { anchor: Anchor::BottomRight, offset_x: 16, offset_y: 16, opacity: 0.6, scale: 1.0 }
    }
}

impl WatermarkPlacement {
    /// Top-left position of a `mw`×`mh` mark on a `w`×`h` image.
    pub fn position(&self, w: u32, h: u32, mw: u32, mh: u32) -> Point {
        let axis = |side: i32, len: u32, mark: u32, off: i32| -> i32 {
            let (len, mark) = (i64::from(len), i64::from(mark));
            let off = i64::from(off);
            let v = match side {
                -1 => off,
                1 => len - mark - off,
                _ => (len - mark) / 2 + off,
            };
            i32c(v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)))
        };
        let (sx, sy) = self.anchor.sides();
        Point::new(axis(sx, w, mw, self.offset_x), axis(sy, h, mh, self.offset_y))
    }
}

/// A text watermark. Its pixels come from [`EffectResources::text_image`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextWatermark {
    /// The text (lines separated by `\n`).
    pub text: String,
    /// Font size in pixels (before [`WatermarkPlacement::scale`]).
    pub size: f32,
    /// Glyph colour.
    pub color: Rgba,
    /// Optional glyph outline colour (drawn about `size / 12` wide).
    pub outline: Option<Rgba>,
    /// Optional box behind the text.
    pub background: Option<Rgba>,
    /// Bold weight.
    pub bold: bool,
    /// Where and how strongly it is drawn.
    pub placement: WatermarkPlacement,
}

impl Default for TextWatermark {
    fn default() -> Self {
        Self {
            text: String::new(),
            size: 24.0,
            color: [255, 255, 255, 255],
            outline: Some([0, 0, 0, 200]),
            background: None,
            bold: true,
            placement: WatermarkPlacement::default(),
        }
    }
}

/// An image watermark loaded from a file. Its pixels come from
/// [`EffectResources::load_image`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageWatermark {
    /// Path of the image (PNG, JPEG, ...).
    pub path: String,
    /// Where and how strongly it is drawn.
    pub placement: WatermarkPlacement,
}

/// Supplies the pixels for effects that need more than the input image.
pub trait EffectResources {
    /// Rasterises `mark` (at its natural size, transparent background, straight-alpha RGBA).
    fn text_image(&self, mark: &TextWatermark) -> Result<Frame>;
    /// Loads the image at `path` as straight-alpha RGBA.
    fn load_image(&self, path: &str) -> Result<Frame>;
}

/// Loads image files from disk; text watermarks are refused (no font engine here).
#[derive(Debug, Clone, Copy, Default)]
pub struct BasicResources;

impl EffectResources for BasicResources {
    fn text_image(&self, _mark: &TextWatermark) -> Result<Frame> {
        Err(FxError::Resource("text watermarks need the editor's text renderer".into()))
    }

    fn load_image(&self, path: &str) -> Result<Frame> {
        load_image_file(path)
    }
}

/// Reads and decodes an image file into RGBA8 (used by [`BasicResources`]).
pub fn load_image_file(path: &str) -> Result<Frame> {
    /// Refuses absurd files before decoding them.
    const MAX_BYTES: u64 = 64 * 1024 * 1024;
    let res = |e: String| FxError::Resource(format!("watermark image {path:?}: {e}"));
    let len = std::fs::metadata(path).map_err(|e| res(e.to_string()))?.len();
    if len > MAX_BYTES {
        return Err(res(format!("file is too large ({len} bytes)")));
    }
    let bytes = std::fs::read(path).map_err(|e| res(e.to_string()))?;
    let frame = Frame::decode(&bytes).map_err(|e| res(e.to_string()))?;
    frame.into_rgba8().map_err(|e| res(e.to_string()))
}

/// Composites `mark` onto `frame` according to `p` (scaled, anchored, faded).
pub fn place_watermark(frame: &mut Frame, mark: &Frame, p: &WatermarkPlacement) -> Result<()> {
    check(frame)?;
    check(mark)?;
    let scale = crate::finite(p.scale, "scale")?.clamp(0.01, 100.0);
    let opacity = crate::finite(p.opacity, "opacity")?.clamp(0.0, 1.0);
    if mark.width() == 0 || mark.height() == 0 || opacity <= 0.0 {
        return Ok(());
    }
    let dim = |v: u32| ((v as f32 * scale).round() as u32).clamp(1, 16_384);
    let scaled;
    let mark = if (scale - 1.0).abs() > f32::EPSILON {
        scaled = resize(mark, dim(mark.width()), dim(mark.height()), ResizeFilter::Bilinear)?;
        &scaled
    } else {
        mark
    };
    let at = p.position(frame.width(), frame.height(), mark.width(), mark.height());
    composite_over(frame, mark, at, opacity, BlendMode::Normal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{solid_frame, testutil::px};

    #[test]
    fn anchors_place_marks_inside_with_offsets() {
        let p = |anchor| WatermarkPlacement { anchor, offset_x: 2, offset_y: 3, ..Default::default() };
        assert_eq!(p(Anchor::TopLeft).position(100, 50, 10, 5), Point::new(2, 3));
        assert_eq!(p(Anchor::BottomRight).position(100, 50, 10, 5), Point::new(88, 42));
        assert_eq!(p(Anchor::Center).position(100, 50, 10, 5), Point::new(47, 25));
        assert_eq!(p(Anchor::Top).position(100, 50, 10, 5), Point::new(47, 3));
        for a in Anchor::ALL {
            let q = WatermarkPlacement { anchor: a, offset_x: 0, offset_y: 0, ..Default::default() };
            let at = q.position(100, 50, 10, 5);
            assert!((0..=90).contains(&at.x) && (0..=45).contains(&at.y), "{a:?}");
        }
    }

    #[test]
    fn place_blends_scales_and_clips() {
        let mut f = solid_frame(20, 20, [0, 0, 0, 255]);
        let mark = solid_frame(2, 2, [255, 255, 255, 255]);
        let p = WatermarkPlacement {
            anchor: Anchor::TopLeft,
            offset_x: 1,
            offset_y: 1,
            opacity: 0.5,
            scale: 2.0,
        };
        place_watermark(&mut f, &mark, &p).unwrap();
        assert_eq!(px(&f, 1, 1), [128, 128, 128, 255]);
        assert_eq!(px(&f, 4, 4), [128, 128, 128, 255], "scaled to 4x4");
        assert_eq!(px(&f, 5, 5), [0, 0, 0, 255]);
        // Off-image and degenerate inputs never fail.
        let far = WatermarkPlacement { offset_x: -1000, ..p };
        place_watermark(&mut f, &mark, &far).unwrap();
        place_watermark(&mut f, &solid_frame(0, 0, [0; 4]), &p).unwrap();
        let nan = WatermarkPlacement { scale: f32::NAN, ..p };
        assert!(place_watermark(&mut f, &mark, &nan).is_err());
    }

    #[test]
    fn basic_resources_refuse_text_and_report_missing_files() {
        assert!(matches!(
            BasicResources.text_image(&TextWatermark::default()),
            Err(FxError::Resource(_))
        ));
        assert!(matches!(
            BasicResources.load_image("/definitely/not/here.png"),
            Err(FxError::Resource(_))
        ));
    }
}
