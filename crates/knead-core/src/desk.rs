//! Where screens sit beside each other, and how the mouse gets from one to
//! the next.

use crate::geom::{Point, Rect};

/// How far a screen is turned, in quarter turns, and whether it is mirrored.
/// The numbers are the ones `monitors.json` and Wayland use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Turn(u8);

impl Turn {
    pub fn new(number: u64) -> Option<Self> {
        u8::try_from(number).ok().filter(|n| *n < 8).map(Self)
    }

    pub fn number(self) -> u8 {
        self.0
    }

    /// The size of what is seen, from the size of the screen itself.
    pub fn seen(self, (w, h): (f64, f64)) -> (f64, f64) {
        if self.0 % 2 == 1 { (h, w) } else { (w, h) }
    }
}

/// Reads `-1080x-840`. Anything else, such as `auto`, is no position.
pub fn position(text: &str) -> Option<(f64, f64)> {
    let (x, y) = text.split_once('x')?;
    let number = |t: &str| t.trim().parse::<i32>().ok().map(f64::from);
    Some((number(x)?, number(y)?))
}

/// How large a screen is, and where it was asked to be.
pub type Wish = ((f64, f64), Option<(f64, f64)>);

/// Give every screen a place, from its size and where it was asked to be.
/// Screens never overlap: one that would, or that has no position, goes to
/// the right of all the others.
pub fn arrange(screens: &[Wish]) -> Vec<Rect> {
    let mut places: Vec<Option<Rect>> = Vec::with_capacity(screens.len());
    for ((w, h), at) in screens {
        let wanted = at.map(|(x, y)| Rect::new(x, y, *w, *h));
        let free = |r: &Rect| !places.iter().flatten().any(|other| other.overlaps(r));
        places.push(wanted.filter(free));
    }
    for i in 0..places.len() {
        if places[i].is_none() {
            let (w, h) = screens[i].0;
            let placed = places.iter().flatten();
            let right = placed.max_by(|a, b| (a.x + a.w).total_cmp(&(b.x + b.w)));
            let (x, y) = right.map_or((0.0, 0.0), |r| (r.x + r.w, r.y));
            places[i] = Some(Rect::new(x, y, w, h));
        }
    }
    places.into_iter().flatten().collect()
}

/// Where the mouse ends up when it moves to `to` from the screen `from`: which
/// screen, and where on the desk. Where no screen follows, it stops at the edge.
pub fn cross(screens: &[Rect], from: usize, to: Point) -> Option<(usize, Point)> {
    let here = screens.get(from)?;
    if here.contains(to) {
        return Some((from, to));
    }
    if let Some(next) = screens.iter().position(|r| r.contains(to)) {
        return Some((next, to));
    }
    let inside = |v: f64, start: f64, length: f64| v.clamp(start, start + length - 1.0);
    let edge = Point {
        x: inside(to.x, here.x, here.w),
        y: inside(to.y, here.y, here.h),
    };
    // Sliding along an edge can still lead onto the next screen.
    let along = [Point { x: to.x, y: edge.y }, Point { x: edge.x, y: to.y }];
    for p in along {
        if let Some(next) = screens.iter().position(|r| r.contains(p)) {
            return Some((next, p));
        }
    }
    Some((from, edge))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    /// The user's desk: the laptop, and a turned monitor to its upper left.
    fn desk() -> Vec<Rect> {
        let turned = Turn::new(1).unwrap().seen((1920.0, 1080.0));
        arrange(&[
            ((1920.0, 1200.0), position("0x0")),
            (turned, position("-1080x-840")),
        ])
    }

    #[test]
    fn positions_and_turns_are_read() {
        assert_eq!(position("-1080x-840"), Some((-1080.0, -840.0)));
        assert_eq!(position("0x0"), Some((0.0, 0.0)));
        assert_eq!(position("auto"), None);
        assert_eq!(Turn::new(3).unwrap().seen((3.0, 2.0)), (2.0, 3.0));
        assert_eq!(Turn::new(6).unwrap().seen((3.0, 2.0)), (3.0, 2.0));
        assert_eq!(Turn::new(8), None);
    }

    #[test]
    fn screens_go_where_they_are_put() {
        let laptop = Rect::new(0.0, 0.0, 1920.0, 1200.0);
        let turned = Rect::new(-1080.0, -840.0, 1080.0, 1920.0);
        assert_eq!(desk(), [laptop, turned]);
    }

    #[test]
    fn screens_without_a_place_of_their_own_go_to_the_right() {
        let (small, large) = ((1920.0, 1080.0), (3840.0, 2160.0));
        let made = arrange(&[
            (small, None),
            (large, Some((0.0, 0.0))),
            (small, Some((100.0, 100.0))),
        ]);
        assert_eq!(made[1], Rect::new(0.0, 0.0, 3840.0, 2160.0));
        assert_eq!(made[0], Rect::new(3840.0, 0.0, 1920.0, 1080.0));
        assert_eq!(made[2], Rect::new(5760.0, 0.0, 1920.0, 1080.0));
        for (i, a) in made.iter().enumerate() {
            assert!(!made[i + 1..].iter().any(|b| a.overlaps(b)));
        }
    }

    #[test]
    fn the_mouse_crosses_only_where_screens_touch() {
        let desk = desk();
        let crossed = cross(&desk, 0, at(-5.0, 300.0)).unwrap();
        assert_eq!(crossed, (1, at(-5.0, 300.0)));
        // Below the end of the turned monitor there is nothing to the left.
        let stopped = cross(&desk, 0, at(-5.0, 1150.0)).unwrap();
        assert_eq!(stopped, (0, at(0.0, 1150.0)));
        let back = cross(&desk, 1, at(4.0, 300.0)).unwrap();
        assert_eq!(back, (0, at(4.0, 300.0)));
        let corner = cross(&desk, 0, at(5000.0, 5000.0)).unwrap();
        assert_eq!(corner, (0, at(1919.0, 1199.0)));
    }

    #[test]
    fn the_mouse_slides_along_an_edge_onto_the_next_screen() {
        let row = arrange(&[((1920.0, 1080.0), None), ((1920.0, 1080.0), None)]);
        let moved = cross(&row, 0, at(1930.0, -8.0)).unwrap();
        assert_eq!(moved, (1, at(1930.0, 0.0)));
        assert_eq!(cross(&row, 7, at(0.0, 0.0)), None);
    }
}
