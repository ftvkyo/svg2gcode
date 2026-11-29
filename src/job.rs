use anyhow::{Context, Result};
use geo::BoundingRect;

use crate::{config::{FabConfig, JobConfig, JobKind, ToolShape}, fab::{FabData, FabOperation, Hole, Speeds}, frame::Frame, io::svg_input::process_svg};


/// The frame of `config`'s board, if it has one.
pub fn frame(config: &FabConfig) -> Result<Option<Frame>> {
    let Some(board) = &config.board else {
        return Ok(None);
    };

    let resolution = config.machine.resolution;
    let mut content = String::new();
    let outline = process_svg(svg::open(&board.outline, &mut content)?, resolution)?.outlines(resolution);
    let bounds = outline.bounding_rect().with_context(|| format!("{:?} has no outline", board.outline))?;

    Ok(Some(Frame::new(bounds, board.flip)))
}

/// What `job` mills, in the machine's coordinates.
pub fn make(config: &FabConfig, frame: Option<&Frame>, job: &JobConfig) -> Result<FabData> {
    let tool = &config.tools[&job.tool];

    if let JobKind::Pins { depth } = job.kind {
        let (Some(frame), Some(board)) = (frame, &config.board) else {
            unreachable!("the config ensures pins have a board");
        };
        anyhow::ensure!(!matches!(tool.shape, ToolShape::V { .. }), "Unsupported tool shape for pins: {:?}", tool.shape);

        let radius = tool.shape.radius(depth);
        let holes = frame.pins(board.pins, radius * 2.0).map(|center| Hole::new(center, radius)).into();

        return Ok(FabData {
            speeds: Speeds::of(tool),
            operation: FabOperation::drill(holes, depth),
        });
    }

    let input = job.input.as_ref().context("the config ensures other jobs have an input")?;
    let mut content = String::new();
    let primitives = process_svg(svg::open(input, &mut content)?, config.machine.resolution)?;
    let mut fd = FabData::new(&config.machine, &job.kind, tool, primitives)?;

    if let Some(frame) = frame {
        fd.transform(&frame.transform(job.side().context("the config ensures jobs have a side")?));
    }

    Ok(fd)
}
