//! Whole boards from `tests/fixtures/`, compared against resvg's rendering of their SVGs.
//! Both sides are rasterised at `PPM`, and what one side has further than a tolerance from the other counts as lost or extra.
//! The comparisons land in `tmp/test-output/visual-<board>/cmp-<layer>.png`: grey agree, red lost, blue extra.

use std::path::Path;

use anyhow::{Context, Result};
use geo::{LineString, Vector2DOps};
use log::info;
use resvg::{tiny_skia::{self, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform}, usvg};

use super::*;
use crate::fab::{FabContourData, FabOperation};


/// Pixels per mm
const PPM: f64 = 20.0;

const RESOLUTION: f64 = 0.1;

/// Outline strokes on both sides are drawn this wide, so only their geometry differs.
const STROKE: f64 = 0.1;

const CUT_OFFSET: f64 = 1.5;

/// Copper lost or extra beyond 0.1 mm, in mm^2: all fixtures measure 0.
const MAX_AREA: f64 = 0.1;

/// Outline lost or extra beyond 0.15 mm, in mm: all fixtures measure 0.
const MAX_LENGTH: f64 = 0.5;


/// A pixel grid over a region of the board, in mm.
struct Frame {
    x: f64,
    y: f64,
    w: u32,
    h: u32,
}

impl Frame {
    fn new(bounds: Rect) -> Self {
        let margin = 3.0;
        let (x, y) = (bounds.left() as f64 - margin, bounds.top() as f64 - margin);
        let w = ((bounds.width() as f64 + 2.0 * margin) * PPM).ceil() as u32;
        let h = ((bounds.height() as f64 + 2.0 * margin) * PPM).ceil() as u32;
        Self { x, y, w, h }
    }

    fn transform(&self) -> Transform {
        Transform::from_row(PPM as f32, 0.0, 0.0, PPM as f32, (-self.x * PPM) as f32, (-self.y * PPM) as f32)
    }

    fn pixmap(&self) -> Pixmap {
        let mut pixmap = Pixmap::new(self.w, self.h).unwrap();
        pixmap.fill(tiny_skia::Color::WHITE);
        pixmap
    }

    fn index(&self, (x, y): (f64, f64)) -> Option<usize> {
        let (x, y) = (((x - self.x) * PPM).floor(), ((y - self.y) * PPM).floor());
        let inside = 0.0 <= x && x < self.w as f64 && 0.0 <= y && y < self.h as f64;
        inside.then(|| y as usize * self.w as usize + x as usize)
    }
}

/// Pixels darker than mid-grey on a white background.
fn dark(pixmap: &Pixmap) -> Vec<bool> {
    pixmap.pixels().iter().map(|p| p.red() < 128).collect()
}

/// Distance in mm from pixel `i` to the nearest set pixel, if one is within `max` mm.
fn distance(set: &[bool], frame: &Frame, i: usize, max: f64) -> Option<f64> {
    let (w, h) = (frame.w as i64, frame.h as i64);
    let (x, y) = (i as i64 % w, i as i64 / w);
    let r = (max * PPM) as i64;

    let mut nearest = None::<i64>;
    for ny in (y - r).max(0)..=(y + r).min(h - 1) {
        for nx in (x - r).max(0)..=(x + r).min(w - 1) {
            let d2 = (nx - x).pow(2) + (ny - y).pow(2);
            if d2 <= r * r && set[(ny * w + nx) as usize] && nearest.is_none_or(|n| d2 < n) {
                nearest = Some(d2);
            }
        }
    }
    nearest.map(|d2| (d2 as f64).sqrt() / PPM)
}


/// A KiCad layer as resvg sees it.
struct Reference {
    tree: usvg::Tree,
    /// Where the viewBox starts, in mm
    origin: (f64, f64),
    /// Tree units per mm
    scale: f64,
}

impl Reference {
    fn new(text: &str) -> Result<Self> {
        let view_box = text.split_once("viewBox=\"").and_then(|(_, rest)| rest.split_once('"')).context("no viewBox")?.0;
        let view_box: Vec<f64> = view_box.split_whitespace().map(str::parse).collect::<Result<_, _>>()?;

        let tree = usvg::Tree::from_str(text, &usvg::Options::default())?;
        let scale = tree.size().width() as f64 / view_box[2];

        Ok(Self { tree, origin: (view_box[0], view_box[1]), scale })
    }

    fn bounds(&self) -> Option<Rect> {
        let b = self.tree.root().abs_stroke_bounding_box()?;
        let to_mm = |x: f32, o: f64| (x as f64 / self.scale + o) as f32;
        Rect::from_ltrb(to_mm(b.left(), self.origin.0), to_mm(b.top(), self.origin.1), to_mm(b.right(), self.origin.0), to_mm(b.bottom(), self.origin.1))
    }

