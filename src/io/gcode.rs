use geo::{Buffer, Coord, Intersects, Line, LineString, MultiPolygon, Point, Vector2DOps, Winding};
use log::warn;

use crate::{config::MachineConfig, fab::{round, FabContourData, FabData, FabHoleData, FabOperation, Hole, Speeds, Tabs}, io::gcode_generator::GCodeGenerator, shape::EPSILON};


/// Where to enter `contour` nearest to `now`: either end of an open path, or anywhere along a ring.
/// Returns the segment it is on and the point.
fn entry(contour: &LineString, now: Coord) -> (usize, Coord) {
    let last = contour.0.len() - 1;
    let distance = |p: &Coord| (*p - now).magnitude_squared();

    if !contour.is_closed() {
        return match distance(&contour.0[last]) < distance(&contour.0[0]) {
            true => (last, contour.0[last]),
            false => (0, contour.0[0]),
        };
    }

    contour.lines().enumerate()
        .map(|(i, line)| {
            let t = (now - line.start).dot_product(line.delta()) / line.delta().magnitude_squared().max(EPSILON);
            let point = match t {
                t if t <= 0.0 => line.start,
                t if t >= 1.0 => line.end,
                t => line.start + line.delta() * t,
            };
            (i, point)
        })
        .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
        .unwrap()
}

/// `contour` from where it is entered: an open path to its other end, a ring round to the entry again.
fn path_from(contour: &LineString, (segment, point): (usize, Coord)) -> Vec<Coord> {
    if !contour.is_closed() {
        return match segment {
            0 => contour.0.clone(),
            _ => contour.0.iter().rev().copied().collect(),
        };
    }

    let mut path: Vec<_> = std::iter::once(point)
        .chain(contour.0[segment + 1..].iter().copied())
        .chain(contour.0[1..=segment].iter().copied())
        .chain(std::iter::once(point))
        .collect();
    path.dedup();
    path
}

fn find_next_contour(contours: &Vec<&LineString>, now: Coord) -> (usize, (usize, Coord)) {
    contours.iter()
        .map(|c| entry(c, now))
        .enumerate()
        .min_by(|(_, (_, a)), (_, (_, b))| (*a - now).magnitude_squared().total_cmp(&(*b - now).magnitude_squared()))
        .unwrap()
}


/// `ring` split where tabs begin and end, starting at the end of the tab nearest to `now`.
/// Each vertex comes with whether the edge to it crosses a tab.
fn split_at_tabs(ring: &[Coord], tabs: &Tabs, now: Coord) -> Option<Vec<(Coord, bool)>> {
    let lengths: Vec<_> = ring.windows(2).map(|w| (w[1] - w[0]).magnitude()).collect();
    let total: f64 = lengths.iter().sum();

    if tabs.length * tabs.count as f64 >= total {
        warn!("Tabs do not fit on a contour {total:.3} long, leaving them out");
        return None;
    }

    let spans: Vec<_> = (0..tabs.count)
        .map(|i| (i as f64 + 0.5) * total / tabs.count as f64)
        .map(|centre| (centre - tabs.length / 2.0, centre + tabs.length / 2.0))
        .collect();
    let in_tab = |s: f64| spans.iter().any(|&(a, b)| a < s && s < b);

    let mut breaks: Vec<_> = spans.iter().flat_map(|&(a, b)| [a, b]).collect();
    breaks.sort_by(f64::total_cmp);

    // Positions along the ring of its vertices and of the tabs' ends
    let mut points = vec![(ring[0], 0.0)];
    let mut start = 0.0;
    for (w, &length) in ring.windows(2).zip(&lengths) {
        let end = start + length;
        for &s in breaks.iter().filter(|&&s| start < s && s < end) {
            points.push((w[0] + (w[1] - w[0]) * ((s - start) / length), s));
        }
        points.push((w[1], end));
        start = end;
    }

    let tab_ends: Vec<_> = points.iter().enumerate()
        .filter(|(_, (_, s))| spans.iter().any(|&(_, b)| (s - b).abs() < EPSILON))
        .map(|(i, _)| i)
        .collect();
    let first = *tab_ends.iter().min_by(|&&a, &&b| (points[a].0 - now).magnitude_squared().total_cmp(&(points[b].0 - now).magnitude_squared()))?;

    let edges: Vec<_> = points.windows(2).map(|w| (w[1].0, in_tab((w[0].1 + w[1].1) / 2.0))).collect();
    let first_point = (points[first].0, false);

    Some(std::iter::once(first_point).chain(edges[first..].iter().chain(&edges[..first]).copied()).collect())
}


