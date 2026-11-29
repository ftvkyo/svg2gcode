use std::{collections::HashMap, iter::once};

use anyhow::{bail, ensure, Context, Result};
use geo::{Area, BooleanOps, Coord, LineString, MultiPolygon, Polygon, RemoveRepeatedPoints};
use log::{error, warn};
use svg::{node::element::{path, tag}, parser::Event, Parser};

use crate::{fab::Hole, shape::{flatten_arc, flatten_cubic, flatten_quadratic, Circle, IntoPolygon, ThickLineString, EPSILON}};

#[derive(Clone, Copy, Debug, Default)]
pub struct Style {
    stroke_width: Option<f64>,
    filled: Option<bool>,
}

impl Style {
    pub fn parse(style: &str) -> Result<Self> {
        let mut parsed = Self::default();

        for prop in style.split(";") {
            if let Some((prop_key, prop_val)) = prop.split_once(":") {
                let prop_key = prop_key.trim();
                let prop_val = prop_val.trim();

                match prop_key {
                    "stroke-width" => {
                        parsed.stroke_width = Some(prop_val.parse()?);
                    },
                    "fill" => {
                        parsed.filled = Some(prop_val != "none");
                    },
                    _ => {}
                }
            }
        }

        Ok(parsed)
    }
}


pub struct SvgContext {
    styles: Vec<Style>,
    transformed: Vec<bool>,
}

impl SvgContext {
    pub fn new() -> Self {
        Self {
            styles: vec![],
            transformed: vec![],
        }
    }

    pub fn group_push(&mut self, attrs: &HashMap<String, svg::node::Value>) -> Result<()> {
        let mut style = Style::default();
        let mut transformed = false;

        for (attr, val) in attrs {
            match attr.as_str() {
                "style" => {
                    style = Style::parse(val)?;
                },
                "transform" => {
                    transformed = *val != "translate(0 0) scale(1 1)";
                },
                "class" => {},
                attr => {
                    bail!("Attribute {attr} (value {val}) is not supported");
                },
            }
        }

        self.styles.push(style);
        self.transformed.push(transformed);

        Ok(())
    }

    pub fn group_pop(&mut self) -> Result<()> {
        assert!(self.styles.pop().is_some());
        assert!(self.transformed.pop().is_some());
        Ok(())
    }

    pub fn is_transformed(&self) -> bool {
        self.transformed.iter().any(|x| *x)
    }

    pub fn get_stroke_width(&self, element: &Style) -> Result<f64> {
        let val = once(element).chain(self.styles.iter().rev()).find_map(|s| s.stroke_width);
        if let Some(val) = val {
            return Ok(val);
        }

        bail!("default (not set) stroke width is not supported");
    }

    pub fn is_filled(&self, element: &Style) -> bool {
        once(element).chain(self.styles.iter().rev()).find_map(|s| s.filled).unwrap_or(true)
    }
}


#[derive(Clone, Debug)]
pub struct PathBuilder {
    inner: LineString,
}

impl PathBuilder {
    pub fn new() -> Self {
        Self {
            inner: LineString::new(vec![]),
        }
    }

    pub fn get_position(&self) -> Result<Coord> {
        self.inner.0.last().copied().context("Tried to get the current line position, but the line is empty")
    }

    pub fn moveto(mut self, ps: impl Iterator<Item = Coord>) -> Result<Self> {
        ensure!(self.inner.0.len() == 0, "Move To is only supported as the first command");
        self.inner.0.extend(ps);
        Ok(self)
    }

    pub fn lineto(mut self, ps: impl Iterator<Item = Coord>) -> Result<Self> {
        ensure!(self.inner.0.len() > 0, "Line To can not be the first command");
        self.inner.0.extend(ps);
        Ok(self)
    }

    pub fn moveby(self, mut ps: impl Iterator<Item = Coord>) -> Result<Self> {
        let first = ps.next().context("Move By needs at least one point")?;
        self.moveto(once(first))?.lineby(ps)
    }

    pub fn lineby(mut self, ps: impl Iterator<Item = Coord>) -> Result<Self> {
        ensure!(self.inner.0.len() > 0, "Line By can not be the first command");
        for p in ps {
            self.inner.0.push(self.get_position()? + p);
        }
        Ok(self)
    }

