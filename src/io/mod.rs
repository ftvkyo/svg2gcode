pub mod excellon_input;
pub mod gcode;
pub mod gcode_generator;
pub mod svg_input;
pub mod svg_output;

use std::path::Path;

use anyhow::{bail, Result};

use excellon_input::{process_excellon, Drills};
use svg_input::{process_svg, SvgPrimitives};

/// A job's input, an Excellon drill file by its extension or an SVG.
pub enum Input {
    Svg(SvgPrimitives),
    Excellon(Drills),
}

impl Input {
    pub fn open(path: &Path, resolution: f64) -> Result<Self> {
        let extension = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());

        let input = match extension.as_deref() {
            Some("drl" | "xln" | "exc") => Self::Excellon(process_excellon(&std::fs::read_to_string(path)?)?),
            _ => {
                let mut content = String::new();
                Self::Svg(process_svg(svg::open(path, &mut content)?, resolution)?)
            },
        };

        Ok(input)
    }

    pub fn svg(self) -> Result<SvgPrimitives> {
        match self {
            Self::Svg(primitives) => Ok(primitives),
            Self::Excellon(_) => bail!("A drill file only has holes, use an SVG"),
        }
    }

    pub fn drills(self) -> Drills {
        match self {
            Self::Svg(primitives) => Drills { holes: primitives.holes().collect(), slots: vec![] },
            Self::Excellon(drills) => drills,
        }
    }
}
