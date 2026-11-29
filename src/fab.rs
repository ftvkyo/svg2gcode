use anyhow::{ensure, Result};
use geo::{algorithm::{buffer::{BufferStyle, LineJoin}, orient::Direction}, unary_union, Area, Buffer, Coord, LineString, MultiPolygon, Orient, Polygon, Simplify, Vector2DOps};
use log::debug;

use crate::{config::{JobKind, MachineConfig, ToolConfig}, io::svg_input::SvgPrimitives, shape::EPSILON};

#[derive(Debug)]
pub struct Hole {
    pub center: Coord,
    pub radius: f64,
}

impl Hole {
    pub fn new(center: Coord, radius: f64) -> Self {
        Self {
            center,
            radius,
        }
    }
}

#[derive(Debug)]
pub struct FabContourData {
    pub contours: Vec<LineString>,
    pub depths: Vec<f64>,
}

impl FabContourData {
    pub fn new(polygons: MultiPolygon, depths: Vec<f64>, offset: f64, resolution: f64) -> Self {
        // unary_union sums windings, so oppositely wound copies of a shape would cancel out
        let polygons_united = unary_union(&polygons.orient(Direction::Default));

        let polygons_united = if offset > 0.0 {
            let style = BufferStyle::new(offset).line_join(LineJoin::Round(resolution / offset));
            polygons_united.buffer_with_style(style)
        } else {
            polygons_united
        };

        // Exteriors clockwise and interiors counter-clockwise: climb milling with M3
        let polygons_united = polygons_united.simplify(resolution / 5.0).orient(Direction::Reversed);

        // Union and simplification can leave zero-area rings behind
        let is_degenerate = |ring: &LineString| Polygon::new(ring.clone(), vec![]).unsigned_area() < EPSILON;

        let mut contours = vec![];

        for polygon in polygons_united {
            contours.extend(polygon.interiors().into_iter().filter(|ring| !is_degenerate(ring)).cloned());
            if !is_degenerate(polygon.exterior()) {
                contours.push(polygon.exterior().clone());
            }
        }

        Self {
            contours,
            depths,
        }
    }
}

#[derive(Debug)]
pub struct FabHoleData {
    pub holes: Vec<Hole>,
    pub depth: f64,
}

impl FabHoleData {
    pub fn new(holes: Vec<Hole>, depth: f64) -> Self {
        let mut holes_unique = vec![];

        // Deduplicate holes
        for hole in holes {
            if !holes_unique.iter().any(|h: &Hole| {
                (hole.center - h.center).magnitude_squared() < EPSILON
                && (hole.radius - h.radius).abs() < EPSILON
            }) {
                holes_unique.push(hole);
            }
        }

        Self {
            holes: holes_unique,
            depth,
        }
    }
}

#[derive(Debug)]
pub enum FabOperation {
    Engrave(FabContourData),
    Cut(FabContourData),
    Drilling(FabHoleData),
    Boring {
        data: FabHoleData,
        depth_per_turn: f64,
        bit_radius: f64,
    }
}

impl FabOperation {
    pub fn engrave_with_offset(polygons: MultiPolygon, depth: f64, offset: f64, resolution: f64) -> Self {
        Self::Engrave(FabContourData::new(polygons, vec![depth], offset, resolution))
    }

    pub fn cut(polygons: MultiPolygon, depth: f64, depth_per_pass: f64, bit_radius: f64, resolution: f64) -> Self {
        let passes = (depth / depth_per_pass - EPSILON).ceil().max(1.0) as usize;

        debug!("Cutting in {passes} passes: depth {depth}, depth_per_pass: {depth_per_pass}");

        let depths: Vec<_> = (1..=passes)
            .map(|pass| (depth_per_pass * pass as f64).min(depth))
            .collect();

        Self::Cut(FabContourData::new(polygons, depths, bit_radius, resolution))
    }

    pub fn drill(holes: Vec<Hole>, depth: f64) -> Self {
        Self::Drilling(FabHoleData::new(holes, depth))
    }

    pub fn bore(holes: Vec<Hole>, depth: f64, depth_per_turn: f64, bit_radius: f64) -> Self {
        Self::Boring {
            data: FabHoleData::new(holes, depth),
            bit_radius,
            depth_per_turn,
        }
    }
}

pub fn hole_filter(hole: &Hole, diameter_min: Option<f64>, diameter_max: Option<f64>) -> bool {
    let diameter = hole.radius * 2.0;
    diameter_min.is_none_or(|min| diameter >= min) && diameter_max.is_none_or(|max| diameter <= max)
}

#[derive(Debug, Clone, Copy)]
pub struct Speeds {
    pub feed: f64,
    pub plunge: f64,
    pub rpm: f64,
}

#[derive(Debug)]
pub struct FabData {
    pub speeds: Speeds,
    pub operation: FabOperation,
}

