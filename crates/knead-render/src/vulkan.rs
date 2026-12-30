//! Experimental nested compositor. Wgpu is restricted to its native Vulkan
//! backend. Smithay still imports client buffers through EGL. Read common
//! shm formats directly, copy ready linear dma-bufs on the GPU and stage
//! other changed textures through GL readback.

mod dma;
use crate::{blur::Backdrop, colour::clear_to_hdr, scene::Drawable};
use anyhow::{Context, Result, bail, ensure};
use smithay::{
    backend::{
        allocator::{Fourcc, format::has_alpha},
        renderer::{
            ExportMem, Texture as _,
            element::{Element, Id},
            gles::{GlesRenderer, GlesTexture},
            utils::CommitCounter,
        },
        winit::WinitGraphicsBackend,
    },
    reexports::wayland_server::protocol::wl_shm::Format,
    utils::{Physical, Rectangle, Size},
    wayland::shm::with_buffer_contents,
};
use std::collections::HashMap;
use wgpu::*;

type Rect = Rectangle<i32, Physical>;
type Window = WinitGraphicsBackend<GlesRenderer>;
const SDR: TextureFormat = TextureFormat::Bgra8Unorm;
const HDR: TextureFormat = TextureFormat::Rgba16Float;

#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(crate) struct Params {
    pub dst: [f32; 4],
    pub src: [f32; 4],
    pub rect: [f32; 4],
    pub colour: [f32; 4],
    pub style: [f32; 4],
    pub extra: [f32; 4],
    pub join: [f32; 4],
    pub screen: [f32; 4],
}

impl Params {
    pub fn new(dst: Rect, alpha: f32, hdr: bool) -> Self {
        let dst = [
            dst.loc.x as f32,
            dst.loc.y as f32,
            dst.size.w as f32,
            dst.size.h as f32,
        ];
        Self {
            dst,
            src: dst,
            rect: dst,
            colour: [0.; 4],
            style: [0., 0., alpha, if hdr { 0. } else { -1. }],
            extra: [0.; 4],
            join: [0.; 4],
            screen: [0.; 4],
        }
    }
}

