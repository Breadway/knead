//! The pictures of a window on another desktop.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ash::{khr, vk};
use smithay::{
    reexports::winit::{
        raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
        window::Window,
    },
    utils::{Physical, Rectangle, Size},
};

use super::{
    Vulkan,
    gpu::{Gpu, VkTexture},
};
use crate::timing;

struct Shown {
    texture: VkTexture,
    /// Signalled when it can be drawn on.
    free: vk::Semaphore,
    /// Signalled when it can be shown.
    ready: vk::Semaphore,
    /// The frame it was last used for, from 1.
    frame: u64,
}

pub struct Chain {
    gpu: Arc<Gpu>,
    surfaces: khr::surface::Instance,
    surface: vk::SurfaceKHR,
    swapchains: khr::swapchain::Device,
    swapchain: vk::SwapchainKHR,
    images: Vec<Shown>,
    spare: vk::Semaphore,
    size: Size<i32, Physical>,
    frame: u64,
    /// Handed to us, and not shown yet.
    next: Option<usize>,
    regions: Vec<vk::RectLayerKHR>,
}

fn semaphore(gpu: &Gpu) -> Result<vk::Semaphore> {
    // SAFETY: a plain new semaphore.
    Ok(unsafe { gpu.device.create_semaphore(&Default::default(), None) }?)
}

