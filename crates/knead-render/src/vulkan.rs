//! Draws with Vulkan. Draws are kept until the picture has to be read or is
//! done, so that every barrier goes in front of one pass, and a frame is one
//! submission.

mod gpu;
mod nested;
mod window;

pub(crate) use nested::VkNested;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    marker::PhantomData,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    rc::Rc,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
    time::Instant,
};

use crate::timing;

use ash::vk;
use smithay::{
    backend::{
        SwapBuffersError,
        allocator::{
            Fourcc,
            dmabuf::{Dmabuf, WeakDmabuf},
            format::FormatSet,
        },
        renderer::{
            Bind, Color32F, ContextId, DebugFlags, Frame, ImportDma, ImportDmaWl, ImportMem,
            ImportMemWl, Renderer, RendererSuper, Texture, TextureFilter,
            sync::{Fence, Interrupted, SyncPoint},
        },
    },
    reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    utils::{Buffer, Physical, Point, Rectangle, Size, Transform},
    wayland::{
        compositor::SurfaceData,
        shm::{shm_format_to_fourcc, with_buffer_contents},
    },
};

use crate::{
    blur::{Blur, MAX_PASSES, shrink},
    gfx::{Fx, Gfx, Look, Place},
    shaders::{Rows, Shape},
};
use gpu::{Error, Gpu, Image, LAYER, Memory, Result, VkTexture, bytes_per_pixel};

type Area = Rectangle<i32, Physical>;

/// What the shader does. The numbers are the ones in `quad.frag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
enum Op {
    Plain,
    Rounded,
    Solid,
    Fill,
    Border,
    Shadow,
    Joined,
    Down,
    Up,
    Final,
    Merged,
}

/// How a colour goes onto what is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Mix {
    Replace,
    Over,
    Times,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    op: Op,
    hdr: bool,
    mix: Mix,
    format: vk::Format,
}

/// As laid out in the shaders.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
struct Push {
    quad: [f32; 4],
    turn: [f32; 4],
    shift: [f32; 4],
    place: [f32; 4],
    rect: [f32; 4],
    colour: [f32; 4],
    look: [f32; 4],
    more: [f32; 4],
}

impl Push {
    fn bytes(&self) -> &[u8] {
        // SAFETY: only floats, so every byte is set.
        unsafe { std::slice::from_raw_parts((&raw const *self).cast(), size_of::<Self>()) }
    }

    fn shape(&mut self, shape: &Shape) {
        self.rect = floats(shape.rect);
        self.look[0] = shape.radius;
        self.more[3] = if shape.rows.sign < 0 { 1.0 } else { 0.0 };
    }
}

fn floats(r: Area) -> [f32; 4] {
    [r.loc.x, r.loc.y, r.size.w, r.size.h].map(|n| n as f32)
}

struct Draw {
    op: Op,
    hdr: bool,
    mix: Mix,
    push: Push,
    texture: Option<VkTexture>,
    /// The blur to draw under it.
    behind: Option<VkTexture>,
    /// Which of the kept rectangles to draw.
    parts: std::ops::Range<usize>,
}

/// What one submission needs until it is done.
struct Slot {
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    times: vk::QueryPool,
    timed: bool,
    /// Timing of the draw that submitted this slot, if timing is on.
    timing: Option<timing::DrawTiming>,
    number: u64,
    used: Vec<VkTexture>,
    staging: Vec<(Memory, usize)>,
    /// For the apps whose buffers it reads.
    signal: vk::Semaphore,
    waits: Vec<vk::Semaphore>,
}

/// More than this is not kept for the next upload.
const KEEP: usize = 1 << 20;

#[derive(Default)]
struct Times {
    total: f64,
    worst: f64,
    frames: u32,
}

pub(crate) struct Vulkan {
    now: Option<Slot>,
    slots: VecDeque<Slot>,
    draws: Vec<Draw>,
    parts: Vec<Area>,
    barriers: Vec<vk::ImageMemoryBarrier2<'static>>,
    pipelines: HashMap<Key, vk::Pipeline>,
    layout: vk::PipelineLayout,
    set: vk::DescriptorSetLayout,
    sampler: vk::Sampler,
    vertex: vk::ShaderModule,
    picture: vk::ShaderModule,
    /// Without a texture.
    shape: vk::ShaderModule,
    merged: vk::ShaderModule,
    imported: HashMap<WeakDmabuf, VkTexture>,
    targets: HashMap<WeakDmabuf, VkTexture>,
    formats: FormatSet,
    /// Wait for the first, and signal the second, with the next submission.
    guard: Option<(vk::Semaphore, vk::Semaphore)>,
    times: Times,
    context: ContextId<VkTexture>,
    gpu: Arc<Gpu>,
}

impl std::fmt::Debug for Vulkan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vulkan").finish_non_exhaustive()
    }
}

const CANVAS: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw()
        | vk::ImageUsageFlags::SAMPLED.as_raw()
        | vk::ImageUsageFlags::TRANSFER_SRC.as_raw()
        | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
);
const PICTURE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::SAMPLED.as_raw() | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
);

/// The kernel's `dma_buf_sync_file`, which turns the fences of a buffer into
/// a file and back.
#[repr(C)]
struct SyncFile {
    flags: u32,
    fd: i32,
}
const EXPORT_SYNC_FILE: libc::c_ulong = 0xC008_6202;
const IMPORT_SYNC_FILE: libc::c_ulong = 0x4008_6203;
const READ: u32 = 1;
const WRITE: u32 = 2;

