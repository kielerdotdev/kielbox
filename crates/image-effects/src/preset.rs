//! Named, ordered effect chains ("presets") that users save once and reuse in the editor
//! and in workflows.

use serde::{Deserialize, Serialize};
use image_types::{Frame, Point};

use crate::{Effect, EffectResources, Placed, Result, resize::tight_copy};

/// A named list of effects applied in order to the whole image.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectPreset {
    /// Display name; presets are looked up by it (case-insensitively).
    pub name: String,
    /// Effects, first applied first.
    pub effects: Vec<Effect>,
}

impl EffectPreset {
    /// A preset with the given name and effects.
    pub fn new(name: impl Into<String>, effects: Vec<Effect>) -> Self {
        Self { name: name.into(), effects }
    }

    /// `true` when any effect can change the image size.
    pub fn changes_size(&self) -> bool {
        self.effects.iter().any(Effect::changes_size)
    }

    /// Applies every effect in order. [`Placed::origin`] is where the input's top-left pixel
    /// ends up in the result (the sum of each step's shift), so callers can move annotations.
    pub fn apply(&self, frame: &Frame, res: &dyn EffectResources) -> Result<Placed> {
        let mut cur = Placed { frame: tight_copy(frame), origin: Point::new(0, 0) };
        for e in &self.effects {
            let Placed { frame, origin } = e.apply_with(&cur.frame, None, res)?;
            cur = Placed {
                frame,
                origin: Point::new(
                    cur.origin.x.saturating_add(origin.x),
                    cur.origin.y.saturating_add(origin.y),
                ),
            };
        }
        Ok(cur)
    }

    /// Finds a preset by name (trimmed, case-insensitive).
    pub fn find<'a>(presets: &'a [EffectPreset], name: &str) -> Option<&'a EffectPreset> {
        let name = name.trim();
        presets.iter().find(|p| p.name.trim().eq_ignore_ascii_case(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BasicResources, ImageWatermark, Rgba, ShadowParams, TextWatermark, WatermarkPlacement,
        solid_frame,
        testutil::{noise, px},
    };

    struct Fixed;
    impl EffectResources for Fixed {
        fn text_image(&self, _: &TextWatermark) -> Result<Frame> {
            Ok(solid_frame(3, 2, [255, 255, 255, 255]))
        }
        fn load_image(&self, _: &str) -> Result<Frame> {
            Ok(solid_frame(2, 2, [255, 0, 0, 255]))
        }
    }

    #[test]
    fn chain_equals_applying_one_by_one() {
        let src = noise(17, 11, true, 3);
        let effects = vec![
            Effect::Grayscale,
            Effect::Border { width: 2, color: [1, 2, 3, 255] },
            Effect::Invert,
            Effect::DropShadow { params: ShadowParams::default() },
        ];
        let preset = EffectPreset::new("Mixed", effects.clone());
        assert!(preset.changes_size());
        let out = preset.apply(&src, &BasicResources).unwrap();
        let mut f = src.clone();
        let mut origin = Point::new(0, 0);
        for e in &effects {
            let p = e.apply(&f, None).unwrap();
            origin = Point::new(origin.x + p.origin.x, origin.y + p.origin.y);
            f = p.frame;
        }
        assert_eq!(out.frame, f);
        assert_eq!(out.origin, origin);
        assert!(out.origin.x >= 2, "border shifts the content");
    }

    #[test]
    fn empty_preset_is_identity_and_serde_round_trips() {
        let src = noise(5, 4, false, 1);
        let out = EffectPreset::default().apply(&src, &BasicResources).unwrap();
        assert_eq!(out.frame, src);
        assert_eq!(out.origin, Point::new(0, 0));

        let p = EffectPreset::new(
            "Share",
            vec![
                Effect::RoundedCorners { radius: 8.0 },
                Effect::TextWatermark(TextWatermark { text: "© me".into(), ..Default::default() }),
                Effect::ImageWatermark(ImageWatermark {
                    path: "logo.png".into(),
                    placement: WatermarkPlacement::default(),
                }),
            ],
        );
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<EffectPreset>(&json).unwrap(), p);
        // Missing fields default, so hand-written presets stay short.
        let short: EffectPreset =
            serde_json::from_str(r#"{"name":"x","effects":[{"type":"text_watermark","text":"hi"}]}"#)
                .unwrap();
        match &short.effects[0] {
            Effect::TextWatermark(t) => {
                assert_eq!(t.text, "hi");
                assert_eq!(t.placement, WatermarkPlacement::default());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn watermarks_use_the_resources_and_keep_size() {
        let src = solid_frame(10, 10, [0, 0, 0, 255]);
        let corner = WatermarkPlacement { offset_x: 0, offset_y: 0, opacity: 1.0, ..Default::default() };
        let p = EffectPreset::new(
            "marks",
            vec![
                Effect::TextWatermark(TextWatermark {
                    text: "x".into(),
                    placement: corner,
                    ..Default::default()
                }),
                Effect::ImageWatermark(ImageWatermark {
                    path: String::new(),
                    placement: WatermarkPlacement { anchor: crate::Anchor::TopLeft, ..corner },
                }),
            ],
        );
        let out = p.apply(&src, &Fixed).unwrap();
        assert_eq!(out.frame.size(), src.size());
        let white: Rgba = [255, 255, 255, 255];
        assert_eq!(px(&out.frame, 9, 9), white);
        assert_eq!(px(&out.frame, 7, 8), white);
        assert_eq!(px(&out.frame, 6, 9), [0, 0, 0, 255]);
        assert_eq!(px(&out.frame, 0, 0), [255, 0, 0, 255]);
        // Without a text renderer the text mark fails loudly instead of silently vanishing.
        assert!(p.apply(&src, &BasicResources).is_err());
        // Blank text is a no-op even without resources.
        let blank = EffectPreset::new(
            "blank",
            vec![Effect::TextWatermark(TextWatermark { text: "  ".into(), ..Default::default() })],
        );
        assert_eq!(blank.apply(&src, &BasicResources).unwrap().frame, src);
    }

    #[test]
    fn find_is_case_insensitive() {
        let ps = vec![EffectPreset::new("Blog Post", vec![]), EffectPreset::new("x", vec![])];
        assert_eq!(EffectPreset::find(&ps, " blog post ").map(|p| p.name.as_str()), Some("Blog Post"));
        assert!(EffectPreset::find(&ps, "nope").is_none());
    }
}
