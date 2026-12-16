use anyhow::{bail, ensure, Result};
use geo::{algorithm::{buffer::{BufferStyle, LineCap, LineJoin}, orient::Direction}, unary_union, AffineOps, AffineTransform, Area, BooleanOps, Buffer, Coord, Distance, Euclidean, Intersects, LineString, MultiLineString, MultiPolygon, Orient, Point, Polygon, Simplify, Vector2DOps};
use log::{debug, warn};

use crate::{config::{JobKind, MachineConfig, Side, ToolConfig, ToolShape}, io::Input, shape::EPSILON};

#[derive(Debug, Clone)]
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

/// A hole of `radius` swept from `start` to `end`.
#[derive(Debug)]
pub struct Slot {
    pub start: Coord,
    pub end: Coord,
    pub radius: f64,
}

impl Slot {
    /// The path of a tool of `bit_radius` around the inside of the slot, counter-clockwise to climb.
    pub fn contour(&self, bit_radius: f64, resolution: f64) -> LineString {
        let inset = self.radius - bit_radius;
        if inset < EPSILON {
            return LineString::from(vec![self.start, self.end, self.start]);
        }

        let style = BufferStyle::new(inset)
            .line_join(LineJoin::Round(resolution / inset))
            .line_cap(LineCap::Round(resolution / inset));
        let stadium = geo::Line::new(self.start, self.end).buffer_with_style(style);

        stadium.orient(Direction::Default).0.into_iter()
            .map(|p| p.exterior().clone())
            .next()
            .unwrap_or_else(|| LineString::from(vec![self.start, self.end, self.start]))
    }

    /// Centres of plunges from `start` to `end`, at most `spacing` apart.
    pub fn plunges(&self, spacing: f64) -> impl Iterator<Item = Coord> {
        let (start, end) = (self.start, self.end);
        let steps = ((end - start).magnitude() / spacing - EPSILON).ceil().max(1.0) as usize;
        (0..=steps).map(move |i| start + (end - start) * (i as f64 / steps as f64))
    }
}

/// Bridges left standing on outside contours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tabs {
    pub count: usize,
    /// Length of each tab along the tool's path, so wider than the tab by the tool's diameter.
    pub length: f64,
    /// Depth of the tabs' top below the surface.
    pub depth: f64,
}

#[derive(Debug, Clone)]
pub struct FabContourData {
    pub contours: Vec<LineString>,
    pub depths: Vec<f64>,
    pub tabs: Option<Tabs>,
}

impl FabContourData {
    pub fn new(polygons: MultiPolygon, depths: Vec<f64>, offset: f64, resolution: f64) -> Self {
        Self::rings(polygons, depths, &[offset], resolution).remove(0)
    }

    /// Contours around the union of `polygons` at each of `offsets`.
    pub fn rings(polygons: MultiPolygon, depths: Vec<f64>, offsets: &[f64], resolution: f64) -> Vec<Self> {
        // unary_union sums windings, so oppositely wound copies of a shape would cancel out
        let united = unary_union(&polygons.orient(Direction::Default));

        offsets.iter()
            .map(|&offset| Self::around(&united, depths.clone(), offset, resolution))
            .collect()
    }

    fn around(united: &MultiPolygon, depths: Vec<f64>, offset: f64, resolution: f64) -> Self {
        let polygons_united = if offset > 0.0 {
            let style = BufferStyle::new(offset).line_join(LineJoin::Round(resolution / offset));
            united.buffer_with_style(style)
        } else {
            united.clone()
        };

        // Exteriors clockwise and interiors counter-clockwise: climb milling with M3
        Self {
            contours: rings_of(polygons_united, Direction::Reversed, resolution),
            depths,
            tabs: None,
        }
    }

    /// The same contours, run the other way.
    pub fn reversed(&self) -> Self {
        Self {
            contours: self.contours.iter().map(|c| c.0.iter().rev().copied().collect()).collect(),
            depths: self.depths.clone(),
            tabs: self.tabs,
        }
    }
}

