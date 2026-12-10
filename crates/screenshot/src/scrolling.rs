//! Scrolling capture: stitch successive captures of a scrolled region into one tall image.
//!
//! The capture loop ([`capture_scrolling`]) is generic over a [`ScrollTarget`], which only
//! knows how to capture the region and scroll it by one step. Platform crates implement
//! the target (mouse wheel, scroll messages, keys); everything here is pure pixel work so
//! it is unit tested with synthetic targets.
//!
//! How frames are matched:
//!
//! - Each row is hashed over its middle columns only. The left and right
//!   [`StitchOptions::side_margin`] are ignored, so a moving scrollbar thumb or a scroll
//!   shadow at the window edge does not break matching. Colours are quantised to 5 bits
//!   per channel so dithering jitter does not either.
//! - Rows that do not change between the first two differing frames, counted from the top
//!   and from the bottom, are a sticky header and footer. They are excluded from matching;
//!   the header is kept once (from the first frame) and the footer once (from the last).
//! - The vertical offset of a new frame is the shift that makes the most informative rows
//!   (rows that are not one flat colour) agree with the previous frame. A shift is accepted
//!   when at least [`StitchOptions::match_threshold`] of the compared rows agree, so a few
//!   noisy or animated rows are tolerated. Only the rows that scrolled into view are
//!   appended.
//! - A frame that differs from the previous one only inside a small box (a blinking caret,
//!   a hover highlight) counts as unchanged. Unchanged frames mean the end of the page.
//! - When no shift matches, the best earlier offset is reused and the result is marked
//!   [`ScrollCapture::partial`], so the caller can tell the user the seams may be off.

use std::ops::ControlFlow;

use image_types::{Frame, PixelFormat};

use crate::{CaptureError, Result};

const BACKEND: &str = "scrolling";

/// A region that can be captured and scrolled. Implementations block until the region has
/// settled after a scroll (the platform target sleeps its settle delay inside
/// [`ScrollTarget::scroll`]).
pub trait ScrollTarget {
    /// Captures the region as 8-bit sRGB. Every capture must have the same size.
    fn capture(&mut self) -> Result<Frame>;
    /// Scrolls the content down by one step and waits for it to settle.
    fn scroll(&mut self) -> Result<()>;
    /// Scrolls to the top of the content, used when [`StitchOptions::scroll_to_top`] is
    /// set. The default does nothing.
    fn scroll_to_top(&mut self) -> Result<()> {
        Ok(())
    }
}

/// How a platform target scrolls the region by one step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScrollMethod {
    /// Mouse wheel at the centre of the region. Works in most applications.
    #[default]
    MouseWheel,
    /// Scroll-bar messages (`WM_VSCROLL` line down) to the control under the centre. For
    /// classic controls that ignore the wheel; most browsers ignore these messages.
    ScrollMessage,
    /// The Page Down key in the window under the centre (focuses it first).
    PageDown,
}

impl ScrollMethod {
    pub const ALL: [Self; 3] = [Self::MouseWheel, Self::ScrollMessage, Self::PageDown];

    /// Stable settings key.
    pub fn key(self) -> &'static str {
        match self {
            Self::MouseWheel => "wheel",
            Self::ScrollMessage => "message",
            Self::PageDown => "page-down",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MouseWheel => "Mouse wheel",
            Self::ScrollMessage => "Scroll messages",
            Self::PageDown => "Page Down key",
        }
    }
}

/// Limits and tuning for a scrolling capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StitchOptions {
    /// Captures to take at most, including the first one.
    pub max_frames: u32,
    /// Height of the stitched image at most, in pixels. Content past it is dropped and
    /// [`ScrollCapture::truncated`] is set.
    pub max_height: u32,
    /// Columns ignored on each side when matching rows. `None` picks 1/16 of the width,
    /// capped at 48 pixels.
    pub side_margin: Option<u32>,
    /// Fraction (0–1) of compared rows that must agree for a shift to be accepted.
    pub match_threshold: f32,
    /// A change confined to a box at most this many pixels wide and tall is ignored (caret).
    pub caret_max: u32,
    /// Consecutive unchanged frames that end the capture. Two tolerates one slow scroll.
    pub unchanged_limit: u32,
    /// Ask the target to scroll to the top before the first capture.
    pub scroll_to_top: bool,
}