impl Chain {
    /// # Safety
    /// The window must outlive this.
    pub unsafe fn new(gpu: &Arc<Gpu>, window: &dyn Window) -> Result<Self> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(on)) = (
            window.display_handle()?.as_raw(),
            window.window_handle()?.as_raw(),
        ) else {
            bail!("the Vulkan renderer needs a Wayland desktop around it");
        };
        let info = vk::WaylandSurfaceCreateInfoKHR::default()
            .display(display.display.as_ptr().cast())
            .surface(on.surface.as_ptr().cast());
        let surfaces = khr::surface::Instance::new(&gpu.entry, &gpu.instance);
        // SAFETY: the caller keeps the window, and with it these handles.
        let surface = unsafe {
            khr::wayland_surface::Instance::new(&gpu.entry, &gpu.instance)
                .create_wayland_surface(&info, None)?
        };
        Ok(Self {
            swapchains: khr::swapchain::Device::new(&gpu.instance, &gpu.device),
            gpu: gpu.clone(),
            surfaces,
            surface,
            swapchain: vk::SwapchainKHR::null(),
            images: Vec::new(),
            spare: semaphore(gpu)?,
            size: Size::default(),
            frame: 0,
            next: None,
            regions: Vec::new(),
        })
    }

    fn clear(&mut self) {
        // SAFETY: nothing is in use once the GPU is idle.
        unsafe {
            let _ = self.gpu.device.device_wait_idle();
            self.gpu.sweep(self.gpu.done());
            for image in self.images.drain(..) {
                self.gpu.device.destroy_semaphore(image.free, None);
                self.gpu.device.destroy_semaphore(image.ready, None);
            }
        }
        self.gpu.sweep(self.gpu.done());
        self.next = None;
    }

    fn resize(&mut self, size: Size<i32, Physical>) -> Result<()> {
        self.clear();
        let (gpu, physical) = (&self.gpu, self.gpu.physical);
        // SAFETY: the surface is ours, and the old pictures are not in use.
        unsafe {
            let can = &self.surfaces;
            if !can.get_physical_device_surface_support(physical, gpu.family, self.surface)? {
                bail!("this graphics card cannot draw on that desktop");
            }
            // Ten bits first, which is what OpenGL ES gets.
            let has = can.get_physical_device_surface_formats(physical, self.surface)?;
            let format = [
                vk::Format::A2R10G10B10_UNORM_PACK32,
                vk::Format::A2B10G10R10_UNORM_PACK32,
                vk::Format::B8G8R8A8_UNORM,
            ]
            .into_iter()
            .find_map(|f| {
                has.iter()
                    .find(|h| h.format == f && h.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
            })
            .context("no pixel format suits that desktop")?;
            // Frames are already asked for one at a time, so never wait here.
            let modes = can.get_physical_device_surface_present_modes(physical, self.surface)?;
            let mode = [vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::IMMEDIATE]
                .into_iter()
                .find(|m| modes.contains(m))
                .unwrap_or(vk::PresentModeKHR::FIFO);
            let limits = can.get_physical_device_surface_capabilities(physical, self.surface)?;
            let extent = vk::Extent2D {
                width: size.w as u32,
                height: size.h as u32,
            };
            let old = self.swapchain;
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(limits.min_image_count)
                .image_format(format.format)
                .image_color_space(format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                )
                .pre_transform(limits.current_transform)
                .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                .present_mode(mode)
                .old_swapchain(old);
            let made = self.swapchains.create_swapchain(&info, None);
            self.swapchains.destroy_swapchain(old, None);
            self.swapchain = vk::SwapchainKHR::null();
            self.swapchain = made?;
            for image in self.swapchains.get_swapchain_images(self.swapchain)? {
                self.images.push(Shown {
                    texture: VkTexture::shown(gpu, image, format.format, extent)?,
                    free: semaphore(gpu)?,
                    ready: semaphore(gpu)?,
                    frame: 0,
                });
            }
            tracing::debug!(
                images = self.images.len(),
                ?format,
                ?mode,
                "window pictures"
            );
        }
        self.size = size;
        Ok(())
    }

    /// The picture to draw next, and how many frames old it is, or 0 if it
    /// must be drawn whole. The same one until it is shown.
    pub fn next(&mut self, size: Size<i32, Physical>) -> Result<(VkTexture, usize)> {
        let at = timing::now();
        let next = self.next_inner(size);
        timing::done("acquire", at);
        next
    }

    fn next_inner(&mut self, size: Size<i32, Physical>) -> Result<(VkTexture, usize)> {
        if self.size != size {
            self.resize(size)?;
        }
        for again in [true, false] {
            if self.next.is_some() {
                break;
            }
            let fence = vk::Fence::null();
            // SAFETY: the spare semaphore is not in use.
            let got = unsafe {
                self.swapchains
                    .acquire_next_image(self.swapchain, u64::MAX, self.spare, fence)
            };
            match got {
                Ok((index, _)) => {
                    // Its last wait is over, or it would not be free.
                    let image = &mut self.images[index as usize];
                    std::mem::swap(&mut self.spare, &mut image.free);
                    self.next = Some(index as usize);
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) if again => self.resize(size)?,
                Err(error) => return Err(error).context("no picture to draw on"),
            }
        }
        let image = &self.images[self.next.context("no picture to draw on")?];
        let age = match image.frame {
            0 => 0,
            frame => (self.frame + 1 - frame) as usize,
        };
        Ok((image.texture.clone(), age))
    }

    /// Have the next submission wait for the picture, and say when it is done.
    pub fn guard(&self, renderer: &mut Vulkan) {
        if let Some(index) = self.next {
            let image = &self.images[index];
            renderer.guard = Some((image.free, image.ready));
        }
    }

    pub fn show(&mut self, damage: &[Rectangle<i32, Physical>]) -> Result<()> {
        let at = timing::now();
        let shown = self.show_inner(damage);
        timing::done("present", at);
        shown
    }

    fn show_inner(&mut self, damage: &[Rectangle<i32, Physical>]) -> Result<()> {
        let index = self.next.take().context("nothing to show")?;
        self.frame += 1;
        self.images[index].frame = self.frame;
        self.regions.clear();
        self.regions.extend(damage.iter().map(|r| vk::RectLayerKHR {
            offset: vk::Offset2D {
                x: r.loc.x,
                y: r.loc.y,
            },
            extent: vk::Extent2D {
                width: r.size.w as u32,
                height: r.size.h as u32,
            },
            layer: 0,
        }));
        let changed = [vk::PresentRegionKHR::default().rectangles(&self.regions)];
        let mut changed = vk::PresentRegionsKHR::default().regions(&changed);
        let (ready, chains) = ([self.images[index].ready], [self.swapchain]);
        let numbers = [index as u32];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&ready)
            .swapchains(&chains)
            .image_indices(&numbers)
            .push_next(&mut changed);
        // SAFETY: the picture was drawn, which signals the semaphore.
        match unsafe { self.swapchains.queue_present(self.gpu.queue, &info) } {
            Ok(_) => Ok(()),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.size = Size::default();
                Ok(())
            }
            Err(error) => Err(error).context("could not show the frame"),
        }
    }

    /// Start over with new pictures.
    pub fn forget(&mut self) {
        self.size = Size::default();
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.clear();
        // SAFETY: the GPU is idle.
        unsafe {
            self.gpu.device.destroy_semaphore(self.spare, None);
            self.swapchains.destroy_swapchain(self.swapchain, None);
            self.surfaces.destroy_surface(self.surface, None);
        }
    }
}
