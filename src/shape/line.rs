use geo::{algorithm::buffer::{BufferStyle, LineCap, LineJoin}, Area, Buffer, Coord, Euclidean, Length, LineString, Polygon, Vector2DOps};
use log::warn;

use super::{IntoPolygon, EPSILON, JOIN_TOLERANCE};


#[derive(Clone, Debug, PartialEq)]
pub struct ThickLineString {
    inner: LineString,
    thickness: f64,
}

impl ThickLineString {
    pub fn new(line: LineString, thickness: f64) -> Self {
        assert!(line.0.len() >= 2);
        assert!(thickness > 0.0);
        assert!(Euclidean.length(&line) > 0.0);

        Self {
            inner: line,
            thickness,
        }
    }

    pub fn line(&self) -> &LineString {
        &self.inner
    }

    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    pub fn is_same(&self, other: &Self) -> bool {
        let a = &self.inner.0;
        let b = &other.inner.0;

        if (self.thickness - other.thickness).abs() > EPSILON || a.len() != b.len() {
            return false;
        }

        let close = |(p, q): (&Coord, &Coord)| (*p - *q).magnitude() < EPSILON;
        a.iter().zip(b.iter()).all(close) || a.iter().zip(b.iter().rev()).all(close)
    }

    pub fn can_join(&self, other: &Self) -> bool {
        (self.thickness - other.thickness).abs() < EPSILON && self.touches(other)
    }

    pub fn touches(&self, other: &Self) -> bool {
        let a = self;
        let b = other;

        let a1 = *a.inner.0.first().unwrap();
        let a2 = *a.inner.0.last().unwrap();

        let b1 = *b.inner.0.first().unwrap();
        let b2 = *b.inner.0.last().unwrap();

        return near(a1, b1)
            || near(a1, b2)
            || near(a2, b1)
            || near(a2, b2);
    }

    pub fn join(&mut self, other: Self) {
        let a = self;
        let b = other;

        let a1 = *a.inner.0.first().unwrap();
        let a2 = *a.inner.0.last().unwrap();

        let b1 = *b.inner.0.first().unwrap();
        let b2 = *b.inner.0.last().unwrap();

        if near(a1, b1) {
            a.inner.0.reverse();
            a.inner.0.extend(b.inner.0.into_iter().skip(1));
        } else if near(a1, b2) {
            a.inner.0.reverse();
            a.inner.0.extend(b.inner.0.into_iter().rev().skip(1));
        } else if near(a2, b1) {
            a.inner.0.extend(b.inner.0.into_iter().skip(1));
        } else if near(a2, b2) {
            a.inner.0.extend(b.inner.0.into_iter().rev().skip(1));
        } else {
            panic!("Tried to merge lines that are not connected");
        }

        let first = a.inner.0[0];
        let last = a.inner.0.last_mut().unwrap();
        if near(first, *last) {
            *last = first;
        }
    }
}


fn near(a: Coord, b: Coord) -> bool {
    (a - b).magnitude() < JOIN_TOLERANCE
}

impl IntoPolygon for ThickLineString {
    fn into_polygon(self, resolution: f64) -> Polygon {
        let Self {
            inner,
            thickness,
        } = self;

        if inner.is_closed() {
            warn!("Found a closed loop of lines, ignoring thickness and interpreting as a polygon.");
            return Polygon::new(inner, vec![]);
        }

        let radius = thickness / 2.0;
        let ratio = resolution / radius;
        let style = BufferStyle::new(radius)
            .line_join(LineJoin::Round(ratio))
            .line_cap(LineCap::Round(ratio));

        let mut polygons = inner.buffer_with_style(style).0;

        // The buffer can leave zero-area slivers where segments of very different lengths meet
        polygons.retain(|p| p.unsigned_area() > EPSILON);
        assert_eq!(polygons.len(), 1);
        polygons.pop().unwrap()
    }
}


#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use geo::line_string;

    use crate::tests::init_test_logger;

    use super::*;


#[test]
fn thick_line_vertices() {
    init_test_logger();

    let l1 = ThickLineString::new(line_string![
        (x: 0.0, y: 0.0),
        (x: 0.0, y: 1.0),
    ], 0.02);
    let p1: Polygon = l1.into_polygon(0.1);

    assert_eq!(p1.interiors().len(), 0);

    let lines: Vec<_> = p1.exterior().lines().collect();
    let contains = |start: Coord, end: Coord| {
        lines.iter().any(|l| (l.start - start).magnitude() < EPSILON && (l.end - end).magnitude() < EPSILON)
    };

    // Two vertical lines
    assert!(contains(Coord { x: 0.01, y: 0.0 }, Coord { x: 0.01, y: 1.0 }), "Got {lines:?}");
    assert!(contains(Coord { x: -0.01, y: 1.0 }, Coord { x: -0.01, y: 0.0 }), "Got {lines:?}");

    let area = p1.unsigned_area();
    assert!((area - (0.02 + PI * 0.01 * 0.01)).abs() < 1e-4, "Got {area}");
}

#[test]
fn thick_line_same() {
    let l1 = ThickLineString::new(line_string![(x: 0.0, y: 0.0), (x: 1.0, y: 0.0), (x: 1.0, y: 1.0)], 0.1);
    let l2 = ThickLineString::new(line_string![(x: 1.0, y: 1.0), (x: 1.0, y: 0.0), (x: 0.0, y: 0.0)], 0.1);
    let l3 = ThickLineString::new(line_string![(x: 0.0, y: 0.0), (x: 1.0, y: 0.0), (x: 1.0, y: 1.0)], 0.2);
    let l4 = ThickLineString::new(line_string![(x: 0.0, y: 0.0), (x: 1.0, y: 0.0)], 0.1);

    assert!(l1.is_same(&l1));
    assert!(l1.is_same(&l2));
    assert!(!l1.is_same(&l3));
    assert!(!l1.is_same(&l4));
}

#[test]
fn thick_line_join_rounded() {
    // From the Edge.Cuts of josefadamcik/Sofle_Pico
    let mut l = ThickLineString::new(line_string![(x: 226.8249, y: 42.8749), (x: 225.4887, y: 41.3739)], 0.1);
    for next in [
        line_string![(x: 225.4887, y: 41.3739), (x: 180.0, y: 41.3739), (x: 180.0, y: 119.0749)],
        line_string![(x: 180.0, y: 119.0749), (x: 226.8248, y: 119.0749), (x: 226.8248, y: 42.8750)],
    ] {
        let next = ThickLineString::new(next, 0.1);
        assert!(l.can_join(&next));
        l.join(next);
    }

    assert_eq!(l.inner.0.len(), 6);
    assert!(l.inner.is_closed());
}

#[test]
fn thick_line_into_arc() {
    init_test_logger();

    // From the Edge.Cuts of diepala/cantor
    let from = Coord { x: 179.81, y: 137.01 };
    let to = Coord { x: 141.84, y: 129.87 };

    let mut points = vec![Coord { x: 187.5139, y: 140.6915 }, from];
    points.extend(crate::shape::flatten_arc(from, to, 71.4521, 71.4521, 0.0, false, false, 0.1));

    let p = ThickLineString::new(LineString::new(points), 0.1).into_polygon(0.1);
    assert!(p.unsigned_area() > 4.7);
}
}
