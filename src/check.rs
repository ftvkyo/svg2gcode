use std::{collections::{BTreeMap, BTreeSet}, fmt::Write, path::Path};

use anyhow::Result;
use geo::Coord;

use crate::{config::{FabConfig, JobConfig, JobKind}, fab::hole_filter, io::Input};


fn kind_name(kind: &JobKind) -> &'static str {
    match kind {
        JobKind::Isolate { .. } => "isolate",
        JobKind::Engrave { .. } => "engrave",
        JobKind::Cut { .. } => "cut",
        JobKind::Drill { .. } => "drill",
        JobKind::Bore { .. } => "bore",
        JobKind::Pins { .. } => "pins",
        JobKind::Clear { .. } => "clear",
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


/// The jobs of `config`, and for every input that holes are made from, which job makes holes and slots of which diameter.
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
        let drills = Input::open(input, config.machine.resolution)?.drills();

        let key = |c: Coord| ((c.x * 1e3).round() as i64, (c.y * 1e3).round() as i64);

        let jobs = |radius: f64| -> Vec<&str> {
            hole_jobs.iter()
                .filter(|j| j.input.as_ref() == Some(input))
                .filter(|j| diameter_range(&j.kind).is_some_and(|(min, max)| hole_filter(radius, min, max)))
                .map(|j| j.name.as_str())
                .collect()
        };

        // Ends of holes, then of slots, by their diameter in micrometres and the jobs that take them
        let mut rows: BTreeMap<(bool, i64, Vec<&str>), BTreeSet<_>> = BTreeMap::new();

        let holes = drills.holes.iter().map(|h| (false, h.radius, h.center, h.center));
        let slots = drills.slots.iter().map(|s| (true, s.radius, s.start, s.end));

        for (slot, radius, start, end) in holes.chain(slots) {
            rows.entry((slot, (radius * 2e3).round() as i64, jobs(radius))).or_default().insert((key(start), key(end)));
        }

        writeln!(out, "\nHoles in {}:", file_name(input))?;

        let mut slots_listed = false;

        for ((slot, diameter, jobs), ends) in &rows {
            if *slot && !slots_listed {
                writeln!(out, "\nSlots in {}:", file_name(input))?;
                slots_listed = true;
            }

            let made_by = match jobs.len() {
                0 => "-- not made by any job".to_string(),
                1 => jobs[0].to_string(),
                _ => format!("{} -- made more than once", jobs.join(", ")),
            };

            writeln!(out, "  {:.3} x {:<4} {made_by}", *diameter as f64 / 1e3, ends.len())?;
        }
    }

    Ok(out)
}