    pub fn close(mut self) -> Result<Polygon> {
        self.inner.remove_repeated_points_mut();
        ensure!(self.inner.0.len() >= 3, "Can only close a path with at least 3 points");
        self.inner.close();
        Ok(Polygon::new(self.inner, vec![]))
    }

    /// Round caps draw a stroke that never moves as a dot.
    pub fn dot(&self) -> Option<Coord> {
        let first = *self.inner.0.first()?;
        if self.inner.0.len() < 2 || self.inner.0.iter().any(|p| *p != first) {
            return None;
        }
        Some(first)
    }

    pub fn enthicken(mut self, thickness: f64) -> Result<ThickLineString> {
        self.inner.remove_repeated_points_mut();
        ensure!(self.inner.0.len() >= 2, "Can only enthicken a path with at least 2 points");
        ensure!(!self.inner.is_closed(), "Didn't expect a line to be closed");
        Ok(ThickLineString::new(self.inner, thickness))
    }
}


#[derive(Debug)]
pub struct SvgPrimitives {
    pub lines: Vec<ThickLineString>,
    pub polygons: Vec<Polygon>,
    pub loops: Vec<(LineString, Option<f64>)>,
    pub circles: Vec<Circle>,
    pub rings: Vec<Circle>,
}

impl SvgPrimitives {
    pub fn new() -> Self {
        Self {
            lines: vec![],
            polygons: vec![],
            loops: vec![],
            circles: vec![],
            rings: vec![],
        }
    }

    fn add_line(&mut self, line_new: ThickLineString) {
        // Joining a duplicate would fold both into a zero-area loop
        if self.lines.iter().any(|line| line.is_same(&line_new)) {
            return;
        }

        for line in &mut self.lines {
            if line.can_join(&line_new) {
                line.join(line_new);
                return;
            }
        }

        self.lines.push(line_new);
    }

    fn join_all_lines(&mut self) {
        let mut new_lines = vec![];

        let find_next = |lines: &Vec<ThickLineString>, current: &ThickLineString| lines.iter()
            .enumerate()
            .rev()
            .find_map(|(i, l)| if l.can_join(current) { Some(i) } else { None });

        while let Some(mut line) = self.lines.pop() {
            while let Some(i) = find_next(&self.lines, &line) {
                line.join(self.lines.remove(i));
            }

            new_lines.push(line);
        }

        self.lines = new_lines;
    }

    /// Lines of different widths still form an outline when they close a loop.
    fn join_loops_across_widths(&mut self) {
        let (mut lines, mut open): (Vec<_>, Vec<_>) = self.lines.drain(..).partition(|l| l.is_closed());

        while let Some(first) = open.pop() {
            let mut chain = first.clone();
            let mut used = vec![];

            while !chain.is_closed() {
                let Some(i) = (0..open.len()).find(|i| !used.contains(i) && open[*i].touches(&chain)) else {
                    break;
                };
                chain.join(open[i].clone());
                used.push(i);
            }

            if chain.is_closed() && Polygon::new(chain.line().clone(), vec![]).unsigned_area() > EPSILON {
                used.sort_unstable();
                for i in used.into_iter().rev() {
                    open.remove(i);
                }
                lines.push(chain);
            } else {
                lines.push(first);
            }
        }

        self.lines = lines;
    }

