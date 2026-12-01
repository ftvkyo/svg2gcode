use std::iter::once;

use geo::{LineString, MultiPolygon};
use svg::{node::element, Document};

use crate::{config::JobKind, fab::{FabContourData, FabData, FabHoleData, FabOperation, Hole}};

const FR4: &str = "#C8BE82";
const COPPER: &str = "#C27A3A";
const HOLE: &str = "#2B2B2B";

/// Width of the drawn tool paths in mm, thin enough to tell passes 0.1 mm apart.
const PATH_WIDTH: f64 = 0.04;

pub struct ViewBox {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl ViewBox {
    pub fn new() -> Self {
        Self {
            min_x: 0.0,
            min_y: 0.0,
            max_x: 0.0,
            max_y: 0.0,
        }
    }

    pub fn include(&mut self, (x, y): (f64, f64)) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    pub fn add_margin(&mut self, margin: f64) {
        self.min_x -= margin;
        self.min_y -= margin;
        self.max_x += margin;
        self.max_y += margin;
    }

    pub fn get(&self) -> (f64, f64, f64, f64) {
        (self.min_x, self.min_y, self.max_x - self.min_x, self.max_y - self.min_y)
    }
}

/// The colour of the paths and holes of a job of `kind`.
fn colour(kind: &JobKind) -> &'static str {
    match kind {
        JobKind::Isolate { .. } => "#2F5FA0",
        JobKind::Clear { .. } => "#1F8A8A",
        JobKind::Engrave { .. } => "#7B3FA8",
        JobKind::Cut { .. } => "#D02020",
        JobKind::Drill { .. } | JobKind::Bore { .. } => HOLE,
        JobKind::Pins { .. } => "#329544",
    }
}

/// `data` drawing on along `contour`.
fn add_contour(mut data: element::path::Data, contour: &LineString, view_box: &mut ViewBox) -> element::path::Data {
    let closed = contour.is_closed();

    // A ring closes onto its first point instead of repeating it
    let mut points = contour.points().skip(closed as usize);
    let p0 = points.next().unwrap();

    data = data.move_to(p0.x_y());
    view_box.include(p0.x_y());

    for p in points {
        data = data.line_to(p.x_y());
        view_box.include(p.x_y());
    }

    if closed {
        data = data.close();
    }

    data
}

fn make_svg_paths<'a>(contours: impl IntoIterator<Item = &'a LineString>, stroke: &str, view_box: &mut ViewBox) -> element::Group {
    let mut g_contours = element::Group::new()
        .set("fill", "none")
        .set("stroke", stroke)
        .set("stroke-width", PATH_WIDTH);

    for contour in contours {
        g_contours = g_contours.add(element::Path::new().set("d", add_contour(element::path::Data::new(), contour, view_box)));
    }

    g_contours
}

fn make_svg_polygons(polygons: &MultiPolygon, fill: &str, view_box: &mut ViewBox) -> element::Group {
    let mut g_polygons = element::Group::new()
        .set("fill", fill)
        .set("fill-rule", "evenodd")
        .set("stroke", "none");

    for polygon in polygons {
        let data = once(polygon.exterior()).chain(polygon.interiors())
            .fold(element::path::Data::new(), |data, ring| add_contour(data, ring, view_box));
        g_polygons = g_polygons.add(element::Path::new().set("d", data));
    }

    g_polygons
}

fn make_svg_holes(holes: &Vec<Hole>, fill: &str, view_box: &mut ViewBox) -> element::Group {
    let mut g_holes = element::Group::new()
        .set("fill", fill)
        .set("stroke", "none");

    for hole in holes {
        view_box.include((hole.center.x, hole.center.y));

        g_holes = g_holes.add(element::Circle::new()
            .set("cx", hole.center.x)
            .set("cy", hole.center.y)
            .set("r", hole.radius));
    }

    g_holes
}

/// The jobs as seen from above, with y up: the board's `outline` if there is one, the copper, then the paths and the holes.
pub fn make_svg<'a>(fds: impl IntoIterator<Item = &'a FabData>, outline: Option<&MultiPolygon>) -> Document {
    let mut view_box = ViewBox::new();

    let mut board = element::Group::new();
    if let Some(outline) = outline {
        board = board.add(make_svg_polygons(outline, FR4, &mut view_box));
    }

    let mut copper = element::Group::new();
    let mut paths = element::Group::new();
    let mut holes = element::Group::new();

    for data in fds {
        let colour = colour(&data.kind);

        if !data.copper.0.is_empty() {
            copper = copper.add(make_svg_polygons(&data.copper, COPPER, &mut view_box));
        }

        match &data.operation {
            FabOperation::Engrave(rings) => paths = paths.add(make_svg_paths(rings.iter().flat_map(|r| &r.contours), colour, &mut view_box)),
            FabOperation::Clear(regions) => paths = paths.add(make_svg_paths(regions.iter().flatten().flat_map(|r| &r.contours), colour, &mut view_box)),
            FabOperation::Cut(FabContourData { contours, .. }) => paths = paths.add(make_svg_paths(contours, colour, &mut view_box)),
            FabOperation::Drilling(FabHoleData { holes: drilled, .. }) => holes = holes.add(make_svg_holes(drilled, colour, &mut view_box)),
            FabOperation::Boring { data: FabHoleData { holes: bored, .. }, slots, .. } => holes = holes
                .add(make_svg_holes(bored, colour, &mut view_box))
                .add(make_svg_paths(&slots.contours, colour, &mut view_box)),
        }
    }

    let machine = element::Group::new()
        .set("transform", "scale(1 -1)")
        .add(board)
        .add(copper)
        .add(paths)
        .add(holes);

    view_box.add_margin(5.0);
    let (x, y, w, h) = view_box.get();

    Document::new()
        .set("viewBox", (x, -(y + h), w, h))
        .add(machine)
}
