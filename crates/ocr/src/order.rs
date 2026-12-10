//! Reading order: group boxes into visual rows (top to bottom) and order each row
//! left to right.

use crate::{OcrLine, Quad};

/// Two boxes share a row when their vertical extents overlap by at least this
/// fraction of the shorter box.
const ROW_OVERLAP: f32 = 0.5;

/// Returns `(row, index)` pairs in reading order for `quads`.
pub fn reading_order(quads: &[Quad]) -> Vec<(usize, usize)> {
    let mut idx: Vec<usize> = (0..quads.len()).collect();
    let bounds: Vec<_> = quads.iter().map(Quad::bounds).collect();
    idx.sort_by(|&a, &b| {
        bounds[a]
            .1
            .total_cmp(&bounds[b].1)
            .then(bounds[a].0.total_cmp(&bounds[b].0))
    });
    // Each row tracks its vertical extent and members.
    let mut rows: Vec<(f32, f32, Vec<usize>)> = vec![];
    for i in idx {
        let (_, top, _, bottom) = bounds[i];
        let h = (bottom - top).max(1.);
        let row = rows.iter_mut().rev().take(3).find(|(rt, rb, _)| {
            let overlap = bottom.min(*rb) - top.max(*rt);
            overlap >= ROW_OVERLAP * h.min((*rb - *rt).max(1.))
        });
        match row {
            Some((rt, rb, members)) => {
                // Keep the row's extent to its members' median height so one tall box
                // does not swallow the next row.
                *rt = rt.min(top).max(*rt - h / 2.);
                *rb = rb.max(bottom).min(*rb + h / 2.);
                members.push(i);
            }
            None => rows.push((top, bottom, vec![i])),
        }
    }
    rows.sort_by(|a, b| (a.0 + a.1).total_cmp(&(b.0 + b.1)));
    let mut out = Vec::with_capacity(quads.len());
    for (r, (_, _, mut members)) in rows.into_iter().enumerate() {
        members.sort_by(|&a, &b| bounds[a].0.total_cmp(&bounds[b].0));
        out.extend(members.into_iter().map(|i| (r, i)));
    }
    out
}

/// Sorts recognised lines into reading order and assigns their row numbers.
pub fn sort_lines(lines: Vec<OcrLine>) -> Vec<OcrLine> {
    let quads: Vec<Quad> = lines.iter().map(|l| l.bbox).collect();
    let mut slots: Vec<Option<OcrLine>> = lines.into_iter().map(Some).collect();
    reading_order(&quads)
        .into_iter()
        .filter_map(|(row, i)| {
            slots[i].take().map(|mut l| {
                l.row = row;
                l
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrResult;

    fn line(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrLine {
        OcrLine {
            text: text.into(),
            bbox: Quad::from_rect(x, y, w, h),
            confidence: Some(0.9),
            row: 0,
        }
    }

    #[test]
    fn rows_top_to_bottom_and_boxes_left_to_right() {
        let lines = vec![
            line("world", 120., 12., 80., 20.),
            line("second", 10., 50., 90., 20.),
            line("hello", 10., 10., 90., 20.),
            line("row", 110., 52., 40., 18.),
        ];
        let r = OcrResult {
            lines: sort_lines(lines),
        };
        assert_eq!(r.text(), "hello world\nsecond row");
        assert_eq!(
            r.lines.iter().map(|l| l.row).collect::<Vec<_>>(),
            [0, 0, 1, 1]
        );
    }

    #[test]
    fn slightly_skewed_baselines_stay_on_one_row() {
        // The right box sits 8 px lower (less than half the 20 px height).
        let lines = vec![line("b", 100., 18., 50., 20.), line("a", 0., 10., 50., 20.)];
        let r = OcrResult {
            lines: sort_lines(lines),
        };
        assert_eq!(r.text(), "a b");
    }

    #[test]
    fn adjacent_rows_with_small_gaps_are_separate() {
        let lines = vec![
            line("3", 0., 44., 50., 20.),
            line("1", 0., 0., 50., 20.),
            line("2", 0., 22., 50., 20.),
        ];
        let r = OcrResult {
            lines: sort_lines(lines),
        };
        assert_eq!(r.text(), "1\n2\n3");
        assert_eq!(sort_lines(vec![]), vec![]);
    }
}