    pub fn add_from_path(&mut self, ctx: &SvgContext, path_data: path::Data, style: &Style, resolution: f64) -> Result<()> {
        let mut builder = PathBuilder::new();
        let mut cubic_control: Option<Coord> = None;
        let mut quadratic_control: Option<Coord> = None;

        let mut commands = path_data.iter();
        while let Some(command) = commands.next() {
            use svg::node::element::path::{Command::*, Position::*};

            let point = |position, from: Coord, x: f32, y: f32| {
                let p = Coord { x: x as f64, y: y as f64 };
                match position {
                    Absolute => p,
                    Relative => from + p,
                }
            };

            // Smooth curves only reflect the control point of a directly preceding curve of the same kind
            if !matches!(command, CubicCurve(..) | SmoothCubicCurve(..)) {
                cubic_control = None;
            }
            if !matches!(command, QuadraticCurve(..) | SmoothQuadraticCurve(..)) {
                quadratic_control = None;
            }

            match command {
                | &Move(_, ref params)
                | &Line(_, ref params) => {
                    ensure!(params.len() % 2 == 0);
                    let pts = params.chunks(2).filter_map(|p| {
                        if let [x, y] = p {
                            Some(Coord{ x: *x as f64, y: *y as f64 })
                        } else {
                            None
                        }
                    });

                    match command {
                        Move(Absolute, ..) => builder = builder.moveto(pts)?,
                        Move(Relative, ..) => builder = builder.moveby(pts)?,
                        Line(Absolute, ..) => builder = builder.lineto(pts)?,
                        Line(Relative, ..) => builder = builder.lineby(pts)?,
                        _ => unreachable!(),
                    }
                },
                &VerticalLine(Absolute, ref params) => {
                    let x = builder.get_position()?.x;
                    builder = builder.lineto(params.iter().map(|y| Coord { x, y: *y as f64 }))?;
                },
                &VerticalLine(Relative, ref params) => {
                    builder = builder.lineby(params.iter().map(|y| Coord { x: 0.0, y: *y as f64 }))?;
                },
                &HorizontalLine(Absolute, ref params) => {
                    let y = builder.get_position()?.y;
                    builder = builder.lineto(params.iter().map(|x| Coord { x: *x as f64, y }))?;
                },
                &HorizontalLine(Relative, ref params) => {
                    builder = builder.lineby(params.iter().map(|x| Coord { x: *x as f64, y: 0.0 }))?;
                },
                &EllipticalArc(_, ref params) => {
                    ensure!(params.len() % 7 == 0);
                    for p in params.chunks(7) {
                        let &[rx, ry, phi, fa, fs, x, y] = p else { unreachable!() };

                        let from = builder.get_position()?;
                        let to = Coord { x: x as f64, y: y as f64 };
                        let to = match command {
                            EllipticalArc(Absolute, ..) => to,
                            EllipticalArc(Relative, ..) => from + to,
                            _ => unreachable!(),
                        };

                        let pts = flatten_arc(from, to, rx as f64, ry as f64, phi as f64, fa != 0.0, fs != 0.0, resolution);
                        builder = builder.lineto(pts.into_iter())?;
                    }
                },
                &CubicCurve(position, ref params) => {
                    ensure!(params.len() % 6 == 0);
                    for p in params.chunks(6) {
                        let &[x1, y1, x2, y2, x, y] = p else { unreachable!() };

                        let from = builder.get_position()?;
                        let c1 = point(position, from, x1, y1);
                        let c2 = point(position, from, x2, y2);
                        let to = point(position, from, x, y);

                        builder = builder.lineto(flatten_cubic(from, c1, c2, to, resolution).into_iter())?;
                        cubic_control = Some(c2);
                    }
                },
                &SmoothCubicCurve(position, ref params) => {
                    ensure!(params.len() % 4 == 0);
                    for p in params.chunks(4) {
                        let &[x2, y2, x, y] = p else { unreachable!() };

                        let from = builder.get_position()?;
                        let c1 = cubic_control.map_or(from, |c| from * 2.0 - c);
                        let c2 = point(position, from, x2, y2);
                        let to = point(position, from, x, y);

                        builder = builder.lineto(flatten_cubic(from, c1, c2, to, resolution).into_iter())?;
                        cubic_control = Some(c2);
                    }
                },
                &QuadraticCurve(position, ref params) => {
                    ensure!(params.len() % 4 == 0);
                    for p in params.chunks(4) {
                        let &[x1, y1, x, y] = p else { unreachable!() };

                        let from = builder.get_position()?;
                        let c = point(position, from, x1, y1);
                        let to = point(position, from, x, y);

                        builder = builder.lineto(flatten_quadratic(from, c, to, resolution).into_iter())?;
                        quadratic_control = Some(c);
                    }
                },
                &SmoothQuadraticCurve(position, ref params) => {
                    ensure!(params.len() % 2 == 0);
                    for p in params.chunks(2) {
                        let &[x, y] = p else { unreachable!() };

                        let from = builder.get_position()?;
                        let c = quadratic_control.map_or(from, |c| from * 2.0 - c);
                        let to = point(position, from, x, y);

                        builder = builder.lineto(flatten_quadratic(from, c, to, resolution).into_iter())?;
                        quadratic_control = Some(c);
                    }
                },
                &Close => {
                    ensure!(commands.next().is_none(), "Multiple subpaths are not supported");
                    let polygon = builder.close()?;
                    if ctx.is_filled(style) {
                        self.polygons.push(polygon);
                    } else {
                        let (exterior, _) = polygon.into_inner();
                        self.loops.push((exterior, ctx.get_stroke_width(style).ok()));
                    }
                    return Ok(());
                },
            }
        }

        let width = ctx.get_stroke_width(style)?;

        if let Some(center) = builder.dot() {
            self.polygons.push(Circle::new(center, width / 2.0).into_polygon(resolution));
            return Ok(());
        }

        let line = builder.enthicken(width)?;
        self.add_line(line);

        Ok(())
    }