/// The rings of `polygons`, simplified and oriented, interiors before their exterior.
fn rings_of(polygons: MultiPolygon, direction: Direction, resolution: f64) -> Vec<LineString> {
    let polygons = polygons.simplify(resolution / 5.0).orient(direction);

    // Union and simplification can leave zero-area rings behind
    let is_degenerate = |ring: &LineString| Polygon::new(ring.clone(), vec![]).unsigned_area() < EPSILON;

    let mut rings = vec![];

    for polygon in polygons {
        rings.extend(polygon.interiors().into_iter().filter(|ring| !is_degenerate(ring)).cloned());
        if !is_degenerate(polygon.exterior()) {
            rings.push(polygon.exterior().clone());
        }
    }

    rings
}

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
pub enum FabOperation {
    /// Rings milled one after another.
    Engrave(Vec<FabContourData>),
    /// Regions cleared one after another, each one ring after another.
    Clear(Vec<Vec<FabContourData>>),
    Cut(FabContourData),
    Drilling(FabHoleData),
    Boring {
        data: FabHoleData,
        /// Slots, milled around their inside.
        slots: FabContourData,
        depth_per_turn: f64,
        bit_radius: f64,
    }
}

impl FabOperation {
    /// Innermost ring first, then the innermost ring again the other way if `deburr`.
    pub fn isolate(polygons: MultiPolygon, depth: f64, offsets: &[f64], deburr: bool, resolution: f64) -> Self {
        let mut rings = FabContourData::rings(polygons, vec![depth], offsets, resolution);
        if deburr {
            rings.push(rings[0].reversed());
        }
        Self::Engrave(rings)
    }

    /// Along `lines`, and around the outline of `filled`, all in one go so the tool takes the nearest next.
    pub fn engrave(lines: Vec<LineString>, filled: MultiPolygon, depth: f64, resolution: f64) -> Self {
        let mut data = FabContourData::new(filled, vec![depth], 0.0, resolution);
        data.contours.extend(lines);
        Self::Engrave(vec![data])
    }

    pub fn cut(polygons: MultiPolygon, depth: f64, depth_per_pass: f64, bit_radius: f64, tabs: Option<Tabs>, resolution: f64) -> Self {
        let depths = steps(depth, depth_per_pass);

        debug!("Cutting in {} passes: depth {depth}, depth_per_pass: {depth_per_pass}", depths.len());

        Self::Cut(FabContourData { tabs, ..FabContourData::new(polygons, depths, bit_radius, resolution) })
    }

    /// For each part of `region`, where the tool's centre may go, rings from its edge inwards 0.4 tool diameters apart.
    /// The material kept is outside them, so they run the other way round than contours around copper to climb.
    pub fn clear(region: MultiPolygon, depth: f64, radius: f64, resolution: f64) -> Self {
        let step = 0.8 * radius;

        let mut regions = vec![];

        for polygon in region {
            let mut rings = vec![];
            let part = MultiPolygon::new(vec![polygon]);
            let mut area = part.clone();
            let mut k = 0;

            while !area.0.is_empty() {
                let contours = rings_of(area, Direction::Default, resolution);
                if !contours.is_empty() {
                    rings.push(FabContourData { contours, depths: vec![depth], tabs: None });
                }

                // Inset the part itself: insetting the last ring again piles up arc vertices that stall the buffer
                k += 1;
                let inset = step * k as f64;
                area = part.buffer_with_style(BufferStyle::new(-inset).line_join(LineJoin::Round(resolution / inset)));
                area.0.retain(|p| p.unsigned_area() > EPSILON);
            }

            if !rings.is_empty() {
                regions.push(rings);
            }
        }

        Self::Clear(regions)
    }

    pub fn drill(holes: Vec<Hole>, depth: f64) -> Self {
        Self::Drilling(FabHoleData::new(holes, depth))
    }

    pub fn bore(holes: Vec<Hole>, slots: FabContourData, depth: f64, depth_per_turn: f64, bit_radius: f64) -> Self {
        Self::Boring {
            data: FabHoleData::new(holes, depth),
            slots,
            bit_radius,
            depth_per_turn,
        }
    }
}

/// Round joins and caps for a buffer of `distance`, their chords at most `deviation` inside the arcs.
pub fn round(distance: f64, deviation: f64) -> BufferStyle<f64> {
    let angle = 2.0 * (1.0 - (deviation / distance.abs()).min(1.0)).acos();
    BufferStyle::new(distance).line_join(LineJoin::Round(angle)).line_cap(LineCap::Round(angle))
}

