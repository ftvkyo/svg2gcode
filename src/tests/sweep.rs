//! The area a program removes, read back from its G-code, so tests can check where the tool goes without trusting the code that sent it there.

use anyhow::{Context, Result};
use geo::{BooleanOps, Buffer, Coord, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Vector2DOps};

use super::word;
use crate::{config::ToolShape, fab::round, shape::EPSILON};


/// Cuts at one depth: paths, and plunges that go nowhere.
struct Level {
    depth: f64,
    paths: Vec<LineString>,
    dots: Vec<Point>,
}

/// Where `gcode` cuts `level` or more below the surface with a tool of `shape`.
/// A cut deeper than `level` is as wide there as a cut that much shallower is at the surface.
pub fn sweep(gcode: &str, shape: &ToolShape, level: f64, resolution: f64) -> Result<MultiPolygon> {
    let mut levels: Vec<Level> = vec![];
    let mut add = |depth: f64, path: Vec<Coord>| {
        if path.is_empty() {
            return;
        }
        let i = match levels.iter().position(|l| (l.depth - depth).abs() < EPSILON) {
            Some(i) => i,
            None => {
                levels.push(Level { depth, paths: vec![], dots: vec![] });
                levels.len() - 1
            },
        };
        match path.len() {
            1 => levels[i].dots.push(path[0].into()),
            _ => levels[i].paths.push(path.into()),
        }
    };

    let mut now = Coord { x: 0.0, y: 0.0 };
    let mut z = f64::INFINITY;
    let mut path: Vec<Coord> = vec![];

    for line in gcode.lines() {
        let next = Coord { x: word(line, 'X').unwrap_or(now.x), y: word(line, 'Y').unwrap_or(now.y) };
        let next_z = word(line, 'Z').unwrap_or(z);

        match line.split_whitespace().next() {
            Some("G1") if next_z < 0.0 => {
                if next_z != z {
                    add(-z, std::mem::take(&mut path));
                }
                if path.is_empty() {
                    path.push(now);
                }
                if next != now {
                    path.push(next);
                }
            },
            // A helix is followed by a full circle at the bottom, which is what it leaves
            Some("G3") if !line.contains('Z') => {
                let offset = Coord { x: word(line, 'I').context("G3 without I")?, y: word(line, 'J').context("G3 without J")? };
                let (centre, radius) = (now + offset, offset.magnitude());
                let steps = (std::f64::consts::TAU * radius / resolution).ceil().max(8.0) as usize;
                let start = (-offset.y).atan2(-offset.x);
                add(-z, std::mem::take(&mut path));
                add(-z, (0..=steps).map(|i| {
                    let a = start + std::f64::consts::TAU * i as f64 / steps as f64;
                    centre + Coord { x: radius * a.cos(), y: radius * a.sin() }
                }).collect());
            },
            _ => add(-z, std::mem::take(&mut path)),
        }

        now = next;
        z = next_z;
    }
    add(-z, path);

    let mut swept = MultiPolygon::new(vec![]);
    for l in levels.into_iter().filter(|l| l.depth > 0.0 && l.depth >= level - EPSILON) {
        let radius = shape.radius(l.depth - level);
        if radius <= 0.0 {
            continue;
        }
        let style = || round(radius, resolution / 100.0);
        swept = swept
            .union(&MultiLineString::new(l.paths).buffer_with_style(style()))
            .union(&MultiPoint::new(l.dots).buffer_with_style(style()));
    }

    Ok(swept)
}


#[cfg(test)]
mod tests {
    use geo::Area;

    use super::*;

    const V: ToolShape = ToolShape::V { angle: 90.0, tip: 0.0 };

    #[test]
    fn cut_and_plunge() -> Result<()> {
        let gcode = "G0 X0 Y0\nG1 Z-1\nG1 X10\nG0 Z1\nG0 X20\nG1 Z-0.5\nG0 Z1\n";

        // A 90 degree V-bit 1 deep is 1 wide each way at the surface, and 0.5 wide half way down
        let surface = sweep(gcode, &V, 0.0, 0.01)?;
        assert!((surface.unsigned_area() - (20.0 + std::f64::consts::PI * 1.25)).abs() < 0.05);
        let half = sweep(gcode, &V, 0.5, 0.01)?;
        assert!((half.unsigned_area() - (10.0 + std::f64::consts::PI * 0.25)).abs() < 0.05);
        Ok(())
    }

    #[test]
    fn bore() -> Result<()> {
        let gcode = "G0 X1.5 Y0\nG1 Z0\nG17\nG3 X1.5 Y0 Z-1 I-1.5 J0 P2\nG17\nG3 X1.5 Y0 I-1.5 J0\nG0 Z1\n";
        let square = ToolShape::Square { diameter: 1.0 };

        // A ring 1 wide around a circle of 1.5: the hole is 4 across, the core 2 across
        let area = sweep(gcode, &square, 0.0, 0.01)?.unsigned_area();
        assert!((area - std::f64::consts::PI * (4.0 - 1.0)).abs() < 0.05, "{area}");
        Ok(())
    }
}