impl Vulkan {
    pub fn new(node: Option<u64>) -> anyhow::Result<Self> {
        let gpu = Gpu::open(node)?;
        let code = |bytes: &[u8]| -> anyhow::Result<vk::ShaderModule> {
            let words = ash::util::read_spv(&mut std::io::Cursor::new(bytes))?;
            let info = vk::ShaderModuleCreateInfo::default().code(&words);
            // SAFETY: made by glslc from the files next to it.
            Ok(unsafe { gpu.device.create_shader_module(&info, None) }?)
        };
        let vertex = code(include_bytes!("vulkan/vertex.spv"))?;
        let picture = code(include_bytes!("vulkan/picture.spv"))?;
        let shape = code(include_bytes!("vulkan/shape.spv"))?;
        let merged = code(include_bytes!("vulkan/merged.spv"))?;
        let edge = vk::SamplerAddressMode::CLAMP_TO_EDGE;
        let info = vk::SamplerCreateInfo::default()
            .min_filter(vk::Filter::LINEAR)
            .mag_filter(vk::Filter::LINEAR)
            .address_mode_u(edge)
            .address_mode_v(edge)
            .address_mode_w(edge);
        // SAFETY: plain new objects, freed when this is dropped.
        let (sampler, set, layout) = unsafe {
            let sampler = gpu.device.create_sampler(&info, None)?;
            let samplers = [sampler];
            let bindings = [0, 1].map(|binding| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(binding)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                    .immutable_samplers(&samplers)
            });
            let info = vk::DescriptorSetLayoutCreateInfo::default()
                .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                .bindings(&bindings);
            let set = gpu.device.create_descriptor_set_layout(&info, None)?;
            let sets = [set];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(STAGES)
                .size(size_of::<Push>() as u32)];
            let info = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&sets)
                .push_constant_ranges(&ranges);
            let layout = gpu.device.create_pipeline_layout(&info, None)?;
            (sampler, set, layout)
        };
        let formats = gpu.formats(
            vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        );
        Ok(Self {
            now: None,
            slots: VecDeque::new(),
            draws: Vec::new(),
            parts: Vec::new(),
            barriers: Vec::new(),
            pipelines: HashMap::new(),
            layout,
            set,
            sampler,
            vertex,
            picture,
            shape,
            merged,
            imported: HashMap::new(),
            targets: HashMap::new(),
            formats,
            guard: None,
            times: Times::default(),
            context: ContextId::new(),
            gpu,
        })
    }

    pub fn node(&self) -> Option<u64> {
        self.gpu.node()
    }

    /// Average and worst milliseconds per frame since the last call.
    pub fn take_times(&mut self) -> (f64, f64) {
        self.collect(self.gpu.done());
        let times = std::mem::take(&mut self.times);
        (times.total / f64::from(times.frames.max(1)), times.worst)
    }

    /// Read the times of the frames that are done.
    fn collect(&mut self, done: u64) {
        for slot in &mut self.slots {
            if slot.number > done || !std::mem::take(&mut slot.timed) {
                continue;
            }
            let mut at = [0u64; 2];
            let flags = vk::QueryResultFlags::TYPE_64;
            // SAFETY: both were written by a submission that is done.
            let read = unsafe {
                let device = &self.gpu.device;
                device.get_query_pool_results(slot.times, 0, &mut at, flags)
            };
            let ms = read
                .ok()
                .map(|()| at[1].saturating_sub(at[0]) as f64 * self.gpu.nanoseconds / 1e6);
            if let Some(ms) = ms {
                self.times.total += ms;
                self.times.worst = self.times.worst.max(ms);
                self.times.frames += 1;
            }
            // Whichever draw submitted this slot owns the result, even when
            // stats polling is what read it.
            if let Some(timing) = slot.timing.take() {
                timing.gpu_done(ms);
            }
        }
    }

    fn make_slot(&self) -> Result<Slot> {
        let device = &self.gpu.device;
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::TRANSIENT)
            .queue_family_index(self.gpu.family);
        let mut outside = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let shared = vk::SemaphoreCreateInfo::default().push_next(&mut outside);
        let times = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::TIMESTAMP)
            .query_count(2);
        // SAFETY: plain new objects, freed when this is dropped.
        unsafe {
            let pool = device.create_command_pool(&info, None)?;
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .command_buffer_count(1);
            Ok(Slot {
                pool,
                commands: device.allocate_command_buffers(&info)?[0],
                times: device.create_query_pool(&times, None)?,
                timed: false,
                timing: None,
                number: 0,
                used: Vec::new(),
                staging: Vec::new(),
                signal: device.create_semaphore(&shared, None)?,
                waits: Vec::new(),
            })
        }
    }

    /// The commands of the next submission.
    fn slot(&mut self) -> Result<&mut Slot> {
        if self.now.is_none() {
            let done = self.gpu.done();
            self.collect(done);
            let mut slot = match self.slots.front() {
                Some(slot) if slot.number <= done => self.slots.pop_front().expect("just seen"),
                _ => self.make_slot()?,
            };
            slot.used.clear();
            slot.staging.retain_mut(|(memory, used)| {
                *used = 0;
                memory.size <= KEEP
            });
            slot.staging.truncate(1);
            self.gpu.sweep(done);
            let info = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            // SAFETY: the GPU is done with these commands.
            unsafe {
                let device = &self.gpu.device;
                device.reset_command_pool(slot.pool, vk::CommandPoolResetFlags::empty())?;
                device.begin_command_buffer(slot.commands, &info)?;
            }
            self.now = Some(slot);
        }
        Ok(self.now.as_mut().expect("just made"))
    }

    /// Record the barriers gathered so far.
    fn settle(&mut self, commands: vk::CommandBuffer) {
        if !self.barriers.is_empty() {
            let info = vk::DependencyInfo::default().image_memory_barriers(&self.barriers);
            // SAFETY: recording, outside any pass.
            unsafe { self.gpu.device.cmd_pipeline_barrier2(commands, &info) };
            self.barriers.clear();
        }
    }

    fn pipeline(&mut self, key: Key) -> Result<vk::Pipeline> {
        if let Some(pipeline) = self.pipelines.get(&key) {
            return Ok(*pipeline);
        }
        let fragment = match key.op {
            Op::Solid | Op::Fill | Op::Border | Op::Shadow | Op::Joined => self.shape,
            Op::Merged => self.merged,
            _ => self.picture,
        };
        let data = [key.op as i32, i32::from(key.hdr)];
        let entries = [0, 1].map(|i| vk::SpecializationMapEntry {
            constant_id: i,
            offset: i * 4,
            size: 4,
        });
        let bytes: Vec<u8> = data.iter().flat_map(|n| n.to_ne_bytes()).collect();
        let special = vk::SpecializationInfo::default()
            .map_entries(&entries)
            .data(&bytes);
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(self.vertex)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fragment)
                .name(c"main")
                .specialization_info(&special),
        ];
        use vk::BlendFactor as B;
        let (from, to) = match key.mix {
            Mix::Times => (B::DST_COLOR, B::ZERO),
            _ => (B::ONE, B::ONE_MINUS_SRC_ALPHA),
        };
        let blend = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(key.mix != Mix::Replace)
            .src_color_blend_factor(from)
            .dst_color_blend_factor(to)
            .src_alpha_blend_factor(from)
            .dst_alpha_blend_factor(to)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
        let vertices = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
        let view = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        let formats = [key.format];
        let mut onto =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let info = [vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertices)
            .input_assembly_state(&assembly)
            .viewport_state(&view)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(self.layout)
            .push_next(&mut onto)];
        let none = vk::PipelineCache::null();
        let device = &self.gpu.device;
        // SAFETY: everything it refers to is alive until the call returns.
        let made = unsafe { device.create_graphics_pipelines(none, &info, None) };
        let pipeline = made.map_err(|(_, error)| error)?[0];
        self.pipelines.insert(key, pipeline);
        Ok(pipeline)
    }

    fn keep(&mut self, texture: &VkTexture) {
        if let Some(slot) = &mut self.now
            && !slot.used.iter().any(|t| Arc::ptr_eq(&t.0, &texture.0))
        {
            slot.used.push(texture.clone());
        }
    }

    /// Draw what was asked for so far, in one pass.
    fn flush(&mut self, target: &VkTexture) -> Result<()> {
        if self.draws.is_empty() {
            return Ok(());
        }
        let commands = self.slot()?.commands;
        let mut draws = std::mem::take(&mut self.draws);
        for draw in &draws {
            for texture in draw.texture.iter().chain(&draw.behind) {
                texture.0.turn(READABLE, &mut self.barriers);
                self.keep(texture);
            }
        }
        target.0.turn(DRAWABLE, &mut self.barriers);
        self.keep(target);
        self.settle(commands);
        begin_pass(&self.gpu, commands, &target.0, vk::AttachmentLoadOp::LOAD);
        let mut bound = None;
        let mut result = Ok(());
        for draw in &mut draws {
            let key = Key {
                op: draw.op,
                hdr: draw.hdr,
                mix: draw.mix,
                format: target.0.format,
            };
            if bound != Some(key) {
                match self.pipeline(key) {
                    Ok(pipeline) => self.use_pipeline(commands, pipeline),
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
                bound = Some(key);
            }
            for (binding, texture) in (0..).zip([&draw.texture, &draw.behind]) {
                if let Some(texture) = texture {
                    self.read_from(commands, binding, texture);
                }
            }
            for (i, part) in self.parts[draw.parts.clone()].iter().enumerate() {
                draw.push.quad = floats(*part);
                // Only the rectangle changes after the first.
                let bytes = if i == 0 { size_of::<Push>() } else { 16 };
                // SAFETY: in a pass, with everything the pipeline reads set.
                unsafe {
                    let device = &self.gpu.device;
                    let bytes = &draw.push.bytes()[..bytes];
                    device.cmd_push_constants(commands, self.layout, STAGES, 0, bytes);
                    device.cmd_draw(commands, 4, 1, 0, 0);
                }
            }
        }
        // SAFETY: ends the pass begun above.
        unsafe { self.gpu.device.cmd_end_rendering(commands) };
        draws.clear();
        self.draws = draws;
        self.parts.clear();
        result
    }

    fn use_pipeline(&self, commands: vk::CommandBuffer, pipeline: vk::Pipeline) {
        let point = vk::PipelineBindPoint::GRAPHICS;
        // SAFETY: pipelines live as long as the renderer.
        unsafe { self.gpu.device.cmd_bind_pipeline(commands, point, pipeline) };
    }

    fn read_from(&self, commands: vk::CommandBuffer, binding: u32, texture: &VkTexture) {
        let image = [vk::DescriptorImageInfo::default()
            .image_view(texture.0.view)
            .image_layout(READABLE)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&image)];
        let point = vk::PipelineBindPoint::GRAPHICS;
        // SAFETY: the texture is kept until the submission is done.
        unsafe {
            self.gpu
                .push
                .cmd_push_descriptor_set(commands, point, self.layout, 0, &write)
        };
    }

    /// One step of a blur.
    fn step(
        &mut self,
        op: Op,
        from: &VkTexture,
        used: Size<i32, Physical>,
        to: &VkTexture,
        size: Size<i32, Physical>,
        reach: f32,
    ) -> Result<()> {
        let whole = to.0.size;
        let mut push = Push {
            quad: [0.0, 0.0, size.w as f32, size.h as f32],
            ..Default::default()
        };
        push.shift[2] = 2.0 / whole.width as f32;
        push.shift[3] = 2.0 / whole.height as f32;
        push.rect = [
            used.w as f32,
            used.h as f32,
            from.0.size.width as f32,
            from.0.size.height as f32,
        ];
        push.colour[0] = used.w as f32 / size.w as f32;
        push.colour[1] = used.h as f32 / size.h as f32;
        push.more[0] = reach;
        self.whole(op, from, to, &push)
    }

    /// Draw one texture over all of another, losing what was there.
    fn whole(&mut self, op: Op, from: &VkTexture, to: &VkTexture, push: &Push) -> Result<()> {
        let pipeline = self.pipeline(Key {
            op,
            hdr: false,
            mix: Mix::Replace,
            format: to.0.format,
        })?;
        let commands = self.slot()?.commands;
        from.0.turn(READABLE, &mut self.barriers);
        to.0.turn(DRAWABLE, &mut self.barriers);
        self.keep(from);
        self.keep(to);
        self.settle(commands);
        begin_pass(&self.gpu, commands, &to.0, vk::AttachmentLoadOp::DONT_CARE);
        self.use_pipeline(commands, pipeline);
        self.read_from(commands, 0, from);
        // SAFETY: in a pass, with everything the pipeline reads set.
        unsafe {
            let device = &self.gpu.device;
            device.cmd_push_constants(commands, self.layout, STAGES, 0, push.bytes());
            device.cmd_draw(commands, 4, 1, 0, 0);
            device.cmd_end_rendering(commands);
        }
        Ok(())
    }

    fn blit(
        &mut self,
        (from, source): (&VkTexture, Area),
        (to, size): (&VkTexture, Size<i32, Physical>),
        filter: vk::Filter,
    ) -> Result<()> {
        let commands = self.slot()?.commands;
        let (src, dst) = (
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        );
        from.0.turn(src, &mut self.barriers);
        to.0.turn(dst, &mut self.barriers);
        self.keep(from);
        self.keep(to);
        self.settle(commands);
        let corner = |x, y, z| vk::Offset3D { x, y, z };
        let end = source.loc + source.size.to_point();
        let region = [vk::ImageBlit::default()
            .src_subresource(LAYER)
            .src_offsets([
                corner(source.loc.x, source.loc.y, 0),
                corner(end.x, end.y, 1),
            ])
            .dst_subresource(LAYER)
            .dst_offsets([corner(0, 0, 0), corner(size.w, size.h, 1)])];
        // SAFETY: both areas are within their images, as the callers check.
        unsafe {
            let device = &self.gpu.device;
            device.cmd_blit_image(
                commands,
                from.0.image,
                src,
                to.0.image,
                dst,
                &region,
                filter,
            );
        }
        Ok(())
    }

    /// Room for the CPU to put `size` bytes for the next submission.
    fn staging(&mut self, size: usize) -> Result<(vk::Buffer, usize, *mut u8)> {
        let gpu = self.gpu.clone();
        let slot = self.slot()?;
        let fits = |(memory, used): &(Memory, usize)| memory.size - used >= size;
        if !slot.staging.last().is_some_and(fits) {
            let room = size.next_multiple_of(1 << 16);
            slot.staging.push((Memory::new(&gpu, room, false)?, 0));
        }
        let (memory, used) = slot.staging.last_mut().expect("just made");
        let start = *used;
        *used = (start + size).next_multiple_of(16).min(memory.size);
        // SAFETY: within the mapping, as checked above.
        Ok((memory.buffer, start, unsafe { memory.at.add(start) }))
    }

    /// Copy parts of a picture from the CPU.
    ///
    /// # Safety
    /// `data` must have `stride` bytes for every row but the last of the
    /// texture, which may be short. It may change meanwhile.
    unsafe fn upload(
        &mut self,
        texture: &VkTexture,
        data: *const u8,
        stride: usize,
        parts: &[Rectangle<i32, Buffer>],
    ) -> Result<()> {
        let each = bytes_per_pixel(texture.0.format);
        let whole = Rectangle::from_size(texture.size());
        let to = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
        for part in parts.iter().filter_map(|p| p.intersection(whole)) {
            if part.is_empty() {
                continue;
            }
            let (w, h) = (part.size.w as usize, part.size.h as usize);
            let row = w * each;
            let (buffer, start, at) = self.staging(row * h)?;
            let first = part.loc.y as usize * stride + part.loc.x as usize * each;
            for y in 0..h {
                // SAFETY: the part is within the texture, and so in `data`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data.add(first + y * stride),
                        at.add(y * row),
                        row,
                    );
                }
            }
            let commands = self.slot()?.commands;
            texture.0.turn(to, &mut self.barriers);
            self.keep(texture);
            self.settle(commands);
            let region = [vk::BufferImageCopy::default()
                .buffer_offset(start as u64)
                .image_subresource(LAYER)
                .image_offset(vk::Offset3D {
                    x: part.loc.x,
                    y: part.loc.y,
                    z: 0,
                })
                .image_extent(vk::Extent3D {
                    width: w as u32,
                    height: h as u32,
                    depth: 1,
                })];
            // SAFETY: the buffer holds the rows, and is kept until it is done.
            unsafe {
                let device = &self.gpu.device;
                device.cmd_copy_buffer_to_image(commands, buffer, texture.0.image, to, &region);
            }
        }
        Ok(())
    }

    /// Send everything recorded. Returns its number.
    fn submit(&mut self) -> Result<u64> {
        let at = timing::now();
        let number = self.submit_inner();
        timing::done("vk_submit", at);
        number
    }

    fn submit_inner(&mut self) -> Result<u64> {
        let commands = self.slot()?.commands;
        let mut slot = self.now.take().expect("just made");
        let sent = self.send(&mut slot, commands);
        match sent {
            Ok(number) => {
                slot.number = number;
                self.slots.push_back(slot);
                Ok(number)
            }
            Err(error) => {
                // Its contents are lost, so start over with a new one.
                self.imported.clear();
                self.barriers.clear();
                if slot.timed {
                    slot.timed = false;
                    if let Some(timing) = slot.timing.take() {
                        timing.cancel_gpu();
                    }
                }
                self.slots.push_front(slot);
                Err(error)
            }
        }
    }

    fn send(&mut self, slot: &mut Slot, commands: vk::CommandBuffer) -> Result<u64> {
        let gpu = self.gpu.clone();
        let device = &gpu.device;
        // Hand the apps' buffers back.
        let mut shared = Vec::new();
        for texture in &slot.used {
            if let Some(about) = &texture.0.shared
                && let Some(buffer) = about.buffer.upgrade()
            {
                shared.push((buffer, about, self.targets.contains_key(&about.buffer)));
            }
            if texture.0.shared.is_some() {
                let _ = texture.0.turn(vk::ImageLayout::GENERAL, &mut self.barriers);
            }
        }
        self.settle(commands);
        // SAFETY: nothing more is recorded.
        unsafe { device.end_command_buffer(commands)? };

        let on = |semaphore| {
            vk::SemaphoreSubmitInfo::default()
                .semaphore(semaphore)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        };
        let guard = self.guard.take();
        let mut waits: Vec<_> = guard.iter().map(|(free, _)| on(*free)).collect();
        let mut waited = 0;
        for (buffer, about, drawn) in &shared {
            if !*drawn && !about.fresh.swap(false, Relaxed) {
                continue;
            }
            let at = timing::now();
            let ready = busy(buffer, *drawn);
            timing::done("dmabuf_wait", at);
            let Some(fd) = ready else {
                continue;
            };
            if slot.waits.len() == waited {
                // SAFETY: a plain new semaphore, freed with the slot.
                let made = unsafe { device.create_semaphore(&Default::default(), None)? };
                slot.waits.push(made);
            }
            let semaphore = slot.waits[waited];
            waited += 1;
            let fd = fd.into_raw_fd();
            let info = vk::ImportSemaphoreFdInfoKHR::default()
                .semaphore(semaphore)
                .flags(vk::SemaphoreImportFlags::TEMPORARY)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                .fd(fd);
            // SAFETY: the semaphore is not in use, and owns the file if this
            // works.
            unsafe {
                if let Err(error) = gpu.semaphore_fd.import_semaphore_fd(&info) {
                    drop(OwnedFd::from_raw_fd(fd));
                    return Err(error.into());
                }
            }
            waits.push(on(semaphore));
        }
        let number = gpu.sent.load(Relaxed) + 1;
        let mut signals = vec![on(gpu.timeline).value(number)];
        signals.extend(guard.iter().map(|(_, ready)| on(*ready)));
        if !shared.is_empty() {
            signals.push(on(slot.signal));
        }
        let buffers = [vk::CommandBufferSubmitInfo::default().command_buffer(commands)];
        let info = [vk::SubmitInfo2::default()
            .wait_semaphore_infos(&waits)
            .command_buffer_infos(&buffers)
            .signal_semaphore_infos(&signals)];
        // SAFETY: everything it uses is kept in the slot until it is done.
        unsafe { device.queue_submit2(gpu.queue, &info, vk::Fence::null())? };
        gpu.sent.store(number, Relaxed);
        if !shared.is_empty() {
            let info = vk::SemaphoreGetFdInfoKHR::default()
                .semaphore(slot.signal)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            // SAFETY: just signalled above. This empties it for the next time.
            let fd = unsafe { gpu.semaphore_fd.get_semaphore_fd(&info)? };
            // A driver may say -1 when it is done already.
            // SAFETY: a new descriptor of our own.
            let fd = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
            // So that apps do not draw on what we still read.
            if let Some(fd) = fd
                && !shared.iter().all(|(b, _, drawn)| mark(b, &fd, *drawn))
            {
                let at = timing::now();
                let waited = gpu.wait(number);
                timing::done("gpu_wait", at);
                waited?;
            }
        }
        Ok(number)
    }

    /// Copy part of a picture back: rows from the top, blue first.
    pub fn read(&mut self, from: &VkTexture, region: Rectangle<i32, Buffer>) -> Result<Vec<u8>> {
        let whole = Rectangle::from_size(from.size());
        if region.is_empty() || !whole.contains_rect(region) {
            return Err(Error::Cannot("copy from outside a picture"));
        }
        let (w, h) = (region.size.w, region.size.h);
        // Also turns any other format into this one.
        let plain = VkTexture::new(&self.gpu, Fourcc::Argb8888, (w as u32, h as u32), CANVAS)?;
        let area = Rectangle::new(
            (region.loc.x, region.loc.y).into(),
            (region.size.w, region.size.h).into(),
        );
        let size = Size::from((w, h));
        self.blit((from, area), (&plain, size), vk::Filter::NEAREST)?;
        let out = Memory::new(&self.gpu, (w * h * 4) as usize, true)?;
        let commands = self.slot()?.commands;
        let src = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        plain.0.turn(src, &mut self.barriers);
        if from.0.shown {
            from.0
                .turn(vk::ImageLayout::PRESENT_SRC_KHR, &mut self.barriers);
        }
        self.settle(commands);
        let copy = [vk::BufferImageCopy::default()
            .image_subresource(LAYER)
            .image_extent(vk::Extent3D {
                width: w as u32,
                height: h as u32,
                depth: 1,
            })];
        let ready = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        let ready = vk::DependencyInfo::default().memory_barriers(&ready);
        // SAFETY: the buffer is as large as the copy, and outlives the wait.
        unsafe {
            let device = &self.gpu.device;
            let image = plain.0.image;
            device.cmd_copy_image_to_buffer(commands, image, src, out.buffer, &copy);
            device.cmd_pipeline_barrier2(commands, &ready);
        }
        let guard = self.guard.take();
        let sent = self.submit();
        self.guard = guard;
        self.gpu.wait(sent?)?;
        // SAFETY: mapped, and the GPU is done writing it.
        Ok(unsafe { std::slice::from_raw_parts(out.at, out.size) }.to_vec())
    }

    fn target(&mut self, buffer: &Dmabuf) -> Result<VkTexture> {
        if let Some(texture) = self.targets.get(&buffer.weak()) {
            return Ok(texture.clone());
        }
        let texture = VkTexture::import(&self.gpu, buffer, CANVAS)?;
        self.targets.insert(buffer.weak(), texture.clone());
        Ok(texture)
    }

    fn check(&self, (w, h): (i32, i32)) -> Result<(u32, u32)> {
        if w <= 0 || h <= 0 || w.max(h) > 16384 {
            return Err(Error::Cannot("make a picture of this size"));
        }
        Ok((w as u32, h as u32))
    }
}

const STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);
const READABLE: vk::ImageLayout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
const DRAWABLE: vk::ImageLayout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;

fn begin_pass(gpu: &Gpu, commands: vk::CommandBuffer, to: &Image, load: vk::AttachmentLoadOp) {
    let onto = [vk::RenderingAttachmentInfo::default()
        .image_view(to.view)
        .image_layout(DRAWABLE)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)];
    let area = [vk::Rect2D {
        offset: vk::Offset2D::default(),
        extent: to.size,
    }];
    let info = vk::RenderingInfo::default()
        .render_area(area[0])
        .layer_count(1)
        .color_attachments(&onto);
    let view = [vk::Viewport {
        x: 0.0,
        y: 0.0,
        width: to.size.width as f32,
        height: to.size.height as f32,
        min_depth: 0.0,
        max_depth: 1.0,
    }];
    // SAFETY: recording, and the image was turned for this.
    unsafe {
        gpu.device.cmd_begin_rendering(commands, &info);
        gpu.device.cmd_set_viewport(commands, 0, &view);
        gpu.device.cmd_set_scissor(commands, 0, &area);
    }
}

/// What to wait for before using an app's buffer, if it is not ready.
fn busy(buffer: &Dmabuf, write: bool) -> Option<OwnedFd> {
    let fd = buffer.handles().next()?.as_raw_fd();
    let mut ready = libc::pollfd {
        fd,
        events: if write { libc::POLLOUT } else { libc::POLLIN },
        revents: 0,
    };
    // SAFETY: one open descriptor.
    if unsafe { libc::poll(&mut ready, 1, 0) } == 1 {
        return None;
    }
    let mut file = SyncFile {
        flags: if write { READ | WRITE } else { READ },
        fd: -1,
    };
    // SAFETY: the kernel fills in the file, which is then ours.
    unsafe {
        if libc::ioctl(fd, EXPORT_SYNC_FILE, &mut file) == 0 && file.fd >= 0 {
            return Some(OwnedFd::from_raw_fd(file.fd));
        }
        // An old kernel. Wait here instead.
        libc::poll(&mut ready, 1, 1000);
    }
    None
}

