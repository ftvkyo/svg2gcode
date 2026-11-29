use std::{collections::{BTreeMap, BTreeSet}, fmt::Write, path::Path};

use anyhow::Result;

use crate::{config::{FabConfig, JobConfig, JobKind}, fab::hole_filter, io::svg_input::process_svg};


fn kind_name(kind: &JobKind) -> &'static str {
    match kind {
        JobKind::Isolate { .. } => "isolate",
        JobKind::Cut { .. } => "cut",
        JobKind::Drill { .. } => "drill",
        JobKind::Bore { .. } => "bore",
        JobKind::Pins { .. } => "pins",
    }
}

fn diameter_range(kind: &JobKind) -> Option<(Option<f64>, Option<f64>)> {
    match *kind {
        JobKind::Drill { diameter_min, diameter_max, .. } | JobKind::Bore { diameter_min, diameter_max, .. } => Some((diameter_min, diameter_max)),
        _ => None,
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}


/// The jobs of `config`, and for every input that holes are made from, which job makes holes of which diameter.
pub fn check(config: &FabConfig) -> Result<String> {
    let mut out = String::new();

    let name_width = config.jobs.iter().map(|j| j.name.len()).max().unwrap_or(0);
    let tool_width = config.jobs.iter().map(|j| j.tool.len()).max().unwrap_or(0);

    for job in &config.jobs {
        let input = job.input.as_deref().map_or("-".into(), file_name);
        let side = match job.side() {
            Some(side) if config.board.is_some() => format!("{side:?}").to_lowercase(),
            _ => "-".into(),
        };
        writeln!(out, "{:name_width$}  {:7}  {:tool_width$}  {:6}  {input}", job.name, kind_name(&job.kind), job.tool, side)?;
    }

    let hole_jobs: Vec<&JobConfig> = config.jobs.iter().filter(|j| diameter_range(&j.kind).is_some()).collect();
    let inputs: BTreeSet<_> = hole_jobs.iter().filter_map(|j| j.input.as_ref()).collect();

    for input in inputs {
        let mut content = String::new();
        let primitives = process_svg(svg::open(input, &mut content)?, config.machine.resolution)?;

        let key = |v: f64| (v * 1e3).round() as i64;

        // Centres of holes by their diameter in micrometres and the jobs that take them
        let mut rows: BTreeMap<(i64, Vec<&str>), BTreeSet<(i64, i64)>> = BTreeMap::new();
        for hole in primitives.holes() {
            let jobs = hole_jobs.iter()
                .filter(|j| j.input.as_ref() == Some(input))
                .filter(|j| diameter_range(&j.kind).is_some_and(|(min, max)| hole_filter(&hole, min, max)))
                .map(|j| j.name.as_str())
                .collect();

            rows.entry((key(hole.radius * 2.0), jobs)).or_default().insert((key(hole.center.x), key(hole.center.y)));
        }

        writeln!(out, "\nHoles in {}:", file_name(input))?;

        for ((diameter, jobs), centres) in &rows {
            let made_by = match jobs.len() {
                0 => "-- not made by any job".to_string(),
                1 => jobs[0].to_string(),
                _ => format!("{} -- made more than once", jobs.join(", ")),
            };

            writeln!(out, "  {:.3} x {:<4} {made_by}", *diameter as f64 / 1e3, centres.len())?;
        }
    }

    Ok(out)
}
