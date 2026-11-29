use geo::{Coord, LineString, Vector2DOps};

use crate::{config::MachineConfig, fab::{FabContourData, FabData, FabHoleData, FabOperation, Hole, Speeds}, io::gcode_generator::GCodeGenerator, shape::EPSILON};


fn find_next_contour(contours: &Vec<&LineString>, now: Coord) -> (usize, usize) {
    return contours.iter()
        .enumerate()
        .flat_map(|(ci, c)| c.0[..c.0.len() - 1].iter().enumerate().map(move |(vi, &p)| (ci, vi, p)))
        .min_by(|(_, _, a), (_, _, b)| (*a - now).magnitude_squared().total_cmp(&(*b - now).magnitude_squared()))
        .map(|(ci, vi, _)| (ci, vi))
        .unwrap();
}


fn make_gcode_contours(config: &MachineConfig, rings: &[FabContourData], speeds: Speeds) -> String {
    let mut gcode = GCodeGenerator::new(speeds, config.safe_height, config.retract);

    gcode.spindle_start_cwise(config.spinup);

    let mut now = Coord { x: 0.0, y: 0.0 };
    for data in rings {
        let mut contours: Vec<_> = data.contours.iter().collect();
        while !contours.is_empty() {
            let (ci, vi) = find_next_contour(&contours, now);
            let contour = contours.remove(ci);

            assert!(contour.is_closed());

            let len = contour.0.len();
            let ring: Vec<_> = contour.0[vi..len - 1].iter().chain(&contour.0[..=vi]).collect();
            now = *ring[0];

            gcode.rapid(now.x, now.y);
            gcode.engage();

            for &depth in &data.depths {
                gcode.move_z(-depth);

                for p in &ring[1..] {
                    gcode.move_xy(p.x, p.y);
                }
            }

            gcode.disengage();
        }
    }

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


fn make_gcode_boring(config: &MachineConfig, data: &FabHoleData, depth_per_turn: f64, bit_radius: f64, speeds: Speeds) -> String {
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

    gcode.spindle_stop();

    gcode.into_string()
}


pub fn make_gcode(config: &MachineConfig, fd: &FabData) -> String {
    let speeds = fd.speeds;
    match &fd.operation {
        FabOperation::Engrave(rings) => make_gcode_contours(config, rings, speeds),
        FabOperation::Cut(data) => make_gcode_contours(config, std::slice::from_ref(data), speeds),

        FabOperation::Drilling(data) => make_gcode_drilling(config, data, speeds),

        FabOperation::Boring {
            data,
            depth_per_turn,
            bit_radius,
        } => make_gcode_boring(config, data, *depth_per_turn, *bit_radius, speeds),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: MachineConfig = MachineConfig { resolution: 0.1, safe_height: 2.0, retract: Some(0.5), spinup: 2.0 };
    const SPEEDS: Speeds = Speeds { feed: 100.0, plunge: 50.0, rpm: 10000.0 };

    fn bore(depth: f64) -> String {
        let data = FabHoleData::new(vec![Hole::new(Coord { x: 0.0, y: 0.0 }, 1.5)], depth);
        make_gcode_boring(&CONFIG, &data, 0.25, 1.1, SPEEDS)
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
        let data = FabContourData { contours: vec![square], depths: vec![0.25, 0.5, 0.75] };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS);

        let count = |line| gcode.lines().filter(|&l| l == line).count();
        assert_eq!(count("G0 Z0.5000"), 1);
        assert_eq!(count("G1 Z0 F50"), 1);
        // Once to start at the safe height, once to retract
        assert_eq!(count("G0 Z2.0000"), 2);
    }

    #[test]
    fn plunge_feed() {
        let square = LineString::from(vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)]);
        let data = FabContourData { contours: vec![square], depths: vec![0.25, 0.5] };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS);

        let feeds: Vec<_> = gcode.lines().filter_map(|l| l.split_once(" F").map(|(_, f)| f)).collect();
        assert_eq!(feeds, ["100", "50", "100", "50", "100"]);
    }

    #[test]
    fn contour_start() {
        let near = LineString::from(vec![(11.0, 11.0), (10.0, 11.0), (10.0, 10.0), (11.0, 10.0), (11.0, 11.0)]);
        let far = LineString::from(vec![(20.0, 20.0), (21.0, 20.0), (21.0, 21.0), (20.0, 21.0), (20.0, 20.0)]);
        let data = FabContourData { contours: vec![far, near], depths: vec![0.25] };
        let gcode = make_gcode_contours(&CONFIG, &[data], SPEEDS);

        let rapid = gcode.lines().find(|l| l.starts_with("G0 X")).unwrap();
        assert_eq!(rapid, "G0 X10.0000 Y10.0000");
    }
}
