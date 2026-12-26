//! Springs solved exactly, so motion is the same at any frame rate and can be
//! retargeted part-way without losing its speed.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpringConfig {
    pub stiffness: f64,
    pub damping: f64,
    /// Go straight to the target, without any motion.
    #[serde(default)]
    pub instant: bool,
}

/// Kinds of motion, by name.
pub const MOTIONS: [(&str, SpringConfig); 5] = [
    ("usual", spring(420.0, 32.0)),
    ("calm", spring(160.0, 26.0)),
    ("quick", spring(900.0, 60.0)),
    ("bouncy", spring(380.0, 18.0)),
    (
        "none",
        SpringConfig {
            instant: true,
            ..spring(420.0, 32.0)
        },
    ),
];

const fn spring(stiffness: f64, damping: f64) -> SpringConfig {
    SpringConfig {
        stiffness,
        damping,
        instant: false,
    }
}

impl Default for SpringConfig {
    fn default() -> Self {
        MOTIONS[0].1
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub value: f64,
    pub velocity: f64,
    pub target: f64,
    /// Close enough to the target to stop, in the value's own units.
    pub epsilon: f64,
}

impl Spring {
    pub const fn at(value: f64, epsilon: f64) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
            epsilon,
        }
    }

    pub fn settled(&self) -> bool {
        self.value == self.target && self.velocity == 0.0
    }

    pub fn snap(&mut self, value: f64) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advance by `dt` seconds.
    pub fn step(&mut self, config: SpringConfig, dt: f64) {
        if self.settled() || dt <= 0.0 {
            return;
        }
        if config.instant {
            return self.snap(self.target);
        }
        let k = config.stiffness.max(1.0);
        let half = config.damping.max(0.1) / 2.0;
        let (x, v) = (self.value - self.target, self.velocity);
        let decay = (-half * dt).exp();
        let under = k - half * half;
        let (nx, nv) = if under > 1e-6 {
            let w = under.sqrt();
            let b = (v + half * x) / w;
            let (sin, cos) = (w * dt).sin_cos();
            let nx = decay * (x * cos + b * sin);
            (nx, decay * w * (b * cos - x * sin) - half * nx)
        } else if under < -1e-6 {
            let w = (-under).sqrt();
            let (r1, r2) = (-half + w, -half - w);
            let a = (v - r2 * x) / (r1 - r2);
            let b = x - a;
            let (e1, e2) = ((r1 * dt).exp(), (r2 * dt).exp());
            (a * e1 + b * e2, a * r1 * e1 + b * r2 * e2)
        } else {
            let b = v + half * x;
            let nx = decay * (x + b * dt);
            (nx, decay * b - half * nx)
        };
        if nx.abs() < self.epsilon && nv.abs() < self.epsilon * 10.0 {
            self.snap(self.target);
        } else {
            self.value = self.target + nx;
            self.velocity = nv;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(config: SpringConfig, dt: f64, seconds: f64) -> Spring {
        let mut s = Spring::at(0.0, 1e-9);
        s.target = 100.0;
        for _ in 0..(seconds / dt).round() as usize {
            s.step(config, dt);
        }
        s
    }

    #[test]
    fn frame_rate_does_not_change_the_motion() {
        for damping in [10.0, 32.0, 2.0 * 420f64.sqrt(), 90.0] {
            let config = SpringConfig {
                stiffness: 420.0,
                damping,
                instant: false,
            };
            let slow = run(config, 0.02, 0.1);
            let fast = run(config, 0.0005, 0.1);
            assert!((slow.value - fast.value).abs() < 1e-6, "damping {damping}");
            assert!((slow.velocity - fast.velocity).abs() < 1e-4);
        }
    }

    #[test]
    fn it_settles_exactly_on_the_target() {
        let mut s = Spring::at(0.0, 0.1);
        s.target = 640.0;
        let mut steps = 0;
        while !s.settled() {
            s.step(SpringConfig::default(), 1.0 / 60.0);
            steps += 1;
            assert!(steps < 120, "still moving after two seconds");
        }
        assert_eq!(s.value, 640.0);
    }

    #[test]
    fn no_motion_is_there_at_once() {
        let mut s = Spring::at(0.0, 0.1);
        s.target = 640.0;
        s.step(MOTIONS[4].1, 0.001);
        assert!(s.settled() && s.value == 640.0);
    }

    #[test]
    fn retargeting_keeps_speed() {
        let mut s = Spring::at(0.0, 0.1);
        s.target = 500.0;
        for _ in 0..4 {
            s.step(SpringConfig::default(), 1.0 / 60.0);
        }
        let speed = s.velocity;
        s.target = -200.0;
        assert_eq!(s.velocity, speed);
        s.step(SpringConfig::default(), 0.001);
        assert!(s.velocity > 0.0, "it should not reverse instantly");
    }
}