pub(crate) enum Source<'a> {
    Texture(
        &'a GlesTexture,
        Option<&'a smithay::backend::renderer::utils::Buffer>,
    ),
    Pixels(&'a [u8]),
    Solid,
    Blur(&'a Backdrop),
}

#[derive(Clone)]
struct Image {
    texture: Texture,
    view: TextureView,
    group: BindGroup,
}

struct Gpu {
    device: Device,
    queue: Queue,
    bindings: BindGroupLayout,
    sampler: Sampler,
    sdr: RenderPipeline,
    hdr: RenderPipeline,
}

impl Gpu {
    fn new(adapter: &Adapter) -> Result<Self> {
        let timestamps = Features::TIMESTAMP_QUERY | Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        let (device, queue) = dma::open(
            adapter,
            DeviceDescriptor {
                required_features: Features::IMMEDIATES | (adapter.features() & timestamps),
                required_limits: Limits {
                    max_immediate_size: 128,
                    ..Default::default()
                },
                ..Default::default()
            },
        )?;
        let entry = |binding, ty| BindGroupLayoutEntry {
            binding,
            ty,
            visibility: ShaderStages::FRAGMENT,
            count: None,
        };
        let bindings = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(
                    0,
                    BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(1, BindingType::Sampler(SamplerBindingType::Filtering)),
            ],
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 128,
        });
        let module = device.create_shader_module(include_wgsl!("vulkan.wgsl"));
        let pipeline = |format| {
            device.create_render_pipeline(&RenderPipelineDescriptor {
                label: None,
                layout: Some(&layout),
                vertex: VertexState {
                    module: &module,
                    entry_point: None,
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: PrimitiveState {
                    topology: PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
                fragment: Some(FragmentState {
                    module: &module,
                    entry_point: None,
                    compilation_options: Default::default(),
                    targets: &[Some(ColorTargetState {
                        format,
                        blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                }),
            })
        };
        let (sdr, hdr) = (pipeline(SDR), pipeline(HDR));
        Ok(Self {
            device,
            queue,
            bindings,
            sampler,
            sdr,
            hdr,
        })
    }

    fn image(&self, w: u32, h: u32, format: TextureFormat) -> Image {
        let texture = self.device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_DST
                | TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let group = self.device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &self.bindings,
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(&view),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        Image {
            texture,
            view,
            group,
        }
    }

    fn upload(&self, w: u32, h: u32, bytes: &[u8]) -> Result<Image> {
        self.write(w, h, TextureFormat::Rgba8Unorm, bytes)
    }

    fn shm(
        &self,
        buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
        t: &GlesTexture,
    ) -> Option<Image> {
        let (w, h) = (t.width(), t.height());
        if w == 0 || h == 0 || w.max(h) > self.device.limits().max_texture_dimension_2d {
            return None;
        }
        let (format, bytes) = with_buffer_contents(buffer, |ptr, len, data| {
            let format = match data.format {
                Format::Argb8888 | Format::Xrgb8888 => SDR,
                Format::Abgr8888 | Format::Xbgr8888 => TextureFormat::Rgba8Unorm,
                _ => return None,
            };
            let row = w as usize * 4;
            let stride = usize::try_from(data.stride).ok()?;
            let offset = usize::try_from(data.offset).ok()?;
            let rows = h as usize;
            if stride < row
                || offset
                    .checked_add((rows - 1).checked_mul(stride)?)?
                    .checked_add(row)?
                    > len
            {
                return None;
            }
            let mut bytes = vec![0; row.checked_mul(rows)?];
            for (y, out) in bytes.chunks_exact_mut(row).enumerate() {
                // SAFETY: each row is within the pool bounds checked above.
                // Do not create a Rust slice over client-mutable memory.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        ptr.add(offset + y * stride),
                        out.as_mut_ptr(),
                        row,
                    );
                }
            }
            Some((format, bytes))
        })
        .ok()??;
        self.write(w, h, format, &bytes).ok()
    }

    fn write(&self, w: u32, h: u32, format: TextureFormat, bytes: &[u8]) -> Result<Image> {
        ensure!(
            w > 0
                && h > 0
                && w.max(h) <= self.device.limits().max_texture_dimension_2d
                && bytes.len() >= w as usize * h as usize * 4,
            "invalid Vulkan upload dimensions"
        );
        let image = self.image(w, h, format);
        self.queue.write_texture(
            image.texture.as_image_copy(),
            bytes,
            TexelCopyBufferLayout {
                bytes_per_row: Some(4 * w),
                ..Default::default()
            },
            image.texture.size(),
        );
        Ok(image)
    }

    fn pass(
        &self,
        encoder: &mut CommandEncoder,
        target: &TextureView,
        clear: Option<[f32; 4]>,
        layers: &[(Params, Image)],
    ) {
        let load = clear.map_or(LoadOp::Load, |[r, g, b, a]| {
            LoadOp::Clear(Color {
                r: r.into(),
                g: g.into(),
                b: b.into(),
                a: a.into(),
            })
        });
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            color_attachments: &[Some(RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load,
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let tex = target.texture();
        pass.set_pipeline(if tex.format() == HDR {
            &self.hdr
        } else {
            &self.sdr
        });
        for (params, image) in layers {
            let mut p = *params;
            p.screen[0] = tex.width() as f32;
            p.screen[1] = tex.height() as f32;
            pass.set_immediates(0, bytemuck::bytes_of(&p));
            pass.set_bind_group(0, &image.group, &[]);
            pass.draw(0..4, 0..1);
        }
    }

    fn blur(
        &self,
        encoder: &mut CommandEncoder,
        scene: &Image,
        b: &Backdrop,
        levels: &mut Vec<Image>,
        previous: Option<Image>,
    ) -> Image {
        let n = b.blur.passes.clamp(1, 5);
        let size = |level: usize| {
            let by = 2u32 << level;
            (
                (b.area.size.w as u32).div_ceil(by),
                (b.area.size.h as u32).div_ceil(by),
            )
        };
        // Reuse the downsample chain on the way up. Only the last pass
        // goes to a window's own image. Its neighbours share the scratch.
        let format = scene.texture.format();
        let fits = |image: &Image, w: u32, h: u32| {
            let t = &image.texture;
            t.format() == format
                && t.width() >= w
                && t.height() >= h
                && t.width() <= w * 2 + 64
                && t.height() <= h * 2 + 64
        };
        let reserve =
            |w: u32, h: u32| self.image(w.next_multiple_of(64), h.next_multiple_of(64), format);
        let (w, h) = size(0);
        let result = previous
            .filter(|t| fits(t, w, h))
            .unwrap_or_else(|| reserve(w, h));
        let mut from = scene.clone();
        let mut used = [0.; 4];
        for (step, level) in (0..=n).chain((0..n).rev()).enumerate() {
            let (w, h) = size(level);
            let to = if step == 2 * n {
                result.clone()
            } else {
                if levels.len() == level {
                    levels.push(reserve(w, h));
                } else if !fits(&levels[level], w, h) {
                    levels[level] = reserve(w, h);
                }
                levels[level].clone()
            };
            let mut p = Params::new(Rect::from_size((w as i32, h as i32).into()), 1., false);
            if from.texture == scene.texture {
                p.src = Params::new(b.area, 1., false).dst;
            } else {
                p.src = used;
                p.style[0] = if step <= n { 5. } else { 6. };
                p.extra[0] = (b.blur.size * 0.5).clamp(0.5, 8.) as f32;
            }
            self.pass(encoder, &to.view, Some([0.; 4]), &[(p, from)]);
            used = p.dst;
            from = to;
        }
        from
    }
}

#[derive(Clone, PartialEq)]
struct Stamp(Id, CommitCounter, Params);

struct Upload {
    texture: GlesTexture,
    commit: CommitCounter,
    image: Image,
}
struct BlurCache {
    clear: [f32; 4],
    behind: Vec<Stamp>,
    area: Rect,
    blur: crate::Blur,
    image: Image,
}

#[derive(Default)]
struct Cache {
    made: u64,
    textures: HashMap<Id, Upload>,
    blurs: HashMap<Id, BlurCache>,
    levels: Vec<Image>,
}

pub(crate) struct Vulkan {
    surface: Surface<'static>,
    config: SurfaceConfiguration,
    gpu: Gpu,
    scene: Option<Image>,
    dummy: Image,
    cache: Cache,
    timer: Option<Timer>,
}

impl Vulkan {
    /// # Safety
    /// The window and its display must outlive the returned renderer.
    pub unsafe fn new(window: &Window) -> Result<Self> {
        let instance = Instance::new(InstanceDescriptor {
            backends: Backends::VULKAN,
            ..InstanceDescriptor::new_without_display_handle()
        });
        // SAFETY: Nested drops this surface before its WinitGraphicsBackend.
        let surface = unsafe {
            instance.create_surface_unsafe(SurfaceTargetUnsafe::from_display_and_window(
                &window.window(),
                &window.window(),
            )?)?
        };
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        tracing::info!(adapter=?adapter.get_info(),"nested Vulkan renderer");
        let mut config = surface
            .get_default_config(&adapter, 1, 1)
            .context("no Vulkan surface configuration")?;
        ensure!(
            surface.get_capabilities(&adapter).formats.contains(&SDR),
            "need a BGRA8 Vulkan surface"
        );
        config.format = SDR;
        if surface
            .get_capabilities(&adapter)
            .usages
            .contains(TextureUsages::COPY_DST)
        {
            config.usage |= TextureUsages::COPY_DST;
        }
        config.present_mode = PresentMode::AutoNoVsync;
        let gpu = Gpu::new(&adapter)?;
        let dummy = gpu.upload(1, 1, &[255; 4])?;
        let timer = Timer::new(&gpu);
        Ok(Self {
            surface,
            config,
            gpu,
            scene: None,
            dummy,
            cache: Cache::default(),
            timer,
        })
    }

    pub fn times(&mut self) -> Option<(f64, f64)> {
        self.timer.as_mut().map(Timer::take)
    }

    pub fn invalidate(&mut self) {
        // An abandoned encoder may contain the only copy of a new texture.
        self.cache = Cache {
            made: self.cache.made,
            ..Default::default()
        };
    }

    pub fn blurs(&self) -> u64 {
        self.cache.made
    }

    pub fn direct(&self) -> bool {
        self.gpu
            .device
            .features()
            .contains(Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF)
    }

    pub fn current(&self, size: Size<i32, Physical>, hdr: bool) -> bool {
        self.scene.as_ref().is_some_and(|s| {
            self.config.width == size.w as u32
                && self.config.height == size.h as u32
                && (s.texture.format() == HDR) == hdr
        })
    }

    pub fn draw(
        &mut self,
        window: &mut Window,
        elements: &[Drawable],
        scale: f64,
        clear: [f32; 4],
        hdr: bool,
        picture: Option<&mut Option<Vec<u8>>>,
    ) -> Result<bool> {
        let size = window.window_size();
        let gpu = &self.gpu;
        if !self.current(size, hdr) {
            self.config.width = size.w as u32;
            self.config.height = size.h as u32;
            self.surface.configure(&gpu.device, &self.config);
            self.scene = Some(gpu.image(
                self.config.width,
                self.config.height,
                if hdr { HDR } else { SDR },
            ));
            self.cache.blurs.clear();
        }
        let scene = self.scene.as_ref().unwrap();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        if let Some(timer) = &self.timer {
            encoder.write_timestamp(&timer.queries, 0);
        }
        let imports = self.cache.compose(
            gpu,
            &self.dummy,
            window.renderer(),
            &mut encoder,
            scene,
            elements,
            scale,
            clear,
        )?;
        let output = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(t) | CurrentSurfaceTexture::Suboptimal(t) => t,
            CurrentSurfaceTexture::Outdated
            | CurrentSurfaceTexture::Timeout
            | CurrentSurfaceTexture::Occluded => {
                self.scene = None;
                window.window().request_redraw();
                bail!("Vulkan surface needs another frame");
            }
            error => bail!("Vulkan acquisition failed: {error:?}"),
        };
        // The SDR scene already has the swapchain format. Only HDR needs
        // another shading pass, unless the window refuses transfer writes.
        if !hdr && self.config.usage.contains(TextureUsages::COPY_DST) {
            encoder.copy_texture_to_texture(
                scene.texture.as_image_copy(),
                output.texture.as_image_copy(),
                scene.texture.size(),
            );
        } else {
            let mut p = Params::new(Rect::from_size(size), 1., false);
            if hdr {
                p.style[0] = 7.;
            }
            gpu.pass(
                &mut encoder,
                &output.texture.create_view(&Default::default()),
                Some([0.; 4]),
                &[(p, scene.clone())],
            );
        }
        let read = picture
            .as_ref()
            .map(|_| readback(gpu, &mut encoder, &scene.texture));
        let timing = self.timer.as_ref().map(|t| t.resolve(gpu, &mut encoder));
        imports.submit(&gpu.queue, encoder);
        window.window().pre_present_notify();
        gpu.queue.present(output);
        if let (Some(timer), Some(buf)) = (&mut self.timer, timing) {
            timer.collect(gpu, buf);
        }
        if let (Some(picture), Some(read)) = (picture, read) {
            *picture = Some(gpu.pixels(read, (0, 0), (size.w, size.h))?);
        }
        Ok(true)
    }

    /// Compose the entire source before cropping so blur can sample both sides
    /// of the capture boundary. Do not disturb the presentation cache.
    pub fn copy(
        &self,
        renderer: &mut GlesRenderer,
        elements: &[Drawable],
        scale: f64,
        clear: [f32; 4],
        region: Rect,
        screen: Size<i32, Physical>,
    ) -> Result<Vec<u8>> {
        let gpu = &self.gpu;
        ensure!(
            !region.is_empty()
                && Rect::from_size(screen).contains_rect(region)
                && screen.w.max(screen.h) as u32 <= gpu.device.limits().max_texture_dimension_2d,
            "invalid Vulkan capture region"
        );
        let target = gpu.image(screen.w as u32, screen.h as u32, SDR);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let imports = Cache::default().compose(
            gpu,
            &self.dummy,
            renderer,
            &mut encoder,
            &target,
            elements,
            scale,
            clear,
        )?;
        let read = readback(gpu, &mut encoder, &target.texture);
        imports.submit(&gpu.queue, encoder);
        gpu.pixels(
            read,
            (region.loc.x, region.loc.y),
            (region.size.w, region.size.h),
        )
    }
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    fn compose(
        &mut self,
        gpu: &Gpu,
        dummy: &Image,
        renderer: &mut GlesRenderer,
        encoder: &mut CommandEncoder,
        scene: &Image,
        elements: &[Drawable],
        scale: f64,
        clear: [f32; 4],
    ) -> Result<dma::Imports> {
        let mut imports = dma::Imports::default();
        let hdr = scene.texture.format() == HDR;
        let mut old = std::mem::take(&mut self.textures);
        let mut blurs = std::mem::take(&mut self.blurs);
        let mut stamps = Vec::new();
        let mut layers = Vec::new();
        let mut load = Some(if hdr { clear_to_hdr(clear) } else { clear });
        for e in elements.iter().rev() {
            let (mut p, source) = e.layer(scale, hdr);
            let id = e.id();
            let commit = e.current_commit();
            let image = match source {
                Source::Solid => dummy.clone(),
                Source::Blur(b) => {
                    let previous = blurs.remove(id);
                    let image = match previous {
                        Some(c)
                            if c.clear == clear
                                && c.area == b.area
                                && c.blur == b.blur
                                && c.behind == stamps =>
                        {
                            c.image
                        }
                        other => {
                            self.made += 1;
                            gpu.pass(encoder, &scene.view, load.take(), &layers);
                            layers.clear();
                            gpu.blur(encoder, scene, b, &mut self.levels, other.map(|c| c.image))
                        }
                    };
                    self.blurs.insert(
                        id.clone(),
                        BlurCache {
                            clear,
                            behind: stamps.clone(),
                            area: b.area,
                            blur: b.blur,
                            image: image.clone(),
                        },
                    );
                    image
                }
                Source::Texture(t, buffer) => {
                    p.screen[3] = u8::from(t.is_y_inverted()) as f32;
                    p.extra[3] = u8::from(t.format().is_some_and(|f| !has_alpha(f))) as f32;
                    let image = if let Some(c) = old
                        .remove(id)
                        .filter(|c| c.commit == commit && c.texture.tex_id() == t.tex_id())
                    {
                        c.image
                    } else if let Some(image) =
                        buffer.and_then(|b| imports.copy(gpu, encoder, b).or_else(|| gpu.shm(b, t)))
                    {
                        image
                    } else {
                        let copy = renderer.copy_texture(
                            t,
                            Rectangle::from_size(t.size()),
                            Fourcc::Abgr8888,
                        )?;
                        gpu.upload(t.width(), t.height(), renderer.map_texture(&copy)?)?
                    };
                    self.textures.insert(
                        id.clone(),
                        Upload {
                            texture: t.clone(),
                            commit,
                            image: image.clone(),
                        },
                    );
                    image
                }
                Source::Pixels(bytes) => gpu.upload(p.src[2] as u32, p.src[3] as u32, bytes)?,
            };
            stamps.push(Stamp(id.clone(), commit, p));
            layers.push((p, image));
        }
        if self.blurs.is_empty() {
            self.levels.clear();
        }
        gpu.pass(encoder, &scene.view, load, &layers);
        Ok(imports)
    }
}

impl Gpu {
    fn pixels(
        &self,
        (buf, stride): (Buffer, usize),
        (x, y): (i32, i32),
        (w, h): (i32, i32),
    ) -> Result<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        buf.map_async(MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(PollType::wait_indefinitely())?;
        rx.recv()??;
        Ok(buf
            .get_mapped_range(..)?
            .chunks_exact(stride)
            .skip(y as usize)
            .take(h as usize)
            .flat_map(|row| row[x as usize * 4..(x + w) as usize * 4].iter().copied())
            .collect())
    }
}

fn buffer(gpu: &Gpu, size: u64, usage: BufferUsages) -> Buffer {
    gpu.device.create_buffer(&BufferDescriptor {
        label: None,
        size,
        usage,
        mapped_at_creation: false,
    })
}

fn readback(gpu: &Gpu, encoder: &mut CommandEncoder, texture: &Texture) -> (Buffer, usize) {
    let stride = (texture.width() * 4).next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
    let buf = buffer(
        gpu,
        u64::from(stride) * u64::from(texture.height()),
        BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    );
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buf,
            layout: TexelCopyBufferLayout {
                bytes_per_row: Some(stride),
                ..Default::default()
            },
        },
        texture.size(),
    );
    (buf, stride as usize)
}

struct Timer {
    queries: QuerySet,
    resolve: Buffer,
    stats: std::sync::Arc<std::sync::Mutex<(f64, f64, u64)>>,
}
impl Timer {
    fn new(gpu: &Gpu) -> Option<Self> {
        if !gpu
            .device
            .features()
            .contains(Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
        {
            return None;
        }
        let queries = gpu.device.create_query_set(&QuerySetDescriptor {
            label: None,
            ty: QueryType::Timestamp,
            count: 2,
        });
        let resolve = buffer(
            gpu,
            16,
            BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC,
        );
        Some(Self {
            queries,
            resolve,
            stats: Default::default(),
        })
    }
    fn resolve(&self, gpu: &Gpu, encoder: &mut CommandEncoder) -> Buffer {
        encoder.write_timestamp(&self.queries, 1);
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        let out = buffer(gpu, 16, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &out, 0, 16);
        out
    }
    fn collect(&self, gpu: &Gpu, buf: Buffer) {
        let stats = self.stats.clone();
        let period = f64::from(gpu.queue.get_timestamp_period());
        buf.clone().map_async(MapMode::Read, .., move |result| {
            if result.is_ok()
                && let Ok(bytes) = buf.get_mapped_range(..)
            {
                let [start, end] = bytemuck::pod_read_unaligned::<[u64; 2]>(&bytes);
                let ms = end.saturating_sub(start) as f64 * period / 1e6;
                let mut stats = stats.lock().unwrap();
                stats.0 += ms;
                stats.1 = stats.1.max(ms);
                stats.2 += 1;
            }
        });
    }
    fn take(&mut self) -> (f64, f64) {
        let (sum, worst, n) = std::mem::take(&mut *self.stats.lock().unwrap());
        (sum / n.max(1) as f64, worst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requires a Vulkan adapter, but no display or DRM master. Exercises the
    /// actual shader, half-float intermediate and padded readback rows.
    #[test]
    #[ignore = "requires a Vulkan adapter"]
    fn mixed_hdr_and_sdr() -> Result<()> {
        let instance = Instance::new(InstanceDescriptor {
            backends: Backends::VULKAN,
            ..InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        let gpu = Gpu::new(&adapter)?;
        let grey = gpu.upload(1, 1, &[128, 128, 128, 255])?;
        let scene = gpu.image(2, 2, HDR);
        let output = gpu.image(2, 2, SDR);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let mut srgb = Params::new(Rect::from_size((1, 2).into()), 1., true);
        srgb.src = [0., 0., 1., 1.];
        let mut pq = srgb;
        pq.dst[0] = 1.;
        pq.rect = pq.dst;
        pq.style[3] = 1.;
        gpu.pass(
            &mut encoder,
            &scene.view,
            Some([0.; 4]),
            &[(srgb, grey.clone()), (pq, grey)],
        );
        let mut encode = Params::new(Rect::from_size((2, 2).into()), 1., false);
        encode.style[0] = 7.;
        gpu.pass(
            &mut encoder,
            &output.view,
            Some([0.; 4]),
            &[(encode, scene)],
        );
        let read = readback(&gpu, &mut encoder, &output.texture);
        gpu.queue.submit([encoder.finish()]);
        let pixels = gpu.pixels(read, (0, 1), (2, 1))?;
        assert_eq!(pixels.len(), 8);
        for (pixel, expected) in pixels.chunks_exact(4).zip([109, 128]) {
            assert_eq!(pixel[3], 255);
            assert!(
                pixel[..3].iter().all(|c| c.abs_diff(expected) <= 1),
                "{pixel:?}"
            );
        }
        Ok(())
    }
}