impl FabData {
    pub fn new(config: &MachineConfig, job: &JobKind, tool: &ToolConfig, primitives: SvgPrimitives) -> Result<Self> {
        use crate::config::{JobKind::*, ToolShape};

        let is_drill = matches!(tool.shape, ToolShape::Drill { .. });

        let operation = match *job {
            Isolate { depth, clearance } => {
                ensure!(!is_drill, "Unsupported tool shape for isolating: {:?}", tool.shape);

                let polygons = primitives.polygons(config.resolution);
                FabOperation::engrave_with_offset(polygons, depth, clearance + tool.shape.radius(depth), config.resolution)
            },
            Cut { depth, step } => {
                ensure!(!is_drill, "Unsupported tool shape for cutting: {:?}", tool.shape);

                let polygons = primitives.outlines(config.resolution);
                FabOperation::cut(polygons, depth, step, tool.shape.radius(depth), config.resolution)
            },
            Drill { depth, diameter_min, diameter_max } => {
                ensure!(!matches!(tool.shape, ToolShape::V { .. }), "Unsupported tool shape for drilling: {:?}", tool.shape);
                let radius = tool.shape.radius(depth);

                let holes = primitives.holes()
                    .filter(|h| hole_filter(h, diameter_min, diameter_max))
                    .map(|hole| Hole { radius, ..hole })
                    .collect();

                FabOperation::drill(holes, depth)
            },
            Bore { depth, step, diameter_min, diameter_max } => {
                ensure!(matches!(tool.shape, ToolShape::Square { .. }), "Unsupported tool shape for boring: {:?}", tool.shape);
                let bit_radius = tool.shape.radius(depth);

                let holes: Vec<_> = primitives.holes()
                    .filter(|h| hole_filter(h, diameter_min, diameter_max))
                    .collect();

                for hole in &holes {
                    let hole_radius = hole.radius;
                    ensure!(bit_radius + 0.1 <= hole_radius + EPSILON, "The hole (r={hole_radius}) is too small for boring with the bit (r={bit_radius}), consider increasing diameter_min");
                    ensure!(bit_radius * 2.0 >= hole_radius - EPSILON, "The hole (r={hole_radius}) is too big for boring with the bit (r={bit_radius}), consider reducing diameter_max");
                }

                FabOperation::bore(holes, depth, step, bit_radius)
            },
        };

        Ok(FabData {
            speeds: Speeds {
                feed: tool.feed,
                plunge: tool.plunge.unwrap_or(tool.feed),
                rpm: tool.rpm,
            },
            operation,
        })
    }
}


#[cfg(test)]
mod tests {
    use geo::{polygon, Winding};

    use super::*;

    fn cut_depths(depth: f64, depth_per_pass: f64) -> Vec<f64> {
        match FabOperation::cut(MultiPolygon::new(vec![]), depth, depth_per_pass, 0.5, 0.1) {
            FabOperation::Cut(data) => data.depths,
            _ => unreachable!(),
        }
    }

    #[test]
    fn cut_passes() {
        assert_eq!(cut_depths(1.0, 0.25), vec![0.25, 0.5, 0.75, 1.0]);
        assert_eq!(cut_depths(1.2, 0.25), vec![0.25, 0.5, 0.75, 1.0, 1.2]);
        assert_eq!(cut_depths(0.2, 0.25), vec![0.2]);
    }

    #[test]
    fn contours_united() {
        let polygons = MultiPolygon::new(vec![
            polygon![(x: 0.0, y: 0.0), (x: 1.0, y: 0.0), (x: 1.0, y: 1.0), (x: 0.0, y: 1.0)],
            polygon![(x: 0.5, y: 0.5), (x: 1.5, y: 0.5), (x: 1.5, y: 1.5), (x: 0.5, y: 1.5)],
        ]);

        let data = FabContourData::new(polygons, vec![1.0], 1.0, 0.1);

        assert_eq!(data.contours.len(), 1);
        assert!(data.contours[0].is_cw());
    }

    #[test]
    fn contours_oriented() {
        let polygons = MultiPolygon::new(vec![
            polygon!(
                exterior: [(x: 0.0, y: 0.0), (x: 0.0, y: 3.0), (x: 3.0, y: 3.0), (x: 3.0, y: 0.0)],
                interiors: [[(x: 1.0, y: 1.0), (x: 2.0, y: 1.0), (x: 2.0, y: 2.0), (x: 1.0, y: 2.0)]],
            ),
        ]);

        let data = FabContourData::new(polygons, vec![1.0], 0.0, 0.1);

        let [interior, exterior] = data.contours.as_slice() else {
            panic!("Got {:?}", data.contours);
        };

        assert!(exterior.is_cw());
        assert!(interior.is_ccw());
    }

    #[test]
    fn contours_winding_independent() {
        let polygons = MultiPolygon::new(vec![
            polygon![(x: 0.0, y: 0.0), (x: 1.0, y: 0.0), (x: 1.0, y: 1.0), (x: 0.0, y: 1.0)],
            polygon![(x: 0.0, y: 0.0), (x: 0.0, y: 1.0), (x: 1.0, y: 1.0), (x: 1.0, y: 0.0)],
            polygon![(x: 5.0, y: 5.0), (x: 5.0, y: 6.0), (x: 6.0, y: 6.0), (x: 6.0, y: 5.0)],
        ]);

        let data = FabContourData::new(polygons, vec![1.0], 0.0, 0.1);

        assert_eq!(data.contours.len(), 2, "Got {:?}", data.contours);
    }
}
