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

#[derive(Debug, Deserialize)]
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
    Cut {
        depth: f64,
        /// Depth per pass.
        step: f64,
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
}

#[derive(Debug, Deserialize)]
pub struct JobConfig {
    /// Names the output file.
    pub name: String,
    pub input: PathBuf,
    /// Key into `tools`.
    pub tool: String,
    #[serde(flatten)]
    pub kind: JobKind,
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
        }

        Ok(config)
    }
}

impl FabConfig {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        std::fs::read_to_string(path)?.parse()
    }

    pub fn relative_to(mut self, path: &std::path::Path) -> Self {
        self.outdir = path.join(&self.outdir);

        for job in &mut self.jobs {
            job.input = path.join(&job.input);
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
    fn job_references() {
        assert!(config(&format!("{JOB}clearance = 0.1{JOB}clearance = 0.1")).is_err());
        assert!(config(&format!("{}clearance = 0.1", JOB.replace("\"v\"", "\"e30\""))).is_err());
        assert!(config(&format!("{}clearance = 0.1", JOB.replace("copper", "../copper"))).is_err());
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
