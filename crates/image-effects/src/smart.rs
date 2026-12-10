//! Content-aware fills: "smart eraser" redaction and edge-coloured padding.
//!
//! Both work from the pixels *around* an area rather than inside it, so blanked-out text
//! blends into the surrounding background instead of leaving an obvious box:
//!
//! * [`SmartFill::Median`] paints the per-channel median of the 1-px ring just outside
//!   the rectangle. It is robust against a few dark text pixels crossing the border.
//! * [`SmartFill::Stretch`] stretches the four border rows/columns inwards and blends them
//!   by inverse distance (a Coons-style patch), which keeps gradients continuous.

use serde::{Deserialize, Serialize};
use image_types::{Frame, Rect};

use crate::{Result, Rgba, check, get_pixel, i32c, region::clip_region};

/// How [`smart_fill`] derives the fill from the surrounding pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartFill {
    /// One flat colour: the median of the surrounding ring.
    #[default]
    Median,
    /// Stretch the border pixels inwards and blend them.
    Stretch,
}

fn median_of(samples: &mut [Rgba]) -> Option<Rgba> {
    if samples.is_empty() {
        return None;
    }
    let mut out = [0u8; 4];
    let mid = samples.len() / 2;
    for (c, slot) in out.iter_mut().enumerate() {
        samples.sort_unstable_by_key(|p| p[c]);
        *slot = samples[mid][c];
    }
    Some(out)
}

/// The pixels of the 1-px ring just outside `r` that lie inside the frame.
fn ring(frame: &Frame, r: Rect) -> Vec<Rgba> {
    let (w, h) = (i32c(frame.width()), i32c(frame.height()));
    let inside = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h;
    let (x0, y0) = (r.x - 1, r.y - 1);
    let (x1, y1) = (r.x.saturating_add(i32c(r.width)), r.y.saturating_add(i32c(r.height)));
    let mut out = Vec::new();
    for x in x0..=x1 {
        for y in [y0, y1] {
            if inside(x, y) {
                out.push(get_pixel(frame, x, y));
            }
        }
    }
    for y in r.y..y1 {
        for x in [x0, x1] {
            if inside(x, y) {
                out.push(get_pixel(frame, x, y));
            }
        }
    }
    out
}

/// The per-channel median colour of the ring of pixels just outside `rect` (clipped to the
/// frame). When the rectangle covers the whole frame the frame's own outer border is used.
/// `None` only for an empty frame.
pub fn border_color(frame: &Frame, rect: Rect) -> Option<Rgba> {
    let mut samples = ring(frame, rect);
    if samples.is_empty() {
        let full = clip_region(frame.width(), frame.height(), None)?;
        samples = ring(frame, full.inflate(-1));
    }
    median_of(&mut samples)
}

/// The per-channel median of the image's outermost pixels: the colour "smart padding"
/// extends the picture with. `None` for an empty frame.
pub fn edge_color(frame: &Frame) -> Option<Rgba> {
    let full = clip_region(frame.width(), frame.height(), None)?;
    let mut samples = ring(frame, full.inflate(-1));
    median_of(&mut samples)
}

