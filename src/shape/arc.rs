use std::f64::consts::TAU;

use geo::Coord;


/// Flatten an SVG elliptical arc into the points that follow `from`, ending exactly at `to`.
/// See SVG 1.1 implementation notes F.6.5 and F.6.6.
pub fn flatten_arc(from: Coord, to: Coord, rx: f64, ry: f64, phi_deg: f64, large_arc: bool, sweep: bool, resolution: f64) -> Vec<Coord> {
    if from == to {
        return vec![];
    }

    let mut rx = rx.abs();
    let mut ry = ry.abs();
    if rx == 0.0 || ry == 0.0 {
        return vec![to];
    }

    let phi = phi_deg.to_radians();
    let sin = phi.sin();
    let cos = phi.cos();

    let dx = (from.x - to.x) / 2.0;
    let dy = (from.y - to.y) / 2.0;
    let x1p = cos * dx + sin * dy;
    let y1p = -sin * dx + cos * dy;

    let lambda = x1p.powi(2) / rx.powi(2) + y1p.powi(2) / ry.powi(2);
    if lambda > 1.0 {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }

    let rx2 = rx.powi(2);
    let ry2 = ry.powi(2);
    let num = rx2 * ry2 - rx2 * y1p.powi(2) - ry2 * x1p.powi(2);
    let den = rx2 * y1p.powi(2) + ry2 * x1p.powi(2);
    let mut coef = (num / den).max(0.0).sqrt();
    if large_arc == sweep {
        coef = -coef;
    }

    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cos * cxp - sin * cyp + (from.x + to.x) / 2.0;
    let cy = sin * cxp + cos * cyp + (from.y + to.y) / 2.0;

    let theta1 = ((y1p - cyp) / ry).atan2((x1p - cxp) / rx);
    let theta2 = ((-y1p - cyp) / ry).atan2((-x1p - cxp) / rx);
    let mut dtheta = theta2 - theta1;
    if !sweep && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += TAU;
    }

    let segments = (rx.max(ry) * dtheta.abs() / resolution).ceil().max(1.0) as usize;

    let mut points = Vec::with_capacity(segments);
    for i in 1..segments {
        let t = theta1 + dtheta * i as f64 / segments as f64;
        points.push(Coord {
            x: cx + cos * rx * t.cos() - sin * ry * t.sin(),
            y: cy + sin * rx * t.cos() + cos * ry * t.sin(),
        });
    }

    points.push(to);
    points
}


#[cfg(test)]
mod tests {
    use geo::Vector2DOps;

    use super::*;

    #[test]
    fn arc_half_circle() {
        let from = Coord { x: 0.0, y: 0.0 };
        let to = Coord { x: 2.0, y: 0.0 };
        let center = Coord { x: 1.0, y: 0.0 };

        let ccw = flatten_arc(from, to, 1.0, 1.0, 0.0, false, false, 0.1);
        let cw = flatten_arc(from, to, 1.0, 1.0, 0.0, false, true, 0.1);

        for pts in [&ccw, &cw] {
            for p in pts.iter() {
                assert!(((*p - center).magnitude() - 1.0).abs() < 1e-9);
            }
            assert_eq!(*pts.last().unwrap(), to);
        }

        // Sweep flag set means the positive-angle direction, which is visually clockwise in y-down SVG
        assert!(ccw[ccw.len() / 2].y > 0.5);
        assert!(cw[cw.len() / 2].y < -0.5);
    }

    #[test]
    fn arc_large() {
        let from = Coord { x: 0.0, y: 0.0 };
        let to = Coord { x: 1.0, y: 1.0 };

        let small = flatten_arc(from, to, 1.0, 1.0, 0.0, false, false, 0.1);
        let large = flatten_arc(from, to, 1.0, 1.0, 0.0, true, false, 0.1);

        let ratio = large.len() as f64 / small.len() as f64;
        assert!((ratio - 3.0).abs() < 0.2);
    }

    #[test]
    fn arc_cryptodancer_notch() {
        let from = Coord { x: 140.3089, y: 137.7837 };
        let to = Coord { x: 142.3089, y: 137.7837 };

        let pts = flatten_arc(from, to, 1.4142, 1.4142, 0.0, false, false, 0.1);
        let sagitta = pts.iter().map(|p| (p.y - from.y).abs()).fold(0.0, f64::max);

        assert!((sagitta - 0.414).abs() < 0.01);
    }
}
