use anyhow::{ensure, Context, Result};
use geo::{algorithm::{buffer::{BufferStyle, LineCap, LineJoin}, orient::Direction}, unary_union, AffineOps, Area, BooleanOps, BoundingRect, Buffer, MultiLineString, MultiPolygon, Orient};
use log::warn;
use svg::Document;

use crate::{config::{BoardConfig, FabConfig, JobConfig, JobKind, Side, ToolConfig, ToolShape}, fab::{FabData, FabOperation, Hole, Speeds}, frame::Frame, io::{svg_input::process_svg, svg_output::make_svg, Input}};


/// The area inside the board's outline, in SVG coordinates.
fn outline(config: &FabConfig, board: &BoardConfig) -> Result<MultiPolygon> {
    let resolution = config.machine.resolution;
    let mut content = String::new();
    Ok(process_svg(svg::open(&board.outline, &mut content)?, resolution)?.outlines(resolution))
}

/// The frame of `config`'s board, if it has one.
pub fn frame(config: &FabConfig) -> Result<Option<Frame>> {
    let Some(board) = &config.board else {
        return Ok(None);
    };

    let bounds = outline(config, board)?.bounding_rect().with_context(|| format!("{:?} has no outline", board.outline))?;

    Ok(Some(Frame::new(bounds, board.flip)))
}

/// Rings that clear the board away from the copper in `job`'s input, in SVG coordinates.
fn clear(config: &FabConfig, job: &JobConfig, tool: &ToolConfig, depth: f64) -> Result<FabData> {
    let board = config.board.as_ref().context("the config ensures clearing has a board")?;
    let input = job.input.as_ref().context("the config ensures clearing has an input")?;
    let resolution = config.machine.resolution;

    let radius = tool.shape.radius(depth);
    ensure!(radius > 0.0 && !matches!(tool.shape, ToolShape::Drill { .. }), "Unsupported tool for clearing: {:?}", tool.shape);

    let round = |distance: f64| BufferStyle::new(distance).line_join(LineJoin::Round(resolution / distance));

    let copper = Input::open(input, resolution)?.svg()?.polygons(resolution);
    let copper = unary_union(&copper.orient(Direction::Default));
    let board_area = outline(config, board)?;

    let region = board_area.difference(&copper.buffer_with_style(round(radius)));
    let operation = FabOperation::clear(region, depth, radius, resolution);

    if let FabOperation::Engrave(rings) = &operation {
        let paths = MultiLineString::new(rings.iter().flat_map(|r| r.contours.iter().cloned()).collect());
        let swept = paths.buffer_with_style(round(radius).line_cap(LineCap::Round(resolution / radius)));
        let left = board_area.difference(&copper).difference(&swept).unsigned_area();
        if left > 0.01 {
            warn!("Job {} leaves {left:.3} mm^2 that the tool does not reach", job.name);
        }
    }

    Ok(FabData {
        speeds: Speeds::of(tool),
        operation,
        kind: job.kind.clone(),
        side: None,
        copper,
    })
}

/// What `job` mills, in the machine's coordinates.
pub fn make(config: &FabConfig, frame: Option<&Frame>, job: &JobConfig) -> Result<FabData> {
    let tool = &config.tools[&job.tool];

    if let JobKind::Pins { depth } = job.kind {
        let (Some(frame), Some(board)) = (frame, &config.board) else {
            unreachable!("the config ensures pins have a board");
        };
        ensure!(!matches!(tool.shape, ToolShape::V { .. }), "Unsupported tool shape for pins: {:?}", tool.shape);

        let radius = tool.shape.radius(depth);
        let holes = frame.pins(board.pins, radius * 2.0).map(|center| Hole::new(center, radius)).into();

        return Ok(FabData {
            speeds: Speeds::of(tool),
            operation: FabOperation::drill(holes, depth),
            kind: job.kind.clone(),
            side: None,
            copper: MultiPolygon::new(vec![]),
        });
    }

    let mut fd = match job.kind {
        JobKind::Clear { depth } => clear(config, job, tool, depth)?,
        _ => {
            let input = job.input.as_ref().context("the config ensures other jobs have an input")?;
            FabData::new(&config.machine, &job.kind, tool, Input::open(input, config.machine.resolution)?)?
        },
    };

    if let Some(frame) = frame {
        let side = job.side().context("the config ensures jobs have a side")?;
        fd.transform(&frame.transform(side));
        fd.side = Some(side);
    }

    Ok(fd)
}

/// Overviews of `fds`, made from `config`'s jobs, by file name.
/// With a board, one of each side as the machine sees it when milling that side, which is facing it.
/// Jobs milled from the other side only show what goes through the board: holes and cuts.
pub fn overviews(config: &FabConfig, frame: Option<&Frame>, fds: &[FabData]) -> Result<Vec<(String, Document)>> {
    let name = &config.name;

    let (Some(frame), Some(board)) = (frame, &config.board) else {
        return Ok(vec![(format!("{name}.svg"), make_svg(fds, None))]);
    };

    let outline = outline(config, board)?;
    let mut overviews = vec![];

    for (side, other) in [(Side::Top, Side::Bottom), (Side::Bottom, Side::Top)] {
        let turn_over = frame.transform(other).inverse().context("a frame's transforms are invertible")?.compose(&frame.transform(side));

        let behind: Vec<_> = fds.iter()
            .filter(|fd| fd.side == Some(other) && !matches!(fd.operation, FabOperation::Engrave(_)))
            .map(|fd| {
                let mut fd = FabData { copper: MultiPolygon::new(vec![]), ..fd.clone() };
                fd.transform(&turn_over);
                fd
            })
            .collect();
        let facing = fds.iter().filter(|fd| fd.side != Some(other));

        let side_name = format!("{side:?}").to_lowercase();
        overviews.push((format!("{name}-{side_name}.svg"), make_svg(facing.chain(&behind), Some(&outline.affine_transform(&frame.transform(side))))));
    }

    Ok(overviews)
}
