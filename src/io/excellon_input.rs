use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use geo::Coord;

use crate::fab::{Hole, Slot};


/// Holes and slots as a drill or bore job takes them.
#[derive(Debug, Default)]
pub struct Drills {
    pub holes: Vec<Hole>,
    pub slots: Vec<Slot>,
}

#[derive(Debug, PartialEq)]
enum Mode {
    Drill,
    Rapid,
    Linear,
}

struct ExcellonReader {
    drills: Drills,
    header: bool,
    /// Millimetres per unit.
    scale: f64,
    /// Integer and decimal digits of a number without a decimal point.
    digits: (i32, i32),
    /// `LZ` keeps leading zeros and drops trailing ones.
    trailing_dropped: bool,
    /// Diameters in millimetres by tool number.
    tools: BTreeMap<u32, f64>,
    tool: Option<f64>,
    mode: Mode,
    plunged: bool,
    position: Coord,
}

impl ExcellonReader {
    fn new() -> Self {
        Self {
            drills: Drills::default(),
            header: false,
            scale: 1.0,
            digits: (3, 3),
            trailing_dropped: false,
            tools: BTreeMap::new(),
            tool: None,
            mode: Mode::Drill,
            plunged: false,
            position: Coord { x: 0.0, y: 0.0 },
        }
    }

    fn line(&mut self, line: &str) -> Result<()> {
        if line.is_empty() || line.starts_with(';') {
            return Ok(());
        }

        if self.header {
            match line {
                "%" | "M95" => self.header = false,
                _ if line.starts_with("METRIC") || line.starts_with("INCH") => self.units(line)?,
                _ if line.starts_with("FMAT") || line.starts_with("VER") => {},
                _ if line.starts_with('T') => self.tool(line)?,
                _ => bail!("Unsupported header line"),
            }
            return Ok(());
        }

        match line {
            "M48" => self.header = true,
            "G90" | "M30" => {},
            "G91" => bail!("Incremental coordinates are not supported"),
            "G05" => self.mode = Mode::Drill,
            "M15" => self.plunged = true,
            "M16" | "M17" => self.plunged = false,
            _ if line.starts_with('T') => self.tool(line)?,
            _ => self.motion(line)?,
        }

        Ok(())
    }

    /// `METRIC` or `INCH`, then optionally `LZ` or `TZ` and the number format as `000.000`.
    fn units(&mut self, line: &str) -> Result<()> {
        let mut parts = line.split(',');

        (self.scale, self.digits) = match parts.next() {
            Some("METRIC") => (1.0, (3, 3)),
            Some("INCH") => (25.4, (2, 4)),
            _ => bail!("Unsupported units"),
        };
        self.trailing_dropped = false;

        for part in parts {
            match part {
                "LZ" => self.trailing_dropped = true,
                "TZ" => {},
                _ => {
                    let (int, dec) = part.split_once('.').context("Unsupported number format")?;
                    self.digits = (int.len() as i32, dec.len() as i32);
                },
            }
        }

        Ok(())
    }

    /// `T1C0.300` defines a tool, `T1` selects one.
    fn tool(&mut self, line: &str) -> Result<()> {
        let rest = &line[1..];
        let (number, rest) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len()));
        let number: u32 = number.parse().context("Invalid tool number")?;

        if let Some((_, diameter)) = rest.split_once('C') {
            let diameter = &diameter[..diameter.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(diameter.len())];
            self.tools.insert(number, self.number(diameter)?);
        } else {
            ensure!(rest.is_empty(), "Unsupported tool parameters");
        }

        if !self.header {
            self.tool = match number {
                0 => None,
                _ => Some(*self.tools.get(&number).context("Undefined tool")?),
            };
        }

        Ok(())
    }

    fn motion(&mut self, line: &str) -> Result<()> {
        let line = if let Some(rest) = line.strip_prefix("G00") {
            self.mode = Mode::Rapid;
            rest
        } else if let Some(rest) = line.strip_prefix("G01") {
            self.mode = Mode::Linear;
            rest
        } else {
            line
        };

        ensure!(line.starts_with(['X', 'Y']), "Unsupported command");

        if let Some((start, end)) = line.split_once("G85") {
            ensure!(self.mode == Mode::Drill, "G85 slot while routing");
            let start = self.coord(start)?;
            let end = self.coord(end)?;
            return self.slot(start, end);
        }

        let start = self.position;
        let end = self.coord(line)?;

        match self.mode {
            Mode::Drill => {
                let diameter = self.tool.context("No tool selected")?;
                self.drills.holes.push(Hole::new(end, diameter / 2.0));
            },
            Mode::Linear if self.plunged => self.slot(start, end)?,
            _ => {},
        }

        Ok(())
    }

    fn slot(&mut self, start: Coord, end: Coord) -> Result<()> {
        let diameter = self.tool.context("No tool selected")?;
        self.drills.slots.push(Slot { start, end, radius: diameter / 2.0 });
        Ok(())
    }

    /// `X..Y..`, either one optional, in the SVG frame: Excellon's Y points up.
    fn coord(&mut self, text: &str) -> Result<Coord> {
        let (x, y) = text.split_at(text.find('Y').unwrap_or(text.len()));
        ensure!(!text.is_empty() && (x.is_empty() || x.starts_with('X')), "Invalid coordinates {text:?}");

        if let Some(x) = x.strip_prefix('X') {
            self.position.x = self.number(x)?;
        }
        if let Some(y) = y.strip_prefix('Y') {
            self.position.y = -self.number(y)?;
        }

        Ok(self.position)
    }

    /// A number in millimetres, from a decimal or one with its zeros suppressed.
    fn number(&self, text: &str) -> Result<f64> {
        let value: f64 = text.parse().with_context(|| format!("Invalid number {text:?}"))?;

        if text.contains('.') {
            return Ok(value * self.scale);
        }

        let (int, dec) = self.digits;
        let digits = text.trim_start_matches(['-', '+']).len() as i32;
        let padding = if self.trailing_dropped { (int + dec - digits).max(0) } else { 0 };

        Ok(value / 10f64.powi(dec - padding) * self.scale)
    }
}


