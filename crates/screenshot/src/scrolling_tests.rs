use super::*;

const W: u32 = 120;
const SCROLLBAR: u32 = 6;

fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

/// A long synthetic "document": white background with 20-pixel text lines of pseudo-random
/// ink. Pairs of rows repeat (like vertical glyph strokes) and gaps between lines are flat,
/// so neighbouring shifts are nearly as good as the right one.
fn page(height: u32, blank_top: u32, seed: u64) -> Vec<u8> {
    let mut data = vec![255u8; (W * height * 4) as usize];
    for y in blank_top..height {
        let line = u64::from((y - blank_top) / 20);
        let in_line = (y - blank_top) % 20;
        if !(4..16).contains(&in_line) {
            continue;
        }
        for x in 0..W {
            let h = mix(seed ^ (line << 32) ^ (u64::from(x / 3) << 8) ^ u64::from(in_line / 2));
            if h.is_multiple_of(4) {
                let i = ((y * W + x) * 4) as usize;
                let shade = (h >> 8) as u8 & 0x7f;
                data[i..i + 3].copy_from_slice(&[shade, shade / 2, 40]);
            }
        }
    }
    data
}

fn band(height: u32, rgb: [u8; 3], seed: u64) -> Vec<u8> {
    let mut data = Vec::with_capacity((W * height * 4) as usize);
    for y in 0..height {
        for x in 0..W {
            let stripe = mix(seed ^ (u64::from(y) << 16) ^ u64::from(x / 5)).is_multiple_of(3);
            let v = if stripe { 30 } else { 0 };
            data.extend_from_slice(&[rgb[0].saturating_sub(v), rgb[1], rgb[2], 255]);
        }
    }
    data
}

/// A synthetic scrollable window: optional sticky header/footer, a scrollbar whose thumb
/// moves, optional noise, caret and glitches.
struct Fake {
    doc: Vec<u8>,
    doc_height: u32,
    view: u32,
    header: Vec<u8>,
    header_h: u32,
    footer: Vec<u8>,
    footer_h: u32,
    y: u32,
    step: u32,
    captures: u32,
    scrolls: u32,
    noise_pixels: u32,
    caret: Option<(u32, u32)>,
    glitch_on: Option<u32>,
    ignore_scroll_on: Option<u32>,
    top_calls: u32,
    resize_on: Option<u32>,
}

impl Fake {
    fn new(doc_height: u32, view: u32, step: u32) -> Self {
        Self::with_page(page(doc_height, 0, 7), doc_height, view, step)
    }

    fn with_page(doc: Vec<u8>, doc_height: u32, view: u32, step: u32) -> Self {
        Self {
            doc,
            doc_height,
            view,
            header: Vec::new(),
            header_h: 0,
            footer: Vec::new(),
            footer_h: 0,
            y: 0,
            step,
            captures: 0,
            scrolls: 0,
            noise_pixels: 0,
            caret: None,
            glitch_on: None,
            ignore_scroll_on: None,
            top_calls: 0,
            resize_on: None,
        }
    }

    fn sticky(mut self, header: u32, footer: u32) -> Self {
        self.header = band(header, [200, 60, 60], 1);
        self.header_h = header;
        self.footer = band(footer, [60, 60, 200], 2);
        self.footer_h = footer;
        self
    }

    fn content_h(&self) -> u32 {
        self.view - self.header_h - self.footer_h
    }

    fn max_y(&self) -> u32 {
        self.doc_height.saturating_sub(self.content_h())
    }

    /// The whole expected tall image: header, every document row, footer.
    fn expected(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        out.extend_from_slice(&self.doc);
        out.extend_from_slice(&self.footer);
        out
    }
}

