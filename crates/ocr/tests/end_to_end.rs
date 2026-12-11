//! Runs the real models. Ignored by default; needs an OCR folder (models, dictionary and
//! the ONNX Runtime library, see docs/OCR.md) and a test image:
//!
//! ```sh
//! KIELBOX_OCR_DIR=/abs/path/to/ocr KIELBOX_OCR_TEST_IMAGE=/abs/path/to/text.png \
//! KIELBOX_OCR_TEST_EXPECT="Hello" cargo test -p ocr --test end_to_end -- --ignored
//! ```
#![cfg(feature = "onnx")]

use ocr::{Rgba, engine::Engine, install};
use std::path::PathBuf;

#[test]
#[ignore = "needs PP-OCR models, ONNX Runtime and KIELBOX_OCR_DIR / KIELBOX_OCR_TEST_IMAGE"]
fn recognises_text_with_real_models() {
    let dir = PathBuf::from(std::env::var_os(install::DIR_ENV).expect("set KIELBOX_OCR_DIR"));
    let image_path =
        std::env::var_os("KIELBOX_OCR_TEST_IMAGE").expect("set KIELBOX_OCR_TEST_IMAGE");
    let found = install::locate(&[dir], install::exe_dir().as_deref()).unwrap();
    let engine = Engine::load(&found).unwrap();
    let img = image::open(&image_path).unwrap().into_rgba8();
    let (w, h) = img.dimensions();
    let started = std::time::Instant::now();
    let result = engine
        .recognize(
            Rgba::new(img.as_raw(), w as usize, h as usize).unwrap(),
            &|| false,
        )
        .unwrap();
    eprintln!("{} lines in {:?}", result.lines.len(), started.elapsed());
    for l in &result.lines {
        eprintln!(
            "row {} {:.3?} {:?} {:?}",
            l.row,
            l.confidence,
            l.text,
            l.bbox.bounds()
        );
    }
    assert_ne!(result.lines.len(), 0, "no text found");
    for l in &result.lines {
        let (x0, y0, x1, y1) = l.bbox.bounds();
        assert!(x0 >= 0. && y0 >= 0. && x1 <= w as f32 && y1 <= h as f32);
        assert!(l.confidence.is_some_and(|c| (0.5..=1.).contains(&c)));
    }
    if let Ok(expect) = std::env::var("KIELBOX_OCR_TEST_EXPECT") {
        let text = result.text();
        assert!(
            text.contains(&expect),
            "{text:?} does not contain {expect:?}"
        );
    }
}
