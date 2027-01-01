//! Short pieces of text, drawn once and kept for as long as they are shown.

use std::{collections::HashMap, process::Command, thread::JoinHandle};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use smithay::backend::{allocator::Fourcc, renderer::RendererSuper};
use tracing::warn;

use crate::gfx::Gfx;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    text: String,
    size: u32,
    width: u32,
    /// In hundredths of a pixel.
    spacing: i32,
    colour: [u8; 4],
}

struct Entry<T> {
    texture: T,
    seen: bool,
}

pub(crate) struct TextCache<R: Gfx> {
    family: String,
    loading: Option<JoinHandle<Option<FontVec>>>,
    font: Option<FontVec>,
    entries: HashMap<Key, Entry<<R as RendererSuper>::TextureId>>,
}

/// The family's font, or whatever stands in for it.
fn load(family: &str) -> Option<FontVec> {
    let found = Command::new("fc-match")
        .args(["--format=%{file}", family])
        .output()
        .ok()?;
    let path = String::from_utf8(found.stdout).ok()?;
    FontVec::try_from_vec(std::fs::read(path).ok()?).ok()
}

impl<R: Gfx> TextCache<R> {
    pub fn new(family: &str) -> Self {
        let family = family.to_owned();
        let wanted = family.clone();
        Self {
            // Finding a font takes a while, so do it out of the way.
            loading: Some(std::thread::spawn(move || load(&wanted))),
            family,
            font: None,
            entries: HashMap::new(),
        }
    }

    /// Forget text that was not asked for since the last call.
    pub fn sweep(&mut self) {
        self.entries
            .retain(|_, entry| std::mem::take(&mut entry.seen));
    }

    /// `size`, `width` and `spacing` are in pixels, and `colour` is premultiplied.
    #[allow(clippy::too_many_arguments)]
    pub fn get(
        &mut self,
        renderer: &mut R,
        family: &str,
        text: &str,
        size: f32,
        width: f32,
        spacing: f32,
        colour: [f32; 4],
    ) -> Option<R::TextureId> {
        if self.family != family {
            *self = Self::new(family);
        }
        if let Some(loading) = self.loading.take() {
            self.font = loading.join().ok().flatten();
            if self.font.is_none() {
                warn!("no font was found for {family}, so there will be no text");
            }
        }
        let key = Key {
            text: text.to_owned(),
            size: size.round() as u32,
            width: width.max(0.0) as u32,
            spacing: (spacing * 100.0).round() as i32,
            colour: colour.map(|c| (c * 255.0).round() as u8),
        };
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.seen = true;
            return Some(entry.texture.clone());
        }
        let (pixels, w, h) = draw(self.font.as_ref()?, &key)?;
        let texture = renderer
            .import_memory(&pixels, Fourcc::Abgr8888, (w, h).into(), false)
            .ok()?;
        let entry = Entry {
            texture: texture.clone(),
            seen: true,
        };
        self.entries.insert(key, entry);
        Some(texture)
    }
}

fn draw(font: &FontVec, key: &Key) -> Option<(Vec<u8>, i32, i32)> {
    let scaled = font.as_scaled(PxScale::from(key.size as f32));
    let limit = key.width as f32;
    let spacing = key.spacing as f32 / 100.0;
    let advance = |text: &[char]| {
        let mut x = 0.0;
        for (i, c) in text.iter().enumerate() {
            let id = scaled.glyph_id(*c);
            if i > 0 {
                x += spacing + scaled.kern(scaled.glyph_id(text[i - 1]), id);
            }
            x += scaled.h_advance(id);
        }
        x
    };
    // Characters the font lacks are left out, rather than drawn as boxes.
    let mut text: Vec<char> = key
        .text
        .chars()
        .filter(|c| *c == ' ' || font.glyph_id(*c).0 != 0)
        .take(200)
        .collect();
    if advance(&text) > limit {
        while !text.is_empty()
            && advance(&text) + scaled.h_advance(scaled.glyph_id('.')) * 3.0 > limit
        {
            text.pop();
        }
        text.extend("...".chars());
    }
    let w = (advance(&text).ceil() as i32 + 2).min(4096);
    let h = scaled.height().ceil() as i32 + 2;
    if text.is_empty() || w < 3 {
        return None;
    }
    let mut pixels = vec![0; (w * h * 4) as usize];
    let mut x = 1.0;
    for (i, c) in text.iter().enumerate() {
        let id = scaled.glyph_id(*c);
        if i > 0 {
            x += spacing + scaled.kern(scaled.glyph_id(text[i - 1]), id);
        }
        let glyph = id.with_scale_and_position(scaled.scale(), point(x, scaled.ascent() + 1.0));
        x += scaled.h_advance(id);
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outline.px_bounds();
        outline.draw(|gx, gy, cover| {
            let (px, py) = (
                gx as i32 + bounds.min.x as i32,
                gy as i32 + bounds.min.y as i32,
            );
            if px < 0 || py < 0 || px >= w || py >= h {
                return;
            }
            let at = ((py * w + px) * 4) as usize;
            for (pixel, ink) in pixels[at..at + 4].iter_mut().zip(key.colour) {
                let value = (f32::from(ink) * cover.min(1.0)).round() as u8;
                // Neighbouring letters can overlap.
                *pixel = (*pixel).max(value);
            }
        });
    }
    Some((pixels, w, h))
}
