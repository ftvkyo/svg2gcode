use std::{collections::HashMap, iter::once, ops::RangeInclusive};

use anyhow::{bail, ensure, Context, Result};
use geo::{unary_union, AffineOps, AffineTransform, Area, BooleanOps, Coord, LineString, MultiPolygon, Polygon, RemoveRepeatedPoints};
use log::{error, warn};
use svg::{node::{element::{path, tag}, Attributes}, parser::Event, Parser};

use crate::{fab::Hole, shape::{flatten_arc, flatten_cubic, flatten_quadratic, Circle, IntoPolygon, ThickLineString, EPSILON}};

#[derive(Clone, Copy, Debug, Default)]
pub struct Style {
    stroke_width: Option<f64>,
    filled: Option<bool>,
    even_odd: Option<bool>,
}

impl Style {
    pub fn parse(style: &str) -> Result<Self> {
        let mut parsed = Self::default();

        for prop in style.split(";") {
            if let Some((key, val)) = prop.split_once(":") {
                parsed.set(key.trim(), val.trim())?;
            }
        }

        Ok(parsed)
    }

    /// The style of an element or group: its presentation attributes, overridden by `sheet`'s rules for it, overridden by its `style`.
    pub fn from_attrs(name: &str, attrs: &Attributes, sheet: &StyleSheet) -> Result<Self> {
        let mut style = Self::default();
        for (key, val) in attrs {
            style.set(key, val)?;
        }
        let style = style.overridden_by(sheet.style(name, attrs));

        Ok(match attrs.get("style") {
            Some(val) => style.overridden_by(Self::parse(val)?),
            None => style,
        })
    }

    /// Whether `key` is a property this understands.
    fn set(&mut self, key: &str, val: &str) -> Result<bool> {
        match key {
            "stroke-width" => self.stroke_width = Some(val.parse()?),
            "fill" => self.filled = Some(val != "none"),
            "fill-rule" => self.even_odd = Some(val == "evenodd"),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn overridden_by(self, other: Self) -> Self {
        Self {
            stroke_width: other.stroke_width.or(self.stroke_width),
            filled: other.filled.or(self.filled),
            even_odd: other.even_odd.or(self.even_odd),
        }
    }
}


/// A simple selector: a tag, classes and an id, like `path.track` or `#outline`.
#[derive(Debug, PartialEq)]
struct Selector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

impl Selector {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text.contains(|c: char| c.is_whitespace() || ">+~:[*".contains(c)) {
            return None;
        }

        let mut selector = Self { tag: None, id: None, classes: vec![] };
        let mut parts = text.split_inclusive(['.', '#']).peekable();

        // `split_inclusive` keeps each delimiter at the end of the part before it
        let mut kind = None;
        while let Some(part) = parts.next() {
            let (name, next) = match part.strip_suffix(['.', '#']) {
                Some(name) => (name, part.chars().last()),
                None => (part, None),
            };
            match kind {
                None if !name.is_empty() => selector.tag = Some(name.to_string()),
                None => {},
                Some('.') if !name.is_empty() => selector.classes.push(name.to_string()),
                Some('#') if !name.is_empty() => selector.id = Some(name.to_string()),
                _ => return None,
            }
            kind = next;
            if kind.is_some() && parts.peek().is_none() {
                return None;
            }
        }

        Some(selector)
    }

    fn matches(&self, name: &str, attrs: &Attributes) -> bool {
        let classes: Vec<&str> = attrs.get("class").map_or(vec![], |c| c.split_whitespace().collect());
        self.tag.as_deref().is_none_or(|t| t == name)
            && self.id.as_deref().is_none_or(|id| attrs.get("id").is_some_and(|v| v.to_string() == id))
            && self.classes.iter().all(|c| classes.contains(&c.as_str()))
    }

    fn specificity(&self) -> (usize, usize, usize) {
        (self.id.is_some() as usize, self.classes.len(), self.tag.is_some() as usize)
    }
}

/// The rules of `<style>` elements with simple selectors.
#[derive(Debug, Default)]
pub struct StyleSheet {
    rules: Vec<(Selector, Style)>,
}

impl StyleSheet {
    pub fn add(&mut self, css: &str) -> Result<()> {
        let mut css = css.replace("<![CDATA[", "").replace("]]>", "");
        while let Some(start) = css.find("/*") {
            let end = css[start..].find("*/").map_or(css.len(), |e| start + e + 2);
            css.replace_range(start..end, "");
        }

        for rule in css.split('}') {
            let Some((selectors, declarations)) = rule.split_once('{') else {
                ensure!(rule.trim().is_empty(), "Malformed CSS near {:?}", rule.trim());
                continue;
            };

            let style = Style::parse(declarations)?;
            for selector in selectors.split(',') {
                match Selector::parse(selector) {
                    Some(selector) => self.rules.push((selector, style)),
                    None => warn!("CSS selector {:?} is not supported, skipping its rule", selector.trim()),
                }
            }
        }

        Ok(())
    }