/// Where the tool is, and how deep if it stayed down after a contour.
struct Tool {
    at: Coord,
    down: Option<f64>,
}

impl Tool {
    fn new() -> Self {
        Self { at: Coord { x: 0.0, y: 0.0 }, down: None }
    }

    fn lift(&mut self, gcode: &mut GCodeGenerator) {
        if self.down.take().is_some() {
            gcode.disengage();
        }
    }
}


/// Where the tool may feed from one contour to the next without lifting: within `room`, at most `reach` far.
struct Links {
    room: MultiPolygon,
    reach: f64,
}

impl Links {
    /// For `fd`'s contours at `depth`: the room is where the tool's centre cuts at most a tenth of the resolution beyond what `fd` cuts anyway,
    /// the reach as far as the tool feeds in the time it takes to feed back down from the retract height.
    fn new(config: &MachineConfig, fd: &FabData, depth: f64) -> Self {
        let resolution = config.resolution;
        let retract = config.retract.unwrap_or(config.safe_height);

        // The shrunk area's round joins stray inside their arcs by up to a hundredth of the resolution, which comes off the slack
        let inset = fd.shape.radius(depth) - resolution / 10.0 + resolution / 100.0;
        let room = match inset > 0.0 {
            true => fd.swept(0.0, resolution).buffer_with_style(round(-inset, resolution / 100.0)),
            false => MultiPolygon::new(vec![]),
        };

        Self {
            room,
            reach: fd.speeds.feed * (retract + depth) / fd.speeds.plunge,
        }
    }

    /// Whether `line` is short enough, and starts in the room without crossing its edge.
    fn allow(&self, line: Line) -> bool {
        let length = line.delta().magnitude();
        length < EPSILON || length <= self.reach
            && self.room.intersects(&Point::from(line.start))
            && !self.room.iter()
                .flat_map(|p| std::iter::once(p.exterior()).chain(p.interiors()))
                .flat_map(|ring| ring.lines())
                .any(|edge| edge.intersects(&line))
    }
}


/// Mills every contour of `data`, nearest first from where the tool is.
/// Contours cut in one pass follow on at depth where `links` allow.
fn mill_contours(gcode: &mut GCodeGenerator, data: &FabContourData, tool: &mut Tool, links: Option<&Links>) {
    let single = match (data.depths.as_slice(), data.tabs) {
        ([depth], None) => Some(*depth),
        _ => None,
    };

    let mut contours: Vec<_> = data.contours.iter().collect();
    while !contours.is_empty() {
        let (ci, at) = find_next_contour(&contours, tool.at);
        let contour = contours.remove(ci);
        let closed = contour.is_closed();
        let path = path_from(contour, at);

        // Outside contours run clockwise
        let tabs = data.tabs.filter(|_| contour.is_cw());
        let mut path = tabs.and_then(|tabs| split_at_tabs(&path, &tabs, tool.at))
            .unwrap_or_else(|| path.iter().map(|&p| (p, false)).collect());

        let start = path[0].0;
        let linked = tool.down.is_some() && tool.down == single && links.is_some_and(|links| links.allow(Line::new(tool.at, start)));

        if linked {
            gcode.move_xy(start.x, start.y);
        } else {
            tool.lift(gcode);
            gcode.rapid(start.x, start.y);
            gcode.engage();
        }

        for &depth in &data.depths {
            if !linked {
                gcode.move_z(-depth);
            }

            let tab_top = tabs.filter(|t| depth > t.depth + EPSILON).map(|t| -t.depth);
            let mut lifted = false;

            for &(p, in_tab) in &path[1..] {
                if let Some(z) = tab_top && in_tab != lifted {
                    gcode.move_z(if in_tab { z } else { -depth });
                    lifted = in_tab;
                }
                gcode.move_xy(p.x, p.y);
            }

            // An open path ends away from its start, so the next pass runs it back
            if !closed {
                path.reverse();
            }
        }

        tool.at = path[0].0;
        tool.down = single;
        if single.is_none() {
            gcode.disengage();
        }
    }
}


