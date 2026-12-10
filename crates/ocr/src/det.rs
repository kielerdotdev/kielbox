//! Text detection: input tensor preparation and DB (differentiable binarisation)
//! post-processing, following PaddleOCR's `DetResizeForTest` and `DBPostProcess`.

use crate::{
    Rgba, Tensor,
    geometry::{Point, Quad, RotatedRect},
};

/// ImageNet statistics applied to BGR channels, as PaddleOCR does.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetConfig {
    /// Images whose short side is smaller are scaled up to it. Screenshots are kept at
    /// their own scale: upscaling (RapidOCR's 736 default) splits words of small UI
    /// text into separate boxes.
    pub min_side: usize,
    /// The long side is capped to bound memory and time.
    pub max_side: usize,
    /// Probability above which a pixel is text.
    pub thresh: f32,
    /// Minimum mean probability inside a box.
    pub box_thresh: f32,
    /// Box growth: distance = area × ratio / perimeter.
    pub unclip_ratio: f32,
    /// Boxes with a shorter side (map pixels) are dropped.
    pub min_size: f32,
    pub max_candidates: usize,
}

impl Default for DetConfig {
    fn default() -> Self {
        Self {
            min_side: 32,
            max_side: 2400,
            thresh: 0.3,
            box_thresh: 0.5,
            unclip_ratio: 1.6,
            min_size: 3.,
            max_candidates: 1000,
        }
    }
}

/// Network input size: both sides a multiple of 32, at least 32.
pub fn input_size(width: usize, height: usize, cfg: &DetConfig) -> (usize, usize) {
    let (w, h) = (width as f32, height as f32);
    let mut ratio = 1f32;
    let short = w.min(h);
    if short < cfg.min_side as f32 {
        ratio = cfg.min_side as f32 / short;
    }
    let long = w.max(h) * ratio;
    if long > cfg.max_side as f32 {
        ratio *= cfg.max_side as f32 / long;
    }
    let round32 = |v: f32| (((v / 32.).round() as usize) * 32).max(32);
    (round32(w * ratio), round32(h * ratio))
}

/// Resizes (bilinear) and normalises to a `[1, 3, H, W]` BGR tensor.
pub fn preprocess(img: &Rgba<'_>, cfg: &DetConfig) -> Tensor {
    let (tw, th) = input_size(img.width, img.height, cfg);
    let sx = img.width as f32 / tw as f32;
    let sy = img.height as f32 / th as f32;
    let plane = tw * th;
    let mut data = vec![0f32; plane * 3];
    for y in 0..th {
        let fy = (y as f32 + 0.5) * sy - 0.5;
        for x in 0..tw {
            let fx = (x as f32 + 0.5) * sx - 0.5;
            for (out_c, src_c) in [2usize, 1, 0].into_iter().enumerate() {
                let v = img.sample(fx, fy, src_c) / 255.;
                data[out_c * plane + y * tw + x] = (v - MEAN[out_c]) / STD[out_c];
            }
        }
    }
    Tensor {
        width: tw,
        height: th,
        data,
    }
}

/// A detected text region in source-image coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextBox {
    pub quad: Quad,
    pub score: f32,
}

/// DB post-processing of a `map_w × map_h` probability map into boxes scaled to the
/// `src_w × src_h` source image.
pub fn postprocess(
    prob: &[f32],
    map_w: usize,
    map_h: usize,
    src_w: usize,
    src_h: usize,
    cfg: &DetConfig,
) -> Vec<TextBox> {
    assert_eq!(prob.len(), map_w * map_h, "probability map size");
    let mut out = vec![];
    let sx = src_w as f32 / map_w as f32;
    let sy = src_h as f32 / map_h as f32;
    for region in components(prob, map_w, map_h, cfg.thresh)
        .into_iter()
        .take(cfg.max_candidates)
    {
        let Some(rect) = RotatedRect::min_area(&region) else {
            continue;
        };
        if rect.short_side() < cfg.min_size {
            continue;
        }
        let quad = rect.quad();
        let score = box_score(prob, map_w, map_h, &quad);
        if score < cfg.box_thresh {
            continue;
        }
        let perimeter = quad.perimeter();
        if perimeter <= 0. {
            continue;
        }
        let grown = rect.grown(quad.area() * cfg.unclip_ratio / perimeter);
        if grown.short_side() < cfg.min_size + 2. {
            continue;
        }
        let mut q = grown.quad();
        for p in &mut q.0 {
            *p = Point::new(
                (p.x * sx).round().clamp(0., src_w as f32),
                (p.y * sy).round().clamp(0., src_h as f32),
            );
        }
        let (w, h) = q.edge_size();
        if w <= 3. || h <= 3. {
            continue;
        }
        out.push(TextBox { quad: q, score });
    }
    out
}

