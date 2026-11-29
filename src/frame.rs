use geo::{AffineTransform, Coord, Rect};

use crate::config::{Flip, Side};


/// The board as it lies on the machine.
/// Seen from the top, the origin is at the lower left corner of the outline's bounds, with y up.
/// To mill the bottom, the board is turned over about the line through its centre along `flip`.
pub struct Frame {
    bounds: Rect,
    flip: Flip,
}

impl Frame {
    /// `bounds` of the outline in SVG coordinates, with y down.
    pub fn new(bounds: Rect, flip: Flip) -> Self {
        Self { bounds, flip }
    }

    /// From SVG coordinates to the machine's when milling `side`.
    pub fn transform(&self, side: Side) -> AffineTransform {
        let (min, max) = (self.bounds.min(), self.bounds.max());

        match (side, self.flip) {
            (Side::Top, _) => AffineTransform::new(1.0, 0.0, -min.x, 0.0, -1.0, max.y),
            (Side::Bottom, Flip::X) => AffineTransform::new(1.0, 0.0, -min.x, 0.0, 1.0, -min.y),
            (Side::Bottom, Flip::Y) => AffineTransform::new(-1.0, 0.0, max.x, 0.0, -1.0, max.y),
        }
    }

    /// Two pins on the flip line, at `along` or 1.5 pin diameters outside the board.
    /// The flip maps them onto themselves, so the same holes register both sides.
    pub fn pins(&self, along: Option<[f64; 2]>, diameter: f64) -> [Coord; 2] {
        let (w, h) = (self.bounds.width(), self.bounds.height());

        let length = match self.flip {
            Flip::X => w,
            Flip::Y => h,
        };
        let along = along.unwrap_or([-1.5 * diameter, length + 1.5 * diameter]);

        along.map(|a| match self.flip {
            Flip::X => Coord { x: a, y: h / 2.0 },
            Flip::Y => Coord { x: w / 2.0, y: a },
        })
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn frame(flip: Flip) -> Frame {
        Frame::new(Rect::new(Coord { x: 10.0, y: 20.0 }, Coord { x: 50.0, y: 40.0 }), flip)
    }

    #[test]
    fn top_side() {
        let t = frame(Flip::X).transform(Side::Top);

        // The outline's lower left corner, seen from the top
        assert_eq!(t.apply(Coord { x: 10.0, y: 40.0 }), Coord { x: 0.0, y: 0.0 });
        assert_eq!(t.apply(Coord { x: 50.0, y: 20.0 }), Coord { x: 40.0, y: 20.0 });
    }

    #[test]
    fn flipped_sides_meet() {
        for flip in [Flip::X, Flip::Y] {
            let frame = frame(flip);
            let (top, bottom) = (frame.transform(Side::Top), frame.transform(Side::Bottom));

            // A point on the flip line stays put, so pins on it register both sides
            for pin in frame.pins(None, 3.0) {
                let svg = top.inverse().unwrap().apply(pin);
                assert_eq!(bottom.apply(svg), pin);
            }

            // Turning the board over keeps it in the same place
            let corners = [Coord { x: 10.0, y: 20.0 }, Coord { x: 50.0, y: 40.0 }];
            let mut seen: Vec<_> = corners.iter().map(|&c| bottom.apply(c)).map(|c| (c.x, c.y)).collect();
            seen.sort_by(|a, b| a.partial_cmp(b).unwrap());
            assert_eq!(seen, [(0.0, 0.0), (40.0, 20.0)]);
        }
    }

    #[test]
    fn default_pins() {
        assert_eq!(frame(Flip::X).pins(None, 2.0), [Coord { x: -3.0, y: 10.0 }, Coord { x: 43.0, y: 10.0 }]);
        assert_eq!(frame(Flip::Y).pins(Some([-5.0, 25.0]), 2.0), [Coord { x: 20.0, y: -5.0 }, Coord { x: 20.0, y: 25.0 }]);
    }
}
