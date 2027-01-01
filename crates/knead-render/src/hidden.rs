//! A desktop that no screen shows. It is only drawn when somebody asks for a
//! picture of it.

use std::{fs::File, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            dmabuf::{AsDmabuf, Dmabuf},
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{Bind, gles::GlesRenderer},
    },
    reexports::wayland_server::protocol::wl_shm,
    utils::{Physical, Size},
};

use crate::{
    copy::{Target, copy},
    gfx::Gfx,
    nested::Job,
    scene::{Effects, Item, SceneBuilder},
    shaders::Rows,
    timing,
    vulkan::Vulkan,
};

/// A picture in the memory of the GPU, for another thread to show. It is drawn
/// over once nobody else holds it.
pub type Shared = Arc<Dmabuf>;

/// One on show, one on its way, and one to draw in.
const FRAMES: usize = 4;

#[allow(private_interfaces)]
pub enum Hidden {
    Gles(Box<HiddenOf<GlesRenderer>>),
    Vulkan(Box<HiddenOf<Vulkan>>),
}

struct HiddenOf<R: Gfx> {
    scene: SceneBuilder<R>,
    renderer: R,
    node: Option<u64>,
    path: Option<PathBuf>,
    frames: Vec<Shared>,
    size: Size<i32, Physical>,
    scale: f64,
}

fn node_path(node: Option<u64>) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let node = node?;
    for entry in std::fs::read_dir("/dev/dri").ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        if path.file_name()?.to_str()?.starts_with("renderD")
            && entry.metadata().ok()?.rdev() == node
        {
            return Some(path);
        }
    }
    None
}

fn wants_vulkan() -> bool {
    std::env::var("KNEAD_RENDERER").is_ok_and(|v| v == "vulkan")
}

fn node_of(device: &EGLDevice) -> Option<u64> {
    let node = device.try_get_render_node().ok().flatten()?;
    Some(node.dev_id())
}