fn make_gcode_contours(config: &MachineConfig, rings: &[FabContourData], speeds: Speeds, links: Option<&Links>) -> String {
    let mut gcode = GCodeGenerator::new(speeds, config.safe_height, config.retract);

    gcode.spindle_start_cwise(config.spinup);

    let mut tool = Tool::new();
    for data in rings {
        mill_contours(&mut gcode, data, &mut tool, links);
    }
    tool.lift(&mut gcode);

    gcode.spindle_stop();

    gcode.into_string()
}


/// How far the nearest start of `data`'s contours is from `now`.
fn distance_to(data: &FabContourData, now: Coord) -> f64 {
    let contours: Vec<_> = data.contours.iter().collect();
    let (_, (_, point)) = find_next_contour(&contours, now);
    (point - now).magnitude()
}


/// Clears every region, nearest first from where the tool is, all of its rings before the next.
fn make_gcode_regions(config: &MachineConfig, regions: &[Vec<FabContourData>], speeds: Speeds, links: Option<&Links>) -> String {
    let mut regions: Vec<_> = regions.iter().collect();

    let mut gcode = GCodeGenerator::new(speeds, config.safe_height, config.retract);

    gcode.spindle_start_cwise(config.spinup);

    let mut tool = Tool::new();
    while !regions.is_empty() {
        let next = (0..regions.len())
            .min_by(|&a, &b| distance_to(&regions[a][0], tool.at).total_cmp(&distance_to(&regions[b][0], tool.at)))
            .unwrap();

        for data in regions.remove(next) {
            mill_contours(&mut gcode, data, &mut tool, links);
        }
    }
    tool.lift(&mut gcode);

    gcode.spindle_stop();

    gcode.into_string()
}


fn find_next_hole(holes: &Vec<&Hole>, now: Coord) -> usize {
    return holes.iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (a.center - now).magnitude_squared().total_cmp(&(b.center - now).magnitude_squared()))
        .map(|(i, _)| i)
        .unwrap();
}


fn make_gcode_drilling(config: &MachineConfig, data: &FabHoleData, speeds: Speeds) -> String {
    let mut holes: Vec<_> = data.holes.iter().collect();

    let mut gcode = GCodeGenerator::new(speeds, config.safe_height, config.retract);

    gcode.spindle_start_cwise(config.spinup);

    let mut now = Coord { x: 0.0, y: 0.0 };
    while !holes.is_empty() {
        let hole = holes.remove(find_next_hole(&holes, now));
        now = hole.center;

        gcode.rapid(hole.center.x, hole.center.y);
        gcode.engage();
        gcode.move_z(-data.depth);
        gcode.disengage();
    }

    gcode.spindle_stop();

    gcode.into_string()
}


fn make_gcode_boring(config: &MachineConfig, data: &FabHoleData, slots: &FabContourData, depth_per_turn: f64, bit_radius: f64, speeds: Speeds) -> String {
    let mut holes: Vec<_> = data.holes.iter().collect();

    let mut gcode = GCodeGenerator::new(speeds, config.safe_height, config.retract);

    gcode.spindle_start_cwise(config.spinup);

    let mut now = Coord { x: 0.0, y: 0.0 };
    while !holes.is_empty() {
        let hole = holes.remove(find_next_hole(&holes, now));
        now = hole.center;

        let offset = Coord {
            x: hole.radius - bit_radius,
            y: 0.0,
        };

        let helix = hole.center + offset;

        let turns = (data.depth / depth_per_turn - EPSILON).ceil().max(1.0) as usize;

        gcode.rapid(helix.x, helix.y);
        gcode.engage();
        gcode.helix_ccwise(helix.x, helix.y, -data.depth, -offset.x, -offset.y, turns);
        gcode.arc_ccwise(helix.x, helix.y, -offset.x, -offset.y);
        gcode.disengage();
    }

    let mut tool = Tool { at: now, down: None };
    mill_contours(&mut gcode, slots, &mut tool, None);
    tool.lift(&mut gcode);

    gcode.spindle_stop();

    gcode.into_string()
}


