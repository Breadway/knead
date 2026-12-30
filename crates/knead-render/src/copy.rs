//! Copies of a screen or a window, for an app that shares it.

use anyhow::{Result, anyhow};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{
            Bind, ExportMem, Offscreen,
            damage::OutputDamageTracker,
            element::utils::{Relocate, RelocateRenderElement},
            gles::{GlesRenderer, GlesTexture},
        },
    },
    utils::{Rectangle, Transform},
};

use crate::scene::Drawable;

/// Where a copy goes.
pub enum Target<'a> {
    /// Memory shared with the app on the GPU, so nothing has to be read back.
    Shared(&'a mut Dmabuf),
    /// Rows from the top, blue first.
    Pixels(&'a mut Vec<u8>),
}

/// Draw the part of a picture that starts at `corner`.
pub(crate) fn copy(
    renderer: &mut GlesRenderer,
    elements: Vec<Drawable<GlesRenderer>>,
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
    let mut damage = OutputDamageTracker::new(size, scale, Transform::Normal);
    match target {
        Target::Shared(buffer) => {
            let mut target = renderer.bind(buffer)?;
            let drawn = damage
                .render_output(renderer, &mut target, 0, &elements, clear)
                .map_err(|e| anyhow!("drawing failed: {e}"))?;
            // The app must not see it half drawn.
            let _ = drawn.sync.wait();
        }
        Target::Pixels(pixels) => {
            let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size.into())?;
            let mut target = renderer.bind(&mut texture)?;
            damage
                .render_output(renderer, &mut target, 0, &elements, clear)
                .map_err(|e| anyhow!("drawing failed: {e}"))?;
            let region = Rectangle::from_size(size.into());
            let made = renderer.copy_framebuffer(&target, region, Fourcc::Argb8888)?;
            *pixels = renderer.map_texture(&made)?.to_vec();
        }
    }
    Ok(())
}
