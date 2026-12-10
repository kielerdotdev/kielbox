//! Canvas conveniences: auto-expanding the canvas under annotations drawn past the image
//! edge, edge-coloured ("smart") padding, and effect presets.

use image_effects::EffectPreset;
use serde::{Deserialize, Serialize};

use super::EditorSession;
use crate::{
    doc::{DocError, Padding},
    geom::{Color, RectF},
    history::Command,
    geom::PointF,
    object::{ArrowHeads, HeadStyle, Object, ObjectId, ObjectKind},
    preset::EditorResources,
    style::Fill,
};

/// Largest padding auto-expansion adds on one side, so a stray drag far off the image
/// cannot allocate an enormous canvas.
pub const AUTO_EXPAND_MAX_PAD: u32 = 8192;

/// Grow the canvas when an annotation is drawn or moved past its edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoExpand {
    /// Space kept between the object and the new canvas edge, in image pixels.
    pub margin: u32,
    /// Background used when the canvas grows; `None` keeps the current canvas background.
    pub background: Option<Fill>,
}

impl Default for AutoExpand {
    fn default() -> Self {
        Self { margin: 16, background: None }
    }
}

/// The padding needed so that `needed` (image space) plus `margin` fits on a canvas of an
/// `w`×`h` image with `cur` padding. Only ever grows; `None` when it already fits.
pub fn expanded_padding(
    cur: Padding,
    (w, h): (u32, u32),
    needed: RectF,
    margin: u32,
) -> Option<Padding> {
    if !needed.is_finite() {
        return None;
    }
    let m = margin as f32;
    // For each side: does the object poke past the current canvas edge? Then the padding
    // becomes "how far past the *image* edge it reaches, plus the margin".
    let side = |beyond_image: f32, current: u32| -> u32 {
        if beyond_image > current as f32 { current.max(abs_pad(beyond_image, m)) } else { current }
    };
    let next = Padding {
        left: side(-needed.x, cur.left),
        top: side(-needed.y, cur.top),
        right: side(needed.right() - w as f32, cur.right),
        bottom: side(needed.bottom() - h as f32, cur.bottom),
    };
    (next != cur).then_some(next)
}

/// What an object visibly paints, tighter than [`Object::render_bounds`] (which is a
/// conservative repaint area): the geometry plus half the stroke, arrow heads only at the
/// ends that have one, and the shadow where it actually falls.
pub fn ink_bounds(o: &Object) -> RectF {
    let st = &o.style;
    let half = if st.has_stroke() { st.stroke_width / 2.0 } else { 0.0 };
    let mut r = match &o.kind {
        // Region effects and text boxes paint inside their rectangle.
        ObjectKind::Blur(_) | ObjectKind::Pixelate(_) | ObjectKind::SmartErase(_) => o.bounds(),
        ObjectKind::Text(_) | ObjectKind::Balloon(_) => o.render_bounds(),
        ObjectKind::Highlight(h) if !h.points.is_empty() => o.bounds().inflate(st.stroke_width / 2.0),
        _ => o.bounds().inflate(half),
    };
    let heads = |r: RectF, h: &ArrowHeads, a: PointF, b: PointF| {
        let reach = h.length(st.stroke_width) * 0.6;
        let mut r = r;
        for (style, at) in [(h.start, a), (h.end, b)] {
            if style != HeadStyle::None {
                r = r.union(&RectF::from_center_size(at, reach * 2.0, reach * 2.0));
            }
        }
        r
    };
    match &o.kind {
        ObjectKind::Arrow(a) => r = heads(r, &a.heads, a.a, a.b),
        ObjectKind::Freehand(f) => {
            if let (Some(h), Some(first), Some(last)) = (&f.arrow, f.points.first(), f.points.last()) {
                r = heads(r, h, *first, *last);
            }
        }
        _ => {}
    }
    if let Some(sh) = &st.shadow {
        r = r.union(&r.translate(sh.dx, sh.dy).inflate(sh.blur * 2.0));
    }
    r
}

fn abs_pad(beyond_image: f32, margin: f32) -> u32 {
    (beyond_image + margin).ceil().clamp(0.0, AUTO_EXPAND_MAX_PAD as f32) as u32
}

impl EditorSession {
    /// Turns canvas auto-expansion on (`Some`) or off (`None`, the default).
    pub fn set_auto_expand(&mut self, auto: Option<AutoExpand>) {
        self.auto_expand = auto;
    }

    /// The auto-expansion setting.
    pub fn auto_expand(&self) -> Option<AutoExpand> {
        self.auto_expand
    }

    /// After a gesture changed `ids`, grows the canvas to hold them, folded into the same
    /// (still open) undo step. Does nothing when auto-expansion is off or no step is open.
    pub(crate) fn auto_expand_objects(&mut self, ids: &[ObjectId]) {
        let Some(auto) = self.auto_expand else { return };
        if !self.history.is_open() {
            return;
        }
        let needed = ids
            .iter()
            .filter_map(|id| self.doc.object(*id))
            .filter(|o| o.visible && !matches!(o.kind, ObjectKind::Spotlight(_) | ObjectKind::Unknown(_)))
            .map(ink_bounds)
            .filter(RectF::is_finite)
            .reduce(|a, b| a.union(&b));
        let Some(needed) = needed else { return };
        let before = self.doc.canvas;
        let Some(padding) =
            expanded_padding(before.padding, self.doc.image_size(), needed, auto.margin)
        else {
            return;
        };
        let mut after = before;
        after.padding = padding;
        if let Some(bg) = auto.background {
            after.background = bg;
        }
        self.history.append_to_open(&mut self.doc, Command::SetCanvas { before, after });
        self.after_change(None, true);
    }

    /// Pads the image by `padding` and fills the new area with the colour of the image's own
    /// edge, so the picture looks extended rather than framed. One undo step.
    pub fn smart_padding(&mut self, padding: Padding) -> Result<(), DocError> {
        self.global_op(|d, _| {
            let c = image_effects::edge_color(d.base()).unwrap_or([255, 255, 255, 255]);
            d.set_padding(padding);
            d.set_background(Fill::solid(Color::rgba(c[0], c[1], c[2], c[3])));
            Ok(())
        })
    }

    /// Applies every effect of `preset` to the base image as one undo step (annotations stay
    /// editable and keep their place on the picture).
    pub fn apply_preset(&mut self, preset: &EffectPreset) -> Result<(), DocError> {
        self.global_op(|d, _| d.apply_preset(preset, &EditorResources))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_grows_only_where_needed_and_never_shrinks() {
        let p0 = Padding::default();
        assert_eq!(expanded_padding(p0, (100, 50), RectF::new(10.0, 10.0, 20.0, 20.0), 16), None);
        let p = expanded_padding(p0, (100, 50), RectF::new(90.0, -5.0, 30.0, 10.0), 16).unwrap();
        assert_eq!(p, Padding { left: 0, top: 21, right: 36, bottom: 0 });
        // Already-padded canvases keep their padding when the object fits.
        let big = Padding::uniform(50);
        assert_eq!(expanded_padding(big, (100, 50), RectF::new(-20.0, -20.0, 5.0, 5.0), 16), None);
        // Absurd geometry is capped.
        let far = expanded_padding(p0, (10, 10), RectF::new(-1e7, 0.0, 1.0, 1.0), 0).unwrap();
        assert_eq!(far.left, AUTO_EXPAND_MAX_PAD);
        assert_eq!(expanded_padding(p0, (10, 10), RectF::new(f32::NAN, 0.0, 1.0, 1.0), 0), None);
    }
}