/// Covers `rect` (frame-local, clipped) with colour taken from around it. A no-op when the
/// rectangle misses the frame.
pub fn smart_fill(frame: &mut Frame, rect: Rect, mode: SmartFill) -> Result<()> {
    check(frame)?;
    let Some(r) = clip_region(frame.width(), frame.height(), Some(rect)) else { return Ok(()) };
    let Some(flat) = border_color(frame, r) else { return Ok(()) };
    let (w, h) = (i32c(frame.width()), i32c(frame.height()));
    let (x1, y1) = (r.x + i32c(r.width), r.y + i32c(r.height));
    // Border samples per side, `None` where that side touches the frame edge.
    let side = |present: bool, f: &dyn Fn(i32) -> Rgba, from: i32, to: i32| -> Option<Vec<Rgba>> {
        present.then(|| (from..to).map(f).collect())
    };
    let top = side(r.y > 0, &|x| get_pixel(frame, x, r.y - 1), r.x, x1);
    let bottom = side(y1 < h, &|x| get_pixel(frame, x, y1), r.x, x1);
    let left = side(r.x > 0, &|y| get_pixel(frame, r.x - 1, y), r.y, y1);
    let right = side(x1 < w, &|y| get_pixel(frame, x1, y), r.y, y1);
    let stride = frame.stride();
    let data = frame.data_mut();
    for y in r.y..y1 {
        let (iy, row) = ((y - r.y) as usize, y as usize * stride);
        for x in r.x..x1 {
            let ix = (x - r.x) as usize;
            let px = match mode {
                SmartFill::Median => flat,
                SmartFill::Stretch => {
                    // Distance (in pixels) from this pixel to each sampled border.
                    let cands = [
                        (top.as_ref().map(|t| t[ix]), (y - r.y + 1) as f32),
                        (bottom.as_ref().map(|b| b[ix]), (y1 - y) as f32),
                        (left.as_ref().map(|l| l[iy]), (x - r.x + 1) as f32),
                        (right.as_ref().map(|rr| rr[iy]), (x1 - x) as f32),
                    ];
                    let mut acc = [0f32; 4];
                    let mut wsum = 0f32;
                    for (p, d) in cands {
                        if let Some(p) = p {
                            let wgt = 1.0 / (d * d);
                            for c in 0..4 {
                                acc[c] += f32::from(p[c]) * wgt;
                            }
                            wsum += wgt;
                        }
                    }
                    if wsum > 0.0 {
                        acc.map(|v| (v / wsum).round().clamp(0.0, 255.0) as u8)
                    } else {
                        flat
                    }
                }
            };
            let i = row + x as usize * 4;
            data[i..i + 4].copy_from_slice(&px);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{solid_frame, testutil::px};

    fn put(f: &mut Frame, x: u32, y: u32, p: Rgba) {
        let i = y as usize * f.stride() + x as usize * 4;
        f.data_mut()[i..i + 4].copy_from_slice(&p);
    }

    #[test]
    fn median_fill_removes_text_on_a_flat_background() {
        let bg = [240, 240, 230, 255];
        let mut f = solid_frame(20, 10, bg);
        // "Text" inside the rect plus one dark pixel that crosses the border ring.
        for x in 5..12 {
            put(&mut f, x, 4, [0, 0, 0, 255]);
        }
        put(&mut f, 4, 4, [0, 0, 0, 255]);
        smart_fill(&mut f, Rect::new(5, 3, 7, 3), SmartFill::Median).unwrap();
        for x in 5..12 {
            assert_eq!(px(&f, x, 4), bg);
        }
        assert_eq!(px(&f, 4, 4), [0, 0, 0, 255], "outside the rect is untouched");
    }

    #[test]
    fn stretch_fill_continues_a_gradient() {
        let mut f = solid_frame(10, 3, [0; 4]);
        for y in 0..3 {
            for x in 0..10u32 {
                put(&mut f, x, y, [(x * 25) as u8, 0, 0, 255]);
            }
        }
        smart_fill(&mut f, Rect::new(3, 0, 4, 3), SmartFill::Stretch).unwrap();
        let reds: Vec<u8> = (2..8).map(|x| px(&f, x, 1)[0]).collect();
        assert!(reds.windows(2).all(|w| w[0] <= w[1]), "monotone: {reds:?}");
        assert!(reds[1] > reds[0] && reds[4] < reds[5]);
    }

    #[test]
    fn whole_frame_and_degenerate_inputs() {
        let mut f = solid_frame(4, 4, [9, 9, 9, 255]);
        smart_fill(&mut f, Rect::new(-5, -5, 50, 50), SmartFill::Stretch).unwrap();
        assert_eq!(px(&f, 2, 2), [9, 9, 9, 255]);
        smart_fill(&mut f, Rect::new(40, 40, 5, 5), SmartFill::Median).unwrap();
        let mut e = solid_frame(0, 0, [0; 4]);
        smart_fill(&mut e, Rect::new(0, 0, 5, 5), SmartFill::Median).unwrap();
        let mut one = solid_frame(1, 1, [1, 2, 3, 4]);
        smart_fill(&mut one, Rect::new(0, 0, 1, 1), SmartFill::Stretch).unwrap();
        assert_eq!(px(&one, 0, 0), [1, 2, 3, 4]);
        assert_eq!(edge_color(&solid_frame(0, 3, [0; 4])), None);
    }

    #[test]
    fn edge_color_is_the_border_median() {
        let mut f = solid_frame(6, 6, [10, 20, 30, 255]);
        put(&mut f, 0, 0, [255, 255, 255, 255]);
        put(&mut f, 3, 3, [255, 0, 0, 255]);
        assert_eq!(edge_color(&f), Some([10, 20, 30, 255]));
        assert_eq!(border_color(&f, Rect::new(2, 2, 2, 2)), Some([10, 20, 30, 255]));
    }
}
