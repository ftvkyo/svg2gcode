use anyhow::{ensure, Context, Result};
use geo::{algorithm::{buffer::{BufferStyle, LineCap, LineJoin}, orient::Direction}, unary_union, AffineOps, Area, BooleanOps, BoundingRect, Buffer, MultiLineString, MultiPolygon, Orient};
use log::warn;
use svg::Document;

use crate::{config::{BoardConfig, FabConfig, JobConfig, JobKind, Side, ToolConfig, ToolShape}, fab::{unseparated, FabData, FabOperation, Hole, Speeds}, frame::Frame, io::{svg_input::process_svg, svg_output::make_svg, Input}};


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

/// Rings that clear the board `clearance` away from the copper in `job`'s input, except what is `cleared` already, in SVG coordinates.
fn clear(config: &FabConfig, job: &JobConfig, tool: &ToolConfig, depth: f64, clearance: f64, stepover: f64, cleared: &MultiPolygon) -> Result<FabData> {
    let board = config.board.as_ref().context("the config ensures clearing has a board")?;
    let input = job.input.as_ref().context("the config ensures clearing has an input")?;
    let resolution = config.machine.resolution;

    let radius = tool.shape.radius(depth);
    ensure!(radius > 0.0 && !matches!(tool.shape, ToolShape::Drill { .. }), "Unsupported tool for clearing: {:?}", tool.shape);
    ensure!(clearance >= 0.0, "Clearance {clearance} should not be negative");

    let round = |distance: f64| BufferStyle::new(distance).line_join(LineJoin::Round(resolution / distance));

    let copper = Input::open(input, resolution)?.svg()?.polygons(resolution);
    let copper = unary_union(&copper.orient(Direction::Default));
    let board_area = outline(config, board)?;

    // What the job leaves alone: the copper and the gap around it
    let kept = if clearance > 0.0 { copper.buffer_with_style(round(clearance)) } else { copper.clone() };

    // What the job is for, leaving out slivers along the edge of what is cleared
    let todo = board_area.difference(&kept).difference(&cleared.buffer(resolution / 10.0));

    // Where the tool's centre may go and reaches some of it
    let region = board_area.difference(&copper.buffer_with_style(round(radius + clearance))).intersection(&todo.buffer_with_style(round(radius)));
    let operation = FabOperation::clear(region.clone(), depth, stepover * 2.0 * radius, resolution);

    if let FabOperation::Clear(regions) = &operation {
        let paths = MultiLineString::new(regions.iter().flatten().flat_map(|r| r.contours.iter().cloned()).collect());
        let swept = paths.buffer_with_style(round(radius).line_cap(LineCap::Round(resolution / radius)));
        let left = todo.difference(&swept);

        // Left within reach, less what simplifying the rings gives up: cusps and strips between rings too far apart
        let reach = region.buffer_with_style(round(radius - resolution / 4.0));
        let unreached = left.difference(&reach).unsigned_area();
        let missed = left.intersection(&reach);
        let cusps = missed.buffer(-resolution / 5.0).0.len();

        if unreached > 0.01 {
            warn!("Job {} leaves {unreached:.3} mm^2 that the tool does not reach", job.name);
        }
        if cusps > 0 {
            warn!("Job {} leaves {cusps} cusps, {:.3} mm^2, between its rings, the stepover is too large", job.name, missed.unsigned_area());
        }
    }

    Ok(FabData {
        speeds: Speeds::of(tool),
        shape: tool.shape,
        operation,
        kind: job.kind.clone(),
        side: None,
        copper,
    })
}