/// Depths of passes down to `depth`, at most `step` apart.
fn steps(depth: f64, step: f64) -> Vec<f64> {
    let passes = (depth / step - EPSILON).ceil().max(1.0) as usize;
    (1..=passes).map(|pass| (step * pass as f64).min(depth)).collect()
}

/// Separate pieces of `copper` that a ring `offset` around it goes around together, and the smallest gap between two of them.
pub fn unseparated(copper: &MultiPolygon, offset: f64, resolution: f64) -> Option<(usize, f64)> {
    if offset <= 0.0 {
        return None;
    }

    let pieces = unary_union(&copper.orient(Direction::Default));
    let grown = pieces.buffer_with_style(BufferStyle::new(offset).line_join(LineJoin::Round(resolution / offset)));

    let mut count = 0;
    let mut gap = f64::INFINITY;

    for area in &grown {
        // A piece's edge is inside the area grown from it
        let inside: Vec<_> = pieces.iter().filter(|p| area.intersects(&Point::from(p.exterior().0[0]))).collect();
        if inside.len() < 2 {
            continue;
        }

        count += inside.len();
        for (i, a) in inside.iter().enumerate() {
            for b in &inside[i + 1..] {
                gap = gap.min(Euclidean.distance(*a, *b));
            }
        }
    }

    (count > 0).then_some((count, gap))
}

/// Offsets of the tool's centre for isolation rings that overlap by half the cut until they clear `width`.
fn isolation_offsets(clearance: f64, radius: f64, width: Option<f64>) -> Result<Vec<f64>> {
    let passes = match width {
        Some(width) => {
            ensure!(radius > 0.0, "A tool that cuts no width cannot isolate {width} wide");
            ((width - 2.0 * radius) / radius - EPSILON).ceil().max(0.0) as usize + 1
        },
        None => 1,
    };

    Ok((1..=passes).map(|k| clearance + radius * k as f64).collect())
}

pub fn hole_filter(radius: f64, diameter_min: Option<f64>, diameter_max: Option<f64>) -> bool {
    let diameter = radius * 2.0;
    diameter_min.is_none_or(|min| diameter >= min) && diameter_max.is_none_or(|max| diameter <= max)
}

#[derive(Debug, Clone, Copy)]
pub struct Speeds {
    pub feed: f64,
    pub plunge: f64,
    pub rpm: f64,
}

