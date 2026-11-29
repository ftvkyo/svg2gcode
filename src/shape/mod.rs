mod arc;
mod bezier;
mod circle;
mod line;

use geo::{Coord, Polygon};

pub use arc::*;
pub use bezier::*;
pub use circle::*;
pub use line::*;

pub const EPSILON: f64 = 0.000000001;

/// KiCad rounds every coordinate to 4 decimals, so ends that should meet can be 1e-4 off on both axes
pub const JOIN_TOLERANCE: f64 = 0.00015;


pub trait CoordExt: Sized {
    fn rotate_ccwise(&self, angle_rad: f64) -> Self;
}


impl CoordExt for Coord {
    fn rotate_ccwise(&self, angle_rad: f64) -> Self {
        let sin = angle_rad.sin();
        let cos = angle_rad.cos();

        Self {
            x: cos * self.x - sin * self.y,
            y: sin * self.x + cos * self.y,
        }
    }
}


pub trait IntoPolygon {
    fn into_polygon(self, resolution: f64) -> Polygon;
}
