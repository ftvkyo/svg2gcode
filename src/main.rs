use std::path::{Path, PathBuf};

use anyhow::{ensure, Result};
use clap::Parser;
use log::{error, info};

use svg2gcode::{config::FabConfig, fab::FabData, io::{gcode::make_gcode, svg_input::process_svg, svg_output::make_svg}};


#[derive(Parser)]
pub struct Args {
    /// Path to the fabrication config.
    pub config: PathBuf,
}


fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();
    if let Err(err) = run(args) {
        error!("{err}");
        std::process::exit(1);
    }
}


fn run(args: Args) -> Result<()> {
    let config = FabConfig::from_file(&args.config)?
        .relative_to(&args.config.parent().unwrap_or(Path::new(".")));

    if !config.outdir.exists() {
        std::fs::create_dir_all(&config.outdir)?;
    }
    ensure!(config.outdir.is_dir(), "{:?} should be a directory", config.outdir);

    let name = config.name;

    let mut fds: Vec<FabData> = Vec::with_capacity(config.jobs.len());

    for job in &config.jobs {
        let job_name = &job.name;

        let mut content = String::new();
        let parser = svg::open(&job.input, &mut content)?;
        let primitives = process_svg(parser, config.machine.resolution)?;

        info!("Job {job_name} - processed the SVG");

        let fd = FabData::new(&config.machine, &job.kind, &config.tools[&job.tool], primitives)?;

        info!("Job {job_name} - generated the fabdata");

        let output_path = config.outdir.join(format!("{name}-{job_name}.ngc"));
        let ngc = make_gcode(&config.machine, &fd);
        std::fs::write(output_path, ngc)?;

        info!("Job {job_name} - produced the G-Code");

        fds.push(fd);
    }

    let document = make_svg(&fds);
    let output_path = config.outdir.join(format!("{name}.svg"));
    svg::save(output_path, &document)?;

    info!("Produced the overview SVG");

    Ok(())
}
