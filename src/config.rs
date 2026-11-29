use std::{collections::{BTreeMap, HashSet}, path::PathBuf, str::FromStr};

use anyhow::{ensure, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ToolShape {
    V,
    Square,
    Drill,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolConfig {
    pub shape: ToolShape,
    /// Cutting diameter of square end mills and drills.
    pub diameter: Option<f64>,
    pub feed: f64,
    pub rpm: f64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum JobKind {
    Isolate {
        depth: f64,
        offset: f64,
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
            tools.v = {{ shape = \"v\", feed = 240, rpm = 12000 }}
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
        assert!(config(&format!("{JOB}offset = 0.2")).is_ok());
        assert!(config(&format!("{JOB}ofset = 0.2")).is_err());
        assert!(config(&format!("{JOB}offset = 0.2\nfeed = 1")).is_err());
        assert!(toml::from_str::<ToolConfig>("shape = \"square\"\ndiameter = 3\nfeed = 1\nrpm = 1").is_ok());
        assert!(toml::from_str::<ToolConfig>("shape = \"square\"\nradius = 1.5\nfeed = 1\nrpm = 1").is_err());
    }

    #[test]
    fn job_references() {
        assert!(config(&format!("{JOB}offset = 0.2{JOB}offset = 0.2")).is_err());
        assert!(config(&format!("{}offset = 0.2", JOB.replace("\"v\"", "\"e30\""))).is_err());
        assert!(config(&format!("{}offset = 0.2", JOB.replace("copper", "../copper"))).is_err());
    }
}