impl Default for StitchOptions {
    fn default() -> Self {
        Self {
            max_frames: 40,
            max_height: 30_000,
            side_margin: None,
            match_threshold: 0.8,
            caret_max: 48,
            unchanged_limit: 2,
            scroll_to_top: false,
        }
    }
}

/// Why the capture loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The region stopped changing after a scroll.
    EndOfPage,
    /// [`StitchOptions::max_frames`] captures were taken.
    MaxFrames,
    /// [`StitchOptions::max_height`] was reached.
    MaxHeight,
}

/// Progress reported after each capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// Captures taken so far.
    pub frames: u32,
    /// Height of the stitched image so far (without the sticky footer).
    pub height: u32,
    /// Some frame did not match and reused an earlier offset.
    pub partial: bool,
}

/// The stitched result.
#[derive(Debug)]
pub struct ScrollCapture {
    /// The tall image, `Rgba8`, with the first frame's origin and scale factor.
    pub frame: Frame,
    /// Captures taken, including unchanged ones.
    pub frames: u32,
    /// Offset (rows appended) of each frame that moved, in order.
    pub offsets: Vec<u32>,
    /// At least one frame matched nothing and reused an earlier offset; seams may be off.
    pub partial: bool,
    /// [`StitchOptions::max_height`] cut the image short.
    pub truncated: bool,
    pub stop: StopReason,
}

/// What [`Stitcher::push`] did with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The frame moved by `offset` rows; that many rows were appended. `matched` is false
    /// when no shift matched and an earlier offset was reused.
    Appended { offset: u32, matched: bool },
    /// The frame did not move (or changed only in a caret-sized box).
    Unchanged,
    /// The height limit was reached; the stitcher accepts no more rows.
    HeightLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowHash {
    hash: u64,
    /// The row is not one flat colour (between the margins), so it says where it is.
    informative: bool,
}

/// Incremental stitcher: feed it frames in scroll order, then [`Stitcher::finish`].
#[derive(Debug)]
pub struct Stitcher {
    opts: StitchOptions,
    width: u32,
    height: u32,
    margin: u32,
    prev: Frame,
    prev_rows: Vec<RowHash>,
    /// Sticky header and footer heights, fixed at the first frame that moved.
    sticky: Option<(u32, u32)>,
    out: Vec<u8>,
    out_rows: u32,
    offsets: Vec<u32>,
    frames: u32,
    partial: bool,
    truncated: bool,
    full: bool,
}

impl Stitcher {
    /// Starts a stitch with the first capture, which is kept whole (up to the height limit).
    pub fn new(first: Frame, opts: StitchOptions) -> Result<Self> {
        let first = rgba8(first)?;
        let (width, height) = (first.width(), first.height());
        if width == 0 || height == 0 {
            return Err(CaptureError::backend(BACKEND, "the scrolling region is empty"));
        }
        let margin = opts
            .side_margin
            .unwrap_or_else(|| (width / 16).min(48))
            .min(width.saturating_sub(1) / 2);
        let prev_rows = row_hashes(&first, margin);
        let keep = height.min(opts.max_height.max(1));
        let mut out = Vec::with_capacity(width as usize * 4 * keep as usize);
        for y in 0..keep {
            out.extend_from_slice(first.row(y));
        }
        Ok(Self {
            opts,
            width,
            height,
            margin,
            prev: first,
            prev_rows,
            sticky: None,
            out,
            out_rows: keep,
            offsets: Vec::new(),
            frames: 1,
            partial: false,
            truncated: keep < height,
            full: keep < height,
        })
    }

    /// Captures accepted so far, including the first and unchanged ones.
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// Progress so far.
    pub fn progress(&self) -> Progress {
        Progress { frames: self.frames, height: self.out_rows, partial: self.partial }
    }

