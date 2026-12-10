//! Small planar geometry for box post-processing: convex hull, minimum-area rectangle
//! (rotating calipers), corner ordering and rectangle growth (DB "unclip").

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }
    fn dist(self, o: Self) -> f32 {
        let d = self.sub(o);
        d.x.hypot(d.y)
    }
}

/// Four corners: top-left, top-right, bottom-right, bottom-left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quad(pub [Point; 4]);

impl Quad {
    pub fn from_rect(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self([
            Point::new(x, y),
            Point::new(x + w, y),
            Point::new(x + w, y + h),
            Point::new(x, y + h),
        ])
    }
    /// Axis-aligned bounds `(min_x, min_y, max_x, max_y)`.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        self.0.iter().fold(
            (f32::MAX, f32::MAX, f32::MIN, f32::MIN),
            |(a, b, c, d), p| (a.min(p.x), b.min(p.y), c.max(p.x), d.max(p.y)),
        )
    }
    /// Width along the top/bottom edges and height along the side edges (the longer of
    /// each pair), as PaddleOCR's crop uses.
    pub fn edge_size(&self) -> (f32, f32) {
        let [a, b, c, d] = self.0;
        (a.dist(b).max(d.dist(c)), a.dist(d).max(b.dist(c)))
    }
    /// The quad turned a quarter counter-clockwise, so the right edge reads as the top.
    pub fn rotated_ccw(&self) -> Self {
        let [a, b, c, d] = self.0;
        Self([b, c, d, a])
    }
    pub fn area(&self) -> f32 {
        polygon_area(&self.0)
    }
    pub fn perimeter(&self) -> f32 {
        (0..4).map(|i| self.0[i].dist(self.0[(i + 1) % 4])).sum()
    }
    /// True when `p` is inside or on the edge of this convex quad.
    pub fn contains(&self, p: Point) -> bool {
        let mut side = None;
        for i in 0..4 {
            let a = self.0[i];
            let b = self.0[(i + 1) % 4];
            let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
            if cross.abs() <= 1e-4 {
                continue;
            }
            let positive = cross > 0.;
            if *side.get_or_insert(positive) != positive {
                return false;
            }
        }
        true
    }
}

/// Shoelace area (absolute).
pub fn polygon_area(points: &[Point]) -> f32 {
    let n = points.len();
    let twice: f32 = (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    twice.abs() / 2.
}

/// Andrew's monotone chain; counter-clockwise in a y-down frame is irrelevant here, only
/// convexity matters. Collinear points are dropped.
pub fn convex_hull(points: &[Point]) -> Vec<Point> {
    let mut p: Vec<Point> = points.to_vec();
    p.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let cross =
        |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut hull: Vec<Point> = Vec::with_capacity(p.len() * 2);
    let push = |hull: &mut Vec<Point>, pt: Point, floor: usize| {
        while hull.len() >= floor && cross(hull[hull.len() - 2], hull[hull.len() - 1], pt) <= 0. {
            hull.pop();
        }
        hull.push(pt);
    };
    // Lower hull forwards, then upper hull backwards; the upper pass never pops into the
    // lower hull.
    for &pt in &p {
        push(&mut hull, pt, 2);
    }
    let floor = hull.len() + 1;
    for &pt in p.iter().rev().skip(1) {
        push(&mut hull, pt, floor);
    }
    hull.pop();
    hull
}

/// A rectangle with arbitrary rotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RotatedRect {
    pub center: Point,
    /// Unit vector along the first side.
    pub axis: Point,
    pub half_w: f32,
    pub half_h: f32,
}