/// Have others wait for us before they use a buffer again.
fn mark(buffer: &Dmabuf, until: &OwnedFd, write: bool) -> bool {
    let Some(fd) = buffer.handles().next() else {
        return false;
    };
    let file = SyncFile {
        flags: if write { WRITE } else { READ },
        fd: until.as_raw_fd(),
    };
    // SAFETY: both are open, and the kernel only reads this.
    unsafe { libc::ioctl(fd.as_raw_fd(), IMPORT_SYNC_FILE, &file) == 0 }
}

impl Drop for Vulkan {
    fn drop(&mut self) {
        let device = &self.gpu.device;
        // SAFETY: nothing is in use once the GPU is idle.
        unsafe {
            let _ = device.device_wait_idle();
            for slot in self.slots.drain(..).chain(self.now.take()) {
                device.destroy_command_pool(slot.pool, None);
                device.destroy_query_pool(slot.times, None);
                device.destroy_semaphore(slot.signal, None);
                for semaphore in slot.waits {
                    device.destroy_semaphore(semaphore, None);
                }
            }
            for (_, pipeline) in self.pipelines.drain() {
                device.destroy_pipeline(pipeline, None);
            }
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_set_layout(self.set, None);
            device.destroy_sampler(self.sampler, None);
            device.destroy_shader_module(self.vertex, None);
            device.destroy_shader_module(self.picture, None);
            device.destroy_shader_module(self.shape, None);
            device.destroy_shader_module(self.merged, None);
        }
    }
}

#[derive(Debug)]
struct Done {
    gpu: Arc<Gpu>,
    number: u64,
}

impl Fence for Done {
    fn is_signaled(&self) -> bool {
        self.gpu.done() >= self.number
    }

