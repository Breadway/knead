//! Copy a client image on the GPU, without mapping it into the compositor.
//! A private copy lets us return the buffer after the transfer, even when
//! the picture stays on screen or is needed for a closing animation.

use super::{Gpu, Image};
use anyhow::Result;
use ash::vk;
use smithay::{
    backend::{
        allocator::{Buffer as _, Fourcc, Modifier},
        renderer::utils::Buffer,
    },
    wayland::dmabuf::get_dmabuf,
};
use std::os::fd::AsRawFd;
use wgpu::{hal::api::Vulkan, *};

const DMA: Features = Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;

pub(super) fn open(adapter: &Adapter, mut desc: DeviceDescriptor<'_>) -> Result<(Device, Queue)> {
    let foreign = ash::ext::queue_family_foreign::NAME;
    // SAFETY: only add a supported extension. The device and queue are
    // returned to the same adapter, using the same features and limits.
    unsafe {
        if adapter.features().contains(desc.required_features | DMA)
            && desc.required_limits.check_limits(&adapter.limits())
            && let Some(raw) = adapter.as_hal::<Vulkan>()
            && raw
                .physical_device_capabilities()
                .supports_extension(foreign)
        {
            desc.required_features |= DMA;
            let opened = raw.open_with_callback(
                desc.required_features,
                &desc.required_limits,
                &desc.memory_hints,
                Some(Box::new(move |args| {
                    if !args.extensions.contains(&foreign) {
                        args.extensions.push(foreign);
                    }
                })),
            )?;
            drop(raw);
            return Ok(adapter.create_device_from_hal::<Vulkan>(opened, &desc)?);
        }
    }
    Ok(pollster::block_on(adapter.request_device(&desc))?)
}

#[derive(Default)]
pub(super) struct Imports {
    held: Vec<Buffer>,
    barriers: Option<(CommandEncoder, CommandEncoder)>,
}

impl Imports {
    pub(super) fn submit(self, queue: &Queue, encoder: CommandEncoder) {
        if let Some((acquire, release)) = self.barriers {
            queue.submit([acquire.finish(), encoder.finish(), release.finish()]);
            // The command buffer already keeps the wgpu textures alive.
            // The callback must not hold device resources of its own.
            queue.on_submitted_work_done(move || drop(self.held));
        } else {
            queue.submit([encoder.finish()]);
        }
    }

    pub(super) fn copy(
        &mut self,
        gpu: &Gpu,
        encoder: &mut CommandEncoder,
        buffer: &Buffer,
    ) -> Option<Image> {
        let dma = get_dmabuf(buffer).ok()?;
        if !gpu.device.features().contains(DMA)
            || dma.num_planes() != 1
            || dma.format().modifier != Modifier::Linear
        {
            return None;
        }
        let format = match dma.format().code {
            Fourcc::Argb8888 | Fourcc::Xrgb8888 => TextureFormat::Bgra8Unorm,
            Fourcc::Abgr8888 | Fourcc::Xbgr8888 => TextureFormat::Rgba8Unorm,
            _ => return None,
        };
        let w = u32::try_from(dma.size().w).ok()?;
        let h = u32::try_from(dma.size().h).ok()?;
        let stride = dma.strides().next()?;
        let offset = dma.offsets().next()?;
        if w == 0
            || h == 0
            || w.max(h) > gpu.device.limits().max_texture_dimension_2d
            || stride < w * 4
            || !stride.is_multiple_of(4)
            || !offset.is_multiple_of(4)
        {
            return None;
        }
        let fd = dma.handles().next()?.try_clone_to_owned().ok()?;
        // Only take the fast path if implicit sync says the writer is done.
        // Otherwise leave the wait and import to EGL.
        let mut ready = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: ready is one live pollfd, and fd is owned here.
        if unsafe { libc::poll(&mut ready, 1, 0) } != 1 || ready.revents != libc::POLLIN {
            return None;
        }
        let size = Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let desc = hal::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUses::COPY_SRC | TextureUses::RESOURCE,
            memory_flags: hal::MemoryFlags::empty(),
            view_formats: vec![],
        };
        // SAFETY: this is the single linear plane already imported by EGL.
        // The duplicated fd is consumed by the HAL. Check that the allocation
        // covers the rows, including any offset and padding.
        let (raw, image, family, device) = unsafe {
            let end = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END);
            if end < 0
                || libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET) < 0
                || (end as u64)
                    < u64::from(offset) + u64::from(h - 1) * u64::from(stride) + u64::from(w) * 4
            {
                return None;
            }
            let dev = gpu.device.as_hal::<Vulkan>()?;
            let raw = dev
                .texture_from_dmabuf_fd(fd, &desc, 0, stride.into(), offset.into())
                .ok()?;
            let image = raw.raw_handle();
            (
                raw,
                image,
                dev.queue_family_index(),
                dev.raw_device().clone(),
            )
        };
        // SAFETY: the DMA image belongs to this device, with matching
        // dimensions and usage. The combined read uses denote GENERAL in
        // wgpu's Vulkan backend. We record both ownership transfers below.
        let source = unsafe {
            gpu.device.create_texture_from_hal::<Vulkan>(
                raw,
                &TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::COPY_SRC | TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                desc.usage,
            )
        };
        let target = gpu.image(w, h, format);
        let barrier = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            );
        let acquire = barrier
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(family)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
        let release = barrier
            .src_queue_family_index(family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_access_mask(vk::AccessFlags::TRANSFER_READ);
        // Raw ownership barriers need their own encoders. In between, wgpu
        // tracks the copy and transitions the source back to GENERAL.
        let (before, after) = self.barriers.get_or_insert_with(|| {
            let new = || gpu.device.create_command_encoder(&Default::default());
            (new(), new())
        });
        let transfer = vk::PipelineStageFlags::TRANSFER;
        // SAFETY: both encoders belong to the same device and are submitted
        // around the copy. Hold the source and its lease through completion.
        for (commands, src, dst, barrier) in [
            (
                before,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                transfer,
                acquire,
            ),
            (
                after,
                transfer,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                release,
            ),
        ] {
            unsafe {
                commands.as_hal_mut::<Vulkan, _, _>(|raw| {
                    device.cmd_pipeline_barrier(
                        raw.unwrap().raw_handle(),
                        src,
                        dst,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier],
                    );
                });
            }
        }
        encoder.copy_texture_to_texture(
            source.as_image_copy(),
            target.texture.as_image_copy(),
            size,
        );
        encoder.transition_resources(
            std::iter::empty(),
            std::iter::once(TextureTransition {
                texture: &source,
                selector: None,
                state: desc.usage,
            }),
        );
        self.held.push(buffer.clone());
        Some(target)
    }
}
