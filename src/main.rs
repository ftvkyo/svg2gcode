use std::path::{Path, PathBuf};

use anyhow::{ensure, Result};
use clap::{Parser, Subcommand};
use log::{error, info};

use svg2gcode::{check::check, config::FabConfig, fab::FabData, io::{gcode::make_gcode, svg_input::process_svg, svg_output::make_svg}};


#[derive(Parser)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Path to the fabrication config, for `generate`.
    #[arg(required = true)]
    pub config: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Write the G-code and the overview SVG (the default).
    Generate {
        /// Path to the fabrication config.
        config: PathBuf,
    },
    /// List the jobs and which job makes which holes, without writing anything.
    Check {
        /// Path to the fabrication config.
        config: PathBuf,
    },
}


fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();
    let command = match (args.command, args.config) {
        (Some(command), _) => command,
        (None, Some(config)) => Command::Generate { config },
        (None, None) => unreachable!("clap requires the config"),
    };

    let result = match command {
        Command::Generate { config } => generate(&config),
        Command::Check { config } => load(&config).and_then(|config| Ok(print!("{}", check(&config)?))),
    };

    if let Err(err) = result {
        error!("{err}");
        std::process::exit(1);
    }
}


fn load(path: &Path) -> Result<FabConfig> {
    Ok(FabConfig::from_file(path)?.relative_to(path.parent().unwrap_or(Path::new("."))))
}


fn generate(path: &Path) -> Result<()> {
    let config = load(path)?;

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
