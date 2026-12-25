//! A rectangle on springs.

use crate::{
    geom::Rect,
    spring::{Spring, SpringConfig},
};

const PIXEL: f64 = 0.2;

#[derive(Debug, Clone)]
pub struct Motion {
    pub(crate) x: Spring,
    pub(crate) y: Spring,
    pub(crate) w: Spring,
    pub(crate) h: Spring,
}

impl Motion {
    pub fn at(r: Rect) -> Self {
        Self {
            x: Spring::at(r.x, PIXEL),
            y: Spring::at(r.y, PIXEL),
            w: Spring::at(r.w, PIXEL),
            h: Spring::at(r.h, PIXEL),
        }
    }

    pub(crate) fn all(&mut self) -> [&mut Spring; 4] {
        [&mut self.x, &mut self.y, &mut self.w, &mut self.h]
    }

    pub fn now(&self) -> Rect {
        Rect::new(
            self.x.value,
            self.y.value,
            self.w.value.max(1.0),
            self.h.value.max(1.0),
        )
    }

    pub fn target(&self) -> Rect {
        Rect::new(self.x.target, self.y.target, self.w.target, self.h.target)
    }

    pub fn aim(&mut self, r: Rect) {
        self.x.target = r.x;
        self.y.target = r.y;
        self.w.target = r.w;
        self.h.target = r.h;
    }

    /// Carry position and speed over to another coordinate space.
    pub(crate) fn map(&mut self, scale: f64, x: f64, y: f64) {
        for (spring, offset) in [
            (&mut self.x, x),
            (&mut self.y, y),
            (&mut self.w, 0.0),
            (&mut self.h, 0.0),
        ] {
            spring.value = spring.value * scale + offset;
            spring.target = spring.target * scale + offset;
            spring.velocity *= scale;
        }
    }

    pub fn moving(&self) -> bool {
        !(self.x.settled() && self.y.settled() && self.w.settled() && self.h.settled())
    }

    pub fn step(&mut self, spring: SpringConfig, dt: f64) {
        for s in self.all() {
            s.step(spring, dt);
        }
    }
}
