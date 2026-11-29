use std::path::PathBuf;

use anyhow::Result;
use serde::Deserialize;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "shape", deny_unknown_fields)]
pub enum BitShape {
    V,
    Square { radius: f64 },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum JobKind {
    EngraveContours {
        depth: f64,
        offset: f64,
    },
    CutContours {
        depth: f64,
        depth_per_pass: f64,
    },
    DrillCircles {
        depth: f64,
        radius_min: Option<f64>,
        radius_max: Option<f64>,
    },
    BoreCircles {
        depth: f64,
        depth_per_turn: f64,
        radius_min: Option<f64>,
        radius_max: Option<f64>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobConfig {
    pub input: PathBuf,
    pub job: JobKind,
    pub bit: BitShape,
    pub feed: f64,
    pub rpm: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedFabConfig {
    pub resolution: f64,
    pub safe_height: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FabConfig {
    pub name: String,
    pub outdir: PathBuf,
    pub shared: SharedFabConfig,
    pub jobs: Vec<JobConfig>,
}

impl FabConfig {
    pub fn from_file(path: &std::path::Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&content)?)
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

    #[test]
    fn unknown_fields() {
        let config = |job: &str| toml::from_str::<FabConfig>(&format!("
            name = \"test\"
            outdir = \"tmp\"
            shared = {{ resolution = 0.1, safe_height = 2.5 }}
            [[jobs]]
            input = \"test.svg\"
            bit = {{ shape = \"V\" }}
            feed = 240
            rpm = 8000
            {job}
        "));

        assert!(config("job = { kind = \"EngraveContours\", depth = 0.1, offset = 0.2 }").is_ok());
        assert!(config("job = { kind = \"EngraveContours\", depth = 0.1, ofset = 0.2 }").is_err());
        assert!(config("job = { kind = \"EngraveContours\", depth = 0.1, offset = 0.2 }\nspeed = 1").is_err());
        assert!(toml::from_str::<BitShape>("shape = \"Square\"\nradius = 1.5").is_ok());
        assert!(toml::from_str::<BitShape>("shape = \"Square\"\nradius = 1.5\ndiameter = 3").is_err());
    }
}