    /// An unfilled circle is still a drill hole.
    pub fn add_circle(&mut self, center: Coord, radius: f64, filled: bool, stroke_width: Option<f64>, resolution: f64) -> Result<()> {
        ensure!(radius > 0.0, "Circle radius should be greater than 0");

        let circle = Circle::new(center, radius);
        if filled {
            self.circles.push(circle);
            return Ok(());
        }

        let (exterior, _) = circle.clone().into_polygon(resolution).into_inner();
        self.loops.push((exterior, stroke_width));
        self.rings.push(circle);

        Ok(())
    }

    pub fn holes(&self) -> impl Iterator<Item = Hole> {
        self.circles.iter()
            .chain(self.rings.iter())
            .map(|c| Hole::new(c.center, c.radius))
    }

    /// The shapes as drawn: every stroke keeps its width, as copper does.
    pub fn polygons(mut self, resolution: f64) -> MultiPolygon {
        self.join_all_lines();

        self.circles.into_iter().map(|c| c.into_polygon(resolution))
            .chain(self.lines.into_iter().map(|l| l.into_polygon(resolution)))
            .chain(self.loops.into_iter().filter_map(|(l, width)| Some(ThickLineString::new(l, width?).into_polygon(resolution))))
            .chain(self.polygons.into_iter())
            .collect()
    }

    /// The area the shapes outline: strokes are centrelines, as on Edge.Cuts.
    /// Closed loops and unfilled shapes nest, so one inside another is a cutout.
    pub fn outlines(mut self, resolution: f64) -> MultiPolygon {
        self.join_all_lines();
        self.join_loops_across_widths();

        let (loops, lines): (Vec<_>, Vec<_>) = self.lines.into_iter().partition(|l| l.is_closed());
        for line in &lines {
            warn!("Outline does not close near {:?}", line.line().0[0]);
        }

        let outlines = loops.into_iter()
            .map(|l| l.into_outline())
            .chain(self.loops.into_iter().map(|(l, _)| Polygon::new(l, vec![])))
            .fold(MultiPolygon::new(vec![]), |outlines, p| outlines.xor(&p));

        self.circles.into_iter().map(|c| c.into_polygon(resolution))
            .chain(lines.into_iter().map(|l| l.into_polygon(resolution)))
            .chain(self.polygons.into_iter())
            .chain(outlines)
            .collect()
    }
}


pub fn process_svg(parser: Parser, resolution: f64) -> Result<SvgPrimitives> {
    let mut ctx = SvgContext::new();
    let mut shapes = SvgPrimitives::new();

    for event in parser {
        match event {

            /* Ignore some events */

            | Event::Instruction(..)
            | Event::Declaration(..)
            | Event::Text(..)
            | Event::Comment(..)
            | Event::Tag(tag::SVG, ..)
            | Event::Tag(tag::Description, ..)
            | Event::Tag(tag::Text, ..)
            | Event::Tag(tag::Title, ..) => {},

            /* Handle group opening and closing */

            Event::Tag(tag::Group, tag::Type::Start, attrs) => {
                ctx.group_push(&attrs)?;
            },
            Event::Tag(tag::Group, tag::Type::End, ..) => {
                ctx.group_pop()?;
            }

            /* Handle paths */

            Event::Tag(tag::Path, tag::Type::Empty, ref attrs) => {
                ensure!(!ctx.is_transformed(), "transformed geometry is not supported");

                let data = attrs.get("d").context("No 'd' on a path")?;
                let data = path::Data::parse(data)?;
                let style = attrs.get("style").map(|s| Style::parse(s)).transpose()?.unwrap_or_default();

                if let Err(err) = shapes.add_from_path(&ctx, data, &style, resolution) {
                    error!("Error processing {event:?}, skipping it:\n{err}");
                }
            },

            /* Handle circles */

            Event::Tag(tag::Circle, tag::Type::Empty, attrs) => {
                ensure!(!ctx.is_transformed(), "transformed geometry is not supported");

                let cx: f64 = attrs.get("cx").context("No 'cx' on circle")?.parse()?;
                let cy: f64 = attrs.get("cy").context("No 'cy' on circle")?.parse()?;
                let r: f64 = attrs.get("r").context("No 'r' on circle")?.parse()?;
                let style = attrs.get("style").map(|s| Style::parse(s)).transpose()?.unwrap_or_default();

                shapes.add_circle(Coord { x: cx, y: cy }, r, ctx.is_filled(&style), ctx.get_stroke_width(&style).ok(), resolution)?;
            },

            /* Handle parser errors */

            Event::Error(err) => {
                bail!("Failed to parse the SVG: {err}");
            },

            /* Everything else is not supported */

            event => {
                warn!("Unsupported event {event:?}");
            }
        }
    }

    Ok(shapes)
}