    /// The style the rules give an element: more specific rules win, and later ones among equals.
    pub fn style(&self, name: &str, attrs: &Attributes) -> Style {
        let mut matching: Vec<_> = self.rules.iter().enumerate().filter(|(_, (s, _))| s.matches(name, attrs)).collect();
        matching.sort_by_key(|(i, (s, _))| (s.specificity(), *i));
        matching.into_iter().fold(Style::default(), |style, (_, (_, rule))| style.overridden_by(*rule))
    }
}

/// An SVG transform list, like `translate(10 0) rotate(90)`.
pub fn parse_transform(text: &str) -> Result<AffineTransform> {
    let mut transforms = vec![];

    for item in text.split(')') {
        let item = item.trim().trim_start_matches(',').trim();
        if item.is_empty() {
            continue;
        }

        let (name, args) = item.split_once('(').with_context(|| format!("Malformed transform {text:?}"))?;
        let args = args.split(|c: char| c == ',' || c.is_whitespace())
            .filter(|a| !a.is_empty())
            .map(str::parse)
            .collect::<Result<Vec<f64>, _>>()?;

        let origin = Coord { x: 0.0, y: 0.0 };
        transforms.push(match (name.trim(), args.as_slice()) {
            ("matrix", &[a, b, c, d, e, f]) => AffineTransform::new(a, c, e, b, d, f),
            ("translate", &[x]) => AffineTransform::translate(x, 0.0),
            ("translate", &[x, y]) => AffineTransform::translate(x, y),
            ("scale", &[s]) => AffineTransform::scale(s, s, origin),
            ("scale", &[x, y]) => AffineTransform::scale(x, y, origin),
            ("rotate", &[angle]) => AffineTransform::rotate(angle, origin),
            ("rotate", &[angle, x, y]) => AffineTransform::rotate(angle, Coord { x, y }),
            ("skewX", &[angle]) => AffineTransform::new(1.0, angle.to_radians().tan(), 0.0, 0.0, 1.0, 0.0),
            ("skewY", &[angle]) => AffineTransform::new(1.0, 0.0, 0.0, angle.to_radians().tan(), 1.0, 0.0),
            _ => bail!("Unsupported transform {item:?}"),
        });
    }

    // The last transform in the list applies first
    Ok(transforms.iter().rev().fold(AffineTransform::identity(), |acc, t| acc.compose(t)))
}

/// The factor a transform scales lengths by, if it scales them equally in every direction.
fn uniform_scale(t: &AffineTransform) -> Option<f64> {
    let (x, y) = (t.a().hypot(t.d()), t.b().hypot(t.e()));
    let orthogonal = (t.a() * t.b() + t.d() * t.e()).abs() < EPSILON;
    (orthogonal && (x - y).abs() < EPSILON).then_some(x)
}

pub struct SvgContext {
    styles: Vec<Style>,
    transforms: Vec<AffineTransform>,
}

impl SvgContext {
    pub fn new() -> Self {
        Self {
            styles: vec![],
            transforms: vec![],
        }
    }

    /// From the current group's coordinates to the document's.
    pub fn transform(&self) -> AffineTransform {
        self.transforms.last().copied().unwrap_or_else(AffineTransform::identity)
    }

    pub fn group_push(&mut self, attrs: &Attributes, style: Style) -> Result<()> {
        let mut transform = self.transform();

        for (attr, val) in attrs {
            match attr.as_str() {
                "transform" => {
                    transform = parse_transform(val)?.compose(&self.transform());
                },
                "style" | "class" | "id" => {},
                attr if Style::default().set(attr, val)? => {},
                attr => {
                    bail!("Attribute {attr} (value {val}) is not supported");
                },
            }
        }

        self.styles.push(style);
        self.transforms.push(transform);

        Ok(())
    }