    fn wait(&self) -> std::result::Result<(), Interrupted> {
        self.gpu.wait(self.number).map_err(|_| Interrupted)
    }

    fn is_exportable(&self) -> bool {
        false
    }

    fn export(&self) -> Option<OwnedFd> {
        None
    }
}

#[derive(Debug)]
pub(crate) struct VkFrame<'frame, 'buffer> {
    renderer: &'frame mut Vulkan,
    target: VkTexture,
    size: Size<i32, Physical>,
    /// How to draw every picture, and whether the scene is HDR.
    fx: Option<(bool, Fx)>,
    /// Nothing shows through the picture, so neither does it through a blur.
    solid: bool,
    /// When recording for this frame began, if draw timing is on.
    started: Option<Instant>,
    buffer: PhantomData<&'buffer ()>,
}

impl VkFrame<'_, '_> {
    fn add(
        &mut self,
        (op, hdr, mix): (Op, bool, Mix),
        mut push: Push,
        dst: Area,
        damage: &[Area],
        texture: Option<&VkTexture>,
    ) {
        let (r, whole) = (&mut *self.renderer, self.target.0.size);
        let start = r.parts.len();
        let all = Rectangle::from_size(dst.size);
        r.parts
            .extend(damage.iter().filter_map(|d| d.intersection(all)));
        r.parts.retain(|p| !p.is_empty());
        if r.parts.len() == start {
            return;
        }
        push.place[0] = dst.loc.x as f32;
        push.place[1] = dst.loc.y as f32;
        push.place[2] = dst.size.w as f32;
        push.place[3] = dst.size.h as f32;
        push.shift[2] = 2.0 / whole.width as f32;
        push.shift[3] = 2.0 / whole.height as f32;
        let parts = start..r.parts.len();
        r.draws.push(Draw {
            op,
            hdr,
            mix,
            push,
            texture: texture.cloned(),
            behind: None,
            parts,
        });
    }

    fn texture(
        &mut self,
        op: (Op, bool, Mix),
        texture: &VkTexture,
        place: &Place,
        fx: Option<&Fx>,
    ) {
        self.texture_rows(op, texture, place, fx, None);
    }

    fn texture_rows(
        &mut self,
        (op, hdr, mix): (Op, bool, Mix),
        texture: &VkTexture,
        place: &Place,
        fx: Option<&Fx>,
        rows: Option<Rows>,
    ) {
        if place.src.size.is_empty() || place.dst.is_empty() {
            return;
        }
        let mut push = turned(place, texture);
        push.look[1] = place.alpha;
        if let Some(fx) = fx {
            push.shape(&fx.shape);
            push.look[2] = fx.dither;
            push.look[3] = fx.space.unwrap_or(0.0);
        } else if let Some(rows) = rows {
            push.more[3] = if rows.sign < 0 { 1.0 } else { 0.0 };
        }
        self.add((op, hdr, mix), push, place.dst, place.damage, Some(texture));
    }

    /// Draw a window together with the blur behind it, away from its corners,
    /// so that those pixels are filled once. Returns what is left to draw.
    fn merge(&mut self, texture: &VkTexture, place: &Place, shape: &Shape) -> Option<Vec<Area>> {
        if !self.solid || place.src.size.is_empty() || place.dst.is_empty() {
            return None;
        }
        let r = &mut *self.renderer;
        let rect = floats(shape.rect);
        // Its own border and shadow come in between, and leave the inside alone.
        let around = |d: &Draw| match d.op {
            Op::Border => d.push.rect == rect,
            Op::Shadow => {
                let [x, y, w, h] = d.push.rect;
                let [a, b, c, e] = rect;
                x <= a && y <= b && x + w >= a + c && y + h >= b + e
            }
            _ => false,
        };
        let at = r.draws.iter().rposition(|d| !around(d))?;
        let blur = &r.draws[at];
        let (push, fits) = (blur.push, blur.op == Op::Rounded && !blur.hdr);
        let same = push.rect == rect && push.look[0] == shape.radius;
        // Only a blur is dithered.
        if !fits || !same || push.look[1] != 1.0 || push.look[2] == 0.0 {
            return None;
        }
        let from = (push.place[0] as i32, push.place[1] as i32).into();
        let moved = |mut a: Area, by: Point<i32, Physical>| {
            a.loc += by;
            a
        };
        let under = r.parts[blur.parts.clone()].iter();
        let under: Vec<Area> = under.map(|p| moved(*p, from)).collect();
        // Its last row and column mix with what is past its end, and can be
        // see-through.
        let sure = (push.place[2] as i32 - 1, push.place[3] as i32 - 1);
        let sure = Rectangle::new(from, sure.into());
        let to = place.dst.loc;
        let own = place.damage.iter().map(|d| moved(*d, to));
        let own: Vec<Area> = own.filter_map(|d| d.intersection(place.dst)).collect();
        let inside = middle(shape, &own);
        let both = under
            .iter()
            .filter_map(|u| u.intersection(sure))
            .flat_map(|u| inside.iter().filter_map(move |i| i.intersection(u)));
        let both: Vec<Area> = both.filter(|b| !b.is_empty()).collect();
        if both.is_empty() {
            return None;
        }
        let start = r.parts.len();
        let left = Rectangle::subtract_rects_many(under, both.iter().copied());
        let back = Point::default() - from;
        r.parts.extend(left.into_iter().map(|p| moved(p, back)));
        let behind = r.draws[at].texture.clone();
        r.draws[at].parts = start..r.parts.len();

        let mut new = turned(place, texture);
        new.look = [0.0, place.alpha, push.look[2], 0.0];
        new.more[3] = push.more[3];
        let (kx, ky) = (push.turn[0], push.turn[3]);
        new.colour = [
            kx,
            ky,
            push.shift[0] - push.place[0] * kx,
            push.shift[1] - push.place[1] * ky,
        ];
        let back = Point::default() - to;
        let parts: Vec<Area> = both.iter().map(|p| moved(*p, back)).collect();
        let how = (Op::Merged, false, Mix::Replace);
        self.add(how, new, place.dst, &parts, Some(texture));
        if let Some(draw) = self.renderer.draws.last_mut() {
            draw.behind = behind;
        }
        let rest = Rectangle::subtract_rects_many(own, both);
        Some(rest.into_iter().map(|p| moved(p, back)).collect())
    }

    fn solid(&mut self, dst: Area, damage: &[Area], colour: [f32; 4], mix: Mix) {
        let push = Push {
            colour,
            ..Default::default()
        };
        self.add((Op::Solid, false, mix), push, dst, damage, None);
    }
}

/// The part of some areas that rounded corners do not touch.
fn middle(shape: &Shape, areas: &[Area]) -> Vec<Area> {
    let (r, c) = (shape.rect, shape.radius.ceil() as i32);
    let (right, bottom) = (r.loc.x + r.size.w - c, r.loc.y + r.size.h - c);
    let corners = [
        (r.loc.x, r.loc.y),
        (right, r.loc.y),
        (r.loc.x, bottom),
        (right, bottom),
    ]
    .map(|at| Rectangle::new(at.into(), (c, c).into()));
    Rectangle::subtract_rects_many(areas.iter().filter_map(|a| a.intersection(r)), corners)
}

/// Where in the texture each pixel comes from, as Smithay works it out.
fn turned(place: &Place, texture: &VkTexture) -> Push {
    let (src, size) = (place.src, texture.size());
    let shown = place.transform.transform_size(src.size);
    let (sx, sy) = (
        (shown.w / f64::from(place.dst.size.w)) as f32,
        (shown.h / f64::from(place.dst.size.h)) as f32,
    );
    let m = place.transform.matrix().matrix2;
    let (w, h) = (shown.w as f32, shown.h as f32);
    let (x, y) = match place.transform {
        Transform::Normal | Transform::Flipped90 => (0.0, 0.0),
        Transform::_90 => (0.0, w),
        Transform::_180 => (w, h),
        Transform::_270 => (h, 0.0),
        Transform::Flipped => (w, 0.0),
        Transform::Flipped180 => (0.0, h),
        Transform::Flipped270 => (h, w),
    };
    let (kx, ky) = (1.0 / size.w as f32, 1.0 / size.h as f32);
    let mut push = Push {
        turn: [
            m.x_axis.x * sx * kx,
            m.x_axis.y * sx * ky,
            m.y_axis.x * sy * kx,
            m.y_axis.y * sy * ky,
        ],
        ..Default::default()
    };
    push.shift[0] = (x + src.loc.x as f32) * kx;
    push.shift[1] = (y + src.loc.y as f32) * ky;
    if texture.0.upside_down {
        push.turn[1] = -push.turn[1];
        push.turn[3] = -push.turn[3];
        push.shift[1] = 1.0 - push.shift[1];
    }
    push
}