/// What `job` mills, in the machine's coordinates, after the jobs `done` before it.
pub fn make(config: &FabConfig, frame: Option<&Frame>, job: &JobConfig, done: &[FabData]) -> Result<FabData> {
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
            shape: tool.shape,
            operation: FabOperation::drill(holes, depth),
            kind: job.kind.clone(),
            side: None,
            copper: MultiPolygon::new(vec![]),
        });
    }

    let mut fd = match job.kind {
        JobKind::Clear { depth, clearance, stepover } => {
            let (Some(frame), Some(side)) = (frame, job.side()) else {
                unreachable!("the config ensures clearing has a board and a side");
            };

            // What earlier jobs on this side cut at the surface, as only the copper matters, back in SVG coordinates
            let to_svg = frame.transform(side).inverse().context("a frame's transforms are invertible")?;
            let cleared = done.iter()
                .filter(|fd| fd.side == Some(side))
                .fold(MultiPolygon::new(vec![]), |cleared, fd| cleared.union(&fd.swept(0.0, config.machine.resolution)))
                .affine_transform(&to_svg)
                .orient(Direction::Default);

            clear(config, job, tool, depth, clearance, stepover, &cleared)?
        },
        _ => {
            let input = job.input.as_ref().context("the config ensures other jobs have an input")?;
            FabData::new(&config.machine, &job.kind, tool, Input::open(input, config.machine.resolution)?)?
        },
    };

    // The innermost ring goes around pieces of copper closer than twice its offset together, leaving them shorted
    if let JobKind::Isolate { depth, clearance, .. } = job.kind {
        let offset = clearance + tool.shape.radius(depth);
        if let Some((count, gap)) = unseparated(&fd.copper, offset, config.machine.resolution) {
            warn!("Job {} does not separate {count} copper pieces: gaps of {gap:.2} mm need clearance + cut radius under {:.2} mm", job.name, gap / 2.0);
        }
    }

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
            .filter(|fd| fd.side == Some(other) && !matches!(fd.operation, FabOperation::Engrave(_) | FabOperation::Clear(_)))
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


#[cfg(test)]
mod tests {
    use std::path::Path;

    use geo::Coord;

    use super::*;
    use crate::tests::OUTDIR;

    /// The nearest the centre of a 1 mm end mill comes to a 2 mm pad in the middle of a 6 mm board.
    fn nearest_to_pad(clearance: f64) -> Result<f64> {
        let dir = Path::new(OUTDIR).join(format!("job-clear-{clearance}"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("board.svg"), r#"<svg><path style="fill:none; stroke-width:0.1" d="M0 0 H6 V6 H0 Z"/></svg>"#)?;
        std::fs::write(dir.join("copper.svg"), r#"<svg><path d="M2 2 H4 V4 H2 Z"/></svg>"#)?;

        let config: FabConfig = format!("
            name = \"test\"
            outdir = \"out\"
            machine = {{ resolution = 0.1, safe_height = 2.5 }}
            board = {{ outline = \"board.svg\", flip = \"x\" }}
            tools.e10 = {{ shape = \"square\", diameter = 1.0, feed = 200, rpm = 12000 }}
            [[jobs]]
            name = \"clear\"
            input = \"copper.svg\"
            tool = \"e10\"
            side = \"bottom\"
            kind = \"clear\"
            depth = 0.1
            clearance = {clearance}
        ").parse::<FabConfig>()?.relative_to(&dir);

        let frame = frame(&config)?;
        let FabOperation::Clear(regions) = make(&config, frame.as_ref(), &config.jobs[0], &[])?.operation else {
            unreachable!();
        };

        // Turning the board over about x at its middle keeps the pad where it is
        let distance = |p: &Coord| ((2.0 - p.x).max(p.x - 4.0).max(0.0)).hypot((2.0 - p.y).max(p.y - 4.0).max(0.0));
        Ok(regions.iter().flatten().flat_map(|r| &r.contours).flat_map(|c| &c.0).map(distance).fold(f64::INFINITY, f64::min))
    }

    #[test]
    fn clearing_clearance() -> Result<()> {
        assert!((nearest_to_pad(0.0)? - 0.5).abs() < 0.01);
        assert!((nearest_to_pad(0.3)? - 0.8).abs() < 0.01);
        Ok(())
    }
}
