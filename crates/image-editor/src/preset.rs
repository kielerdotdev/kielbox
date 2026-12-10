//! Effect presets with the editor's text renderer: what workflows and the editor use to run
//! an [`EffectPreset`] (including text watermarks, which need the bundled font).

use image_effects::{
    EffectPreset, EffectResources, FxError, Placed, TextWatermark, load_image_file,
};
use image_types::Frame;

use crate::{
    doc::{Canvas, Document},
    geom::{Color, RectF},
    object::{FontSpec, Object, ObjectId, ObjectKind, TextContent, TextOutline, TextShape},
    render::{RenderOptions, render, with_text_engine},
    session::sync_text_rect,
    style::{Fill, Style},
};

/// [`EffectResources`] backed by the editor: text watermarks are shaped with the bundled
/// font, watermark images are read from disk.
#[derive(Debug, Clone, Copy, Default)]
pub struct EditorResources;

fn color(c: [u8; 4]) -> Color {
    Color::rgba(c[0], c[1], c[2], c[3])
}

impl EffectResources for EditorResources {
    fn text_image(&self, mark: &TextWatermark) -> image_effects::Result<Frame> {
        text_watermark_frame(mark)
    }

    fn load_image(&self, path: &str) -> image_effects::Result<Frame> {
        load_image_file(path)
    }
}

/// Largest text watermark bitmap edge, so a typo'd font size cannot allocate gigabytes.
const MAX_MARK_EDGE: f32 = 8192.0;

/// Rasterises a text watermark at its natural size on a transparent background.
pub fn text_watermark_frame(mark: &TextWatermark) -> image_effects::Result<Frame> {
    if !mark.size.is_finite() {
        return Err(FxError::NotFinite("size"));
    }
    let size = mark.size.clamp(4.0, 1024.0);
    let outline_w = mark.outline.map_or(0.0, |_| (size / 12.0).max(1.0));
    let content = TextContent {
        text: mark.text.clone(),
        font: FontSpec { size, bold: mark.bold, ..FontSpec::default() },
        color: color(mark.color),
        outline: mark.outline.map(|c| TextOutline { color: color(c), width: outline_w }),
        background: mark.background.map(color),
        padding: if mark.background.is_some() { size * 0.3 } else { 0.0 },
        ..TextContent::default()
    };
    // Room for the outline and anti-aliasing fringe outside the text box.
    let margin = (outline_w + 2.0).ceil();
    let mut obj = Object::new(
        ObjectId(1),
        Style { stroke_width: 0.0, ..Style::default() },
        ObjectKind::Text(TextShape {
            rect: RectF::new(margin, margin, 0.0, 0.0),
            auto_width: true,
            content,
            ..TextShape::default()
        }),
    );
    with_text_engine(|engine| sync_text_rect(&mut obj, engine));
    let b = obj.bounds();
    let w = (b.w + 2.0 * margin).ceil().clamp(1.0, MAX_MARK_EDGE) as u32;
    let h = (b.h + 2.0 * margin).ceil().clamp(1.0, MAX_MARK_EDGE) as u32;
    let mut doc = Document::new(image_effects::solid_frame(w, h, [0; 4]))
        .map_err(|e| FxError::Resource(e.to_string()))?;
    doc.canvas = Canvas { background: Fill::None, ..Canvas::default() };
    doc.insert_object(0, obj);
    Ok(render(&doc, &RenderOptions::default()))
}

/// Applies `preset` to a frame with [`EditorResources`] (the entry point for workflows).
pub fn apply_preset(frame: &Frame, preset: &EffectPreset) -> image_effects::Result<Placed> {
    let rgba;
    let frame = if frame.format() == image_types::PixelFormat::Rgba8
        && frame.color_space() == image_types::ColorSpace::Srgb
    {
        frame
    } else {
        rgba = frame.clone().into_rgba8().map_err(|e| FxError::Resource(e.to_string()))?;
        &rgba
    };
    preset.apply(frame, &EditorResources)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image_effects::{Anchor, Effect, WatermarkPlacement, get_pixel};

    #[test]
    fn text_watermark_has_ink_and_transparent_surroundings() {
        let f = text_watermark_frame(&TextWatermark {
            text: "Kielbox".into(),
            size: 20.0,
            outline: None,
            ..TextWatermark::default()
        })
        .unwrap();
        assert!(f.width() > 40 && f.height() >= 20, "{}x{}", f.width(), f.height());
        assert_eq!(get_pixel(&f, 0, 0)[3], 0);
        let ink = (0..f.height())
            .flat_map(|y| f.row(y).chunks_exact(4).map(|p| p[3]).collect::<Vec<_>>())
            .filter(|a| *a > 128)
            .count();
        assert!(ink > 20, "glyph pixels drawn: {ink}");
        let huge = text_watermark_frame(&TextWatermark {
            text: "x".into(),
            size: f32::INFINITY,
            ..TextWatermark::default()
        });
        assert!(huge.is_err());
    }

    #[test]
    fn preset_with_text_watermark_marks_the_anchored_corner_only() {
        let src = image_effects::solid_frame(200, 100, [0, 0, 0, 255]);
        let preset = EffectPreset::new(
            "mark",
            vec![Effect::TextWatermark(TextWatermark {
                text: "WM".into(),
                size: 24.0,
                color: [255, 255, 255, 255],
                outline: None,
                placement: WatermarkPlacement {
                    anchor: Anchor::BottomRight,
                    offset_x: 4,
                    offset_y: 4,
                    opacity: 1.0,
                    scale: 1.0,
                },
                ..TextWatermark::default()
            })],
        );
        let out = apply_preset(&src, &preset).unwrap().frame;
        assert_eq!(out.size(), src.size());
        let bright = |x0: u32, x1: u32, y0: u32, y1: u32| {
            (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| get_pixel(&out, x as i32, y as i32)[0] > 128)
                .count()
        };
        assert!(bright(120, 200, 50, 100) > 20, "bottom-right has the mark");
        assert_eq!(bright(0, 100, 0, 50), 0, "top-left untouched");
    }
}