impl Frame for VkFrame<'_, '_> {
    type Error = Error;
    type TextureId = VkTexture;

    fn context_id(&self) -> ContextId<VkTexture> {
        self.renderer.context.clone()
    }

    fn clear(&mut self, colour: Color32F, at: &[Area]) -> Result<()> {
        let whole = Rectangle::from_size(self.size);
        self.solid = colour.is_opaque();
        self.solid(whole, at, colour.components(), Mix::Replace);
        Ok(())
    }

    fn draw_solid(&mut self, dst: Area, damage: &[Area], colour: Color32F) -> Result<()> {
        let mix = if colour.is_opaque() {
            Mix::Replace
        } else {
            Mix::Over
        };
        self.solid(dst, damage, colour.components(), mix);
        Ok(())
    }

    fn render_texture_from_to(
        &mut self,
        texture: &VkTexture,
        src: Rectangle<f64, Buffer>,
        dst: Area,
        damage: &[Area],
        opaque: &[Area],
        transform: Transform,
        alpha: f32,
    ) -> Result<()> {
        let mut place = Place {
            src,
            dst,
            damage,
            transform,
            alpha,
        };
        if let Some((hdr, fx)) = self.fx {
            let how = (Op::Rounded, hdr, Mix::Over);
            let rest = if hdr {
                None
            } else {
                self.merge(texture, &place, &fx.shape)
            };
            if let Some(rest) = &rest {
                place.damage = rest;
            }
            self.texture(how, texture, &place, Some(&fx));
            return Ok(());
        }
        let plain = |mix| (Op::Plain, false, mix);
        if alpha != 1.0 || (texture.has_alpha() && opaque.is_empty()) {
            self.texture(plain(Mix::Over), texture, &place, None);
        } else if !texture.has_alpha() {
            self.texture(plain(Mix::Replace), texture, &place, None);
        } else {
            let see =
                Rectangle::subtract_rects_many(damage.iter().copied(), opaque.iter().copied());
            let solid = Rectangle::subtract_rects_many(damage.iter().copied(), see.iter().copied());
            place.damage = &see;
            self.texture(plain(Mix::Over), texture, &place, None);
            place.damage = &solid;
            self.texture(plain(Mix::Replace), texture, &place, None);
        }
        Ok(())
    }

    fn transformation(&self) -> Transform {
        Transform::Normal
    }

    fn output_size(&self) -> Size<i32, Physical> {
        self.size
    }

    fn wait(&mut self, sync: &SyncPoint) -> Result<()> {
        self.renderer.wait(sync)
    }

    fn finish(self) -> Result<SyncPoint> {
        let started = self.started;
        let (r, target) = (self.renderer, &self.target);
        r.flush(target)?;
        timing::done("encode", started);
        let end = if target.0.shown {
            vk::ImageLayout::PRESENT_SRC_KHR
        } else {
            READABLE
        };
        if target.0.shared.is_none() {
            target.0.turn(end, &mut r.barriers);
        }
        let slot = r.slot()?;
        let (commands, times) = (slot.commands, slot.times);
        slot.timed = true;
        slot.timing = timing::current();
        if let Some(timing) = &slot.timing {
            timing.expect_gpu();
        }
        r.settle(commands);
        let after = vk::PipelineStageFlags2::ALL_COMMANDS;
        // SAFETY: recording, and the first time was written when it began.
        unsafe {
            let device = &r.gpu.device;
            device.cmd_write_timestamp2(commands, after, times, 1);
        }
        let number = r.submit()?;
        Ok(SyncPoint::from(Done {
            gpu: r.gpu.clone(),
            number,
        }))
    }
}

impl RendererSuper for Vulkan {
    type Error = Error;
    type TextureId = VkTexture;
    type Framebuffer<'buffer> = VkTexture;
    type Frame<'frame, 'buffer>
        = VkFrame<'frame, 'buffer>
    where
        'buffer: 'frame,
        Self: 'frame;
}

impl Renderer for Vulkan {
    fn context_id(&self) -> ContextId<VkTexture> {
        self.context.clone()
    }

    fn downscale_filter(&mut self, _: TextureFilter) -> Result<()> {
        Ok(())
    }

    fn upscale_filter(&mut self, _: TextureFilter) -> Result<()> {
        Ok(())
    }

    fn set_debug_flags(&mut self, _: DebugFlags) {}

    fn debug_flags(&self) -> DebugFlags {
        DebugFlags::empty()
    }

    fn render<'frame, 'buffer>(
        &'frame mut self,
        target: &'frame mut VkTexture,
        size: Size<i32, Physical>,
        transform: Transform,
    ) -> Result<VkFrame<'frame, 'buffer>>
    where
        'buffer: 'frame,
    {
        if transform != Transform::Normal {
            return Err(Error::Cannot("draw a turned picture"));
        }
        self.draws.clear();
        self.parts.clear();
        self.imported.retain(|buffer, _| !buffer.is_gone());
        self.targets.retain(|buffer, _| !buffer.is_gone());
        let started = timing::now();
        let slot = self.slot()?;
        let (commands, times) = (slot.commands, slot.times);
        let before = vk::PipelineStageFlags2::ALL_COMMANDS;
        // SAFETY: recording, outside any pass.
        unsafe {
            let device = &self.gpu.device;
            device.cmd_reset_query_pool(commands, times, 0, 2);
            device.cmd_write_timestamp2(commands, before, times, 0);
        }
        Ok(VkFrame {
            target: target.clone(),
            renderer: self,
            size,
            fx: None,
            solid: false,
            started,
            buffer: PhantomData,
        })
    }

    fn wait(&mut self, sync: &SyncPoint) -> Result<()> {
        let at = timing::now();
        let done = sync.wait().map_err(|_| Error::Cannot("wait for a picture"));
        timing::done("render_wait", at);
        done
    }
}

impl Bind<Dmabuf> for Vulkan {
    fn bind(&mut self, target: &mut Dmabuf) -> Result<VkTexture> {
        self.target(target)
    }

    fn supported_formats(&self) -> Option<FormatSet> {
        Some(
            self.gpu
                .formats(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND),
        )
    }
}

impl From<Error> for SwapBuffersError {
    fn from(error: Error) -> Self {
        Self::TemporaryFailure(Box::new(error))
    }
}

impl ImportMem for Vulkan {
    fn import_memory(
        &mut self,
        data: &[u8],
        code: Fourcc,
        size: Size<i32, Buffer>,
        flipped: bool,
    ) -> Result<VkTexture> {
        if flipped {
            return Err(Error::Cannot("read a picture from the bottom"));
        }
        let wanted = self.check((size.w, size.h))?;
        let texture = VkTexture::new(&self.gpu, code, wanted, PICTURE)?;
        self.update_memory(&texture, data, Rectangle::from_size(size))?;
        Ok(texture)
    }

    fn update_memory(
        &mut self,
        texture: &VkTexture,
        data: &[u8],
        region: Rectangle<i32, Buffer>,
    ) -> Result<()> {
        let size = texture.0.size;
        let stride = size.width as usize * bytes_per_pixel(texture.0.format);
        if data.len() < stride * size.height as usize {
            return Err(Error::Cannot("read a picture that is cut short"));
        }
        // SAFETY: there are enough rows, as just checked.
        unsafe { self.upload(texture, data.as_ptr(), stride, &[region]) }
    }

    fn mem_formats(&self) -> Box<dyn Iterator<Item = Fourcc>> {
        Box::new(gpu::SHARED.into_iter())
    }
}

/// The texture a surface's shared memory goes to, kept between its buffers.
type Kept = Arc<Mutex<Option<(ContextId<VkTexture>, VkTexture)>>>;

