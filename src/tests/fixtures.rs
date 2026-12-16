//! Whole boards from `tests/fixtures/`, run job by job.
//! Each job's G-code is summarised and compared against the board's `summary.txt`.
//! `BLESS=1 cargo test` rewrites the summaries instead.
//! Isolation and clearing should keep their clearance from the copper, read back from the G-code.
//! Clearing after other jobs should remove at the surface what it would on its own, together with them.
//! Nothing should be cut beyond the contours, where the tool links them at depth.
//! The G-code and the overview SVGs land in `tmp/test-output/fixture-<board>/`.

use std::{collections::BTreeSet, fmt::Write, path::Path};

use anyhow::{bail, Context, Result};
use geo::{Area, BooleanOps, Buffer, Coord, LineString, MultiPolygon, Polygon, Vector2DOps};

use super::*;
use super::sweep::sweep;
use crate::{check::check, config::{FabConfig, JobKind}, io::gcode::make_gcode, job, shape::EPSILON};


/// How far a cut read back from the G-code may stray from its contours: links within a tenth of the resolution, the contours' area read back within a hundredth.
fn link_tolerance(resolution: f64) -> f64 {
    resolution / 10.0 + resolution / 100.0
}

/// How far a cut read back from the G-code may stray from the geometry it is made from: contours are simplified within a fifth of the resolution.
fn tolerance(resolution: f64) -> f64 {
    resolution / 5.0 + resolution / 10.0
}


/// What a job's G-code does, independent of the order and the formatting of its moves.
#[derive(Default)]
struct GCodeSummary {
    feeds: BTreeSet<String>,
    rpms: BTreeSet<String>,
    rapid: f64,
    cut: f64,
    plunges: usize,
    tabs: usize,
    depths: BTreeSet<String>,
    passes_cw: usize,
    passes_ccw: usize,
    passes_open: usize,
    area_cw: f64,
    area_ccw: f64,
    drills: BTreeSet<String>,
    bores: BTreeSet<String>,
}

impl GCodeSummary {
    fn new(gcode: &str) -> Result<Self> {
        let mut summary = Self::default();

        let mut now = Coord { x: 0.0, y: 0.0 };
        let mut z = f64::INFINITY;
        let mut pass: Vec<Coord> = vec![];
        let mut pass_z = f64::INFINITY;
        let mut pass_moved = false;

        let end_pass = |summary: &mut Self, pass: &mut Vec<Coord>| {
            if pass.len() > 1 && (pass[0] - pass[pass.len() - 1]).magnitude() > EPSILON {
                summary.passes_open += 1;
            } else if pass.len() > 2 {
                let area = Polygon::new(LineString::from(std::mem::take(pass)), vec![]).signed_area();
                if area < 0.0 {
                    summary.passes_cw += 1;
                    summary.area_cw -= area;
                } else {
                    summary.passes_ccw += 1;
                    summary.area_ccw += area;
                }
            }
            pass.clear();
        };

        for line in gcode.lines() {
            let next = Coord {
                x: word(line, 'X').unwrap_or(now.x),
                y: word(line, 'Y').unwrap_or(now.y),
            };
            let next_z = word(line, 'Z').unwrap_or(z);

            match line.split_whitespace().next() {
                Some("G0") => {
                    if z <= 0.0 && next_z > 0.0 {
                        end_pass(&mut summary, &mut pass);
                        pass_z = f64::INFINITY;
                        if !pass_moved {
                            summary.drills.insert(format!("{:.3} {:.3}", now.x, now.y));
                        }
                    }
                    summary.rapid += (next - now).magnitude();
                },
                Some("G1") => {
                    if let Some(feed) = word(line, 'F') {
                        summary.feeds.insert(feed.to_string());
                    }
                    if line.contains('Z') {
                        if z > 0.0 && next_z <= 0.0 {
                            summary.plunges += 1;
                            pass_moved = false;
                        }
                        if next_z < pass_z {
                            end_pass(&mut summary, &mut pass);
                            pass.push(next);
                            pass_z = next_z;
                            if next_z < 0.0 {
                                summary.depths.insert(format!("{:.3}", -next_z));
                            }
                        } else if next_z > z {
                            summary.tabs += 1;
                        }
                    } else if line.contains('X') {
                        summary.cut += (next - now).magnitude();
                        pass.push(next);
                        pass_moved = true;
                    }
                },
                Some("G3") => {
                    let offset = Coord { x: word(line, 'I').context("G3 without I")?, y: word(line, 'J').context("G3 without J")? };
                    let center = now + offset;
                    if line.contains('Z') {
                        summary.bores.insert(format!("{:.3} {:.3} {:.3}", center.x, center.y, offset.magnitude()));
                        summary.depths.insert(format!("{:.3}", -next_z));
                    }
                    pass_moved = true;
                },
                Some("G90" | "G21" | "G17" | "G4" | "M3" | "M5" | "M30") => {},
                Some(w) if w.starts_with('S') => {
                    summary.rpms.insert(word(line, 'S').context("S without a value")?.to_string());
                },
                other => bail!("unexpected G-code line {other:?}"),
            }

            now = next;
            z = next_z;
        }

        Ok(summary)
    }

