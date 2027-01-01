//! Copies of a screen or a window, for an app that shares it.

use anyhow::{Result, anyhow};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{
            damage::OutputDamageTracker,
            element::utils::{Relocate, RelocateRenderElement},
        },
    },
    utils::{Rectangle, Transform},
};

use crate::{gfx::Gfx, scene::Drawable, timing};

/// Where a copy goes.
pub enum Target<'a> {
    /// Memory shared with the app on the GPU, so nothing has to be read back.
    Shared(&'a mut Dmabuf),
    /// Rows from the top, blue first.
    Pixels(&'a mut Vec<u8>),
}

/// Draw the part of a picture that starts at `corner`.
pub(crate) fn copy<R: Gfx>(
    renderer: &mut R,
    elements: Vec<Drawable<R>>,
    scale: f64,
    corner: (i32, i32),
    size: (i32, i32),
    target: Target,
    clear: [f32; 4],
) -> Result<()> {
    let by = (-corner.0, -corner.1);
    let elements: Vec<_> = elements
        .into_iter()
        .map(|e| RelocateRenderElement::from_element(e, by, Relocate::Relative))
        .collect();
    let detailed = renderer.reports_draw_phases();
    let mut damage = OutputDamageTracker::new(size, scale, Transform::Normal);
    match target {
        Target::Shared(buffer) => {
            let mut target = renderer.bind(buffer)?;
            let at = (!detailed).then(timing::now).flatten();
            let drawn = damage
                .render_output(renderer, &mut target, 0, &elements, clear)
                .map_err(|e| anyhow!("drawing failed: {e}"))?;
            timing::done("encode", at);
            // The app must not see it half drawn.
            let at = timing::now();
            let _ = drawn.sync.wait();
            timing::done("render_wait", at);
        }
        Target::Pixels(pixels) => {
            let mut texture = renderer.canvas(Fourcc::Abgr8888, size.into())?;
            let mut target = renderer.onto(&mut texture)?;
            let at = (!detailed).then(timing::now).flatten();
            damage
                .render_output(renderer, &mut target, 0, &elements, clear)
                .map_err(|e| anyhow!("drawing failed: {e}"))?;
            timing::done("encode", at);
            let region = Rectangle::from_size(size.into());
            let at = timing::now();
            let read = renderer.pixels(&target, region);
            timing::done("read", at);
            *pixels = read?;
        }
    }
    Ok(())
}