    /// Adds the next capture.
    pub fn push(&mut self, frame: Frame) -> Result<Step> {
        if self.full {
            return Ok(Step::HeightLimit);
        }
        let frame = rgba8(frame)?;
        if frame.width() != self.width || frame.height() != self.height {
            return Err(CaptureError::backend(
                BACKEND,
                format!(
                    "the region changed size from {}x{} to {}x{} while scrolling",
                    self.width,
                    self.height,
                    frame.width(),
                    frame.height()
                ),
            ));
        }
        self.frames += 1;
        let rows = row_hashes(&frame, self.margin);
        if self.is_tiny_change(&frame, &rows) {
            self.advance(frame, rows);
            return Ok(Step::Unchanged);
        }
        let (header, footer) = if let Some(sticky) = self.sticky {
            sticky
        } else {
            let sticky = sticky_bands(&self.prev_rows, &rows);
            // The first frame was kept whole; its footer is re-added from the last frame.
            self.drop_rows(sticky.1);
            self.sticky = Some(sticky);
            sticky
        };
        let content = header as usize..(self.height - footer) as usize;
        let hint = self.offsets.last().copied();
        let found = best_offset(
            &self.prev_rows[content.clone()],
            &rows[content.clone()],
            self.opts.match_threshold,
            hint,
        );
        let (offset, matched) = match found {
            Some(0) => {
                self.advance(frame, rows);
                return Ok(Step::Unchanged);
            }
            Some(offset) => (offset, true),
            None => {
                self.partial = true;
                (self.fallback_offset(content.len() as u32), false)
            }
        };
        let room = self.opts.max_height.saturating_sub(self.out_rows + footer);
        let take = offset.min(room);
        let bottom = self.height - footer;
        for y in bottom - take..bottom {
            self.out.extend_from_slice(frame.row(y));
        }
        self.out_rows += take;
        self.offsets.push(offset);
        self.advance(frame, rows);
        if take < offset || room == take {
            self.truncated |= take < offset;
            self.full = true;
            return Ok(Step::HeightLimit);
        }
        Ok(Step::Appended { offset, matched })
    }

    /// Finishes the image: appends the sticky footer from the last frame.
    pub fn finish(mut self, stop: StopReason) -> Result<ScrollCapture> {
        let footer = self.sticky.map_or(0, |(_, footer)| footer);
        for y in self.height - footer..self.height {
            self.out.extend_from_slice(self.prev.row(y));
        }
        self.out_rows += footer;
        let mut frame = Frame::from_rgba8(self.width, self.out_rows, self.out)?;
        frame.origin = self.prev.origin;
        frame.scale_factor = self.prev.scale_factor;
        Ok(ScrollCapture {
            frame,
            frames: self.frames,
            offsets: self.offsets,
            partial: self.partial,
            truncated: self.truncated,
            stop,
        })
    }

    fn advance(&mut self, frame: Frame, rows: Vec<RowHash>) {
        self.prev = frame;
        self.prev_rows = rows;
    }

    fn drop_rows(&mut self, rows: u32) {
        let rows = rows.min(self.out_rows);
        self.out_rows -= rows;
        self.out.truncate(self.out_rows as usize * self.width as usize * 4);
    }

    /// The best earlier offset: the most common one, else the whole content height.
    fn fallback_offset(&self, content: u32) -> u32 {
        let mut counts: Vec<(u32, usize)> = Vec::new();
        for &offset in &self.offsets {
            match counts.iter_mut().find(|(o, _)| *o == offset) {
                Some((_, n)) => *n += 1,
                None => counts.push((offset, 1)),
            }
        }
        // Ties go to the latest offset, which reflects the current scroll step best.
        counts
            .iter()
            .rev()
            .max_by_key(|(_, n)| *n)
            .map_or(content.max(1), |(offset, _)| (*offset).min(content).max(1))
    }

    /// `true` when `frame` differs from the previous one only in a caret-sized box (or not
    /// at all).
    fn is_tiny_change(&self, frame: &Frame, rows: &[RowHash]) -> bool {
        let changed: Vec<u32> = (0..self.height)
            .filter(|&y| rows[y as usize] != self.prev_rows[y as usize])
            .collect();
        let (Some(&top), Some(&bottom)) = (changed.first(), changed.last()) else {
            return true;
        };
        if bottom - top + 1 > self.opts.caret_max {
            return false;
        }
        let (mut left, mut right) = (u32::MAX, 0);
        for &y in &changed {
            let (a, b) = (self.prev.row(y), frame.row(y));
            for x in self.margin..self.width - self.margin {
                let i = x as usize * 4;
                if quantise(&a[i..i + 4]) != quantise(&b[i..i + 4]) {
                    left = left.min(x);
                    right = right.max(x);
                }
            }
        }
        left == u32::MAX || right - left < self.opts.caret_max
    }
}