    fn write(&self, out: &mut String) {
        let join = |set: &BTreeSet<String>| set.iter().map(String::as_str).collect::<Vec<_>>().join(" ");

        writeln!(out, "  feed {} rpm {}", join(&self.feeds), join(&self.rpms)).unwrap();
        writeln!(out, "  rapid {:.3}", self.rapid).unwrap();
        writeln!(out, "  plunges {}", self.plunges).unwrap();
        if self.tabs > 0 {
            writeln!(out, "  tabs {}", self.tabs).unwrap();
        }
        writeln!(out, "  depths {}", if self.depths.is_empty() { "none".into() } else { join(&self.depths) }).unwrap();
        if self.passes_cw + self.passes_ccw + self.passes_open > 0 {
            writeln!(out, "  cut {:.3}", self.cut).unwrap();
            writeln!(out, "  passes cw {} ccw {}", self.passes_cw, self.passes_ccw).unwrap();
            if self.passes_open > 0 {
                writeln!(out, "  passes open {}", self.passes_open).unwrap();
            }
            writeln!(out, "  area cw {:.3} ccw {:.3}", self.area_cw, self.area_ccw).unwrap();
        }
        for drill in &self.drills {
            writeln!(out, "  drill {drill}").unwrap();
        }
        for bore in &self.bores {
            writeln!(out, "  bore {bore}").unwrap();
        }
    }
}


/// Lines that differ, comparing numbers within `tolerance` and everything else exactly.
fn diff(expected: &str, actual: &str, tolerance: f64) -> Vec<String> {
    let same_token = |a: &str, b: &str| match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) => (a - b).abs() <= tolerance,
        _ => a == b,
    };

    let same_line = |a: &str, b: &str| {
        let (a, b): (Vec<_>, Vec<_>) = (a.split_whitespace().collect(), b.split_whitespace().collect());
        a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| same_token(a, b))
    };

    let (expected, actual): (Vec<_>, Vec<_>) = (expected.lines().collect(), actual.lines().collect());

    let mut diffs = vec![];
    for i in 0..expected.len().max(actual.len()) {
        let (e, a) = (expected.get(i).copied().unwrap_or(""), actual.get(i).copied().unwrap_or(""));
        if !same_line(e, a) {
            diffs.push(format!("line {}: expected {e:?}, got {a:?}", i + 1));
        }
    }
    diffs
}