impl Speeds {
    pub fn of(tool: &ToolConfig) -> Self {
        Self {
            feed: tool.feed,
            plunge: tool.plunge.unwrap_or(tool.feed),
            rpm: tool.rpm,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FabData {
    pub speeds: Speeds,
    pub shape: ToolShape,
    pub operation: FabOperation,
    pub kind: JobKind,
    /// The side milled, if the job has a board.
    pub side: Option<Side>,
    /// The copper the job mills around, for the overview.
    pub copper: MultiPolygon,
}

impl FabData {
    pub fn new(config: &MachineConfig, job: &JobKind, tool: &ToolConfig, input: Input) -> Result<Self> {
        use crate::config::{JobKind::*, TabsConfig};

        let is_drill = matches!(tool.shape, ToolShape::Drill { .. });
        let mut copper = MultiPolygon::new(vec![]);

        let operation = match *job {
            Isolate { depth, clearance, width, deburr } => {
                ensure!(!is_drill, "Unsupported tool shape for isolating: {:?}", tool.shape);

                let offsets = isolation_offsets(clearance, tool.shape.radius(depth), width)?;

                let polygons = input.svg()?.polygons(config.resolution);
                copper = polygons.clone();
                FabOperation::isolate(polygons, depth, &offsets, deburr, config.resolution)
            },
            Engrave { depth } => {
                ensure!(!is_drill, "Unsupported tool shape for engraving: {:?}", tool.shape);

                let (lines, filled) = input.svg()?.centrelines(config.resolution);
                FabOperation::engrave(lines, filled, depth, config.resolution)
            },
            Cut { depth, step, tabs } => {
                ensure!(!is_drill, "Unsupported tool shape for cutting: {:?}", tool.shape);

                let radius = tool.shape.radius(depth);
                let tabs = match tabs {
                    Some(TabsConfig { count, width, height }) => {
                        ensure!(count > 0 && width > 0.0 && 0.0 < height && height < depth, "Tabs should be at least one, have a width, and be lower than the cut");
                        Some(Tabs { count, length: width + 2.0 * radius, depth: depth - height })
                    },
                    None => None,
                };

                let polygons = input.svg()?.outlines(config.resolution);
                FabOperation::cut(polygons, depth, step, radius, tabs, config.resolution)
            },
            Drill { depth, diameter_min, diameter_max } => {
                ensure!(!matches!(tool.shape, ToolShape::V { .. }), "Unsupported tool shape for drilling: {:?}", tool.shape);
                let radius = tool.shape.radius(depth);

                let drills = input.drills();
                let slots: Vec<_> = drills.slots.iter().filter(|s| hole_filter(s.radius, diameter_min, diameter_max)).collect();

                let wide = slots.iter().filter(|s| s.radius > radius + 0.05).count();
                if wide > 0 {
                    warn!("{wide} slots are wider than the drill, consider boring them");
                }

                // A slot is a row of plunges half the tool's diameter apart, so a drill bit is only loaded axially
                let plunges = slots.into_iter().flat_map(|s| s.plunges(radius));

                let holes = drills.holes.into_iter()
                    .filter(|h| hole_filter(h.radius, diameter_min, diameter_max))
                    .map(|h| h.center)
                    .chain(plunges)
                    .map(|center| Hole::new(center, radius))
                    .collect();

                FabOperation::drill(holes, depth)
            },
            Pins { .. } | Clear { .. } => bail!("Pins and clearing need the board"),
            Bore { depth, step, diameter_min, diameter_max } => {
                ensure!(matches!(tool.shape, ToolShape::Square { .. }), "Unsupported tool shape for boring: {:?}", tool.shape);
                let bit_radius = tool.shape.radius(depth);

                let drills = input.drills();

                let holes: Vec<_> = drills.holes.into_iter()
                    .filter(|h| hole_filter(h.radius, diameter_min, diameter_max))
                    .collect();

                for hole in &holes {
                    let hole_radius = hole.radius;
                    ensure!(bit_radius + 0.1 <= hole_radius + EPSILON, "The hole (r={hole_radius}) is too small for boring with the bit (r={bit_radius}), consider increasing diameter_min");
                    ensure!(bit_radius * 2.0 >= hole_radius - EPSILON, "The hole (r={hole_radius}) is too big for boring with the bit (r={bit_radius}), consider reducing diameter_max");
                }

                let slots: Vec<_> = drills.slots.iter()
                    .filter(|s| hole_filter(s.radius, diameter_min, diameter_max))
                    .collect();

                for slot in &slots {
                    let slot_radius = slot.radius;
                    ensure!(bit_radius <= slot_radius + EPSILON, "The slot (r={slot_radius}) is narrower than the bit (r={bit_radius}), consider increasing diameter_min");
                    ensure!(bit_radius * 2.0 >= slot_radius - EPSILON, "The slot (r={slot_radius}) is too wide for the bit (r={bit_radius}), consider reducing diameter_max");
                }

                let slots = FabContourData {
                    contours: slots.iter().map(|s| s.contour(bit_radius, config.resolution)).collect(),
                    depths: steps(depth, step),
                    tabs: None,
                };

                FabOperation::bore(holes, slots, depth, step, bit_radius)
            },
        };

        Ok(FabData {
            speeds: Speeds::of(tool),
            shape: tool.shape,
            operation,
            kind: job.clone(),
            side: None,
            copper,
        })
    }

    /// Moves everything by `transform`, keeping the direction contours are milled in.
    pub fn transform(&mut self, transform: &AffineTransform) {
        let mirrors = transform.a() * transform.e() - transform.b() * transform.d() < 0.0;

        let contours = |data: &mut FabContourData| for contour in &mut data.contours {
            contour.affine_transform_mut(transform);
            if mirrors {
                contour.0.reverse();
            }
        };

        let holes = |data: &mut FabHoleData| for hole in &mut data.holes {
            hole.center = transform.apply(hole.center);
        };

        self.copper.affine_transform_mut(transform);

        match &mut self.operation {
            FabOperation::Engrave(rings) => rings.iter_mut().for_each(contours),
            FabOperation::Clear(regions) => regions.iter_mut().flatten().for_each(contours),
            FabOperation::Cut(data) => contours(data),
            FabOperation::Drilling(data) => holes(data),
            FabOperation::Boring { data, slots, .. } => {
                holes(data);
                contours(slots);
            },
        }
    }

    /// Where the job cuts `level` or more below the surface, within a hundredth of `resolution`.
    /// A cut is as wide there as a cut that much shallower is at the surface.
    pub fn swept(&self, level: f64, resolution: f64) -> MultiPolygon {
        let round = |radius: f64| round(radius, resolution / 100.0);
        let reaches = |depth: f64| depth > level - EPSILON;

        let contours = |data: &FabContourData| {
            // Tabs stand above the deepest pass
            let depth = data.depths.iter().copied().fold(0.0, f64::max);
            let depth = data.tabs.map_or(depth, |t| t.depth.min(depth));
            let radius = self.shape.radius(depth - level);
            match reaches(depth) && radius > 0.0 {
                true => MultiLineString::new(data.contours.clone()).buffer_with_style(round(radius)),
                false => MultiPolygon::new(vec![]),
            }
        };

        let holes = |data: &FabHoleData| match reaches(data.depth) {
            true => unary_union(&data.holes.iter().flat_map(|h| Point::from(h.center).buffer_with_style(round(h.radius))).collect::<Vec<_>>()),
            false => MultiPolygon::new(vec![]),
        };

        let parts: Vec<_> = match &self.operation {
            FabOperation::Engrave(rings) => rings.iter().map(contours).collect(),
            FabOperation::Clear(regions) => regions.iter().flatten().map(contours).collect(),
            FabOperation::Cut(data) => vec![contours(data)],
            FabOperation::Drilling(data) => vec![holes(data)],
            FabOperation::Boring { data, slots, .. } => vec![holes(data), contours(slots)],
        };

        parts.iter().fold(MultiPolygon::new(vec![]), |swept, part| swept.union(part))
    }
}


#[cfg(test)]
mod tests {
    use geo::{polygon, BoundingRect, Winding};

    use super::*;

    fn cut_depths(depth: f64, depth_per_pass: f64) -> Vec<f64> {
        match FabOperation::cut(MultiPolygon::new(vec![]), depth, depth_per_pass, 0.5, None, 0.1) {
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
    fn slot_contour() {
        let slot = Slot { start: Coord { x: 0.0, y: 0.0 }, end: Coord { x: 2.0, y: 0.0 }, radius: 0.8 };

        // Inset by the bit, so the path reaches 0.3 beyond the ends and to the sides
        let contour = slot.contour(0.5, 0.01);
        assert!(contour.is_ccw());
        let rect = contour.bounding_rect().unwrap();
        assert!((rect.min().x + 0.3).abs() < 0.01 && (rect.max().x - 2.3).abs() < 0.01);
        assert!((rect.max().y - 0.3).abs() < 0.01);

        // As wide as the bit: there and back along the centreline
        assert_eq!(slot.contour(0.8, 0.01).0, [slot.start, slot.end, slot.start]);
    }

    #[test]
    fn slot_plunges() {
        let slot = Slot { start: Coord { x: 0.0, y: 0.0 }, end: Coord { x: 1.0, y: 0.0 }, radius: 0.75 };
        let xs = |spacing| slot.plunges(spacing).map(|c| c.x).collect::<Vec<_>>();

        assert_eq!(xs(0.5), vec![0.0, 0.5, 1.0]);
        assert_eq!(xs(0.4), vec![0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]);
        assert_eq!(xs(2.0), vec![0.0, 1.0]);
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
    fn isolation_passes() {
        assert_eq!(isolation_offsets(0.1, 0.1, None).unwrap(), [0.2]);
        assert_eq!(isolation_offsets(0.1, 0.1, Some(0.2)).unwrap(), [0.2]);
        assert_eq!(isolation_offsets(0.1, 0.1, Some(0.3)).unwrap().len(), 2);
        assert_eq!(isolation_offsets(0.1, 0.1, Some(0.5)).unwrap().len(), 4);
        assert!(isolation_offsets(0.1, 0.0, Some(0.5)).is_err());
    }

    #[test]
    fn isolation_deburr() {
        let polygons = MultiPolygon::new(vec![polygon![(x: 0.0, y: 0.0), (x: 1.0, y: 0.0), (x: 1.0, y: 1.0), (x: 0.0, y: 1.0)]]);

        let FabOperation::Engrave(rings) = FabOperation::isolate(polygons, 0.1, &[0.2, 0.3], true, 0.1) else {
            unreachable!();
        };

        assert_eq!(rings.len(), 3);
        assert!(rings[0].contours[0].is_cw());
        assert!(rings[2].contours[0].is_ccw());
        assert_eq!(rings[0].contours[0].0.len(), rings[2].contours[0].0.len());
    }

    #[test]
    fn engraving_paths() {
        let lines = vec![LineString::from(vec![(0.0, 0.0), (0.0, 2.0), (1.0, 2.0)])];
        let filled = MultiPolygon::new(vec![
            polygon![(x: 5.0, y: 0.0), (x: 6.0, y: 0.0), (x: 6.0, y: 1.0), (x: 5.0, y: 1.0)],
            polygon![(x: 5.5, y: 0.5), (x: 6.5, y: 0.5), (x: 6.5, y: 1.5), (x: 5.5, y: 1.5)],
        ]);

        let FabOperation::Engrave(rings) = FabOperation::engrave(lines.clone(), filled, 0.1, 0.1) else {
            unreachable!();
        };

        // Overlapping fills share one outline, the line stays open
        let [data] = rings.as_slice() else {
            panic!("Got {rings:?}");
        };
        assert_eq!(data.contours.len(), 2);
        assert!(data.contours[0].is_cw());
        assert_eq!(data.contours[1], lines[0]);
    }

    #[test]
    fn clearing_rings() {
        let region = MultiPolygon::new(vec![polygon!(
            exterior: [(x: 0.0, y: 0.0), (x: 10.0, y: 0.0), (x: 10.0, y: 10.0), (x: 0.0, y: 10.0)],
            interiors: [[(x: 4.0, y: 4.0), (x: 6.0, y: 4.0), (x: 6.0, y: 6.0), (x: 4.0, y: 6.0)]],
        )]);

        let FabOperation::Clear(regions) = FabOperation::clear(region, 0.1, 0.5, 0.1) else {
            unreachable!();
        };
        let [rings] = regions.as_slice() else {
            panic!("Got {regions:?}");
        };

        // From the edge inwards 0.4 mm apart: five across the 4 mm band, one more in its corners
        assert_eq!(rings.len(), 6);

        // The kept material is outside the region and inside its hole
        let [hole, edge] = rings[0].contours.as_slice() else {
            panic!("Got {:?}", rings[0].contours);
        };
        assert!(edge.is_ccw());
        assert!(hole.is_cw());
    }

    #[test]
    fn clearing_regions() {
        let square = |x: f64| polygon![(x: x, y: 0.0), (x: x + 2.0, y: 0.0), (x: x + 2.0, y: 2.0), (x: x, y: 2.0)];
        let region = MultiPolygon::new(vec![square(0.0), square(5.0)]);

        let FabOperation::Clear(regions) = FabOperation::clear(region, 0.1, 0.5, 0.1) else {
            unreachable!();
        };

        // Each square on its own, every ring of it one contour
        assert_eq!(regions.len(), 2);
        assert!(regions.iter().flatten().all(|r| r.contours.len() == 1));
    }

    #[test]
    fn unseparated_copper() {
        let square = |x: f64| polygon![(x: x, y: 0.0), (x: x + 1.0, y: 0.0), (x: x + 1.0, y: 1.0), (x: x, y: 1.0)];
        let copper = MultiPolygon::new(vec![square(0.0), square(1.5), square(5.0)]);

        // A ring 0.25 off touches between the squares 0.5 apart, the third stays on its own
        let (count, gap) = unseparated(&copper, 0.26, 0.05).unwrap();
        assert_eq!(count, 2);
        assert!((gap - 0.5).abs() < 1e-9);
        assert!(unseparated(&copper, 0.24, 0.05).is_none());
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
