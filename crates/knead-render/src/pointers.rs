//! Pictures of the mouse pointer, from the user's cursor theme.

use std::collections::HashMap;

use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    input::pointer::CursorIcon,
    utils::{Physical, Point, Transform},
};
use tracing::warn;
use xcursor::{CursorTheme, parser::parse_xcursor};

#[derive(Clone)]
pub(crate) struct Shape {
    pub pixels: std::sync::Arc<[u8]>,
    pub picture: MemoryRenderBuffer,
    pub tip: Point<i32, Physical>,
}

pub(crate) struct Pointers {
    /// What these were made for.
    pub asked: (String, u32),
    theme: CursorTheme,
    size: u32,
    /// By name, and size in pixels.
    shapes: HashMap<(&'static str, u32), Shape>,
}

impl Pointers {
    pub fn new(asked: (String, u32)) -> Self {
        let name = Some(asked.0.clone()).filter(|n| !n.is_empty());
        let name = name.or_else(|| std::env::var("XCURSOR_THEME").ok());
        let usual = || std::env::var("XCURSOR_SIZE").ok()?.parse().ok();
        let size = Some(asked.1).filter(|s| *s > 0).or_else(usual);
        Self {
            asked,
            theme: CursorTheme::load(name.as_deref().unwrap_or("default")),
            size: size.unwrap_or(24).clamp(8, 256),
            shapes: HashMap::new(),
        }
    }

    /// Moving pointers show their first picture only.
    pub fn get(&mut self, icon: CursorIcon, scale: f64) -> Shape {
        let size = (f64::from(self.size) * scale).round() as u32;
        let key = (icon.name(), size);
        if let Some(shape) = self.shapes.get(&key) {
            return shape.clone();
        }
        let names = std::iter::once(icon.name())
            .chain(icon.alt_names().iter().copied())
            .chain(["default", "left_ptr"]);
        let shape = names
            .filter_map(|name| self.load(name, size))
            .next()
            .unwrap_or_else(|| {
                warn!("the cursor theme has no {}", icon.name());
                arrow(size)
            });
        self.shapes.insert(key, shape.clone());
        shape
    }

    fn load(&self, name: &str, size: u32) -> Option<Shape> {
        let file = std::fs::read(self.theme.load_icon(name)?).ok()?;
        let all = parse_xcursor(&file)?;
        let best = all.iter().min_by_key(|i| i.size.abs_diff(size))?;
        Some(Shape {
            pixels: best.pixels_rgba.as_slice().into(),
            picture: MemoryRenderBuffer::from_slice(
                &best.pixels_rgba,
                Fourcc::Abgr8888,
                (best.width as i32, best.height as i32),
                1,
                Transform::Normal,
                None,
            ),
            tip: (best.xhot as i32, best.yhot as i32).into(),
        })
    }
}

/// A plain arrow, for a computer without any cursor theme.
fn arrow(size: u32) -> Shape {
    let n = size.max(8) as i32;
    let mut pixels = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let inside = x * 10 <= y * 7 && (x + y * 7 / 10) <= n * 9 / 10;
            let edge = x == 0 || (x + 1) * 10 > y * 7 || (x + 1 + y * 7 / 10) > n * 9 / 10;
            pixels.extend(match (inside, edge) {
                (true, true) => [0, 0, 0, 255],
                (true, false) => [255; 4],
                _ => [0; 4],
            });
        }
    }
    Shape {
        pixels: pixels.as_slice().into(),
        picture: MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            (n, n),
            1,
            Transform::Normal,
            None,
        ),
        tip: (0, 0).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_size_wins_and_grows_with_the_screen() {
        let mut pointers = Pointers::new(("no such theme".into(), 96));
        assert_eq!(pointers.size, 96);
        pointers.get(CursorIcon::Default, 1.5);
        assert!(pointers.shapes.contains_key(&("default", 144)));
    }
}