impl RotatedRect {
    /// Minimum-area enclosing rectangle of `points` (rotating calipers over the hull).
    pub fn min_area(points: &[Point]) -> Option<Self> {
        let hull = convex_hull(points);
        match hull.len() {
            0 => return None,
            1 => {
                return Some(Self {
                    center: hull[0],
                    axis: Point::new(1., 0.),
                    half_w: 0.,
                    half_h: 0.,
                });
            }
            _ => {}
        }
        let mut best: Option<(f32, Self)> = None;
        for i in 0..hull.len() {
            let e = hull[(i + 1) % hull.len()].sub(hull[i]);
            let len = e.x.hypot(e.y);
            if len <= f32::EPSILON {
                continue;
            }
            let u = Point::new(e.x / len, e.y / len);
            let v = Point::new(-u.y, u.x);
            let (mut u0, mut u1, mut v0, mut v1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
            for p in &hull {
                let pu = p.x * u.x + p.y * u.y;
                let pv = p.x * v.x + p.y * v.y;
                u0 = u0.min(pu);
                u1 = u1.max(pu);
                v0 = v0.min(pv);
                v1 = v1.max(pv);
            }
            let area = (u1 - u0) * (v1 - v0);
            if best.is_none_or(|(a, _)| area < a - 1e-6) {
                let cu = f32::midpoint(u0, u1);
                let cv = f32::midpoint(v0, v1);
                best = Some((
                    area,
                    Self {
                        center: Point::new(cu * u.x + cv * v.x, cu * u.y + cv * v.y),
                        axis: u,
                        half_w: (u1 - u0) / 2.,
                        half_h: (v1 - v0) / 2.,
                    },
                ));
            }
        }
        best.map(|(_, r)| r)
    }

    pub fn short_side(&self) -> f32 {
        2. * self.half_w.min(self.half_h)
    }

    /// Grows every side outwards by `d`. A rectangle offset by `d` with round joins has
    /// exactly this minimum-area rectangle, which is what DB's unclip produces.
    pub fn grown(&self, d: f32) -> Self {
        Self {
            half_w: self.half_w + d,
            half_h: self.half_h + d,
            ..*self
        }
    }

    /// Corners ordered like PaddleOCR's `get_mini_boxes`: the two left-most points
    /// (top first), then the two right-most (top first), returned as
    /// top-left, top-right, bottom-right, bottom-left.
    pub fn quad(&self) -> Quad {
        let u = Point::new(self.axis.x * self.half_w, self.axis.y * self.half_w);
        let v = Point::new(-self.axis.y * self.half_h, self.axis.x * self.half_h);
        let c = self.center;
        let mut pts = [
            Point::new(c.x - u.x - v.x, c.y - u.y - v.y),
            Point::new(c.x + u.x - v.x, c.y + u.y - v.y),
            Point::new(c.x + u.x + v.x, c.y + u.y + v.y),
            Point::new(c.x - u.x + v.x, c.y - u.y + v.y),
        ];
        pts.sort_by(|a, b| a.x.total_cmp(&b.x));
        let (tl, bl) = if pts[1].y > pts[0].y {
            (pts[0], pts[1])
        } else {
            (pts[1], pts[0])
        };
        let (tr, br) = if pts[3].y > pts[2].y {
            (pts[2], pts[3])
        } else {
            (pts[3], pts[2])
        };
        Quad([tl, tr, br, bl])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn hull_drops_interior_points() {
        let pts = [
            Point::new(0., 0.),
            Point::new(4., 0.),
            Point::new(4., 3.),
            Point::new(0., 3.),
            Point::new(2., 1.),
            Point::new(2., 0.),
        ];
        let hull = convex_hull(&pts);
        assert_eq!(hull.len(), 4);
        assert!(close(polygon_area(&hull), 12.));
    }

    #[test]
    fn min_area_rect_of_axis_aligned_and_rotated_boxes() {
        let r = RotatedRect::min_area(&[
            Point::new(1., 1.),
            Point::new(11., 1.),
            Point::new(11., 5.),
            Point::new(1., 5.),
        ])
        .unwrap();
        assert!(close(r.short_side(), 4.));
        let q = r.quad();
        assert_eq!(q, Quad::from_rect(1., 1., 10., 4.));

        // A 10 × 2 box rotated 45°.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let pts: Vec<Point> = [(0., 0.), (10., 0.), (10., 2.), (0., 2.)]
            .iter()
            .map(|&(x, y)| Point::new(x * s - y * s + 20., x * s + y * s))
            .collect();
        let r = RotatedRect::min_area(&pts).unwrap();
        assert!(close(r.short_side(), 2.));
        assert!(close(r.half_w.max(r.half_h), 5.));
        assert!(close(r.quad().area(), 20.));
    }

    #[test]
    fn grow_and_contains() {
        let r = RotatedRect::min_area(&[
            Point::new(0., 0.),
            Point::new(4., 0.),
            Point::new(4., 2.),
            Point::new(0., 2.),
        ])
        .unwrap()
        .grown(1.);
        let q = r.quad();
        assert_eq!(q, Quad::from_rect(-1., -1., 6., 4.));
        assert!(q.contains(Point::new(-1., 0.)));
        assert!(q.contains(Point::new(2., 1.)));
        assert!(!q.contains(Point::new(5.5, 1.)));
        assert!(close(q.perimeter(), 20.));
        assert_eq!(q.edge_size(), (6., 4.));
        assert_eq!(q.rotated_ccw().0[0], Point::new(5., -1.));
    }
}