/// Holes and slots of an Excellon drill file, in millimetres.
pub fn process_excellon(text: &str) -> Result<Drills> {
    let mut reader = ExcellonReader::new();

    for (i, line) in text.lines().enumerate() {
        reader.line(line.trim()).with_context(|| format!("Line {}: {line:?}", i + 1))?;
    }

    Ok(reader.drills)
}


#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "M48\n; DRILL file KiCad 10.0.8\nFMAT,2\nMETRIC\nT1C0.400\nT2C1.500\n%\nG90\nG05\n";

    fn close(a: Coord, b: (f64, f64)) -> bool {
        (a.x - b.0).abs() < 1e-9 && (a.y - b.1).abs() < 1e-9
    }

    #[test]
    fn holes() {
        let drills = process_excellon(&format!("{HEADER}T1\nX125.603Y-108.966\nY-110.0\nT2\nX1.0Y2.0\nM30\n")).unwrap();

        let [a, b, c] = drills.holes.as_slice() else {
            panic!("Got {:?}", drills.holes);
        };
        assert!(close(a.center, (125.603, 108.966)) && a.radius == 0.2);
        assert!(close(b.center, (125.603, 110.0)));
        assert!(close(c.center, (1.0, -2.0)) && c.radius == 0.75);
        assert!(drills.slots.is_empty());
    }

    #[test]
    fn slots() {
        let routed = "G00X122.954Y-87.528\nM15\nG01X123.29Y-86.273\nM16\nG05\nX1Y1\n";
        let alternate = "X122.954Y-87.528G85X123.29Y-86.273\nG05\nX1Y1\n";

        for body in [routed, alternate] {
            let drills = process_excellon(&format!("{HEADER}T2\n{body}M30\n")).unwrap();

            let [slot] = drills.slots.as_slice() else {
                panic!("Got {:?}", drills.slots);
            };
            assert!(close(slot.start, (122.954, 87.528)));
            assert!(close(slot.end, (123.29, 86.273)));
            assert_eq!(slot.radius, 0.75);
            assert_eq!(drills.holes.len(), 1, "{body}");
        }
    }

    #[test]
    fn number_formats() {
        let cases = [
            ("METRIC", "X063464Y-076050"),
            ("METRIC,TZ", "X63464Y-76050"),
            ("METRIC,LZ", "X063464Y-07605"),
            ("METRIC,LZ,000.000", "X063464Y-07605"),
            ("INCH", "X024986Y-029944"),
            ("INCH,TZ", "X24986Y-29944"),
            ("INCH,LZ", "X024986Y-029944"),
        ];

        for (units, hit) in cases {
            let drills = process_excellon(&format!("M48\n{units}\nT1C1.000\n%\nT1\n{hit}\nM30\n")).unwrap();
            let center = drills.holes[0].center;
            let expected = if units.starts_with("INCH") { (2.4986 * 25.4, 2.9944 * 25.4) } else { (63.464, 76.05) };
            assert!(close(center, expected), "{units} {hit}: got {center:?}");
        }

        let inch = process_excellon("M48\nINCH\nT1C0.0394\n%\nT1\nX1.0Y-1.0\n").unwrap();
        assert!((inch.holes[0].radius - 0.0394 * 25.4 / 2.0).abs() < 1e-9);
    }

    #[test]
    fn unsupported() {
        assert!(process_excellon(&format!("{HEADER}X1Y1\n")).is_err());
        assert!(process_excellon(&format!("{HEADER}T3\n")).is_err());
        assert!(process_excellon(&format!("{HEADER}G91\n")).is_err());
        assert!(process_excellon(&format!("{HEADER}T1\nG02X1Y1\n")).is_err());
        assert!(process_excellon("M48\nATC,ON\n%\n").is_err());
    }
}