impl ScrollTarget for Fake {
    fn capture(&mut self) -> Result<Frame> {
        self.captures += 1;
        if self.resize_on == Some(self.captures) {
            return Ok(Frame::from_rgba8(W, self.view + 1, vec![0; (W * (self.view + 1) * 4) as usize])?);
        }
        let row = (W * 4) as usize;
        let mut data = self.header.clone();
        let start = self.y as usize * row;
        data.extend_from_slice(&self.doc[start..start + self.content_h() as usize * row]);
        data.extend_from_slice(&self.footer);
        if self.glitch_on == Some(self.captures) {
            for (i, b) in data.iter_mut().enumerate() {
                *b = mix(i as u64 ^ 0xdead) as u8;
            }
        }
        // Scrollbar thumb on the right edge, positioned by the scroll offset.
        let thumb = self.y * self.view / self.doc_height.max(1);
        for y in 0..self.view {
            for x in W - SCROLLBAR..W {
                let i = ((y * W + x) * 4) as usize;
                let on = (thumb..thumb + 20).contains(&y);
                data[i..i + 4].copy_from_slice(if on { &[90, 90, 90, 255] } else { &[230, 230, 230, 255] });
            }
        }
        for n in 0..self.noise_pixels {
            let h = mix(u64::from(self.captures) << 20 ^ u64::from(n));
            let (x, y) = (8 + (h % u64::from(W - 16)) as u32, (h >> 20) as u32 % self.view);
            let i = ((y * W + x) * 4) as usize;
            data[i..i + 3].copy_from_slice(&[255, 0, 255]);
        }
        if let Some((cx, cy)) = self.caret
            && self.captures.is_multiple_of(2)
        {
            for y in cy..cy + 14 {
                for x in cx..cx + 2 {
                    let i = ((y * W + x) * 4) as usize;
                    data[i..i + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
        let mut frame = Frame::from_rgba8(W, self.view, data)?;
        frame.origin = image_types::Point::new(10, 20);
        Ok(frame)
    }

    fn scroll(&mut self) -> Result<()> {
        self.scrolls += 1;
        if self.ignore_scroll_on == Some(self.scrolls) {
            return Ok(());
        }
        self.y = (self.y + self.step).min(self.max_y());
        Ok(())
    }

    fn scroll_to_top(&mut self) -> Result<()> {
        self.top_calls += 1;
        self.y = 0;
        Ok(())
    }
}

fn run(fake: &mut Fake, opts: StitchOptions) -> ScrollCapture {
    capture_scrolling(fake, opts, |_| ControlFlow::Continue(())).expect("scrolling capture")
}

/// Compares two tall images ignoring the scrollbar and margin columns.
fn assert_same_interior(actual: &Frame, expected: &[u8]) {
    let rows = expected.len() / (W as usize * 4);
    assert_eq!(actual.height() as usize, rows, "stitched height");
    for y in 0..rows {
        let a = &actual.row(y as u32)[..((W - SCROLLBAR) * 4) as usize];
        let e = &expected[y * W as usize * 4..][..a.len()];
        assert!(a == e, "row {y} differs");
    }
}

#[test]
fn stitches_a_plain_scroll_exactly() {
    let mut fake = Fake::new(500, 100, 37);
    let result = run(&mut fake, StitchOptions::default());
    assert_eq!(result.stop, StopReason::EndOfPage);
    assert!(!result.partial && !result.truncated);
    assert_same_interior(&result.frame, &fake.expected());
    // 400 rows to scroll: ten full steps and a final short one of 30.
    assert_eq!(result.offsets.len(), 11);
    assert_eq!(*result.offsets.last().unwrap(), 400 - 37 * 10);
    assert_eq!(result.frame.origin, image_types::Point::new(10, 20));
}

#[test]
fn keeps_sticky_header_and_footer_once() {
    let mut fake = Fake::new(600, 140, 29).sticky(18, 12);
    let result = run(&mut fake, StitchOptions::default());
    assert_eq!(result.stop, StopReason::EndOfPage);
    assert!(!result.partial);
    assert_same_interior(&result.frame, &fake.expected());
}

#[test]
fn page_down_sized_steps_with_little_overlap() {
    let mut fake = Fake::new(900, 120, 110);
    let result = run(&mut fake, StitchOptions::default());
    assert!(!result.partial);
    assert_same_interior(&result.frame, &fake.expected());
}

#[test]
fn blank_page_top_is_not_mistaken_for_a_header() {
    let mut fake = Fake::with_page(page(400, 30, 3), 400, 100, 25);
    let result = run(&mut fake, StitchOptions::default());
    assert!(!result.partial);
    assert_same_interior(&result.frame, &fake.expected());
}

#[test]
fn a_page_that_fits_returns_the_single_frame() {
    let mut fake = Fake::new(100, 100, 40);
    let result = run(&mut fake, StitchOptions::default());
    assert_eq!(result.stop, StopReason::EndOfPage);
    assert_eq!(result.offsets, Vec::<u32>::new());
    assert_eq!(result.frames, 3, "first capture plus two unchanged attempts");
    assert_same_interior(&result.frame, &fake.expected());
}

#[test]
fn sparse_noise_is_tolerated() {
    let mut fake = Fake::new(500, 100, 31);
    fake.noise_pixels = 4;
    let result = run(&mut fake, StitchOptions::default());
    assert!(!result.partial, "noise should not break matching");
    assert_eq!(result.stop, StopReason::EndOfPage);
    assert_eq!(result.frame.height(), 500);
    assert!(result.offsets[..result.offsets.len() - 1].iter().all(|&o| o == 31));
}

#[test]
fn a_blinking_caret_does_not_keep_the_capture_going() {
    let mut fake = Fake::new(300, 100, 50);
    fake.caret = Some((40, 50));
    let opts = StitchOptions { max_frames: 30, ..StitchOptions::default() };
    let result = run(&mut fake, opts);
    assert_eq!(result.stop, StopReason::EndOfPage);
    assert_eq!(result.frame.height(), 300);
    assert!(result.frames < 30);
}

#[test]
fn an_unmatched_frame_reuses_the_earlier_offset_and_is_partial() {
    let mut fake = Fake::new(600, 100, 40);
    fake.glitch_on = Some(4);
    let result = run(&mut fake, StitchOptions::default());
    assert!(result.partial);
    assert_eq!(result.frame.height(), 600, "reused offsets keep the geometry");
    assert_eq!(result.stop, StopReason::EndOfPage);
}

#[test]
fn a_slow_scroll_is_retried_before_ending() {
    let mut fake = Fake::new(400, 100, 45);
    fake.ignore_scroll_on = Some(2);
    let result = run(&mut fake, StitchOptions::default());
    assert!(!result.partial);
    assert_same_interior(&result.frame, &fake.expected());
}

#[test]
fn stops_at_max_frames() {
    let mut fake = Fake::new(2000, 100, 40);
    let opts = StitchOptions { max_frames: 5, ..StitchOptions::default() };
    let result = run(&mut fake, opts);
    assert_eq!(result.stop, StopReason::MaxFrames);
    assert_eq!(result.frames, 5);
    assert_eq!(result.frame.height(), 100 + 4 * 40);
}

#[test]
fn stops_at_max_height_including_the_footer() {
    let mut fake = Fake::new(2000, 100, 40).sticky(10, 10);
    let opts = StitchOptions { max_height: 333, ..StitchOptions::default() };
    let result = run(&mut fake, opts);
    assert_eq!(result.stop, StopReason::MaxHeight);
    assert!(result.truncated);
    assert_eq!(result.frame.height(), 333);
    // The footer is still the last band.
    let expected = fake.expected();
    let last = &expected[expected.len() - (W * 4) as usize..];
    assert_eq!(&result.frame.row(332)[..((W - SCROLLBAR) * 4) as usize], &last[..((W - SCROLLBAR) * 4) as usize]);
}

#[test]
fn scrolls_to_top_first_when_asked() {
    let mut fake = Fake::new(500, 100, 37);
    fake.y = 250;
    let opts = StitchOptions { scroll_to_top: true, ..StitchOptions::default() };
    let result = run(&mut fake, opts);
    assert_eq!(fake.top_calls, 1);
    assert_same_interior(&result.frame, &fake.expected());
}

#[test]
fn progress_can_cancel() {
    let mut fake = Fake::new(2000, 100, 40);
    let mut seen = Vec::new();
    let result = capture_scrolling(&mut fake, StitchOptions::default(), |p| {
        seen.push(p.frames);
        if p.frames == 3 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    });
    assert!(matches!(result, Err(CaptureError::Cancelled)));
    assert_eq!(seen, [1, 2, 3]);
    assert_eq!(fake.captures, 3);
}

#[test]
fn a_region_that_changes_size_is_an_error() {
    let mut fake = Fake::new(500, 100, 37);
    fake.resize_on = Some(3);
    let result = capture_scrolling(&mut fake, StitchOptions::default(), |_| ControlFlow::Continue(()));
    assert!(matches!(result, Err(CaptureError::Backend { .. })), "{result:?}");
}

#[test]
fn bgra_frames_are_accepted() {
    let first = Frame::from_rgba8(4, 4, vec![9; 64]).unwrap().into_bgra8().unwrap();
    let stitcher = Stitcher::new(first, StitchOptions::default()).unwrap();
    let out = stitcher.finish(StopReason::EndOfPage).unwrap();
    assert_eq!(out.frame.format(), PixelFormat::Rgba8);
    assert_eq!(out.frame.height(), 4);
}

#[test]
fn best_offset_prefers_the_previous_step_on_ties() {
    // A periodic pattern: every shift that is a multiple of 4 matches perfectly.
    let rows: Vec<RowHash> =
        (0..64).map(|i| RowHash { hash: (i % 4) as u64 + 1, informative: true }).collect();
    assert_eq!(best_offset(&rows, &rows, 0.9, None), Some(0));
    let prev: Vec<RowHash> = rows.clone();
    let cur: Vec<RowHash> = rows[12..].iter().copied().chain(rows[..12].iter().copied()).collect();
    assert_eq!(best_offset(&prev, &cur, 0.9, Some(12)), Some(12));
}

#[test]
fn sticky_bands_leave_room_for_matching() {
    let a: Vec<RowHash> = (0..30).map(|i| RowHash { hash: i, informative: true }).collect();
    assert_eq!(sticky_bands(&a, &a).0 + sticky_bands(&a, &a).1, 30 - 10);
    let mut b = a.clone();
    b[5].hash = 99;
    assert_eq!(sticky_bands(&a, &b), (3, 17), "5 + 24 rows shrink to 20 in proportion");
}

#[test]
fn heavier_noise_on_a_taller_region_still_matches() {
    let mut fake = Fake::new(1500, 300, 70).sticky(24, 0);
    fake.noise_pixels = 12;
    let result = run(&mut fake, StitchOptions::default());
    assert!(!result.partial);
    assert_eq!(result.frame.height(), 24 + 1500);
    assert!(result.offsets[..result.offsets.len() - 1].iter().all(|&o| o == 70), "{:?}", result.offsets);
}

#[test]
fn scroll_method_keys_round_trip() {
    for method in ScrollMethod::ALL {
        assert_eq!(ScrollMethod::from_key(method.key()), Some(method));
    }
    assert_eq!(ScrollMethod::from_key("nope"), None);
}