pub fn make_gcode(config: &MachineConfig, fd: &FabData) -> String {
    let speeds = fd.speeds;
    match &fd.operation {
        FabOperation::Engrave(rings) => {
            let links = rings.first().map(|data| Links::new(config, fd, data.depths[0]));
            make_gcode_contours(config, rings, speeds, links.as_ref())
        },
        FabOperation::Clear(regions) => {
            let links = regions.first().map(|rings| Links::new(config, fd, rings[0].depths[0]));
            make_gcode_regions(config, regions, speeds, links.as_ref())
        },
        FabOperation::Cut(data) => make_gcode_contours(config, std::slice::from_ref(data), speeds, None),

        FabOperation::Drilling(data) => make_gcode_drilling(config, data, speeds),

        FabOperation::Boring {
            data,
            slots,
            depth_per_turn,
            bit_radius,
        } => make_gcode_boring(config, data, slots, *depth_per_turn, *bit_radius, speeds),
    }
}


#[cfg(test)]
mod tests {
    use geo::{polygon, Area, BooleanOps};

    use super::*;
    use crate::config::{JobKind, ToolShape};

    const CONFIG: MachineConfig = MachineConfig { resolution: 0.1, safe_height: 2.0, retract: Some(0.5), spinup: 2.0 };
    const SPEEDS: Speeds = Speeds { feed: 100.0, plunge: 50.0, rpm: 10000.0 };

    fn bore(depth: f64) -> String {
        let data = FabHoleData::new(vec![Hole::new(Coord { x: 0.0, y: 0.0 }, 1.5)], depth);
        let slots = FabContourData { contours: vec![], depths: vec![], tabs: None };
        make_gcode_boring(&CONFIG, &data, &slots, 0.25, 1.1, SPEEDS)
    }

    #[test]
    fn boring_turns() {
        assert!(bore(1.2).contains(" P5"));
        assert!(bore(0.2).contains(" P1"));
    }

    #[test]
    fn boring_spindle() {
        // A right-hand end mill cuts with M3, and G3 inside a hole is then climb milling
        let gcode = bore(1.2);
        assert!(gcode.lines().any(|l| l == "M3"));
        assert!(gcode.lines().any(|l| l.starts_with("G3 ")));
    }

    #[test]
    fn spinup() {
        let gcode = bore(1.2);
        let lines: Vec<_> = gcode.lines().collect();
        let start = lines.iter().position(|&l| l == "M3").unwrap();
        assert_eq!(lines[start + 1], "G4 P2.0000");
    }

