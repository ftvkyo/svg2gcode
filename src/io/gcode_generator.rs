use crate::fab::Speeds;

macro_rules! always_assert_eq {
    ($a:expr, $b:expr) => {
        let a = &$a;
        let b = &$b;
        if a != b {
            panic!("failed assert: {}, got {:?} and {:?}", stringify!($a == $b), a, b);
        }
    }
}

macro_rules! always_assert_ne {
    ($a:expr, $b:expr) => {
        let a = &$a;
        let b = &$b;
        if a == b {
            panic!("failed assert: {}, got {:?} and {:?}", stringify!($a != $b), a, b);
        }
    }
}

/// A coordinate as G-code prints it: four decimals and no negative zero.
struct Num(f64);

impl std::fmt::Display for Num {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let rounded = (self.0 * 1e4).round() / 1e4;
        write!(f, "{:.4}", rounded + 0.0)
    }
}

#[derive(Debug, PartialEq)]
enum GCodeState {
    Stopped,
    SpinningDisengaged,
    SpinningEngaged,
}

use GCodeState::*;

pub struct GCodeGenerator {
    speeds: Speeds,
    safe_height: f64,
    retract: Option<f64>,
    feed: f64,

    state: GCodeState,
    actions: Vec<String>,
}

impl GCodeGenerator {
    pub fn new(speeds: Speeds, safe_height: f64, retract: Option<f64>) -> Self {
        Self {
            speeds,
            safe_height,
            retract,
            feed: speeds.feed,
            state: GCodeState::Stopped,
            actions: vec![
                format!("G90"), // Absolute
                format!("G21"), // Use millimeters
                format!("G1 F{}", speeds.feed), // Feed
                format!("S{}", speeds.rpm), // Spindle
                format!("G0 Z{}", Num(safe_height)), // Go to safe height
            ],
        }
    }

    pub fn spindle_start_cwise(&mut self, spinup: f64) {
        always_assert_eq!(self.state, Stopped);
        self.actions.push(format!("M3"));
        if spinup > 0.0 {
            self.actions.push(format!("G4 P{}", Num(spinup)));
        }
        self.state = SpinningDisengaged;
    }

    pub fn spindle_stop(&mut self) {
        always_assert_eq!(self.state, SpinningDisengaged);
        self.actions.push(format!("M5"));
        self.state = Stopped;
    }

    pub fn engage(&mut self) {
        always_assert_eq!(self.state, SpinningDisengaged);
        if let Some(retract) = self.retract {
            self.actions.push(format!("G0 Z{}", Num(retract)));
        }
        let feed = self.feed_word(self.speeds.plunge);
        self.actions.push(format!("G1 Z0{feed}"));
        self.state = SpinningEngaged;
    }

    pub fn disengage(&mut self) {
        always_assert_eq!(self.state, SpinningEngaged);
        self.actions.push(format!("G0 Z{}", Num(self.safe_height)));
        self.state = SpinningDisengaged;
    }

    pub fn rapid(&mut self, x: f64, y: f64) {
        always_assert_ne!(self.state, SpinningEngaged);
        self.actions.push(format!("G0 X{} Y{}", Num(x), Num(y)));
    }

    pub fn move_xy(&mut self, x: f64, y: f64) {
        always_assert_eq!(self.state, SpinningEngaged);
        let feed = self.feed_word(self.speeds.feed);
        self.actions.push(format!("G1 X{} Y{}{feed}", Num(x), Num(y)));
    }

    pub fn move_z(&mut self, z: f64) {
        always_assert_eq!(self.state, SpinningEngaged);
        let feed = self.feed_word(self.speeds.plunge);
        self.actions.push(format!("G1 Z{}{feed}", Num(z)));
    }

    pub fn helix_ccwise(&mut self, end_x: f64, end_y: f64, end_z: f64, offset_x: f64, offset_y: f64, turns: usize) {
        always_assert_eq!(self.state, SpinningEngaged);

        // 1. Select the axis
        // - G17 - Z-axis, XY-plane
        // - G18 - Y-axis, XZ-plane
        // - G19 - X-axis, YZ-plane

        self.actions.push(format!("G17"));

        // 2. Do the move
        // As viewed from the positive end of the axis:
        // - G2 - clockwise
        // - G3 - counterclockwise

        let feed = self.feed_word(self.speeds.feed);
        self.actions.push(format!("G3 X{} Y{} Z{} I{} J{} P{}{feed}", Num(end_x), Num(end_y), Num(end_z), Num(offset_x), Num(offset_y), turns));
    }

    pub fn arc_ccwise(&mut self, end_x: f64, end_y: f64, offset_x: f64, offset_y: f64) {
        always_assert_eq!(self.state, SpinningEngaged);

        self.actions.push(format!("G17"));
        let feed = self.feed_word(self.speeds.feed);
        self.actions.push(format!("G3 X{} Y{} I{} J{}{feed}", Num(end_x), Num(end_y), Num(offset_x), Num(offset_y)));
    }

    /// An ` F` word if the move needs another feed than the last one.
    fn feed_word(&mut self, feed: f64) -> String {
        if feed == self.feed {
            return String::new();
        }
        self.feed = feed;
        format!(" F{feed}")
    }

    pub fn into_string(mut self) -> String {
        always_assert_eq!(self.state, Stopped);
        self.actions.push(format!("M30"));
        self.actions.join("\n") + "\n"
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinate_precision() {
        let mut gcode = GCodeGenerator::new(Speeds { feed: 100.0, plunge: 100.0, rpm: 10000.0 }, 2.0, None);
        gcode.rapid(31.988999998390675, 0.0);
        assert_eq!(gcode.actions.last().unwrap(), "G0 X31.9890 Y0.0000");

        gcode.rapid(-0.0, -0.00001);
        assert_eq!(gcode.actions.last().unwrap(), "G0 X0.0000 Y0.0000");
    }

    #[test]
    fn program_end() {
        let gcode = GCodeGenerator::new(Speeds { feed: 100.0, plunge: 100.0, rpm: 10000.0 }, 2.0, None);
        assert!(gcode.into_string().ends_with("\nM30\n"));
    }
}