fn check_board(board: &str) -> Result<()> {
    init_test_logger();

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(board);
    let outdir = Path::new(OUTDIR).join(format!("fixture-{board}"));
    if outdir.exists() {
        std::fs::remove_dir_all(&outdir)?;
    }
    ensure_dir(&outdir)?;

    let config_path = dir.join(format!("{board}.svg2gcode.toml"));
    let config = FabConfig::from_file(&config_path)?.relative_to(&dir);

    let mut summary = String::new();
    let mut fds = vec![];
    let mut programs: Vec<String> = vec![];

    let frame = job::frame(&config)?;

    for (index, job) in config.jobs.iter().enumerate() {
        let input = job.input.as_ref().map_or("-".into(), |i| i.file_name().unwrap().to_string_lossy().into_owned());
        let side = if config.board.is_some() { format!(" {:?}", job.side()) } else { String::new() };
        writeln!(summary, "{} {input} {}{side} {:?}", job.name, job.tool, job.kind)?;

        let fd = job::make(&config, frame.as_ref(), job, &fds)?;

        let gcode = make_gcode(&config.machine, &fd);
        std::fs::write(outdir.join(config.program_name(index)), &gcode)?;
        GCodeSummary::new(&gcode)?.write(&mut summary);

        // Links between contours at depth cut nothing beyond the contours themselves
        let resolution = config.machine.resolution;
        let swept = sweep(&gcode, &fd.shape, 0.0, resolution)?;
        let beyond = swept.difference(&fd.swept(0.0, resolution).buffer(link_tolerance(resolution))).unsigned_area();
        ensure!(beyond < 1e-4, "{board} {} cuts {beyond:.4} mm^2 beyond its contours", job.name);

        if let JobKind::Isolate { clearance, .. } | JobKind::Clear { clearance, .. } = job.kind {
            let entered = swept.intersection(&fd.copper.buffer(clearance - tolerance(resolution))).unsigned_area();
            ensure!(entered < 1e-4, "{board} {} cuts {entered:.4} mm^2 closer than {clearance} mm to the copper", job.name);
        }

        if matches!(job.kind, JobKind::Clear { .. }) {
            let everything = make_gcode(&config.machine, &job::make(&config, frame.as_ref(), job, &[])?);

            let mut before = MultiPolygon::new(vec![]);
            for (done, program) in fds.iter().zip(&programs).filter(|(done, _)| done.side == fd.side) {
                before = before.union(&sweep(program, &done.shape, 0.0, resolution)?);
            }
            let rest = before.union(&sweep(&gcode, &fd.shape, 0.0, resolution)?);
            let again = before.union(&sweep(&everything, &fd.shape, 0.0, resolution)?);

            let missed = again.difference(&rest.buffer(tolerance(resolution))).unsigned_area();
            let extra = rest.difference(&again.buffer(tolerance(resolution))).unsigned_area();
            ensure!(missed < 1e-4 && extra < 1e-4, "{board} {} leaves {missed:.4} mm^2 and cuts {extra:.4} mm^2 more than clearing everything again", job.name);
        }

        fds.push(fd);
        programs.push(gcode);
    }

    for (file_name, document) in job::overviews(&config, frame.as_ref(), &fds)? {
        svg::save(outdir.join(file_name), &document)?;
    }
    std::fs::write(outdir.join("summary.txt"), &summary)?;

    let expected_path = dir.join("summary.txt");
    if std::env::var_os("BLESS").is_some() {
        std::fs::write(&expected_path, &summary)?;
        return Ok(());
    }

    let expected = std::fs::read_to_string(&expected_path)
        .with_context(|| format!("no {expected_path:?}, run with BLESS=1 to create it"))?;

    let diffs = diff(&expected, &summary, 0.002);
    let shown = diffs.iter().take(10).cloned().collect::<Vec<_>>().join("\n");
    ensure!(diffs.is_empty(), "{board} differs from its summary in {} lines, BLESS=1 accepts the change:\n{shown}", diffs.len());

    Ok(())
}

/// Every drill mark of `board`'s Holes SVG is a hole of the same diameter in its drill file, so both share one frame.
fn check_drill_file(board: &str) -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(board);
    let marks = Input::open(&dir.join(format!("{board}-Holes.svg")), 0.1)?.drills();
    let drills = Input::open(&dir.join(format!("{board}.drl")), 0.1)?.drills();

    for mark in &marks.holes {
        let found = drills.holes.iter().any(|h| (h.center - mark.center).magnitude() < 1e-3 && (h.radius - mark.radius).abs() < 1e-3);
        ensure!(found, "{board}.drl has no hole at {mark:?}");
    }

    Ok(())
}


#[test]
fn cryptodancer() -> Result<()> {
    check_board("cryptodancer")
}

#[test]
fn cryptodancer_check() -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cryptodancer");
    let config = FabConfig::from_file(&dir.join("cryptodancer.svg2gcode.toml"))?.relative_to(&dir);
    let report = check(&config)?;

    // 170 pad holes and 102 vias
    assert!(report.lines().any(|l| l == "  1.000 x 272  drill-holes"));
    // Of the encoders
    assert!(report.lines().any(|l| l == "  2.100 x 2    -- not made by any job"));
    assert!(report.contains("\nSlots in cryptodancer.drl:\n  1.500 x 4    bore-encoder-legs\n"));
    Ok(())
}

#[test]
fn cryptodancer_drill_file() -> Result<()> {
    check_drill_file("cryptodancer")
}

#[test]
fn twomes() -> Result<()> {
    check_board("twomes")
}

#[test]
fn twomes_drill_file() -> Result<()> {
    check_drill_file("twomes")
}

#[test]
fn flower() -> Result<()> {
    check_board("flower")
}

#[test]
fn gingerbread() -> Result<()> {
    check_board("gingerbread")
}

#[test]
fn summary_diff() {
    assert!(diff("rapid 1.000\n", "rapid 1.001\n", 0.002).is_empty());
    assert_eq!(diff("rapid 1.000\n", "rapid 1.003\n", 0.002).len(), 1);
    assert_eq!(diff("drill 1 2\n", "drill 1 2\ndrill 3 4\n", 0.002).len(), 1);
    assert_eq!(diff("passes cw 1\n", "passes ccw 1\n", 0.002).len(), 1);
}
