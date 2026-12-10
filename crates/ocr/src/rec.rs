//! Text recognition: crop and straighten a detected box into the model's input, and
//! CTC greedy decoding of the output, following PaddleOCR's `get_rotate_crop_image`,
//! `resize_norm_img` and `CTCLabelDecode`.

use crate::{Quad, Rgba, Tensor, dict::Dictionary};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecConfig {
    /// Model input height (48 for PP-OCRv3 and later, 32 for v2).
    pub height: usize,
    /// Inputs narrower than this are zero-padded (in normalised space) to it.
    pub min_width: usize,
    /// Upper bound for very long boxes.
    pub max_width: usize,
    /// Recognitions with a lower mean probability are dropped.
    pub min_score: f32,
}

impl Default for RecConfig {
    fn default() -> Self {
        Self {
            height: 48,
            min_width: 320,
            max_width: 3200,
            min_score: 0.5,
        }
    }
}

/// The box as it should be read: boxes at least 1.5 times taller than wide are treated
/// as vertical text and turned a quarter counter-clockwise, like PaddleOCR.
pub fn reading_quad(quad: &Quad) -> Quad {
    let (w, h) = quad.edge_size();
    if w > 0. && h / w >= 1.5 {
        quad.rotated_ccw()
    } else {
        *quad
    }
}

/// Samples the box straight out of the source image and resizes it to the model
/// height, keeping its aspect ratio, into a `[1, 3, height, W]` BGR tensor normalised to
/// `-1..1`. Returns `None` for degenerate boxes.
pub fn preprocess(img: &Rgba<'_>, quad: &Quad, cfg: &RecConfig) -> Option<Tensor> {
    let q = reading_quad(quad);
    let (cw, ch) = q.edge_size();
    if cw < 1. || ch < 1. {
        return None;
    }
    let target_h = cfg.height;
    let content_w = ((target_h as f32 * cw / ch).ceil() as usize).clamp(1, cfg.max_width);
    let width = content_w.max(cfg.min_width);
    let [p0, p1, _, p3] = q.0;
    let plane = width * target_h;
    let mut data = vec![0f32; plane * 3];
    for y in 0..target_h {
        let t = (y as f32 + 0.5) / target_h as f32;
        for x in 0..content_w {
            let s = (x as f32 + 0.5) / content_w as f32;
            // Box coordinates are pixel edges; sampling uses pixel centres.
            let px = p0.x + s * (p1.x - p0.x) + t * (p3.x - p0.x) - 0.5;
            let py = p0.y + s * (p1.y - p0.y) + t * (p3.y - p0.y) - 0.5;
            for (out_c, src_c) in [2usize, 1, 0].into_iter().enumerate() {
                let v = img.sample(px, py, src_c) / 255.;
                data[out_c * plane + y * width + x] = (v - 0.5) / 0.5;
            }
        }
    }
    Some(Tensor {
        width,
        height: target_h,
        data,
    })
}

/// CTC greedy decode of `steps × classes` probabilities: the best class per step,
/// repeats collapsed, blanks (class 0) removed. The score is the mean probability of
/// the kept characters (0 when nothing is kept).
pub fn ctc_decode(probs: &[f32], classes: usize, dict: &Dictionary) -> (String, f32) {
    let mut text = String::new();
    let (mut sum, mut kept) = (0f32, 0usize);
    let mut prev = None;
    for step in probs.chunks_exact(classes) {
        let (best, p) = step
            .iter()
            .copied()
            .enumerate()
            .fold(
                (0, f32::MIN),
                |acc, (i, p)| if p > acc.1 { (i, p) } else { acc },
            );
        if prev != Some(best)
            && let Some(c) = dict.get(best)
        {
            text.push_str(c);
            sum += p;
            kept += 1;
        }
        prev = Some(best);
    }
    let score = if kept == 0 { 0. } else { sum / kept as f32 };
    (text, score)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Point;

    fn dict() -> Dictionary {
        Dictionary::parse("a\nb\nc")
            .unwrap()
            .for_classes(5)
            .unwrap()
    }

    /// One-hot-ish steps: `classes` per step, `hot` gets `p`, the rest share the remainder.
    fn steps(seq: &[(usize, f32)], classes: usize) -> Vec<f32> {
        seq.iter()
            .flat_map(|&(hot, p)| {
                (0..classes).map(move |i| {
                    if i == hot {
                        p
                    } else {
                        (1. - p) / (classes - 1) as f32
                    }
                })
            })
            .collect()
    }

    #[test]
    fn ctc_collapses_repeats_and_blanks() {
        // a a _ a b b _ _ c space
        let p = steps(
            &[
                (1, 0.9),
                (1, 0.8),
                (0, 0.9),
                (1, 0.7),
                (2, 0.6),
                (2, 0.9),
                (0, 0.9),
                (0, 0.9),
                (3, 0.5),
                (4, 0.9),
            ],
            5,
        );
        let (text, score) = ctc_decode(&p, 5, &dict());
        assert_eq!(text, "aabc ");
        // Kept: first a (0.9), a after blank (0.7), first b (0.6), c (0.5), space (0.9).
        assert!(
            (score - (0.9 + 0.7 + 0.6 + 0.5 + 0.9) / 5.).abs() < 1e-5,
            "{score}"
        );
    }

    #[test]
    fn ctc_of_blanks_is_empty_with_zero_score() {
        let (text, score) = ctc_decode(&steps(&[(0, 0.99); 6], 5), 5, &dict());
        assert_eq!((text.as_str(), score), ("", 0.));
        assert_eq!(ctc_decode(&[], 5, &dict()).0, "");
    }

    #[test]
    fn crops_keep_aspect_and_pad_to_minimum_width() {
        // 100 × 20 white image with a black left half.
        let (w, h) = (100, 20);
        let mut px = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..50 {
                px[(y * w + x) * 4..][..3].fill(0);
            }
        }
        let img = Rgba::new(&px, w, h).unwrap();
        let cfg = RecConfig::default();
        let t = preprocess(&img, &Quad::from_rect(0., 0., 100., 20.), &cfg).unwrap();
        assert_eq!(t.shape(), [1, 3, 48, 320]);
        // Content is 48 × 100/20 = 240 wide: left half black (-1), right half white (1),
        // then zero padding.
        assert!((t.data[10] + 1.).abs() < 1e-4);
        assert!((t.data[230] - 1.).abs() < 1e-4);
        assert_eq!(t.data[300], 0.);
        let wide = preprocess(&img, &Quad::from_rect(0., 0., 100., 2.), &cfg).unwrap();
        assert_eq!(wide.width, 2400);
        assert!(preprocess(&img, &Quad::from_rect(0., 0., 0.5, 10.), &cfg).is_none());
    }

    #[test]
    fn tall_boxes_are_read_rotated() {
        let tall = Quad::from_rect(0., 0., 10., 40.);
        let r = reading_quad(&tall);
        assert_eq!(r.0[0], Point::new(10., 0.));
        assert_eq!(r.edge_size(), (40., 10.));
        let square = Quad::from_rect(0., 0., 10., 14.);
        assert_eq!(reading_quad(&square), square);
    }
}