    #[test]
    fn contour_passes() {
        let square = LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)]);
        let data = FabContourData { contours: vec![square], depths: vec![0.25, 0.5, 0.75], tabs: None };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS, None);

        let count = |line| gcode.lines().filter(|&l| l == line).count();
        assert_eq!(count("G0 Z0.5000"), 1);
        assert_eq!(count("G1 Z0 F50"), 1);
        // Once to start at the safe height, once to retract
        assert_eq!(count("G0 Z2.0000"), 2);
    }

    #[test]
    fn plunge_feed() {
        let square = LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)]);
        let data = FabContourData { contours: vec![square], depths: vec![0.25, 0.5], tabs: None };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS, None);

        let feeds: Vec<_> = gcode.lines().filter_map(|l| l.split_once(" F").map(|(_, f)| f)).collect();
        assert_eq!(feeds, ["100", "50", "100", "50", "100"]);
    }

    #[test]
    fn contour_tabs() {
        // Clockwise, 40 long
        let square = LineString::from(vec![(0.0, 0.0), (0.0, 10.0), (10.0, 10.0), (10.0, 0.0), (0.0, 0.0)]);
        let tabs = Tabs { count: 2, length: 4.0, depth: 1.0 };
        let data = FabContourData { contours: vec![square], depths: vec![0.5, 1.5], tabs: Some(tabs) };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS, None);

        let count = |line| gcode.lines().filter(|&l| l.starts_with(line)).count();
        // Only the pass below the tabs' top climbs over both of them
        assert_eq!(count("G1 Z-1.0000"), 2);
        // Down once between the tabs, the contour ends on the second
        assert_eq!(count("G1 Z-1.5000"), 2);

        // Starting at the end of a tab
        let rapid = gcode.lines().find(|l| l.starts_with("G0 X")).unwrap();
        assert_eq!(rapid, "G0 X8.0000 Y0.0000");
    }

    #[test]
    fn contour_start() {
        let near = LineString::from(vec![(11.0, 11.0), (10.0, 11.0), (10.0, 10.0), (11.0, 10.0), (11.0, 11.0)]);
        let far = LineString::from(vec![(20.0, 20.0), (21.0, 20.0), (21.0, 21.0), (20.0, 21.0), (20.0, 20.0)]);
        let data = FabContourData { contours: vec![far, near], depths: vec![0.25], tabs: None };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS, None);

        let rapid = gcode.lines().find(|l| l.starts_with("G0 X")).unwrap();
        assert_eq!(rapid, "G0 X10.0000 Y10.0000");
    }

    #[test]
    fn linked_rings() {
        let square = |a: f64, b: f64| LineString::from(vec![(a, a), (a, b), (b, b), (b, a), (a, a)]);
        let ring = |a: f64, b: f64| FabContourData { contours: vec![square(a, b)], depths: vec![0.25], tabs: None };
        let rings = vec![ring(0.0, 10.0), ring(1.0, 9.0)];
        let plunges = |room: MultiPolygon| {
            let links = Links { room, reach: 2.0 };
            make_gcode_regions(&CONFIG, &[rings.clone()], SPEEDS, Some(&links)).lines().filter(|&l| l.starts_with("G1 Z0")).count()
        };

        // From one ring to the next at depth, unless the way there leaves the room
        let outer = MultiPolygon::new(vec![geo::Rect::new((-1.0, -1.0), (11.0, 11.0)).to_polygon()]);
        assert_eq!(plunges(outer), 1);
        let band = MultiPolygon::new(vec![geo::Polygon::new(square(-1.0, 11.0), vec![square(0.5, 9.5)])]);
        assert_eq!(plunges(band), 2);
    }

    #[test]
    fn link_room() {
        // An L-shaped region cleared with a 3 mm end mill, whose inside corner rounds the room
        let region = MultiPolygon::new(vec![polygon![(x: 0.0, y: 0.0), (x: 20.0, y: 0.0), (x: 20.0, y: 8.0), (x: 8.0, y: 8.0), (x: 8.0, y: 20.0), (x: 0.0, y: 20.0)]]);
        let fd = FabData {
            speeds: SPEEDS,
            shape: ToolShape::Square { diameter: 3.0 },
            operation: FabOperation::clear(region, 0.25, 1.5, CONFIG.resolution),
            kind: JobKind::Clear { depth: 0.25, clearance: 0.0, stepover: 0.5 },
            side: None,
            copper: MultiPolygon::new(vec![]),
        };
        let links = Links::new(&CONFIG, &fd, 0.25);

        // Anywhere in the room, the tool cuts at most a tenth of the resolution beyond the rings
        let resolution = CONFIG.resolution;
        let reach = links.room.buffer_with_style(round(1.5, resolution / 100.0));
        let beyond = reach.difference(&fd.swept(0.0, resolution).buffer(resolution / 10.0 + resolution / 100.0)).unsigned_area();
        assert!(beyond < 1e-6, "{beyond}");
    }

    #[test]
    fn open_paths() {
        let first = LineString::from(vec![(5.0, 0.0), (1.0, 0.0)]);
        let second = LineString::from(vec![(1.0, 1.0), (1.0, 5.0)]);
        let data = FabContourData { contours: vec![second, first], depths: vec![0.25, 0.5], tabs: None };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS, None);

        // From the nearer end, there and back without closing, then on from where the tool is
        let moves: Vec<_> = gcode.lines()
            .filter(|l| l.starts_with("G0 X") || l.starts_with("G1 X"))
            .map(|l| l.split(" F").next().unwrap())
            .collect();
        assert_eq!(moves, [
            "G0 X1.0000 Y0.0000", "G1 X5.0000 Y0.0000", "G1 X1.0000 Y0.0000",
            "G0 X1.0000 Y1.0000", "G1 X1.0000 Y5.0000", "G1 X1.0000 Y1.0000",
        ]);
    }
}
