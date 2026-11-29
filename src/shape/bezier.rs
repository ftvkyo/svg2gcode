use geo::{Coord, Vector2DOps};


/// Flatten a quadratic Bezier curve into the points that follow `from`, ending exactly at `to`.
pub fn flatten_quadratic(from: Coord, c: Coord, to: Coord, resolution: f64) -> Vec<Coord> {
    let length = (c - from).magnitude() + (to - c).magnitude();

    flatten(length, to, resolution, |t| {
        let s = 1.0 - t;
        from * (s * s) + c * (2.0 * s * t) + to * (t * t)
    })
}


/// Flatten a cubic Bezier curve into the points that follow `from`, ending exactly at `to`.
pub fn flatten_cubic(from: Coord, c1: Coord, c2: Coord, to: Coord, resolution: f64) -> Vec<Coord> {
    let length = (c1 - from).magnitude() + (c2 - c1).magnitude() + (to - c2).magnitude();

    flatten(length, to, resolution, |t| {
        let s = 1.0 - t;
        from * (s * s * s) + c1 * (3.0 * s * s * t) + c2 * (3.0 * s * t * t) + to * (t * t * t)
    })
}


/// `length` is that of the control polygon, which is never shorter than the curve.
fn flatten(length: f64, to: Coord, resolution: f64, at: impl Fn(f64) -> Coord) -> Vec<Coord> {
    let segments = (length / resolution).ceil().max(1.0) as usize;

    let mut points = Vec::with_capacity(segments);
    for i in 1..segments {
        points.push(at(i as f64 / segments as f64));
    }

    points.push(to);
    points
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_quarter_circle() {
        // From the Edge.Cuts of foostan/crkbd
        let from = Coord { x: 25.0, y: 10.0 };
        let to = Coord { x: 30.0, y: 15.0 };
        let center = Coord { x: 25.0, y: 15.0 };

        let pts = flatten_cubic(from, Coord { x: 27.7614, y: 10.0 }, Coord { x: 30.0, y: 12.2386 }, to, 0.1);

        assert_eq!(*pts.last().unwrap(), to);
        for (a, b) in std::iter::once(&from).chain(pts.iter()).zip(pts.iter()) {
            assert!((*b - *a).magnitude() <= 0.1);
            assert!(((*b - center).magnitude() - 5.0).abs() < 0.01);
        }
    }

    #[test]
    fn quadratic_midpoint() {
        let from = Coord { x: 0.0, y: 0.0 };
        let to = Coord { x: 2.0, y: 0.0 };

        let pts = flatten_quadratic(from, Coord { x: 1.0, y: 0.75 }, to, 0.125);

        assert_eq!(pts.len(), 20);
        assert_eq!(pts[9], Coord { x: 1.0, y: 0.375 });
        assert_eq!(*pts.last().unwrap(), to);
    }

    #[test]
    fn degenerate() {
        let p = Coord { x: 1.0, y: 1.0 };

        assert_eq!(flatten_cubic(p, p, p, p, 0.1), vec![p]);
    }
}