    pub fn group_pop(&mut self) -> Result<()> {
        assert!(self.styles.pop().is_some());
        assert!(self.transforms.pop().is_some());
        Ok(())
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

    pub fn is_even_odd(&self, element: &Style) -> bool {
        once(element).chain(self.styles.iter().rev()).find_map(|s| s.even_odd).unwrap_or(false)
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

    pub fn moveby(self, from: Coord, mut ps: impl Iterator<Item = Coord>) -> Result<Self> {
        let first = ps.next().context("Move By needs at least one point")?;
        self.moveto(once(from + first))?.lineby(ps)
    }

    pub fn lineby(mut self, ps: impl Iterator<Item = Coord>) -> Result<Self> {
        ensure!(self.inner.0.len() > 0, "Line By can not be the first command");
        for p in ps {
            self.inner.0.push(self.get_position()? + p);
        }
        Ok(self)
    }

    pub fn transformed(mut self, transform: &AffineTransform) -> Self {
        self.inner.affine_transform_mut(transform);
        self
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

    /// `transform` maps the path into the document; strokes need it to scale uniformly.
    pub fn add_from_path(&mut self, ctx: &SvgContext, path_data: path::Data, style: &Style, transform: &AffineTransform, resolution: f64) -> Result<()> {
        let scale = uniform_scale(transform);
        let stroke_width = || -> Result<f64> {
            let scale = scale.context("Strokes under a non-uniform scale or skew are not supported")?;
            Ok(ctx.get_stroke_width(style)? * scale)
        };

        // Curves are flattened before the transform, so in finer steps where it magnifies
        let magnification = (transform.a() * transform.e() - transform.b() * transform.d()).abs().sqrt();
        let resolution = resolution / magnification.max(EPSILON);

        let mut builder = PathBuilder::new();
        let mut open = vec![];
        let mut closed = vec![];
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

                    // A move starts another subpath, relative to where the last one ended
                    if let Move(..) = command {
                        let pen = builder.get_position().unwrap_or(Coord { x: 0.0, y: 0.0 });
                        let finished = std::mem::replace(&mut builder, PathBuilder::new());
                        if finished.inner.0.len() >= 2 {
                            open.push(finished);
                        }

                        builder = match command {
                            Move(Absolute, ..) => builder.moveto(pts)?,
                            _ => builder.moveby(pen, pts)?,
                        };
                        continue;
                    }

                    match command {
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
                    // Drawing on after a close starts from where the subpath started
                    let start = *builder.inner.0.first().context("Close Path can not be the first command")?;
                    closed.push(builder.transformed(transform).close()?.into_inner().0);
                    builder = PathBuilder::new().moveto(once(start))?;
                },
            }
        }

        if builder.inner.0.len() >= 2 {
            open.push(builder);
        }
        ensure!(!open.is_empty() || !closed.is_empty(), "A path should draw something");

        if ctx.is_filled(style) {
            let polygons = closed.into_iter().map(|ring| Polygon::new(ring, vec![]));
            if ctx.is_even_odd(style) {
                self.polygons.extend(polygons.fold(MultiPolygon::new(vec![]), |filled, p| filled.xor(&p)));
            } else {
                // unary_union sums windings, which is the nonzero rule
                self.polygons.extend(unary_union(&polygons.collect::<Vec<_>>()));
            }
        } else {
            for ring in closed {
                self.loops.push((ring, stroke_width().ok()));
            }
        }

        for builder in open {
            let width = stroke_width()?;
            let builder = builder.transformed(transform);

            match builder.dot() {
                Some(center) => self.polygons.push(Circle::new(center, width / 2.0).into_polygon(resolution)),
                None => self.add_line(builder.enthicken(width)?),
            }
        }

        Ok(())
    }

    /// An unfilled circle is still a drill hole.
    /// Under a non-uniform scale or skew a circle is an ellipse, so it is only a shape.
    pub fn add_circle(&mut self, center: Coord, radius: f64, filled: bool, stroke_width: Option<f64>, transform: &AffineTransform, resolution: f64) -> Result<()> {
        ensure!(radius > 0.0, "Circle radius should be greater than 0");

        let Some(scale) = uniform_scale(transform) else {
            ensure!(filled, "Unfilled circles under a non-uniform scale or skew are not supported");
            let local = resolution / (transform.a() * transform.e() - transform.b() * transform.d()).abs().sqrt();
            self.polygons.push(Circle::new(center, radius).into_polygon(local).affine_transform(transform));
            return Ok(());
        };

        let (center, radius, stroke_width) = (transform.apply(center), radius * scale, stroke_width.map(|w| w * scale));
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

    /// The centrelines of the strokes, and the filled shapes.
    pub fn centrelines(mut self, resolution: f64) -> (Vec<LineString>, MultiPolygon) {
        self.join_all_lines();

        let lines = self.lines.into_iter().map(|l| l.line().clone())
            .chain(self.loops.into_iter().map(|(l, _)| l))
            .collect();

        let filled = self.circles.into_iter().map(|c| c.into_polygon(resolution))
            .chain(self.polygons)
            .collect();

        (lines, filled)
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


fn number(attrs: &Attributes, key: &str) -> Result<Option<f64>> {
    attrs.get(key).map(|v| v.parse::<f64>().with_context(|| format!("{key}={v:?} is not a number"))).transpose()
}

/// Path data that draws a basic shape element.
fn shape_path(name: &str, attrs: &Attributes) -> Result<String> {
    let get = |key| -> Result<f64> { number(attrs, key)?.with_context(|| format!("No '{key}' on {name}")) };
    let or_zero = |key| -> Result<f64> { Ok(number(attrs, key)?.unwrap_or(0.0)) };

    Ok(match name {
        "rect" => {
            let (x, y, w, h) = (or_zero("x")?, or_zero("y")?, get("width")?, get("height")?);
            ensure!(w > 0.0 && h > 0.0, "A rect should have a width and a height");

            // A missing corner radius takes the other one
            let (rx, ry) = match (number(attrs, "rx")?, number(attrs, "ry")?) {
                (Some(rx), Some(ry)) => (rx, ry),
                (Some(r), None) | (None, Some(r)) => (r, r),
                (None, None) => (0.0, 0.0),
            };
            let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));

            if rx <= 0.0 || ry <= 0.0 {
                format!("M{x} {y} H{} V{} H{x} Z", x + w, y + h)
            } else {
                let arc = |ex: f64, ey: f64| format!("A{rx} {ry} 0 0 1 {ex} {ey}");
                format!("M{} {y} H{} {} V{} {} H{} {} V{} {} Z",
                    x + rx, x + w - rx, arc(x + w, y + ry), y + h - ry, arc(x + w - rx, y + h),
                    x + rx, arc(x, y + h - ry), y + ry, arc(x + rx, y))
            }
        },
        "ellipse" => {
            let (cx, cy, rx, ry) = (or_zero("cx")?, or_zero("cy")?, get("rx")?, get("ry")?);
            ensure!(rx > 0.0 && ry > 0.0, "An ellipse should have both radii");
            format!("M{} {cy} A{rx} {ry} 0 1 1 {} {cy} A{rx} {ry} 0 1 1 {} {cy} Z", cx + rx, cx - rx, cx + rx)
        },
        "line" => format!("M{} {} L{} {}", or_zero("x1")?, or_zero("y1")?, or_zero("x2")?, or_zero("y2")?),
        "polyline" | "polygon" => {
            let points = attrs.get("points").with_context(|| format!("No 'points' on {name}"))?;
            let numbers: Vec<&str> = points.split(|c: char| c == ',' || c.is_whitespace()).filter(|n| !n.is_empty()).collect();
            ensure!(numbers.len() >= 4 && numbers.len() % 2 == 0, "{name} needs pairs of coordinates, got {points:?}");
            let close = if name == "polygon" { " Z" } else { "" };
            format!("M{}{close}", numbers.join(" "))
        },
        _ => bail!("{name} is not a basic shape"),
    })
}

/// From an element's coordinates to the document's.
fn element_transform(ctx: &SvgContext, attrs: &Attributes) -> Result<AffineTransform> {
    Ok(match attrs.get("transform") {
        Some(val) => parse_transform(val)?.compose(&ctx.transform()),
        None => ctx.transform(),
    })
}

/// The index of the event that ends the element starting at `start`.
fn element_end(events: &[Event], start: usize) -> Result<usize> {
    if !matches!(events[start], Event::Tag(_, tag::Type::Start, _)) {
        return Ok(start);
    }

    let mut depth = 0;
    for (i, event) in events.iter().enumerate().skip(start) {
        match event {
            Event::Tag(_, tag::Type::Start, _) => depth += 1,
            Event::Tag(_, tag::Type::End, _) => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            },
            _ => {},
        }
    }

    bail!("An element is not closed")
}

/// Reads a document's events, following `<use>` into the elements it references.
struct Reader<'a, 'l> {
    events: &'a [Event<'l>],
    /// The events of each element with an `id`.
    ids: HashMap<String, RangeInclusive<usize>>,
    /// The elements `<use>` is reading, to catch it referring back to itself.
    using: Vec<String>,
    sheet: StyleSheet,
    ctx: SvgContext,
    shapes: SvgPrimitives,
    resolution: f64,
}

impl Reader<'_, '_> {
    fn read(&mut self, range: RangeInclusive<usize>) -> Result<()> {
        let events = self.events;
        let resolution = self.resolution;

        let mut i = *range.start();
        while i <= *range.end() {
            match &events[i] {

                /* Ignore some events */

                | Event::Instruction(..)
                | Event::Declaration(..)
                | Event::Text(..)
                | Event::Comment(..)
                | Event::Tag(tag::SVG, ..)
                | Event::Tag(tag::Description, ..)
                | Event::Tag(tag::Text, ..)
                | Event::Tag(tag::Title, ..)
                | Event::Tag(tag::Definitions | tag::Symbol, tag::Type::Empty, ..) => {},

                /* Skip style sheets, read up front, and what is only drawn through <use> */

                Event::Tag(tag::Style | tag::Definitions | tag::Symbol, tag::Type::Start, ..) => {
                    i = element_end(events, i)?;
                },

                Event::Tag(tag::Use, tag::Type::Empty, attrs) => {
                    self.use_element(attrs)?;
                },

                /* Handle group opening and closing */

                Event::Tag(tag::Group, tag::Type::Start, attrs) => {
                    self.ctx.group_push(attrs, Style::from_attrs("g", attrs, &self.sheet)?)?;
                },
                Event::Tag(tag::Group, tag::Type::End, ..) => {
                    self.ctx.group_pop()?;
                }

                /* Handle paths */

                event @ Event::Tag(name @ (tag::Path | tag::Rectangle | tag::Ellipse | tag::Line | tag::Polyline | tag::Polygon), tag::Type::Empty, attrs) => {
                    let data = match *name {
                        tag::Path => attrs.get("d").context("No 'd' on a path")?.to_string(),
                        name => shape_path(name, attrs)?,
                    };
                    let data = path::Data::parse(&data)?;
                    let style = Style::from_attrs(name, attrs, &self.sheet)?;
                    let transform = element_transform(&self.ctx, attrs)?;

                    if let Err(err) = self.shapes.add_from_path(&self.ctx, data, &style, &transform, resolution) {
                        error!("Error processing {event:?}, skipping it:\n{err}");
                    }
                },

                /* Handle circles */

                Event::Tag(tag::Circle, tag::Type::Empty, attrs) => {
                    let transform = element_transform(&self.ctx, attrs)?;
                    let cx = number(attrs, "cx")?.unwrap_or(0.0);
                    let cy = number(attrs, "cy")?.unwrap_or(0.0);
                    let r = number(attrs, "r")?.context("No 'r' on circle")?;
                    let style = Style::from_attrs("circle", attrs, &self.sheet)?;

                    self.shapes.add_circle(Coord { x: cx, y: cy }, r, self.ctx.is_filled(&style), self.ctx.get_stroke_width(&style).ok(), &transform, resolution)?;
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

            i += 1;
        }

        Ok(())
    }

    /// Draws the referenced element as a group moved by `x` and `y`, styled and transformed like the `<use>`.
    fn use_element(&mut self, attrs: &Attributes) -> Result<()> {
        let href = attrs.get("href").or_else(|| attrs.get("xlink:href")).context("No 'href' on use")?;
        let id = href.strip_prefix('#').with_context(|| format!("Only references within the document are supported, not {href:?}"))?.to_string();
        let range = self.ids.get(&id).with_context(|| format!("No element with id {id:?}"))?.clone();
        ensure!(!self.using.contains(&id), "<use> of {id:?} refers back to itself");

        let mut group = Attributes::new();
        for (key, val) in attrs {
            if !matches!(key.as_str(), "href" | "xlink:href" | "x" | "y" | "width" | "height") {
                group.insert(key.clone(), val.clone());
            }
        }
        let (x, y) = (number(attrs, "x")?.unwrap_or(0.0), number(attrs, "y")?.unwrap_or(0.0));
        let transform = attrs.get("transform").map_or(String::new(), |t| t.to_string());
        group.insert("transform".into(), format!("{transform} translate({x} {y})").into());

        // A symbol draws its content, never itself
        let range = match &self.events[*range.start()] {
            Event::Tag(tag::Symbol, _, symbol) => {
                if symbol.contains_key("viewBox") {
                    warn!("The viewBox of symbol {id:?} is ignored");
                }
                (range.start() + 1)..=(range.end() - 1)
            },
            _ => range,
        };

        self.ctx.group_push(&group, Style::from_attrs("use", attrs, &self.sheet)?)?;
        self.using.push(id);
        self.read(range)?;
        self.using.pop();
        self.ctx.group_pop()
    }
}

pub fn process_svg(parser: Parser, resolution: f64) -> Result<SvgPrimitives> {
    let events: Vec<_> = parser.collect();

    let mut ids = HashMap::new();
    for (i, event) in events.iter().enumerate() {
        if let Event::Tag(_, tag::Type::Start | tag::Type::Empty, attrs) = event
            && let Some(id) = attrs.get("id") {
            ids.insert(id.to_string(), i..=element_end(&events, i)?);
        }
    }

    let mut sheet = StyleSheet::default();
    for pair in events.windows(2) {
        if let [Event::Tag(tag::Style, tag::Type::Start, _), Event::Text(css)] = pair {
            sheet.add(css)?;
        }
    }

    let mut reader = Reader {
        events: &events,
        ids,
        using: vec![],
        sheet,
        ctx: SvgContext::new(),
        shapes: SvgPrimitives::new(),
        resolution,
    };

    if !events.is_empty() {
        reader.read(0..=events.len() - 1)?;
    }

    Ok(reader.shapes)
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

    }

    #[test]
    fn transform_lists() {
        let apply = |text: &str, x: f64, y: f64| {
            let p = parse_transform(text).unwrap().apply(Coord { x, y });
            ((p.x * 1e9).round() / 1e9 + 0.0, (p.y * 1e9).round() / 1e9 + 0.0)
        };

        assert_eq!(apply("translate(10 0) scale(2)", 1.0, 0.0), (12.0, 0.0));
        assert_eq!(apply("scale(2),translate(10)", 1.0, 0.0), (22.0, 0.0));
        assert_eq!(apply("rotate(90)", 1.0, 0.0), (0.0, 1.0));
        assert_eq!(apply("rotate(180 5 5)", 0.0, 0.0), (10.0, 10.0));
        assert_eq!(apply("matrix(1 0 0 -1 3 4)", 1.0, 1.0), (4.0, 3.0));
        assert_eq!(apply("skewX(45)", 0.0, 1.0), (1.0, 1.0));
        assert!(parse_transform("rotate(1 2)").is_err());
        assert!(parse_transform("perspective(1)").is_err());
    }

    #[test]
    fn transformed_geometry() {
        let path = r#"<svg><g style="stroke-width:0.2" transform="translate(10 0)"><path transform="rotate(90)" d="M0 0 L1 0"/></g></svg>"#;
        let shapes = process_svg(svg::read(path).unwrap(), 0.1).unwrap();
        assert_eq!(shapes.lines[0].line().0, [Coord { x: 10.0, y: 0.0 }, Coord { x: 10.0, y: 1.0 }]);

        // Stroke widths and circles scale with the transform
        let circle = r#"<svg><g style="stroke-width:0.1" transform="scale(-2 2)"><g><circle cx="1" cy="0" r="1"/></g></g></svg>"#;
        let shapes = process_svg(svg::read(circle).unwrap(), 0.1).unwrap();
        let hole = shapes.holes().next().unwrap();
        assert_eq!((hole.center, hole.radius), (Coord { x: -2.0, y: 0.0 }, 2.0));

        // A circle squashed into an ellipse is a shape, not a hole
        let ellipse = r#"<svg><g transform="scale(2 1)"><circle cx="0" cy="0" r="1"/></g></svg>"#;
        let shapes = process_svg(svg::read(ellipse).unwrap(), 0.01).unwrap();
        assert_eq!(shapes.holes().count(), 0);
        assert!((shapes.polygons(0.01).unsigned_area() - 2.0 * PI).abs() < 0.01);

        // A stroke would be squashed too
        let stroke = r#"<svg><g style="stroke-width:0.1" transform="scale(2 1)"><path d="M0 0 L1 1"/></g></svg>"#;
        assert!(process_svg(svg::read(stroke).unwrap(), 0.1).unwrap().lines.is_empty());
    }

    #[test]
    fn presentation_attributes() {
        let text = r#"<svg><g stroke-width="0.5" fill="none"><path style="stroke-width:1" stroke-width="2" d="M0 0 L10 0 L10 10 Z"/></g></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();
        assert_eq!(shapes.loops[0].1, Some(1.0));

        let text = r#"<svg><g stroke-width="0.5"><path fill="none" d="M0 0 L10 0 L10 10 Z"/></g></svg>"#;
        let shapes = process_svg(svg::read(text).unwrap(), 0.1).unwrap();
        assert_eq!(shapes.loops[0].1, Some(0.5));
    }

    #[test]
    fn basic_shapes() {
        let area = |element: &str| {
            let text = format!(r#"<svg><g style="stroke-width:0.1">{element}</g></svg>"#);
            process_svg(svg::read(&text).unwrap(), 0.01).unwrap().polygons(0.01).unsigned_area()
        };

        assert!((area(r#"<rect x="1" y="1" width="4" height="2"/>"#) - 8.0).abs() < 1e-3);
        assert!((area(r#"<rect width="4" height="2" rx="1"/>"#) - (8.0 - 4.0 + PI)).abs() < 1e-2);
        assert!((area(r#"<ellipse cx="5" cy="5" rx="2" ry="1"/>"#) - 2.0 * PI).abs() < 1e-2);
        assert!((area(r#"<polygon points="0,0 4,0 4,3"/>"#) - 6.0).abs() < 1e-3);

        // Open shapes are strokes
        let line = 10.0 * 0.1 + PI * 0.05 * 0.05;
        assert!((area(r#"<line x1="0" y1="0" x2="10" y2="0"/>"#) - line).abs() < 1e-3);
        assert!((area(r#"<polyline points="0 0 5 0 10 0"/>"#) - line).abs() < 1e-3);
    }

    #[test]
    fn use_elements() {
        let area = |body: &str| {
            let text = format!(r##"<svg><defs><rect id="pad" width="2" height="1"/></defs>
                <symbol id="pair"><use href="#pad"/><use href="#pad" x="3"/></symbol>{body}</svg>"##);
            process_svg(svg::read(&text).unwrap(), 0.1).map(|s| s.polygons(0.1).unsigned_area())
        };

        // Definitions draw nothing by themselves
        assert_eq!(area("").unwrap(), 0.0);
        assert!((area(r##"<use href="#pair" transform="scale(2)"/><use xlink:href="#pad" y="5"/>"##).unwrap() - 18.0).abs() < 1e-9);

        // Where a <use> lands
        let text = r##"<svg><circle id="c" r="1"/><use href="#c" x="5" transform="translate(0 2)"/></svg>"##;
        let holes: Vec<_> = process_svg(svg::read(text).unwrap(), 0.1).unwrap().holes().map(|h| h.center).collect();
        assert_eq!(holes, [Coord { x: 0.0, y: 0.0 }, Coord { x: 5.0, y: 2.0 }]);

        assert!(area(r##"<use href="#nothing"/>"##).is_err());
        let cycle = r##"<svg><g id="a"><use href="#a"/></g></svg>"##;
        assert!(process_svg(svg::read(cycle).unwrap(), 0.1).is_err());
    }

    #[test]
    fn selectors() {
        let parse = |s| Selector::parse(s).map(|s| (s.tag, s.id, s.classes));
        assert_eq!(parse("path.track.wide"), Some((Some("path".into()), None, vec!["track".into(), "wide".into()])));
        assert_eq!(parse("#edge"), Some((None, Some("edge".into()), vec![])));
        assert_eq!(parse("g path"), None);
        assert_eq!(parse("a:hover"), None);
        assert_eq!(parse("path."), None);
    }

    #[test]
    fn style_sheets() {
        let width = |body: &str| {
            let text = format!(r#"<svg><style>/* tracks */ path {{ stroke-width: 1 }} .thin, #x {{ stroke-width: 0.1 }}
                path.thin {{ stroke-width: 0.2 }}</style><g stroke-width="5">{body}</g></svg>"#);
            let area = process_svg(svg::read(&text).unwrap(), 0.01).unwrap().polygons(0.01).unsigned_area();

            // A unit long stroke with round caps
            [0.1, 0.2, 1.0, 3.0, 5.0].into_iter().find(|w| (area - (w + PI * w * w / 4.0)).abs() < 1e-2 * w)
        };

        assert_eq!(width(r#"<path d="M0 0 L1 0"/>"#), Some(1.0));
        assert_eq!(width(r#"<path class="thin" d="M0 0 L1 0"/>"#), Some(0.2));
        assert_eq!(width(r#"<path class="thin" stroke-width="3" d="M0 0 L1 0"/>"#), Some(0.2));
        assert_eq!(width(r#"<path class="thin" style="stroke-width:3" d="M0 0 L1 0"/>"#), Some(3.0));
        assert_eq!(width(r#"<line class="thin" x2="1"/>"#), Some(0.1));
        assert_eq!(width(r#"<line x2="1"/>"#), Some(5.0));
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
        let attrs = Attributes::from([("style".into(), "stroke-width:0.1".into())]);
        ctx.group_push(&attrs, Style::from_attrs("g", &attrs, &StyleSheet::default()).unwrap()).unwrap();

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
            shapes.add_from_path(&ctx, path::Data::parse(d).unwrap(), &Style::default(), &AffineTransform::identity(), 0.1).unwrap();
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
    fn silkscreen_centrelines() {
        // An L of separate segments, as KiCad draws text, a circle, and a filled polarity mark
        let text = r#"<svg><g style="fill:none; stroke-width:0.15">
            <path d="M0 0 L0 2"/><path d="M0 2 L1 2"/><circle cx="5" cy="5" r="1"/></g>
            <path style="fill:#000000; stroke:none" d="M10 0 L11 1 L10 2 Z"/></svg>"#;
        let (lines, filled) = process_svg(svg::read(text).unwrap(), 0.1).unwrap().centrelines(0.1);

        let [l, circle] = lines.as_slice() else {
            panic!("Got {lines:?}");
        };
        assert!(!l.is_closed() && l.0.len() == 3);
        assert!(circle.is_closed());
        assert_eq!(filled.0.len(), 1);
    }

    #[test]
    fn multiple_subpaths() {
        let area = |path: &str| {
            let text = format!(r#"<svg><g style="stroke-width:0.1">{path}</g></svg>"#);
            process_svg(svg::read(&text).unwrap(), 0.1).unwrap().polygons(0.1).unsigned_area()
        };

        // Two separate squares, the second drawn relative to where the first started
        assert!((area(r#"<path d="M0 0 h1 v1 h-1 Z m2 0 h1 v1 h-1 Z"/>"#) - 2.0).abs() < 1e-9);

        // A square with a square hole: the nonzero rule needs the hole wound the other way, even-odd does not
        let ring = |inner: &str, rule: &str| format!(r#"<path fill-rule="{rule}" d="M0 0 h4 v4 h-4 Z {inner}"/>"#);
        assert!((area(&ring("M1 1 v2 h2 v-2 Z", "nonzero")) - 12.0).abs() < 1e-9);
        assert!((area(&ring("M1 1 h2 v2 h-2 Z", "nonzero")) - 16.0).abs() < 1e-9);
        assert!((area(&ring("M1 1 h2 v2 h-2 Z", "evenodd")) - 12.0).abs() < 1e-9);

        // Open subpaths are strokes
        let text = r#"<svg><g style="stroke-width:0.1"><path d="M0 0 L1 0 M0 1 L1 1"/></g></svg>"#;
        assert_eq!(process_svg(svg::read(text).unwrap(), 0.1).unwrap().lines.len(), 2);
    }

    #[test]
    fn relative_move_extra_pairs() {
        let pts = [Coord { x: 1.0, y: 1.0 }, Coord { x: 2.0, y: 0.0 }];
        let builder = PathBuilder::new().moveby(Coord { x: 0.0, y: 0.0 }, pts.into_iter()).unwrap();

        assert_eq!(builder.inner.0, vec![Coord { x: 1.0, y: 1.0 }, Coord { x: 3.0, y: 1.0 }]);
    }
}