impl ImportMemWl for Vulkan {
    fn import_shm_buffer(
        &mut self,
        buffer: &WlBuffer,
        surface: Option<&SurfaceData>,
        damage: &[Rectangle<i32, Buffer>],
    ) -> Result<VkTexture> {
        let kept = surface.map(|s| s.data_map.get_or_insert_threadsafe(Kept::default));
        let mut kept = kept.map(|k| k.lock().unwrap());
        let made = with_buffer_contents(buffer, |data, length, about| {
            let code = shm_format_to_fourcc(about.format).filter(|c| gpu::SHARED.contains(c));
            let code = code.ok_or(Error::Cannot("read this kind of shared memory"))?;
            let size = self.check((about.width, about.height))?;
            let each = bytes_per_pixel(gpu::format_of(code)?);
            let [offset, stride] = [about.offset, about.stride].map(usize::try_from);
            let (Ok(offset), Ok(stride)) = (offset, stride) else {
                return Err(Error::Cannot("read shared memory backwards"));
            };
            let row = size.0 as usize * each;
            let end = offset + (size.1 as usize - 1) * stride + row;
            if stride < row || end > length {
                return Err(Error::Cannot("read past the end of shared memory"));
            }
            let old = kept.as_ref().and_then(|k| k.as_ref());
            let old = old.filter(|(context, texture)| {
                let now = Size::from((about.width, about.height));
                *context == self.context && texture.size() == now && texture.format() == Some(code)
            });
            let whole = [Rectangle::from_size((about.width, about.height).into())];
            let (texture, parts) = match old {
                Some((_, texture)) if !damage.is_empty() => (texture.clone(), damage),
                Some((_, texture)) => (texture.clone(), &whole[..]),
                None => (VkTexture::new(&self.gpu, code, size, PICTURE)?, &whole[..]),
            };
            // SAFETY: every row is within the pool, as checked above.
            unsafe { self.upload(&texture, data.add(offset), stride, parts)? };
            Ok(texture)
        });
        let texture = made.map_err(Error::Buffer)??;
        if let Some(kept) = &mut kept {
            **kept = Some((self.context.clone(), texture.clone()));
        }
        Ok(texture)
    }
}

impl ImportDma for Vulkan {
    fn dmabuf_formats(&self) -> FormatSet {
        self.formats.clone()
    }

    fn import_dmabuf(
        &mut self,
        buffer: &Dmabuf,
        _: Option<&[Rectangle<i32, Buffer>]>,
    ) -> Result<VkTexture> {
        if let Some(texture) = self.imported.get(&buffer.weak()) {
            if let Some(shared) = &texture.0.shared {
                shared.fresh.store(true, Relaxed);
            }
            return Ok(texture.clone());
        }
        let usage = vk::ImageUsageFlags::SAMPLED;
        let texture = VkTexture::import(&self.gpu, buffer, usage)?;
        self.imported.insert(buffer.weak(), texture.clone());
        Ok(texture)
    }
}

impl ImportDmaWl for Vulkan {}

/// Scratch space every blur shares, and how many were made.
#[derive(Debug, Default)]
pub(crate) struct Levels {
    levels: Vec<VkTexture>,
    hdr: bool,
    made: u64,
}

/// Textures grow in steps of this, as with OpenGL ES.
const STEP: i32 = 128;

fn reserve(
    gpu: &Arc<Gpu>,
    have: Option<&VkTexture>,
    size: Size<i32, Physical>,
    hdr: bool,
) -> Result<VkTexture> {
    let round = |n: i32| (n.max(1) + STEP - 1) / STEP * STEP;
    let want = (round(size.w), round(size.h));
    if let Some(texture) = have {
        let have = texture.size();
        let fits = have.w >= size.w && have.h >= size.h;
        if fits && have.w * have.h <= 4 * want.0 * want.1 {
            return Ok(texture.clone());
        }
    }
    let code = if hdr {
        Fourcc::Abgr16161616f
    } else {
        Fourcc::Abgr8888
    };
    VkTexture::new(gpu, code, (want.0 as u32, want.1 as u32), CANVAS)
}

impl Gfx for Vulkan {
    /// Whether the scene is HDR.
    type Shaders = bool;
    type Final = ();
    /// Works it out by itself, in `VkFrame::merge`.
    type Merged = std::convert::Infallible;
    type Blurs = Rc<RefCell<Levels>>;
    type Timer = ();

    fn reports_draw_phases(&self) -> bool {
        true
    }

