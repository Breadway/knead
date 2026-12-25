//! Colours for the whole desktop, taken from a picture.

use std::path::Path;

use anyhow::Result;
use chrono::{Local, Timelike};
use image::RgbImage;
use serde_json::{Map, Value, json};

/// How much text has to stand out from what is behind it. The level the web's
/// accessibility rules ask for.
const CONTRAST: f32 = 4.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Dark,
    Light,
    Sun,
}

pub const TONES: [(Tone, &str); 3] = [
    (Tone::Dark, "Dark"),
    (Tone::Light, "Light"),
    (Tone::Sun, "With the sun"),
];

impl Tone {
    pub fn named(name: &str) -> Self {
        let found = TONES.iter().find(|(_, n)| *n == name);
        found.map_or(Self::Dark, |(tone, _)| *tone)
    }

    pub fn name(self) -> &'static str {
        let found = TONES.iter().find(|(tone, _)| *tone == self);
        found.map_or("Dark", |(_, name)| name)
    }

    pub fn is_day(self) -> bool {
        match self {
            Self::Dark => false,
            Self::Light => true,
            Self::Sun => (7..18).contains(&Local::now().hour()),
        }
    }
}

type Rgb = [f32; 3];

/// Hue in turns, then saturation and lightness from 0 to 1.
fn hsl(r: f32, g: f32, b: f32) -> Rgb {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) / 2.0, max - min);
    if d < 1e-4 {
        return [0.0, 0.0, l];
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h / 6.0, s, l]
}

fn rgb(h: f32, s: f32, l: f32) -> Rgb {
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n: f32| {
        let k = (n + h * 12.0).rem_euclid(12.0);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

fn brightness(c: Rgb) -> f32 {
    let [r, g, b] = c.map(|v| {
        if v <= 0.04 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (brightness(a), brightness(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn text(c: Rgb) -> String {
    let [r, g, b] = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    format!("rgba({r:02x}{g:02x}{b:02x}ff)")
}

/// The most eye-catching hue, how strong it is, and the overall hue.
fn hues(picture: &RgbImage) -> (f32, f32, f32) {
    let mut bins = [(0.0f32, 0.0f32); 24];
    let (mut x, mut y) = (0.0, 0.0);
    for p in picture.pixels() {
        let [r, g, b] = p.0.map(|v| f32::from(v) / 255.0);
        let [h, s, l] = hsl(r, g, b);
        // Nearly black and nearly white pixels have no colour to speak of.
        let vivid = s * (1.0 - (2.0 * l - 1.0).abs());
        let bin = &mut bins[(h * 24.0) as usize % 24];
        bin.0 += vivid * vivid;
        bin.1 += vivid * vivid * s;
        let turn = h * std::f32::consts::TAU;
        x += turn.cos() * vivid;
        y += turn.sin() * vivid;
    }
    let near = |i: usize| bins[(i + 23) % 24].0 / 2.0 + bins[i].0 + bins[(i + 1) % 24].0 / 2.0;
    let best = (0..24)
        .max_by(|a, b| near(*a).total_cmp(&near(*b)))
        .unwrap_or(0);
    let (weight, strong) = bins[best];
    let whole = y.atan2(x) / std::f32::consts::TAU;
    if weight < 0.01 {
        return (0.47, 0.0, 0.47);
    }
    (
        (best as f32 + 0.5) / 24.0,
        strong / weight,
        whole.rem_euclid(1.0),
    )
}

/// Settings for Knead, by name.
fn settings(picture: &RgbImage, day: bool) -> Map<String, Value> {
    let (hue, strong, whole) = hues(picture);
    let grey = strong == 0.0;
    let tint = |s: f32| if grey { 0.0 } else { s };
    let (bg, fg) = if day {
        (rgb(whole, tint(0.28), 0.93), rgb(whole, tint(0.25), 0.1))
    } else {
        (rgb(whole, tint(0.3), 0.06), rgb(whole, tint(0.25), 0.93))
    };
    let strong = tint(strong.clamp(0.42, 0.72));
    let (mut l, step) = if day { (0.36, -0.01) } else { (0.66, 0.01) };
    while contrast(rgb(hue, strong, l), bg) < CONTRAST && (0.05..0.95).contains(&l) {
        l += step;
    }
    let edge = if day { 0.76 } else { 0.2 };
    let colours = json!({
        "active_border": text(rgb(hue, strong, l)),
        "inactive_border": text(rgb(whole, tint(0.18), edge)),
        "panel_colour": text(bg),
        "text_colour": text(fg),
    });
    colours.as_object().cloned().unwrap_or_default()
}

pub fn from_picture(path: &Path, day: bool) -> Result<Map<String, Value>> {
    let small = image::open(path)?.thumbnail(96, 96).into_rgb8();
    Ok(settings(&small, day))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &Value) -> Rgb {
        let hex = value.as_str().unwrap();
        let n = u32::from_str_radix(&hex[5..11], 16).unwrap();
        [n >> 16, n >> 8 & 255, n & 255].map(|v| v as f32 / 255.0)
    }

    #[test]
    fn everything_can_be_read_whatever_the_picture() {
        for hue in 0..36 {
            for s in [0.0, 0.2, 1.0] {
                let c = rgb(hue as f32 / 36.0, s, 0.5).map(|v| (v * 255.0) as u8);
                let picture = RgbImage::from_pixel(4, 4, image::Rgb(c));
                for day in [false, true] {
                    let all = settings(&picture, day);
                    let bg = parse(&all["panel_colour"]);
                    assert!(contrast(parse(&all["text_colour"]), bg) > 10.0);
                    let accent = contrast(parse(&all["active_border"]), bg);
                    assert!(accent > CONTRAST - 0.1, "{c:?} {day} {accent}");
                    assert_eq!(brightness(bg) > 0.5, day);
                }
            }
        }
    }

    #[test]
    fn the_accent_is_the_colour_that_stands_out() {
        // Mostly dull blue, with some orange.
        let picture = RgbImage::from_fn(10, 10, |x, _| {
            image::Rgb(if x < 3 { [250, 130, 20] } else { [60, 66, 80] })
        });
        let [r, g, b] = parse(&settings(&picture, false)["active_border"]);
        assert!(r > g && g > b, "{r} {g} {b}");
    }

    #[test]
    fn colours_survive_the_round_trip() {
        for c in [[0.2, 0.4, 0.9], [0.9, 0.1, 0.3], [0.5, 0.5, 0.5]] {
            let [h, s, l] = hsl(c[0], c[1], c[2]);
            for (a, b) in rgb(h, s, l).into_iter().zip(c) {
                assert!((a - b).abs() < 0.01);
            }
        }
    }
}