#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::*;

    #[test]
    fn parser_error() {
        let parser = svg::read(r#"<svg><path d="M0 0 L1 0 L1 1 Z"#).unwrap();
        assert!(process_svg(parser, 0.1).is_err());
    }

    #[test]
    fn transformed_group() {
        let text = r#"<svg><g style="stroke-width:0.3"><g transform="rotate(-325 56.5 59.7)"><text>I</text></g>
            <path d="M56 58.7 L57 60.7"/></g></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();
        assert_eq!(shapes.lines.len(), 1);

        let path = r#"<svg><g transform="rotate(90)"><path d="M0 0 L1 0"/></g></svg>"#;
        assert!(process_svg(svg::read(path).unwrap(), 0.1).is_err());

        let circle = r#"<svg><g transform="scale(-1 1)"><g><circle cx="0" cy="0" r="1"/></g></g></svg>"#;
        assert!(process_svg(svg::read(circle).unwrap(), 0.1).is_err());
    }

    #[test]
    fn element_stroke_width() {
        let text = r#"<svg><g style="stroke-width:0.1"><path style="stroke-width:1" d="M0 0 L10 0"/></g></svg>"#;
        let polygons = process_svg(svg::read(text).unwrap(), 0.1).unwrap().polygons(0.1);

        assert!((polygons.unsigned_area() - (10.0 + PI * 0.25)).abs() < 0.01);
    }

    #[test]
    fn group_class() {
        let text = r#"<svg><g style="stroke-width:0.3"><g class="stroked-text"><path d="M56 58.7 L57 60.7"/></g></g></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();
        assert_eq!(shapes.lines.len(), 1);
    }

    #[test]
    fn smooth_curves() {
        let mut ctx = SvgContext::new();
        ctx.group_push(&HashMap::from([("style".into(), "stroke-width:0.1".into())])).unwrap();

        // Each pair describes the same curve
        let pairs = [
            ("M0 0 C0 1 1 2 2 2 C3 2 4 1 4 0", "M0 0 C0 1 1 2 2 2 S4 1 4 0"),
            ("M0 0 c0 1 1 2 2 2 c1 0 2 -1 2 -2", "M0 0 c0 1 1 2 2 2 s2 -1 2 -2"),
            ("M0 0 Q1 2 2 2 Q3 2 4 0", "M0 0 Q1 2 2 2 T4 0"),
            ("M0 0 q1 2 2 2 t2 -2", "M0 0 Q1 2 2 2 Q3 2 4 0"),
            ("M0 0 L1 0 Q1 0 2 1", "M0 0 L1 0 T2 1"),
        ];

        let line = |d| {
            let mut shapes = SvgPrimitives::new();
            shapes.add_from_path(&ctx, path::Data::parse(d).unwrap(), &Style::default(), 0.1).unwrap();
            shapes.lines.pop().unwrap()
        };

        for (a, b) in pairs {
            assert_eq!(line(a), line(b), "{a} vs {b}");
        }
    }

    #[test]
    fn zero_length_stroke() {
        let text = r#"<svg><g style="stroke-width:0.5"><path d="M139.192 91.186 L139.192 91.186"/></g></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();

        assert!(shapes.lines.is_empty());
        assert!(shapes.circles.is_empty());
        assert_eq!(shapes.polygons.len(), 1);
        assert!((shapes.polygons[0].unsigned_area() - PI * 0.25 * 0.25).abs() < 0.01);
    }

    #[test]
    fn duplicate_stroke() {
        let text = r#"<svg><g style="stroke-width:1.5">
            <path d="M163.65 104 L164.35 104"/><path d="M164.35 104 L163.65 104"/></g></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();

        assert!(shapes.polygons(0.1).unsigned_area() > 2.5);
    }

    #[test]
    fn nested_outlines() {
        // A board with a cutout, both wound the same way, each drawn as separate segments
        let text = r#"<svg><g style="stroke-width:0.1">
            <path d="M0 0 L10 0"/><path d="M10 0 L10 10"/><path d="M10 10 L0 10"/><path d="M0 10 L0 0"/>
            <path d="M3 3 L6 3"/><path d="M6 3 L6 6"/><path d="M6 6 L3 6"/><path d="M3 6 L3 3"/>
            </g></svg>"#;
        let polygons = process_svg(svg::read(text).unwrap(), 0.1).unwrap().outlines(0.1);

        assert_eq!(polygons.0.len(), 1);
        assert_eq!(polygons.0[0].interiors().len(), 1);
        assert!((polygons.unsigned_area() - 91.0).abs() < 1e-6);
    }

    #[test]
    fn mixed_width_outline() {
        let text = r#"<svg><g style="stroke-width:0.1">
            <path d="M0 0 L10 0"/><path d="M10 0 L10 10"/><path d="M10 10 L0 10"/>
            <path style="stroke-width:0.15" d="M0 10 L0 0"/>
            <path d="M20 0 L21 0"/><path style="stroke-width:0.15" d="M21 0 L20 0"/>
            </g></svg>"#;
        let polygons = process_svg(svg::read(text).unwrap(), 0.1).unwrap().outlines(0.1);

        // The square closes, the two strokes on top of each other stay strokes
        assert_eq!(polygons.0.len(), 3);
        assert!((polygons.0[2].unsigned_area() - 100.0).abs() < 1e-6, "Got {polygons:?}");
    }

    #[test]
    fn track_ring() {
        // A guard ring of tracks around a pad, as drawn on copper
        let text = r#"<svg><g style="fill:none; stroke-width:0.5">
            <path d="M10 10 L20 10"/><path d="M20 10 L20 20"/><path d="M20 20 L10 20"/><path d="M10 20 L10 10"/></g>
            <circle cx="15" cy="15" r="1"/></svg>"#;
        let polygons = process_svg(svg::read(text).unwrap(), 0.1).unwrap().polygons(0.1);

        assert_eq!(polygons.0.len(), 2);
        assert!(polygons.0.iter().any(|p| p.interiors().len() == 1));
        // 10.5 mm outside, 9.5 mm inside, the pad
        assert!((polygons.unsigned_area() - (10.5 * 10.5 - 9.5 * 9.5 + PI)).abs() < 0.1, "Got {}", polygons.unsigned_area());
    }

    #[test]
    fn unfilled_outlines() {
        let text = r#"<svg><g style="fill:none; stroke-width:0.1">
            <path d="M0 0 L10 0 L10 10 L0 10 Z"/><circle cx="7" cy="7" r="1"/></g>
            <path style="fill:none" d="M2 2 L4 2 L4 4 L2 4 Z"/></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();

        assert_eq!(shapes.holes().count(), 1);

        let polygons = shapes.outlines(0.1);
        assert_eq!(polygons.0.len(), 1);
        assert_eq!(polygons.0[0].interiors().len(), 2);
    }

    #[test]
    fn multiple_subpaths() {
        let mut shapes = SvgPrimitives::new();
        let data = path::Data::parse("M0 0 L1 0 L1 1 Z M2 2 L3 2 L3 3 Z").unwrap();

        assert!(shapes.add_from_path(&SvgContext::new(), data, &Style::default(), 0.1).is_err());
        assert!(shapes.polygons.is_empty());
    }

    #[test]
    fn relative_move_extra_pairs() {
        let pts = [Coord { x: 1.0, y: 1.0 }, Coord { x: 2.0, y: 0.0 }];
        let builder = PathBuilder::new().moveby(pts.into_iter()).unwrap();

        assert_eq!(builder.inner.0, vec![Coord { x: 1.0, y: 1.0 }, Coord { x: 3.0, y: 1.0 }]);
    }
}