    fn final_shader(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn new_timer(&mut self) -> Option<()> {
        None
    }

    fn timer_begin(&mut self, _timer: &mut ()) -> Result<(), Error> {
        Ok(())
    }

    fn timer_end(&mut self, _timer: &mut (), _shown: bool) -> Result<(), Error> {
        Ok(())
    }

    fn timer_take(&mut self, _timer: &mut ()) -> Option<(f64, f64)> {
        None
    }

    fn shaders(&mut self, hdr: bool) -> Result<bool> {
        Ok(hdr)
    }

    fn begin_fx(frame: &mut VkFrame<'_, '_>, hdr: &bool, fx: &Fx) {
        frame.fx = Some((*hdr, *fx));
    }

    fn end_fx(frame: &mut VkFrame<'_, '_>) {
        frame.fx = None;
    }

    fn picture(
        frame: &mut VkFrame<'_, '_>,
        texture: &VkTexture,
        place: Place,
        fx: Option<(&bool, &Fx)>,
    ) -> Result<()> {
        match fx {
            Some((hdr, fx)) => {
                frame.texture((Op::Rounded, *hdr, Mix::Over), texture, &place, Some(fx));
            }
            None => {
                let solid = !texture.has_alpha() && place.alpha == 1.0;
                let mix = if solid { Mix::Replace } else { Mix::Over };
                frame.texture((Op::Plain, false, mix), texture, &place, None);
            }
        }
        Ok(())
    }

    fn shape(
        frame: &mut VkFrame<'_, '_>,
        hdr: &bool,
        look: Look,
        shape: &Shape,
        colour: [f32; 4],
        place: Place,
    ) -> Result<()> {
        let mut push = Push {
            colour,
            ..Default::default()
        };
        push.shape(shape);
        push.look[1] = place.alpha;
        let op = match look {
            Look::Fill => Op::Fill,
            Look::Border { width } => {
                push.more[0] = width;
                Op::Border
            }
            Look::Shadow { range, power } => {
                push.more = [range, power, 0.0, 0.0];
                Op::Shadow
            }
            Look::Joined {
                curve,
                start,
                end,
                back,
                upright,
            } => {
                push.more[0] = curve;
                push.more[2] = start + 2.0 * end + 4.0 * back + 8.0 * upright;
                Op::Joined
            }
        };
        frame.add((op, *hdr, Mix::Over), push, place.dst, place.damage, None);
        Ok(())
    }

    fn last(
        frame: &mut VkFrame<'_, '_>,
        texture: &VkTexture,
        place: Place,
        (): &(),
        rows: Rows,
    ) -> Result<()> {
        frame.texture_rows(
            (Op::Final, false, Mix::Replace),
            texture,
            &place,
            None,
            Some(rows),
        );
        Ok(())
    }

    fn tint(
        frame: &mut VkFrame<'_, '_>,
        dst: Area,
        damage: &[Area],
        [r, g, b]: [f32; 3],
    ) -> Result<()> {
        frame.solid(dst, damage, [r, g, b, 1.0], Mix::Times);
        Ok(())
    }

    fn canvas(&mut self, code: Fourcc, size: Size<i32, Buffer>) -> Result<VkTexture> {
        let size = self.check((size.w, size.h))?;
        VkTexture::new(&self.gpu, code, size, CANVAS)
    }

    fn onto(&mut self, texture: &mut VkTexture) -> Result<VkTexture> {
        Ok(texture.clone())
    }

    fn pixels(&mut self, target: &VkTexture, region: Rectangle<i32, Buffer>) -> Result<Vec<u8>> {
        self.read(target, region)
    }

    fn backdrop(
        &mut self,
        blurs: &mut Option<Rc<RefCell<Levels>>>,
        kept: &mut Option<VkTexture>,
        size: Size<i32, Physical>,
        blur: Blur,
        hdr: bool,
    ) -> anyhow::Result<(Rc<RefCell<Levels>>, VkTexture)> {
        if blurs.as_ref().is_none_or(|b| b.borrow().hdr != hdr) {
            *blurs = Some(Rc::new(RefCell::new(Levels {
                hdr,
                ..Default::default()
            })));
            *kept = None;
        }
        let shared = blurs.as_ref().expect("just made").clone();
        let mut inside = shared.borrow_mut();
        for level in 0..=blur.passes.clamp(1, MAX_PASSES) {
            let need = shrink(size, level + 1);
            let have = inside.levels.get(level);
            // Shared, so only ever grow: another window may need the room.
            let need = have.map_or(need, |t| {
                (need.w.max(t.size().w), need.h.max(t.size().h)).into()
            });
            let texture = reserve(&self.gpu, have, need, hdr)?;
            match inside.levels.get_mut(level) {
                Some(have) => *have = texture,
                None => inside.levels.push(texture),
            }
        }
        drop(inside);
        let texture = reserve(&self.gpu, kept.as_ref(), shrink(size, 1), hdr)?;
        *kept = Some(texture.clone());
        Ok((shared, texture))
    }

    fn capture(
        frame: &mut VkFrame<'_, '_>,
        blurs: &Rc<RefCell<Levels>>,
        result: &VkTexture,
        area: Area,
        _: Rows,
        blur: Blur,
    ) -> Result<()> {
        let (r, target) = (&mut *frame.renderer, &frame.target);
        r.flush(target)?;
        let mut blurs = blurs.borrow_mut();
        blurs.made += 1;
        let levels = &blurs.levels;
        let passes = blur
            .passes
            .clamp(1, MAX_PASSES)
            .min(levels.len().saturating_sub(1));
        let reach = (blur.size * 0.5).clamp(0.5, 8.0) as f32;
        let whole = Size::from((target.size().w, target.size().h));
        let first = shrink(area.size, 1);
        if Rectangle::from_size(whole).contains_rect(area) {
            r.blit((target, area), (&levels[0], first), vk::Filter::LINEAR)?;
        } else {
            // A copy of part of a screen. Repeat its edge.
            let place = Place {
                src: Rectangle::new(
                    (f64::from(area.loc.x), f64::from(area.loc.y)).into(),
                    (f64::from(area.size.w), f64::from(area.size.h)).into(),
                ),
                dst: Rectangle::from_size(first),
                damage: &[],
                transform: Transform::Normal,
                alpha: 1.0,
            };
            let mut push = turned(&place, target);
            push.look[1] = 1.0;
            push.quad = floats(place.dst);
            push.shift[2] = 2.0 / levels[0].0.size.width as f32;
            push.shift[3] = 2.0 / levels[0].0.size.height as f32;
            r.whole(Op::Plain, target, &levels[0], &push)?;
        }
        for level in 0..passes {
            let (from, to) = (&levels[level], &levels[level + 1]);
            let (used, size) = (shrink(area.size, level + 1), shrink(area.size, level + 2));
            r.step(Op::Down, from, used, to, size, reach)?;
        }
        for level in (0..passes).rev() {
            let to = if level == 0 { result } else { &levels[level] };
            let (used, size) = (shrink(area.size, level + 2), shrink(area.size, level + 1));
            r.step(Op::Up, &levels[level + 1], used, to, size, reach)?;
        }
        Ok(())
    }

    fn made(blurs: &Rc<RefCell<Levels>>) -> u64 {
        blurs.borrow().made
    }

    fn merged(_: &Rc<RefCell<Levels>>) -> Option<Self::Merged> {
        None
    }

    fn begin_merged(
        _: &mut VkFrame<'_, '_>,
        program: &Self::Merged,
        _: &VkTexture,
        _: Area,
        _: Rows,
    ) -> Result<()> {
        match *program {}
    }

    fn end_merged(_: &mut VkFrame<'_, '_>) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draw one grey pixel as sRGB and one as PQ, through the HDR passes.
    #[test]
    #[ignore = "needs a graphics card"]
    fn hdr_and_sdr_side_by_side() -> anyhow::Result<()> {
        let mut vk = Vulkan::new(None)?;
        let grey = [128, 128, 128, 255];
        let grey = vk.import_memory(&grey, Fourcc::Abgr8888, (1, 1).into(), false)?;
        let mut light = vk.canvas(Fourcc::Abgr16161616f, (2, 2).into())?;
        let mut out = vk.canvas(Fourcc::Abgr8888, (2, 2).into())?;
        let size = Size::from((2, 2));
        let place = |dst: Area, damage, w| Place {
            src: Rectangle::from_size((w, w).into()),
            dst,
            damage,
            transform: Transform::Normal,
            alpha: 1.0,
        };

        let mut frame = vk.render(&mut light, size, Transform::Normal)?;
        let half = [Rectangle::from_size((1, 2).into())];
        for (x, space) in [(0, 0.0), (1, 1.0)] {
            let rect = Rectangle::new((x, 0).into(), (1, 2).into());
            let rows = Rows { sign: 1, offset: 0 };
            let shape = Shape {
                rect,
                radius: 0.0,
                rows,
            };
            let fx = Fx {
                shape,
                space: Some(space),
                dither: 0.0,
            };
            Vulkan::picture(
                &mut frame,
                &grey,
                place(rect, &half, 1.0),
                Some((&true, &fx)),
            )?;
        }
        let _ = frame.finish()?;

        let mut frame = vk.render(&mut out, size, Transform::Normal)?;
        let whole = [Rectangle::from_size(size)];
        Vulkan::last(
            &mut frame,
            &light,
            place(whole[0], &whole, 2.0),
            &(),
            Rows { sign: 1, offset: 0 },
        )?;
        let _ = frame.finish()?;

        let pixels = vk.pixels(&out, Rectangle::from_size((2, 2).into()))?;
        for (pixel, wanted) in pixels.chunks_exact(4).zip([109u8, 128, 109, 128]) {
            assert_eq!(pixel[3], 255);
            let close = pixel[..3].iter().all(|c| c.abs_diff(wanted) <= 1);
            assert!(close, "{pixel:?} is not {wanted}");
        }
        Ok(())
    }

    /// The dither noise uses the rows OpenGL ES reads, from the bottom for a
    /// nested window and from the top for a DRM display.
    #[test]
    #[ignore = "needs a graphics card"]
    fn dither_noise_uses_the_opengl_es_rows() -> anyhow::Result<()> {
        let mut vk = Vulkan::new(None)?;
        let grey = [128u8, 128, 128, 255].repeat(16);
        let picture = vk.import_memory(&grey, Fourcc::Abgr8888, (4, 4).into(), false)?;
        let size = Size::from((4, 4));
        let whole = [Rectangle::from_size((4, 4).into())];
        let noise = |x: f32, y: f32| {
            let a = (x * 0.06711056 + y * 0.00583715).fract();
            (52.982_918 * a).fract() - 0.5
        };
        for (sign, offset) in [(-1, 4), (1, 0)] {
            let mut out = vk.canvas(Fourcc::Abgr8888, (4, 4).into())?;
            let place = Place {
                src: Rectangle::from_size((4.0, 4.0).into()),
                dst: whole[0],
                damage: &whole,
                transform: Transform::Normal,
                alpha: 0.8,
            };
            let fx = Fx {
                shape: Shape {
                    rect: whole[0],
                    radius: 0.0,
                    rows: Rows { sign, offset },
                },
                space: None,
                dither: 1.0,
            };
            let mut frame = vk.render(&mut out, size, Transform::Normal)?;
            frame.texture(
                (Op::Rounded, false, Mix::Replace),
                &picture,
                &place,
                Some(&fx),
            );
            let _ = frame.finish()?;
            let pixels = vk.pixels(&out, Rectangle::from_size((4, 4).into()))?;
            let mut off = 0;
            for y in 0..4 {
                for x in 0..4 {
                    let pixel = &pixels[4 * (y * 4 + x)..4 * (y * 4 + x) + 4];
                    let row = if sign < 0 {
                        4.0 - (y as f32 + 0.5)
                    } else {
                        y as f32 + 0.5
                    };
                    let n = noise(x as f32 + 0.5, row);
                    let wanted = (128.0 * 0.8 + n * 0.8 + 0.5).floor() as u8;
                    assert_eq!(pixel[3], 204);
                    assert!(
                        pixel[0].abs_diff(wanted) <= 1,
                        "sign {sign} pixel {x},{y}: {pixel:?} is not {wanted}"
                    );
                    off += usize::from(pixel[0] != wanted);
                }
            }
            assert!(off <= 1, "sign {sign}: {off} pixels round differently");
        }
        Ok(())
    }
}
