//! Offline OCR with PaddleOCR (PP-OCR) detection and recognition models in ONNX format.
//!
//! The pipeline is: [`det`] (resize, normalise, DB post-processing into rotated boxes),
//! [`rec`] (crop each box, recognise, CTC greedy decode with a [`dict::Dictionary`]) and
//! [`order`] (reading order into rows). Those modules are pure Rust and are tested with
//! synthetic tensors. The ONNX Runtime part lives in `engine` (feature `onnx`), which
//! loads the runtime library dynamically from an absolute path found by [`install`].
//! The app runs without the runtime or the models; OCR then reports
//! [`OcrError::NotInstalled`].
#![allow(clippy::doc_markdown)] // PaddleOCR, OpenCV and model names read as prose.

pub mod det;
pub mod dict;
#[cfg(feature = "onnx")]
pub mod engine;
pub mod geometry;
pub mod install;
pub mod order;
pub mod rec;

pub use geometry::{Point, Quad};

/// One recognised text box, in source-image pixel coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    pub text: String,
    /// Corners in reading order: top-left, top-right, bottom-right, bottom-left.
    pub bbox: Quad,
    /// Mean per-character probability in `0..=1`; `None` when the engine reports none.
    pub confidence: Option<f32>,
    /// Index of the visual row this box belongs to; boxes of a row share it and are
    /// ordered left to right.
    pub row: usize,
}

/// Lines in reading order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
}

impl OcrResult {
    /// Plain text: boxes of a row joined by a space, rows by a newline.
    pub fn text(&self) -> String {
        join_lines(&self.lines)
    }
}

/// Joins lines in reading order: boxes of a row with a space, rows with a newline.
pub fn join_lines(lines: &[OcrLine]) -> String {
    let mut out = String::new();
    let mut row = None;
    for line in lines {
        match row {
            Some(r) if r == line.row => out.push(' '),
            Some(_) => out.push('\n'),
            None => {}
        }
        row = Some(line.row);
        out.push_str(&line.text);
    }
    out
}

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    /// Models or the runtime library are missing. The message says what was looked for.
    #[error("OCR engine not installed: {0}")]
    NotInstalled(String),
    /// The runtime library exists but could not be loaded or is too old.
    #[error("ONNX Runtime could not be loaded: {0}")]
    Runtime(String),
    /// A model or dictionary is unreadable or does not match the pipeline.
    #[error("OCR model error: {0}")]
    Model(String),
    #[error("Invalid image: {0}")]
    Image(String),
    #[error("Cancelled")]
    Cancelled,
}

/// RGBA8 pixels, row-major, no padding.
#[derive(Clone, Copy, Debug)]
pub struct Rgba<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
}

impl<'a> Rgba<'a> {
    pub fn new(data: &'a [u8], width: usize, height: usize) -> Result<Self, OcrError> {
        if width == 0 || height == 0 {
            return Err(OcrError::Image("empty image".into()));
        }
        if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(data.len()) {
            return Err(OcrError::Image(format!(
                "{} bytes for {width} × {height} RGBA",
                data.len()
            )));
        }
        Ok(Self {
            data,
            width,
            height,
        })
    }

    /// Bilinear sample of channel `c` at continuous pixel-index coordinates (pixel
    /// centres are integers). Edges are replicated.
    pub(crate) fn sample(&self, x: f32, y: f32, c: usize) -> f32 {
        let max_x = (self.width - 1) as f32;
        let max_y = (self.height - 1) as f32;
        let x = x.clamp(0., max_x);
        let y = y.clamp(0., max_y);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let px = |x: usize, y: usize| f32::from(self.data[(y * self.width + x) * 4 + c]);
        let top = px(x0, y0) * (1. - fx) + px(x1, y0) * fx;
        let bottom = px(x0, y1) * (1. - fx) + px(x1, y1) * fx;
        top * (1. - fy) + bottom * fy
    }
}

/// Planar f32 tensor of shape `[1, 3, height, width]`, channels in **BGR** order
/// (PaddleOCR models are trained on OpenCV BGR images).
#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    pub width: usize,
    pub height: usize,
    pub data: Vec<f32>,
}

impl Tensor {
    pub fn shape(&self) -> [usize; 4] {
        [1, 3, self.height, self.width]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, row: usize) -> OcrLine {
        OcrLine {
            text: text.into(),
            bbox: Quad::default(),
            confidence: Some(1.),
            row,
        }
    }

    #[test]
    fn joined_text_uses_rows() {
        let r = OcrResult {
            lines: vec![line("a", 0), line("b", 0), line("c", 1)],
        };
        assert_eq!(r.text(), "a b\nc");
        assert_eq!(OcrResult::default().text(), "");
    }

    #[test]
    fn image_size_is_checked_and_sampling_replicates_edges() {
        assert!(Rgba::new(&[0; 7], 1, 2).is_err());
        assert!(Rgba::new(&[], 0, 0).is_err());
        let data = [0, 0, 0, 255, 100, 0, 0, 255];
        let img = Rgba::new(&data, 2, 1).unwrap();
        assert!((img.sample(0.5, 0., 0) - 50.).abs() < 1e-4);
        assert!((img.sample(-3., 9., 0) - 0.).abs() < 1e-4);
        assert!((img.sample(5., 0., 0) - 100.).abs() < 1e-4);
    }
}