impl<R: Gfx> HiddenOf<R> {
    fn new_with(
        renderer: R,
        node: Option<u64>,
        path: Option<PathBuf>,
        size: (i32, i32),
        scale: f64,
    ) -> Result<Self> {
        let mut renderer = renderer;
        let scene = SceneBuilder::new(&mut renderer).context("a shader did not compile")?;
        Ok(Self {
            scene,
            renderer,
            node,
            path,
            frames: Vec::new(),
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

    pub(crate) fn work<T>(&mut self, job: impl Job<T>) -> T {
        job.run(&mut self.renderer, &mut self.scene)
    }

    pub(crate) fn blurs(&mut self) -> u64 {
        self.scene.blurs()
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

    fn make_frames(&mut self) -> Result<()> {
        let path = self
            .path
            .as_ref()
            .context("the graphics chip has no path")?;
        let card = File::options().read(true).write(true).open(path)?;
        let mut maker = GbmAllocator::new(GbmDevice::new(card)?, GbmBufferFlags::RENDERING);
        let formats = Bind::<Dmabuf>::supported_formats(&self.renderer).unwrap_or_default();
        let ours = formats.iter().filter(|f| f.code == Fourcc::Xrgb8888);
        let modifiers: Vec<_> = ours.map(|f| f.modifier).collect();
        let (w, h) = (self.size.w as u32, self.size.h as u32);
        for _ in 0..FRAMES {
            let made = maker.create_buffer_with_flags(
                w,
                h,
                Fourcc::Xrgb8888,
                &modifiers,
                GbmBufferFlags::RENDERING,
            )?;
            self.frames.push(Arc::new(made.export()?));
        }
        Ok(())
    }

    /// The whole desktop, for another thread to show, or nothing while every
    /// picture is still in use there. Nothing is copied.
    pub fn frame(&mut self, items: &[Item], scale: f64) -> Result<Option<Shared>> {
        if self.frames.is_empty() {
            self.make_frames()?;
        }
        let free = |f: &&Shared| Arc::strong_count(f) == 1;
        let Some(frame) = self.frames.iter().find(free).cloned() else {
            return Ok(None);
        };
        let rows = Rows { sign: 1, offset: 0 };
        let renderer = &mut self.renderer;
        let elements = self
            .scene
            .build(renderer, items, scale, self.size, rows, false);
        copy(
            renderer,
            elements,
            scale,
            (0, 0),
            (self.size.w, self.size.h),
            Target::Shared(&mut Dmabuf::clone(&frame)),
            self.scene.effects.clear,
        )?;
        Ok(Some(frame))
    }

    /// Nobody watches any more, so give the memory back.
    pub fn drop_frames(&mut self) {
        self.frames.clear();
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
        let at = timing::now();
        let elements = self
            .scene
            .build(renderer, &items, scale, self.size, rows, false);
        timing::done("dmabuf", at);
        let mut pixels = Vec::new();
        let at = timing::now();
        let copied = copy(
            renderer,
            elements,
            scale,
            (0, 0),
            (self.size.w, self.size.h),
            Target::Pixels(&mut pixels),
            self.scene.effects.clear,
        );
        timing::done("read", at);
        copied?;
        *picture = Some(pixels);
        Ok(false)
    }
}

impl HiddenOf<GlesRenderer> {
    fn open(node: Option<u64>, size: (i32, i32), scale: f64) -> Result<Self> {
        let devices = EGLDevice::enumerate().context("could not look for a graphics chip")?;
        let mut devices = devices.filter(|d| node_of(d).is_some());
        let device = match node {
            Some(_) => devices.find(|d| node_of(d) == node),
            None => devices.next(),
        };
        let device = device.context("no graphics chip to draw with")?;
        let node = node_of(&device);
        let path = device.render_device_path().ok();
        // SAFETY: the device is not tied to anything that could go away.
        let display = unsafe { EGLDisplay::new(device) }?;
        let context = EGLContext::new(&display)?;
        // SAFETY: the context is new, and only used on this thread.
        let renderer = unsafe { GlesRenderer::new(context) }?;
        HiddenOf::new_with(renderer, node, path, size, scale)
    }
}

impl HiddenOf<Vulkan> {
    fn open(node: Option<u64>, size: (i32, i32), scale: f64) -> Result<Self> {
        let renderer = Vulkan::new(node).context("could not start Vulkan")?;
        let node = renderer.node().or(node);
        let path = node_path(node);
        HiddenOf::new_with(renderer, node, path, size, scale)
    }
}

macro_rules! hidden {
    ($self:expr, $h:ident => $e:expr) => {
        match $self {
            Hidden::Gles($h) => $e,
            Hidden::Vulkan($h) => $e,
        }
    };
}

impl Hidden {
    pub fn open(node: Option<u64>, size: (i32, i32), scale: f64) -> Result<Self> {
        if wants_vulkan() {
            match HiddenOf::<Vulkan>::open(node, size, scale) {
                Ok(hidden) => return Ok(Self::Vulkan(Box::new(hidden))),
                Err(error) => {
                    tracing::warn!("vulkan hidden desktop failed, using OpenGL ES: {error:#}")
                }
            }
        }
        Ok(Self::Gles(Box::new(HiddenOf::<GlesRenderer>::open(
            node, size, scale,
        )?)))
    }

    pub fn size(&self) -> Size<i32, Physical> {
        hidden!(self, h => h.size())
    }
    pub fn scale(&self) -> f64 {
        hidden!(self, h => h.scale())
    }
    pub fn set_effects(&mut self, effects: Effects) {
        hidden!(self, h => h.set_effects(effects))
    }
    pub(crate) fn work<T>(&mut self, job: impl Job<T>) -> T {
        hidden!(self, h => h.work(job))
    }
    pub(crate) fn blurs(&mut self) -> u64 {
        hidden!(self, h => h.blurs())
    }
    pub fn take_gpu_times(&mut self) -> Option<(f64, f64)> {
        hidden!(self, h => h.take_gpu_times())
    }
    pub fn shm_formats(&self) -> Vec<wl_shm::Format> {
        hidden!(self, h => h.shm_formats())
    }
    pub fn dmabuf_formats(&self) -> (FormatSet, Option<u64>) {
        hidden!(self, h => h.dmabuf_formats())
    }
    pub fn import_dmabuf(&mut self, buffer: &Dmabuf) -> bool {
        hidden!(self, h => h.import_dmabuf(buffer))
    }
    pub fn frame(&mut self, items: &[Item], scale: f64) -> Result<Option<Shared>> {
        hidden!(self, h => h.frame(items, scale))
    }
    pub fn drop_frames(&mut self) {
        hidden!(self, h => h.drop_frames())
    }
    pub fn draw(
        &mut self,
        items: &[Item],
        scale: f64,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        hidden!(self, h => h.draw(items, scale, picture))
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::Rectangle;

    use super::*;
    use crate::scene::{Border, Mirror, Panel};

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

    #[test]
    #[ignore = "needs a graphics chip"]
    fn vulkan_matches_opengl_es() {
        let items = [Item::Panel(Panel {
            key: ("test", 0),
            rect: Rectangle::new((0.0, 0.0).into(), (40.0, 48.0).into()),
            radius: 10.0,
            colour: [0.1, 0.4, 0.2, 0.8],
            alpha: 0.8,
            border: Some(Border {
                width: 2.0,
                colour: [1.0, 1.0, 1.0, 1.0],
            }),
            join: None,
        })];
        let mut gles = HiddenOf::<GlesRenderer>::open(None, (64, 48), 1.0).unwrap();
        let mut vulkan = HiddenOf::<Vulkan>::open(None, (64, 48), 1.0).unwrap();
        let mut a = None;
        let mut b = None;
        gles.draw(&items, 1.0, Some(&mut a)).unwrap();
        vulkan.draw(&items, 1.0, Some(&mut b)).unwrap();
        let (a, b) = (a.unwrap(), b.unwrap());
        let worst = a
            .iter()
            .zip(&b)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        assert!(worst <= 2, "OpenGL ES and Vulkan differ by {worst}");
    }

    #[test]
    #[ignore = "needs a graphics chip"]
    fn another_thread_can_show_a_frame() {
        let whole = Rectangle::from_size((64.0, 48.0).into());
        let red = Item::Panel(Panel {
            key: ("test", 0),
            rect: whole,
            radius: 0.0,
            colour: [1.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            border: None,
            join: None,
        });
        let work = move || {
            let mut hidden = Hidden::open(None, (64, 48), 1.0).unwrap();
            let held: Vec<_> = (0..FRAMES)
                .map(|_| hidden.frame(std::slice::from_ref(&red), 1.0).unwrap())
                .collect();
            assert!(held.iter().all(Option::is_some));
            assert!(hidden.frame(&[], 1.0).unwrap().is_none(), "all in use");
            held[0].clone().unwrap()
        };
        let frame = std::thread::spawn(work).join().unwrap();
        let mut other = Hidden::open(None, (64, 48), 1.0).unwrap();
        let items = [Item::Mirror(Mirror {
            frame,
            turn: 1,
            area: whole,
        })];
        let mut picture = None;
        other.draw(&items, 1.0, Some(&mut picture)).unwrap();
        assert_eq!(picture.unwrap()[..3], [0, 0, 255], "blue first");
    }
}