    fn render(&self, frame: &Frame) -> Vec<bool> {
        let s = PPM / self.scale;
        let transform = Transform::from_row(s as f32, 0.0, 0.0, s as f32, ((self.origin.0 - frame.x) * PPM) as f32, ((self.origin.1 - frame.y) * PPM) as f32);
        let mut pixmap = frame.pixmap();
        resvg::render(&self.tree, transform, &mut pixmap.as_mut());
        dark(&pixmap)
    }
}

/// KiCad draws Edge.Cuts with whatever width the board uses.
fn with_stroke_width(text: &str, width: f64) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("stroke-width:") {
        let value = after.trim_start().trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        out += &format!("{before}stroke-width:{width}");
        rest = value;
    }
    out + rest
}

fn make_path(contours: &[LineString]) -> tiny_skia::Path {
    let mut pb = PathBuilder::new();
    for contour in contours {
        let mut points = contour.points();
        let p0 = points.next().unwrap();
        pb.move_to(p0.x() as f32, p0.y() as f32);
        for p in points {
            pb.line_to(p.x() as f32, p.y() as f32);
        }
        if contour.is_closed() {
            pb.close();
        }
    }
    pb.finish().unwrap()
}


/// What one side has further than `tolerance` from the other, in pixels.
struct Comparison {
    lost: Vec<bool>,
    extra: Vec<bool>,
}

impl Comparison {
    fn new(reference: &[bool], ours: &[bool], frame: &Frame, tolerance: f64) -> Self {
        let beyond = |a: &[bool], b: &[bool]| {
            (0..a.len()).map(|i| a[i] && !b[i] && distance(b, frame, i, tolerance).is_none()).collect()
        };
        Self {
            lost: beyond(reference, ours),
            extra: beyond(ours, reference),
        }
    }

    fn areas(&self) -> (f64, f64) {
        let area = |px: &[bool]| px.iter().filter(|&&p| p).count() as f64 / PPM / PPM;
        (area(&self.lost), area(&self.extra))
    }

    /// A 2-bit palette PNG, which writes far faster than RGBA in debug builds.
    fn save(&self, reference: &[bool], ours: &[bool], frame: &Frame, path: impl AsRef<Path>) -> Result<()> {
        let (w, h) = (frame.w as usize, frame.h as usize);
        let index = |i: usize| -> u8 {
            if self.lost[i] {
                2
            } else if self.extra[i] {
                3
            } else if reference[i] && ours[i] {
                1
            } else {
                0
            }
        };

        // Four pixels to a byte, rows padded to whole bytes
        let stride = w.div_ceil(4);
        let mut data = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                data[y * stride + x / 4] |= index(y * w + x) << (6 - 2 * (x % 4));
            }
        }

        let mut encoder = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), frame.w, frame.h);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Two);
        encoder.set_palette(vec![255, 255, 255, 170, 170, 170, 220, 0, 0, 0, 0, 230]);
        encoder.set_compression(png::Compression::Fast);
        encoder.write_header()?.write_image_data(&data)?;
        Ok(())
    }
}


fn layer(board: &str, layer: &str) -> Result<(String, std::path::PathBuf)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(board);
    let outdir = Path::new(OUTDIR).join(format!("visual-{board}"));
    ensure_dir(&outdir)?;

    let text = std::fs::read_to_string(dir.join(format!("{board}-{layer}.svg")))?;
    Ok((text, outdir.join(format!("cmp-{layer}.png"))))
}

fn primitives(text: &str) -> Result<crate::io::svg_input::SvgPrimitives> {
    let parser = svg::read(text)?;
    process_svg(parser, RESOLUTION)
}

/// Copper: offset-0 contours filled even-odd, lost and extra area in mm^2 beyond 0.1 mm.
fn check_copper(board: &str, layer_name: &str) -> Result<()> {
    init_test_logger();
    let (text, png) = layer(board, layer_name)?;

    let polygons = primitives(&text)?.polygons(RESOLUTION);
    let contours = FabContourData::new(polygons, vec![0.0], 0.0, RESOLUTION).contours;
    let path = make_path(&contours);

    let reference = Reference::new(&text)?;
    let bounds = reference.bounds().map_or(path.bounds(), |b| b.join(&path.bounds()).unwrap());
    let frame = Frame::new(bounds);

    let mut pixmap = frame.pixmap();
    pixmap.fill_path(&path, &Paint::default(), FillRule::EvenOdd, frame.transform(), None);
    let ours = dark(&pixmap);
    let theirs = reference.render(&frame);

    let cmp = Comparison::new(&theirs, &ours, &frame, 0.1);
    cmp.save(&theirs, &ours, &frame, &png)?;

    let (lost, extra) = cmp.areas();
    info!("{board} {layer_name}: lost {lost:.2} mm^2, extra {extra:.2} mm^2");
    ensure!(lost <= MAX_AREA && extra <= MAX_AREA,
        "{board} {layer_name}: lost {lost:.2} mm^2, extra {extra:.2} mm^2, max {MAX_AREA}, see {png:?}");

    Ok(())
}

