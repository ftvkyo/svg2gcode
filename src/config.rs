use std::{collections::{BTreeMap, HashSet}, path::PathBuf, str::FromStr};

use anyhow::{ensure, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq, Clone, Copy)]
#[serde(tag = "shape", rename_all = "lowercase", deny_unknown_fields)]
pub enum ToolShape {
    V {
        /// Included angle in degrees.
        angle: f64,
        /// Width of the flat tip.
        tip: f64,
    },
    Square {
        diameter: f64,
    },
    Drill {
        diameter: f64,
    },
}

impl ToolShape {
    /// Radius of the cut at `depth`.
    pub fn radius(&self, depth: f64) -> f64 {
        match *self {
            ToolShape::V { angle, tip } => tip / 2.0 + depth * (angle / 2.0).to_radians().tan(),
            ToolShape::Square { diameter } | ToolShape::Drill { diameter } => diameter / 2.0,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ToolConfig {
    #[serde(flatten)]
    pub shape: ToolShape,
    pub feed: f64,
    /// Feed along Z, `feed` by default.
    pub plunge: Option<f64>,
    pub rpm: f64,
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
pub struct TabsConfig {
    /// Tabs on each outside contour, spread evenly along it.
    pub count: usize,
    /// Length of each tab along the contour.
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum JobKind {
    Isolate {
        depth: f64,
        /// Gap between the copper and the cut at the surface.
        clearance: f64,
        /// Width to clear around the copper, one pass wide by default.
        width: Option<f64>,
        /// Run the innermost pass again the other way, to clean the copper's edge.
        #[serde(default)]
        deburr: bool,
    },
    /// Single lines: strokes along their centreline, whatever their width, and filled shapes around their outline.
    Engrave {
        depth: f64,
    },
    Cut {
        depth: f64,
        /// Depth per pass.
        step: f64,
        /// Bridges left on the outside of the board, so it stays in the stock.
        tabs: Option<TabsConfig>,
    },
    Drill {
        depth: f64,
        diameter_min: Option<f64>,
        diameter_max: Option<f64>,
    },
    Bore {
        depth: f64,
        /// Depth per turn.
        step: f64,
        diameter_min: Option<f64>,
        diameter_max: Option<f64>,
    },
    /// Holes for the pins of `board`.
    Pins {
        depth: f64,
    },
    /// The board's area away from the copper, except what earlier jobs on the same side cut at the surface.
    Clear {
        depth: f64,
        /// Gap between the copper and the cut, 0 by default.
        /// To leave the copper's edge to an isolate job, put the cut inside that job's band, which runs from its `clearance` to at least `clearance + width`:
        /// isolating at 0.12 with a width of 0.3 cuts 0.12 to 0.42 from the copper, so clear at about 0.3.
        #[serde(default)]
        clearance: f64,
        /// Distance between rings, as a share of the tool's diameter.
        #[serde(default = "JobKind::default_stepover")]
        stepover: f64,
    },
}

impl JobKind {
    fn default_stepover() -> f64 {
        0.5
    }
}

#[derive(Debug, Deserialize)]
pub struct JobConfig {
    /// Names the output file.
    pub name: String,
    /// The SVG to mill, for every kind but `pins`.
    pub input: Option<PathBuf>,
    /// Key into `tools`.
    pub tool: String,
    /// Needs `board`, and is taken from a `B_Cu`, `F_Cu`, `B_SilkS` or `F_SilkS` input name by default.
    pub side: Option<Side>,
    #[serde(flatten)]
    pub kind: JobKind,
}

impl JobConfig {
    pub fn side(&self) -> Option<Side> {
        let input = self.input.as_ref()?.file_name()?.to_string_lossy();
        let names = |side: char| ["Cu", "SilkS"].iter().any(|layer| input.contains(&format!("{side}_{layer}")) || input.contains(&format!("{side}.{layer}")));
        self.side.or_else(|| {
            if names('B') {
                Some(Side::Bottom)
            } else if names('F') {
                Some(Side::Top)
            } else {
                None
            }
        })
    }
}

#[derive(Debug, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Top,
    Bottom,
}

/// The axis the board is turned over about.
#[derive(Debug, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Flip {
    X,
    Y,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardConfig {
    /// SVG whose outline sets the board's frame, usually Edge.Cuts.
    pub outline: PathBuf,
    pub flip: Flip,
    /// Pin positions along the flip line, 1.5 pin diameters outside the board by default.
    pub pins: Option<[f64; 2]>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineConfig {
    pub resolution: f64,
    pub safe_height: f64,
    /// Height to rapid down to before feeding into the material, `safe_height` by default.
    pub retract: Option<f64>,
    /// Seconds to wait after starting the spindle.
    #[serde(default = "MachineConfig::default_spinup")]
    pub spinup: f64,
}

impl MachineConfig {
    fn default_spinup() -> f64 {
        2.0
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FabConfig {
    pub name: String,
    pub outdir: PathBuf,
    pub machine: MachineConfig,
    pub board: Option<BoardConfig>,
    pub tools: BTreeMap<String, ToolConfig>,
    pub jobs: Vec<JobConfig>,
}

impl FromStr for FabConfig {
    type Err = anyhow::Error;

    fn from_str(content: &str) -> Result<Self> {
        let config: Self = toml::from_str(content)?;

        let machine = &config.machine;
        if let Some(retract) = machine.retract {
            ensure!((0.0..=machine.safe_height).contains(&retract), "Retract height {retract} should be between 0 and the safe height {}", machine.safe_height);
        }

        let mut names = HashSet::new();
        for job in &config.jobs {
            let name = &job.name;
            ensure!(!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "Job name {name:?} should consist of letters, digits, '-' and '_'");
            ensure!(names.insert(name), "Job name {name:?} is used more than once");
            ensure!(config.tools.contains_key(&job.tool), "Job {name:?} uses an undefined tool {:?}", job.tool);

            let is_pins = matches!(job.kind, JobKind::Pins { .. });
            ensure!(job.input.is_some() != is_pins, "Job {name:?} should have an input unless it makes pins");

            if let JobKind::Clear { stepover, .. } = job.kind {
                ensure!((0.05..=1.0).contains(&stepover), "Job {name:?} should step over 0.05 to 1 of the tool's diameter");
            }

            let needs_board = is_pins || matches!(job.kind, JobKind::Clear { .. }) || job.side.is_some();
            match config.board {
                Some(_) => ensure!(is_pins || job.side().is_some(), "Job {name:?} should have a side, its input does not name one"),
                None => ensure!(!needs_board, "Job {name:?} needs a board for its side, pins or clearing"),
            }
        }

        Ok(config)
    }
}

impl FabConfig {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        std::fs::read_to_string(path)?.parse()
    }

    /// The G-code file of the job at `index`, numbered from 1 and padded so the files sort in job order.
    pub fn program_name(&self, index: usize) -> String {
        let width = self.jobs.len().to_string().len();
        format!("{}-{:0width$}-{}.ngc", self.name, index + 1, self.jobs[index].name)
    }

    pub fn relative_to(mut self, path: &std::path::Path) -> Self {
        self.outdir = path.join(&self.outdir);

        if let Some(board) = &mut self.board {
            board.outline = path.join(&board.outline);
        }

        for job in &mut self.jobs {
            job.input = job.input.as_ref().map(|input| path.join(input));
        }

        self
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn config(jobs: &str) -> Result<FabConfig> {
        format!("
            name = \"test\"
            outdir = \"tmp\"
            machine = {{ resolution = 0.1, safe_height = 2.5 }}
            tools.v = {{ shape = \"v\", angle = 30, tip = 0.1, feed = 240, rpm = 12000 }}
            {jobs}
        ").parse()
    }

    const JOB: &str = "
        [[jobs]]
        name = \"copper\"
        input = \"test.svg\"
        tool = \"v\"
        kind = \"isolate\"
        depth = 0.1
    ";

    #[test]
    fn unknown_fields() {
        assert!(config(&format!("{JOB}clearance = 0.1")).is_ok());
        assert!(config(&format!("{JOB}clearanse = 0.1")).is_err());
        assert!(config(&format!("{JOB}clearance = 0.1\nfeed = 1")).is_err());
        assert!(config(&JOB.replace("isolate", "engrave")).is_ok());
        assert!(config(&format!("{}clearance = 0.1", JOB.replace("isolate", "engrave"))).is_err());
        assert!(toml::from_str::<ToolConfig>("shape = \"square\"\ndiameter = 3\nfeed = 1\nrpm = 1").is_ok());
        assert!(toml::from_str::<ToolConfig>("shape = \"square\"\nradius = 1.5\nfeed = 1\nrpm = 1").is_err());
        assert!(toml::from_str::<ToolConfig>("shape = \"v\"\nangle = 30\nfeed = 1\nrpm = 1").is_err());
        assert!(toml::from_str::<ToolConfig>("shape = \"v\"\nangle = 30\ntip = 0.1\ndiameter = 3\nfeed = 1\nrpm = 1").is_err());
    }

    #[test]
    fn tool_radius() {
        let v = ToolShape::V { angle: 90.0, tip: 0.1 };
        assert!((v.radius(0.0) - 0.05).abs() < 1e-9);
        assert!((v.radius(0.1) - 0.15).abs() < 1e-9);
        assert_eq!(ToolShape::Square { diameter: 3.0 }.radius(1.0), 1.5);
    }

    #[test]
    fn program_names() -> Result<()> {
        let job = |n: usize| JOB.replace("copper", &format!("job{n}")) + "clearance = 0.1";

        let few = config(&(1..=9).map(job).collect::<String>())?;
        assert_eq!(few.program_name(8), "test-9-job9.ngc");

        let many = config(&(1..=10).map(job).collect::<String>())?;
        assert_eq!(many.program_name(0), "test-01-job1.ngc");
        assert_eq!(many.program_name(9), "test-10-job10.ngc");
        Ok(())
    }

    #[test]
    fn job_references() {
        assert!(config(&format!("{JOB}clearance = 0.1{JOB}clearance = 0.1")).is_err());
        assert!(config(&format!("{}clearance = 0.1", JOB.replace("\"v\"", "\"e30\""))).is_err());
        assert!(config(&format!("{}clearance = 0.1", JOB.replace("copper", "../copper"))).is_err());
    }

    #[test]
    fn sides() -> Result<()> {
        let board = "board = { outline = \"test-Edge_Cuts.svg\", flip = \"x\" }";
        let job = format!("{JOB}clearance = 0.1");
        let pins = "[[jobs]]\nname = \"pins\"\ntool = \"v\"\nkind = \"pins\"\ndepth = 2";

        assert!(config(&job).is_ok());
        assert!(config(&format!("{job}\nside = \"top\"")).is_err());
        assert!(config(&format!("{board}\n{job}")).is_err());
        assert!(config(&format!("{board}\n{job}\nside = \"top\"")).is_ok());
        assert_eq!(config(&format!("{board}\n{}", job.replace("test.svg", "test-B_Cu.svg")))?.jobs[0].side(), Some(Side::Bottom));
        assert_eq!(config(&format!("{board}\n{}", job.replace("test.svg", "test-F.SilkS.svg")))?.jobs[0].side(), Some(Side::Top));
        assert!(config(&format!("{board}\n{pins}")).is_ok());
        assert!(config(pins).is_err());
        Ok(())
    }

    #[test]
    fn retract_height() {
        let machine = |retract: f64| format!("
            name = \"test\"
            outdir = \"tmp\"
            machine = {{ resolution = 0.1, safe_height = 2.5, retract = {retract} }}
            tools = {{}}
            jobs = []
        ").parse::<FabConfig>();

        assert!(machine(0.5).is_ok());
        assert!(machine(3.0).is_err());
        assert!(machine(-1.0).is_err());
    }
}