/// 8-connected regions above `thresh`. Each region is returned as the outline points
/// (first and last pixel of every row run, both pixel edges) that bound it, which is
/// enough for its convex hull.
fn components(prob: &[f32], w: usize, h: usize, thresh: f32) -> Vec<Vec<Point>> {
    let mut seen = vec![false; prob.len()];
    let mut regions = vec![];
    let mut stack = vec![];
    for start in 0..prob.len() {
        if seen[start] || prob[start] <= thresh {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        // Per-row horizontal extent of this region.
        let mut rows = std::collections::BTreeMap::<usize, (usize, usize)>::new();
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            let e = rows.entry(y).or_insert((x, x));
            e.0 = e.0.min(x);
            e.1 = e.1.max(x);
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let n = ny * w + nx;
                    if !seen[n] && prob[n] > thresh {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        // OpenCV contours run through pixel centres; using them keeps box sizes in line
        // with PaddleOCR's thresholds.
        let mut pts = Vec::with_capacity(rows.len() * 2);
        for (&y, &(x0, x1)) in &rows {
            pts.push(Point::new(x0 as f32, y as f32));
            pts.push(Point::new(x1 as f32, y as f32));
        }
        regions.push(pts);
    }
    regions
}

/// Mean probability over map pixels whose centre lies inside `quad` ("fast" score).
fn box_score(prob: &[f32], w: usize, h: usize, quad: &Quad) -> f32 {
    let (x0, y0, x1, y1) = quad.bounds();
    let xs = (x0.floor().max(0.) as usize)..=(x1.ceil().min((w - 1) as f32) as usize);
    let ys = (y0.floor().max(0.) as usize)..=(y1.ceil().min((h - 1) as f32) as usize);
    let (mut sum, mut n) = (0f64, 0usize);
    for y in ys {
        for x in xs.clone() {
            if quad.contains(Point::new(x as f32, y as f32)) {
                sum += f64::from(prob[y * w + x]);
                n += 1;
            }
        }
    }
    if n == 0 { 0. } else { (sum / n as f64) as f32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A probability map with filled rectangles `(x, y, w, h, p)`.
    fn map(w: usize, h: usize, rects: &[(usize, usize, usize, usize, f32)]) -> Vec<f32> {
        let mut m = vec![0.; w * h];
        for &(rx, ry, rw, rh, p) in rects {
            for y in ry..ry + rh {
                for x in rx..rx + rw {
                    m[y * w + x] = p;
                }
            }
        }
        m
    }

    #[test]
    fn input_size_is_a_multiple_of_32_and_bounded() {
        let cfg = DetConfig::default();
        assert_eq!(input_size(1920, 1080, &cfg), (1920, 1088));
        // Screenshot-sized images keep their scale; tiny ones are scaled up.
        assert_eq!(input_size(900, 260, &cfg), (896, 256));
        assert_eq!(input_size(40, 16, &cfg), (96, 32));
        // Long side is capped.
        let (w, h) = input_size(10_000, 800, &cfg);
        assert!(w <= 2400 + 16 && h >= 32 && w % 32 == 0 && h % 32 == 0);
        assert_eq!(
            input_size(1, 1, &DetConfig { min_side: 1, ..cfg }),
            (32, 32)
        );
    }

    #[test]
    fn preprocess_normalises_bgr_planes() {
        // One red pixel: R = 255 goes to the third (R) plane of BGR.
        let img = Rgba::new(&[255, 0, 0, 255], 1, 1).unwrap();
        let cfg = DetConfig {
            min_side: 1,
            ..Default::default()
        };
        let t = preprocess(&img, &cfg);
        assert_eq!(t.shape(), [1, 3, 32, 32]);
        let plane = 32 * 32;
        assert!((t.data[0] - (0. - MEAN[0]) / STD[0]).abs() < 1e-5);
        assert!((t.data[2 * plane] - (1. - MEAN[2]) / STD[2]).abs() < 1e-5);
    }

    #[test]
    fn db_finds_separate_boxes_scaled_to_source() {
        let cfg = DetConfig::default();
        let m = map(64, 32, &[(4, 4, 20, 6, 0.9), (30, 20, 30, 8, 0.8)]);
        let mut boxes = postprocess(&m, 64, 32, 128, 64, &cfg);
        boxes.sort_by(|a, b| a.quad.0[0].x.total_cmp(&b.quad.0[0].x));
        assert_eq!(boxes.len(), 2);
        let (x0, y0, x1, y1) = boxes[0].quad.bounds();
        // Region spans map x 4..=23, y 4..=9 (centres); unclip grows it by
        // area × 1.6 / perimeter = 19 × 5 × 1.6 / 48 ≈ 3.17; then ×2 to source.
        assert!((x0 - 2. * (4. - 3.17)).abs() <= 1.5, "{x0}");
        assert!((x1 - 2. * (23. + 3.17)).abs() <= 1.5, "{x1}");
        assert!((y0 - 2. * (4. - 3.17)).abs() <= 1.5, "{y0}");
        assert!((y1 - 2. * (9. + 3.17)).abs() <= 1.5, "{y1}");
        assert!((boxes[0].score - 0.9).abs() < 1e-4);
        assert!((boxes[1].score - 0.8).abs() < 1e-4);
    }

    #[test]
    fn db_drops_weak_tiny_and_below_threshold_regions() {
        let cfg = DetConfig::default();
        // Above thresh but mean below box_thresh; a 2-pixel-high sliver; a 0.2 region.
        let m = map(
            64,
            32,
            &[
                (2, 2, 20, 6, 0.4),
                (30, 2, 20, 2, 0.95),
                (2, 20, 20, 6, 0.2),
            ],
        );
        assert_eq!(postprocess(&m, 64, 32, 64, 32, &cfg), vec![]);
    }

    #[test]
    fn db_boxes_are_clipped_to_the_image() {
        let cfg = DetConfig::default();
        let m = map(32, 32, &[(0, 0, 32, 8, 0.9)]);
        let boxes = postprocess(&m, 32, 32, 32, 32, &cfg);
        assert_eq!(boxes.len(), 1);
        let (x0, y0, x1, _) = boxes[0].quad.bounds();
        assert!(x0 >= 0. && y0 >= 0. && x1 <= 32.);
    }

    #[test]
    fn db_handles_rotated_text() {
        // A diagonal band: pixels with |x - y| <= 4 on a 40 × 40 map, inside a
        // 4..36 window.
        let (w, h) = (40, 40);
        let mut m = vec![0.; w * h];
        for y in 4..36 {
            for x in 4usize..36 {
                if x.abs_diff(y) <= 4 {
                    m[y * w + x] = 0.9;
                }
            }
        }
        let boxes = postprocess(&m, w, h, w, h, &DetConfig::default());
        assert_eq!(boxes.len(), 1);
        let q = boxes[0].quad;
        let (a, b) = q.edge_size();
        assert!(a.max(b) > 2. * a.min(b), "{a} × {b}");
        // The edges run at 45°, not axis-aligned.
        let [p, r, ..] = q.0;
        assert!(
            (((r.y - p.y) / (r.x - p.x)).abs() - 1.).abs() < 0.2,
            "{q:?}"
        );
    }
}