/// `contours` as strokes against KiCad's, lost and extra length in mm beyond 0.15 mm.
/// Returns the frame and KiCad's strokes in it.
fn check_strokes(board: &str, layer_name: &str, text: &str, png: &Path, contours: &[LineString]) -> Result<(Frame, Vec<bool>)> {
    let path = make_path(contours);

    let reference = Reference::new(&with_stroke_width(text, STROKE))?;
    let bounds = reference.bounds().map_or(path.bounds(), |b| b.join(&path.bounds()).unwrap());
    let frame = Frame::new(bounds);

    let mut pixmap = frame.pixmap();
    let stroke = Stroke { width: STROKE as f32, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
    pixmap.stroke_path(&path, &Paint::default(), &stroke, frame.transform(), None);
    let ours = dark(&pixmap);
    let theirs = reference.render(&frame);

    let cmp = Comparison::new(&theirs, &ours, &frame, 0.15);
    cmp.save(&theirs, &ours, &frame, png)?;

    let (lost, extra) = cmp.areas();
    let (lost, extra) = (lost / STROKE, extra / STROKE);
    info!("{board} {layer_name}: lost {lost:.1} mm, extra {extra:.1} mm");
    ensure!(lost <= MAX_LENGTH && extra <= MAX_LENGTH,
        "{board} {layer_name}: lost {lost:.1} mm, extra {extra:.1} mm, max {MAX_LENGTH}, see {png:?}");

    Ok((frame, theirs))
}

/// Edge.Cuts: the outline contours as strokes against KiCad's.
/// Then every cut contour should run outside the board at `CUT_OFFSET` from the outline.
fn check_edge(board: &str) -> Result<()> {
    init_test_logger();
    let layer_name = "Edge_Cuts";
    let (text, png) = layer(board, layer_name)?;

    let outlines = primitives(&text)?.outlines(RESOLUTION);
    let contours = FabContourData::new(outlines.clone(), vec![0.0], 0.0, RESOLUTION).contours;
    let cuts = FabContourData::new(outlines, vec![0.0], CUT_OFFSET, RESOLUTION).contours;
    let (frame, theirs) = check_strokes(board, layer_name, &text, &png, &contours)?;

    let w = frame.w as usize;
    let mut bad = vec![];
    for (c, cut) in cuts.iter().enumerate() {
        let mut samples = vec![];
        for line in cut.lines() {
            let n = (line.delta().magnitude() / 0.5).max(1.0) as usize;
            samples.extend((0..n).map(|t| line.start + line.delta() * (t as f64 / n as f64)));
        }

        let (mut inside, mut off) = (0, 0);
        for s in &samples {
            let Some(i) = frame.index(s.x_y()) else { continue };
            // Even-odd ray cast to the right, counting the outline strokes the row crosses
            let row_end = (i / w + 1) * w;
            let crossings = (i..row_end).filter(|&j| theirs[j] && (j == i || !theirs[j - 1])).count();
            if !theirs[i] && crossings % 2 == 1 {
                inside += 1;
            }
            let dist = distance(&theirs, &frame, i, CUT_OFFSET + 0.3).unwrap_or(f64::INFINITY);
            if (dist - CUT_OFFSET).abs() > 0.3 {
                off += 1;
            }
        }

        let (inside, off) = (inside as f64 / samples.len() as f64, off as f64 / samples.len() as f64);
        if inside > 0.5 || off > 0.1 {
            bad.push(format!("cut {c} near {:?}: {:.0}% inside the board, {:.0}% off {CUT_OFFSET} mm", cut.0[0].x_y(), inside * 100.0, off * 100.0));
        }
    }
    info!("{board} {layer_name}: {} cuts, {} bad", cuts.len(), bad.len());
    ensure!(bad.is_empty(), "{board} {layer_name}: cuts are off the outline:\n{}", bad.join("\n"));

    Ok(())
}

/// Silkscreen: the engraved paths as strokes against KiCad's.
fn check_silkscreen(board: &str, layer_name: &str) -> Result<()> {
    init_test_logger();
    let (text, png) = layer(board, layer_name)?;

    let (lines, filled) = primitives(&text)?.centrelines(RESOLUTION);
    let FabOperation::Engrave(rings) = FabOperation::engrave(lines, filled, 0.0, RESOLUTION) else {
        unreachable!();
    };
    check_strokes(board, layer_name, &text, &png, &rings[0].contours)?;

    Ok(())
}


#[test]
fn cryptodancer() -> Result<()> {
    check_copper("cryptodancer", "B_Cu")?;
    check_silkscreen("cryptodancer", "F_SilkS")?;
    check_edge("cryptodancer")
}

#[test]
fn twomes() -> Result<()> {
    check_copper("twomes", "F_Cu")?;
    check_copper("twomes", "B_Cu")?;
    check_edge("twomes")
}

#[test]
fn flower() -> Result<()> {
    check_copper("flower", "F_Cu")?;
    check_copper("flower", "B_Cu")?;
    check_edge("flower")
}

#[test]
fn gingerbread() -> Result<()> {
    check_copper("gingerbread", "F_Cu")?;
    check_edge("gingerbread")
}