/// Runs a scrolling capture: capture, scroll, capture… until the page ends or a limit is
/// reached. `progress` is called after each capture; returning `Break` cancels with
/// [`CaptureError::Cancelled`].
pub fn capture_scrolling<T: ScrollTarget + ?Sized>(
    target: &mut T,
    opts: StitchOptions,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<ScrollCapture> {
    if opts.scroll_to_top {
        target.scroll_to_top()?;
    }
    let mut stitcher = Stitcher::new(target.capture()?, opts)?;
    if progress(stitcher.progress()).is_break() {
        return Err(CaptureError::Cancelled);
    }
    let mut unchanged = 0;
    let stop = loop {
        if stitcher.full {
            break StopReason::MaxHeight;
        }
        if stitcher.frames() >= opts.max_frames.max(1) {
            break StopReason::MaxFrames;
        }
        target.scroll()?;
        let step = stitcher.push(target.capture()?)?;
        if progress(stitcher.progress()).is_break() {
            return Err(CaptureError::Cancelled);
        }
        match step {
            Step::Appended { .. } => unchanged = 0,
            Step::Unchanged => {
                unchanged += 1;
                if unchanged >= opts.unchanged_limit.max(1) {
                    break StopReason::EndOfPage;
                }
            }
            Step::HeightLimit => break StopReason::MaxHeight,
        }
    };
    stitcher.finish(stop)
}

fn rgba8(frame: Frame) -> Result<Frame> {
    if frame.format() == PixelFormat::Rgba8 && frame.stride() == frame.width() as usize * 4 {
        return Ok(frame);
    }
    Ok(frame.into_rgba8()?)
}

/// RGB at 5 bits per channel, alpha ignored.
fn quantise(px: &[u8]) -> u32 {
    u32::from_le_bytes([px[0] & 0xF8, px[1] & 0xF8, px[2] & 0xF8, 0])
}

fn row_hashes(frame: &Frame, margin: u32) -> Vec<RowHash> {
    let (start, end) = (margin as usize * 4, (frame.width() - margin) as usize * 4);
    (0..frame.height())
        .map(|y| {
            let row = &frame.row(y)[start..end];
            let first = quantise(&row[..4]);
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            let mut flat = true;
            for px in row.as_chunks::<4>().0 {
                let q = quantise(px);
                flat &= q == first;
                hash = (hash ^ u64::from(q)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            RowHash { hash, informative: !flat }
        })
        .collect()
}

/// Rows unchanged at the top and bottom between two frames that moved, limited so that at
/// least a third of the frame (and 8 rows) stays available for matching.
fn sticky_bands(prev: &[RowHash], cur: &[RowHash]) -> (u32, u32) {
    let height = prev.len() as u32;
    let header = prev.iter().zip(cur).take_while(|(a, b)| a == b).count() as u32;
    let footer = prev.iter().rev().zip(cur.iter().rev()).take_while(|(a, b)| a == b).count() as u32;
    let budget = height.saturating_sub((height / 3).max(8).min(height));
    if header + footer <= budget {
        return (header, footer);
    }
    // Shrink both bands in proportion; something that large is probably not sticky anyway.
    let header_part = (u64::from(header) * u64::from(budget) / u64::from(header + footer)) as u32;
    (header_part, budget - header_part)
}

/// The downward shift of `cur` against `prev` that best explains it, or `None` when no
/// shift agrees on at least `threshold` of the compared rows. Ties prefer the shift closest
/// to `hint` (the previous offset), then the smallest shift.
fn best_offset(prev: &[RowHash], cur: &[RowHash], threshold: f32, hint: Option<u32>) -> Option<u32> {
    let n = prev.len();
    if n == 0 {
        return None;
    }
    let min_overlap = (n / 12).max(4).min(n);
    let mut best: Option<(f32, u32)> = None;
    for shift in 0..=n - min_overlap {
        let overlap = n - shift;
        let (mut agree, mut compared) = (0usize, 0usize);
        for i in 0..overlap {
            let (a, b) = (prev[i + shift], cur[i]);
            if a == b {
                if a.informative {
                    agree += 1;
                    compared += 1;
                }
            } else {
                compared += 1;
            }
        }
        if agree < 3 {
            continue;
        }
        let score = agree as f32 / compared as f32;
        if score < threshold {
            continue;
        }
        let shift = shift as u32;
        let better = match best {
            None => true,
            Some((s, b)) if (score - s).abs() <= f32::EPSILON => {
                hint.is_some_and(|h| shift.abs_diff(h) < b.abs_diff(h))
            }
            Some((s, _)) => score > s,
        };
        if better {
            best = Some((score, shift));
        }
    }
    best.map(|(_, shift)| shift)
}

#[cfg(test)]
#[path = "scrolling_tests.rs"]
mod tests;
