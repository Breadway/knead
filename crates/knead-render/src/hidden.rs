//! A desktop that no screen shows. It is only drawn when somebody asks for a
//! picture of it.

use anyhow::{Context, Result};
use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf, format::FormatSet},
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{
            ImportDma, ImportMem, ImportMemWl,
            gles::{GlesRenderer, GlesTexture},
        },
    },
    reexports::wayland_server::protocol::wl_shm,
    utils::{Physical, Size},
};

use crate::{
    copy::{Target, copy},
    scene::{Effects, Item, SceneBuilder},
    shaders::Rows,
};

pub struct Hidden {
    scene: SceneBuilder,
    renderer: GlesRenderer,
    node: Option<u64>,
    size: Size<i32, Physical>,
    scale: f64,
}

fn node_of(device: &EGLDevice) -> Option<u64> {
    let node = device.try_get_render_node().ok().flatten()?;
    Some(node.dev_id())
}

impl Hidden {
    /// `node` is the graphics chip to use, or else the first one is. This must
    /// be called on the thread that will draw.
    pub fn open(node: Option<u64>, size: (i32, i32), scale: f64) -> Result<Self> {
        let devices = EGLDevice::enumerate().context("could not look for a graphics chip")?;
        let mut devices = devices.filter(|d| node_of(d).is_some());
        let device = match node {
            Some(_) => devices.find(|d| node_of(d) == node),
            None => devices.next(),
        };
        let device = device.context("no graphics chip to draw with")?;
        let node = node_of(&device);
        // SAFETY: the device is not tied to anything that could go away.
        let display = unsafe { EGLDisplay::new(device) }?;
        let context = EGLContext::new(&display)?;
        // SAFETY: the context is new, and only used on this thread.
        let mut renderer = unsafe { GlesRenderer::new(context) }?;
        let scene = SceneBuilder::new(&mut renderer).context("a shader did not compile")?;
        Ok(Self {
            scene,
            renderer,
            node,
            size: size.into(),
            scale,
        })
    }

    pub fn size(&self) -> Size<i32, Physical> {
        self.size
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn set_effects(&mut self, effects: Effects) {
        self.scene.effects = effects;
    }

    pub(crate) fn import(&mut self, pixels: &[u8], size: (i32, i32)) -> Result<GlesTexture> {
        let size = size.into();
        Ok(self
            .renderer
            .import_memory(pixels, Fourcc::Abgr8888, size, false)?)
    }

    /// There is only one picture here, whatever it is called.
    pub(crate) fn scenes(&mut self) -> impl Iterator<Item = (&str, &mut SceneBuilder)> {
        std::iter::once(("", &mut self.scene))
    }

    pub(crate) fn workshop(&mut self) -> (&mut GlesRenderer, &mut SceneBuilder) {
        (&mut self.renderer, &mut self.scene)
    }

    /// Nothing is drawn often enough here to be worth timing.
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        None
    }

    pub fn shm_formats(&self) -> Vec<wl_shm::Format> {
        self.renderer.shm_formats().collect()
    }

    pub fn dmabuf_formats(&self) -> (FormatSet, Option<u64>) {
        (self.renderer.dmabuf_formats(), self.node)
    }

    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(buffer, None).is_ok()
    }

    /// Fill `picture` if there is one, without the pointer, with rows from the
    /// top, blue first.
    /// Always returns false, since no display shows it.
    pub fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        let Some(picture) = picture else {
            return Ok(false);
        };
        let rows = Rows { sign: 1, offset: 0 };
        let pointer = |i: &&Item| matches!(i, Item::Pointer(_));
        let items: Vec<Item> = items.iter().filter(|i| !pointer(i)).cloned().collect();
        let renderer = &mut self.renderer;
        let elements = self
            .scene
            .build(renderer, &items, scale, self.size, rows, false);
        let mut pixels = Vec::new();
        copy(
            renderer,
            elements,
            scale,
            (0, 0),
            (self.size.w, self.size.h),
            Target::Pixels(&mut pixels),
            self.scene.effects.clear,
        )?;
        *picture = Some(pixels);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::Rectangle;

    use super::*;
    use crate::scene::Panel;

    #[test]
    #[ignore = "needs a graphics chip"]
    fn draws_only_when_asked_and_on_any_thread() {
        let work = || {
            let mut hidden = Hidden::open(None, (64, 48), 1.0).unwrap();
            let items = [Item::Panel(Panel {
                key: ("test", 0),
                rect: Rectangle::new((0.0, 0.0).into(), (32.0, 48.0).into()),
                radius: 0.0,
                colour: [1.0, 0.0, 0.0, 1.0],
                alpha: 1.0,
                border: None,
                join: None,
            })];
            assert!(!hidden.draw(&items, 1.0, None).unwrap());
            let mut picture = None;
            hidden.draw(&items, 1.0, Some(&mut picture)).unwrap();
            let picture = picture.unwrap();
            assert_eq!(picture.len(), 64 * 48 * 4);
            let at = |x: usize, y: usize| &picture[(y * 64 + x) * 4..][..3];
            assert_eq!(at(8, 8), [0, 0, 255], "blue first");
            assert_ne!(at(48, 8), [0, 0, 255]);
        };
        let threads: Vec<_> = (0..2).map(|_| std::thread::spawn(work)).collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }
}
