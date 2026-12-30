//! The device, and the pictures and memory that belong to it.

use std::{
    ffi::CStr,
    fmt,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed},
    },
};

use ash::{ext, khr, vk};
use smithay::{
    backend::{
        allocator::{
            Buffer as _, Format, Fourcc, Modifier,
            dmabuf::{Dmabuf, WeakDmabuf},
            format::{FormatSet, has_alpha},
        },
        renderer::Texture,
    },
    utils::{Buffer, Size},
};

#[derive(Debug)]
pub enum Error {
    Vulkan(vk::Result),
    Buffer(smithay::wayland::shm::BufferAccessError),
    Cannot(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vulkan(result) => write!(f, "Vulkan: {result}"),
            Self::Buffer(error) => write!(f, "an app's buffer: {error}"),
            Self::Cannot(what) => write!(f, "Vulkan cannot {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<vk::Result> for Error {
    fn from(result: vk::Result) -> Self {
        Self::Vulkan(result)
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

const NEEDED: [&CStr; 8] = [
    khr::swapchain::NAME,
    khr::push_descriptor::NAME,
    khr::external_memory_fd::NAME,
    khr::external_semaphore_fd::NAME,
    khr::incremental_present::NAME,
    ext::external_memory_dma_buf::NAME,
    ext::image_drm_format_modifier::NAME,
    ext::queue_family_foreign::NAME,
];

const FORMATS: [(Fourcc, vk::Format); 10] = [
    (Fourcc::Abgr8888, vk::Format::R8G8B8A8_UNORM),
    (Fourcc::Xbgr8888, vk::Format::R8G8B8A8_UNORM),
    (Fourcc::Argb8888, vk::Format::B8G8R8A8_UNORM),
    (Fourcc::Xrgb8888, vk::Format::B8G8R8A8_UNORM),
    (Fourcc::Abgr2101010, vk::Format::A2B10G10R10_UNORM_PACK32),
    (Fourcc::Xbgr2101010, vk::Format::A2B10G10R10_UNORM_PACK32),
    (Fourcc::Argb2101010, vk::Format::A2R10G10B10_UNORM_PACK32),
    (Fourcc::Xrgb2101010, vk::Format::A2R10G10B10_UNORM_PACK32),
    (Fourcc::Abgr16161616f, vk::Format::R16G16B16A16_SFLOAT),
    (Fourcc::Xbgr16161616f, vk::Format::R16G16B16A16_SFLOAT),
];

/// What apps can put in shared memory, the same as with OpenGL ES 3.
pub const SHARED: [Fourcc; 8] = [
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr2101010,
    Fourcc::Xbgr2101010,
    Fourcc::Abgr16161616f,
    Fourcc::Xbgr16161616f,
];

pub fn format_of(code: Fourcc) -> Result<vk::Format> {
    let found = FORMATS.iter().find(|(c, _)| *c == code);
    found
        .map(|(_, f)| *f)
        .ok_or(Error::Cannot("use this pixel format"))
}

pub fn bytes_per_pixel(format: vk::Format) -> usize {
    match format {
        vk::Format::R16G16B16A16_SFLOAT => 8,
        _ => 4,
    }
}

/// Something the GPU may still be using.
enum Old {
    Image(vk::Image, vk::ImageView, vk::DeviceMemory),
    Buffer(vk::Buffer, vk::DeviceMemory),
}

pub struct Gpu {
    // Unloads the library, so it goes last.
    pub device: ash::Device,
    pub push: khr::push_descriptor::Device,
    pub memory_fd: khr::external_memory_fd::Device,
    pub semaphore_fd: khr::external_semaphore_fd::Device,
    pub instance: ash::Instance,
    pub entry: ash::Entry,
    pub physical: vk::PhysicalDevice,
    pub queue: vk::Queue,
    pub family: u32,
    pub nanoseconds: f64,
    memory: vk::PhysicalDeviceMemoryProperties,
    /// Counts finished submissions.
    pub timeline: vk::Semaphore,
    /// The number of the last submission.
    pub sent: AtomicU64,
    old: Mutex<Vec<(u64, Old)>>,
}

impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gpu").finish_non_exhaustive()
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: nothing else refers to the device any more.
        unsafe {
            let _ = self.device.device_wait_idle();
            for (_, old) in self.old.get_mut().unwrap().drain(..) {
                old.free(&self.device);
            }
            self.device.destroy_semaphore(self.timeline, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

impl Old {
    /// # Safety
    /// The GPU must be done with it.
    unsafe fn free(self, device: &ash::Device) {
        unsafe {
            match self {
                Self::Image(image, view, memory) => {
                    device.destroy_image_view(view, None);
                    // The images of a swapchain belong to it.
                    if memory != vk::DeviceMemory::null() {
                        device.destroy_image(image, None);
                        device.free_memory(memory, None);
                    }
                }
                Self::Buffer(buffer, memory) => {
                    device.destroy_buffer(buffer, None);
                    device.free_memory(memory, None);
                }
            }
        }
    }
}

fn node_of(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Option<u64> {
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut all = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
    // SAFETY: the device belongs to the instance.
    unsafe { instance.get_physical_device_properties2(physical, &mut all) };
    let (major, minor) = (drm.render_major as u32, drm.render_minor as u32);
    (drm.has_render == vk::TRUE).then(|| libc::makedev(major, minor))
}

impl Gpu {
    /// `node` is the render node to use, if that is known.
    pub fn open(node: Option<u64>) -> anyhow::Result<Arc<Self>> {
        use anyhow::Context;
        // SAFETY: the usual calls to start Vulkan. Everything made here is
        // kept in `Gpu`, which lets go of it in the right order. What a
        // failure half way leaves behind ends with the process.
        unsafe {
            let entry = ash::Entry::load().context("no Vulkan")?;
            let app = vk::ApplicationInfo::default()
                .application_name(c"knead")
                .api_version(vk::API_VERSION_1_3);
            let surfaces = [khr::surface::NAME, khr::wayland_surface::NAME].map(CStr::as_ptr);
            let info = vk::InstanceCreateInfo::default()
                .application_info(&app)
                .enabled_extension_names(&surfaces);
            let instance = entry.create_instance(&info, None)?;
            let fits = |p: &vk::PhysicalDevice| {
                let new =
                    instance.get_physical_device_properties(*p).api_version >= vk::API_VERSION_1_3;
                let has = instance.enumerate_device_extension_properties(*p);
                let has = has.unwrap_or_default();
                let known = |n: &&CStr| {
                    has.iter()
                        .any(|e| e.extension_name_as_c_str().is_ok_and(|e| e == *n))
                };
                new && NEEDED.iter().all(|n| known(n))
            };
            let mut found = instance.enumerate_physical_devices()?;
            found.retain(fits);
            let physical = found
                .iter()
                .find(|p| node.is_some() && node_of(&instance, **p) == node)
                .or(found.first())
                .copied()
                .context("no graphics card has the Vulkan that Knead needs")?;
            let family = instance
                .get_physical_device_queue_family_properties(physical)
                .iter()
                .position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .context("no graphics queue")? as u32;
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&[1.0])];
            let names = NEEDED.map(CStr::as_ptr);
            let mut new12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
            let mut new13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true);
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names)
                .push_next(&mut new12)
                .push_next(&mut new13);
            let device = instance.create_device(physical, &info, None)?;
            let mut kind =
                vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
            let properties = instance.get_physical_device_properties(physical);
            tracing::info!(
                name = ?properties.device_name_as_c_str().unwrap_or_default(),
                "drawing with Vulkan"
            );
            Ok(Arc::new(Self {
                push: khr::push_descriptor::Device::new(&instance, &device),
                memory_fd: khr::external_memory_fd::Device::new(&instance, &device),
                semaphore_fd: khr::external_semaphore_fd::Device::new(&instance, &device),
                queue: device.get_device_queue(family, 0),
                family,
                nanoseconds: f64::from(properties.limits.timestamp_period),
                memory: instance.get_physical_device_memory_properties(physical),
                timeline: device.create_semaphore(&info, None)?,
                sent: AtomicU64::new(0),
                old: Mutex::default(),
                device,
                physical,
                instance,
                entry,
            }))
        }
    }

    pub fn node(&self) -> Option<u64> {
        node_of(&self.instance, self.physical)
    }

    /// The number of the last submission that is done.
    pub fn done(&self) -> u64 {
        // SAFETY: the semaphore is ours.
        unsafe { self.device.get_semaphore_counter_value(self.timeline) }.unwrap_or(0)
    }

    pub fn wait(&self, number: u64) -> Result<()> {
        let (semaphores, values) = ([self.timeline], [number]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        // SAFETY: as above.
        Ok(unsafe { self.device.wait_semaphores(&info, u64::MAX) }?)
    }

    fn discard(&self, old: Old) {
        // Whatever is being recorded holds on to what it uses until it is
        // sent, so only what was sent already can still need this.
        let after = self.sent.load(Relaxed);
        self.old.lock().unwrap().push((after, old));
    }

    pub fn sweep(&self, done: u64) {
        self.old
            .lock()
            .unwrap()
            .extract_if(.., |(after, _)| *after <= done)
            // SAFETY: the last submission that could use it is done.
            .for_each(|(_, old)| unsafe { old.free(&self.device) });
    }

    fn allocate(
        &self,
        needs: vk::MemoryRequirements,
        wanted: vk::MemoryPropertyFlags,
        next: &mut vk::MemoryDedicatedAllocateInfo,
        import: Option<OwnedFd>,
    ) -> Result<vk::DeviceMemory> {
        let types = self.memory.memory_types_as_slice();
        let index = (0..types.len())
            .filter(|i| needs.memory_type_bits & (1 << i) != 0)
            .find(|i| types[*i].property_flags.contains(wanted))
            .ok_or(Error::Cannot("find memory for this"))?;
        let mut info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(index as u32)
            .push_next(next);
        // SAFETY: a valid request. Vulkan owns the descriptor if it worked.
        unsafe {
            let Some(fd) = import else {
                return Ok(self.device.allocate_memory(&info, None)?);
            };
            let fd = fd.into_raw_fd();
            let mut from = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
                .fd(fd);
            info = info.push_next(&mut from);
            let made = self.device.allocate_memory(&info, None);
            if made.is_err() {
                drop(OwnedFd::from_raw_fd(fd));
            }
            Ok(made?)
        }
    }

    /// The formats and layouts that can be shared with other programs.
    pub fn formats(&self, wanted: vk::FormatFeatureFlags) -> FormatSet {
        let mut all = Vec::new();
        for (code, format) in FORMATS {
            // SAFETY: asks for the count, and then for that many.
            let found = unsafe {
                let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
                let mut about = vk::FormatProperties2::default().push_next(&mut list);
                let ask = &self.instance;
                ask.get_physical_device_format_properties2(self.physical, format, &mut about);
                let mut found = vec![Default::default(); list.drm_format_modifier_count as usize];
                let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
                    .drm_format_modifier_properties(&mut found);
                let mut about = vk::FormatProperties2::default().push_next(&mut list);
                ask.get_physical_device_format_properties2(self.physical, format, &mut about);
                found
            };
            all.extend(
                found
                    .iter()
                    .filter(|m| m.drm_format_modifier_tiling_features.contains(wanted))
                    .map(|m| Format {
                        code,
                        modifier: Modifier::from(m.drm_format_modifier),
                    }),
            );
        }
        all.into_iter().collect()
    }
}

/// Memory that both sides can reach.
pub struct Memory {
    gpu: Arc<Gpu>,
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pub at: *mut u8,
    pub size: usize,
}

impl fmt::Debug for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Memory").field("size", &self.size).finish()
    }
}

impl Memory {
    /// With `read`, in the kind of memory the CPU can read quickly.
    pub fn new(gpu: &Arc<Gpu>, size: usize, read: bool) -> Result<Self> {
        use vk::MemoryPropertyFlags as P;
        let usage = if read {
            vk::BufferUsageFlags::TRANSFER_DST
        } else {
            vk::BufferUsageFlags::TRANSFER_SRC
        };
        let mut wanted = P::HOST_VISIBLE | P::HOST_COHERENT;
        if read {
            wanted |= P::HOST_CACHED;
        }
        let info = vk::BufferCreateInfo::default()
            .size(size as u64)
            .usage(usage);
        // SAFETY: a new buffer with memory of its own, mapped until it goes.
        unsafe {
            let buffer = gpu.device.create_buffer(&info, None)?;
            let needs = gpu.device.get_buffer_memory_requirements(buffer);
            let mut own = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let made = gpu.allocate(needs, wanted, &mut own, None);
            let memory = made.inspect_err(|_| gpu.device.destroy_buffer(buffer, None))?;
            let mut this = Self {
                gpu: gpu.clone(),
                buffer,
                memory,
                at: std::ptr::null_mut(),
                size,
            };
            gpu.device.bind_buffer_memory(buffer, memory, 0)?;
            let whole = vk::WHOLE_SIZE;
            this.at = gpu
                .device
                .map_memory(memory, 0, whole, vk::MemoryMapFlags::empty())?
                .cast();
            Ok(this)
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.gpu.discard(Old::Buffer(self.buffer, self.memory));
    }
}

/// An app's buffer.
#[derive(Debug)]
pub struct Shared {
    pub buffer: WeakDmabuf,
    /// Set when the app may have drawn since we last looked.
    pub fresh: AtomicBool,
}

#[derive(Debug)]
pub struct Image {
    gpu: Arc<Gpu>,
    pub image: vk::Image,
    pub view: vk::ImageView,
    memory: vk::DeviceMemory,
    pub format: vk::Format,
    code: Fourcc,
    pub size: vk::Extent2D,
    pub upside_down: bool,
    pub shared: Option<Shared>,
    /// One of the pictures of a window.
    pub shown: bool,
    layout: AtomicI32,
}

#[derive(Debug, Clone)]
pub struct VkTexture(pub Arc<Image>);

impl Texture for VkTexture {
    fn size(&self) -> Size<i32, Buffer> {
        (self.0.size.width as i32, self.0.size.height as i32).into()
    }

    fn width(&self) -> u32 {
        self.0.size.width
    }

    fn height(&self) -> u32 {
        self.0.size.height
    }

    fn format(&self) -> Option<Fourcc> {
        Some(self.0.code)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let old = Old::Image(self.image, self.view, self.memory);
        self.gpu.discard(old);
    }
}

const WHOLE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

pub const LAYER: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

fn view(gpu: &Gpu, image: vk::Image, format: vk::Format, opaque: bool) -> Result<vk::ImageView> {
    let mut parts = vk::ComponentMapping::default();
    if opaque {
        parts.a = vk::ComponentSwizzle::ONE;
    }
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .components(parts)
        .subresource_range(WHOLE);
    // SAFETY: the image was just made with this format.
    Ok(unsafe { gpu.device.create_image_view(&info, None) }?)
}

impl VkTexture {
    pub fn new(
        gpu: &Arc<Gpu>,
        code: Fourcc,
        (width, height): (u32, u32),
        usage: vk::ImageUsageFlags,
    ) -> Result<Self> {
        let format = format_of(code)?;
        let info = image_info(format, width, height).usage(usage);
        // SAFETY: a new image with memory of its own.
        unsafe {
            let image = gpu.device.create_image(&info, None)?;
            let needs = gpu.device.get_image_memory_requirements(image);
            let mut own = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let wanted = vk::MemoryPropertyFlags::DEVICE_LOCAL;
            let memory = gpu.allocate(needs, wanted, &mut own, None);
            Self::finish(gpu, image, memory, code, &info)
        }
    }

    /// # Safety
    /// `image` must be new, and `memory` must be right for it.
    unsafe fn finish(
        gpu: &Arc<Gpu>,
        image: vk::Image,
        memory: Result<vk::DeviceMemory>,
        code: Fourcc,
        info: &vk::ImageCreateInfo,
    ) -> Result<Self> {
        let (format, vk::Extent3D { width, height, .. }) = (info.format, info.extent);
        // What is drawn on may not have its parts rearranged.
        let drawn = info.usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT);
        unsafe {
            let memory = memory.inspect_err(|_| gpu.device.destroy_image(image, None))?;
            let made = gpu.device.bind_image_memory(image, memory, 0);
            let made = made
                .map_err(Error::from)
                .and_then(|()| view(gpu, image, format, !drawn && !has_alpha(code)));
            let view = made.inspect_err(|_| {
                gpu.device.destroy_image(image, None);
                gpu.device.free_memory(memory, None);
            })?;
            Ok(Self(Arc::new(Image {
                gpu: gpu.clone(),
                image,
                view,
                memory,
                format,
                code,
                size: vk::Extent2D { width, height },
                upside_down: false,
                shared: None,
                shown: false,
                layout: AtomicI32::new(vk::ImageLayout::UNDEFINED.as_raw()),
            })))
        }
    }

    /// One picture of a window, which keeps the image itself.
    pub fn shown(
        gpu: &Arc<Gpu>,
        image: vk::Image,
        format: vk::Format,
        size: vk::Extent2D,
    ) -> Result<Self> {
        let code = FORMATS.iter().find(|(_, f)| *f == format);
        let code = code.ok_or(Error::Cannot("draw in this format"))?.0;
        Ok(Self(Arc::new(Image {
            gpu: gpu.clone(),
            image,
            view: view(gpu, image, format, false)?,
            memory: vk::DeviceMemory::null(),
            format,
            code,
            size,
            upside_down: false,
            shared: None,
            shown: true,
            layout: AtomicI32::new(vk::ImageLayout::UNDEFINED.as_raw()),
        })))
    }

    /// Use an app's buffer where it is.
    pub fn import(gpu: &Arc<Gpu>, buffer: &Dmabuf, usage: vk::ImageUsageFlags) -> Result<Self> {
        let Format { code, modifier } = buffer.format();
        let format = format_of(code)?;
        let (width, height) = (buffer.width(), buffer.height());
        let fds: Vec<_> = buffer.handles().collect();
        let same = |fd: &std::os::fd::BorrowedFd| {
            // SAFETY: only reads about open descriptors.
            let about = |fd: i32| unsafe {
                let mut stat = std::mem::zeroed::<libc::stat>();
                (libc::fstat(fd, &mut stat) == 0).then_some((stat.st_dev, stat.st_ino))
            };
            about(fd.as_raw_fd()).is_some() && about(fd.as_raw_fd()) == about(fds[0].as_raw_fd())
        };
        if modifier == Modifier::Invalid || !fds.iter().all(same) {
            return Err(Error::Cannot("read a buffer laid out like this"));
        }
        let planes: Vec<_> = buffer
            .offsets()
            .zip(buffer.strides())
            .map(|(offset, stride)| vk::SubresourceLayout {
                offset: offset.into(),
                row_pitch: stride.into(),
                ..Default::default()
            })
            .collect();
        let kind = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        let mut layout = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(modifier.into())
            .plane_layouts(&planes);
        let mut outside = vk::ExternalMemoryImageCreateInfo::default().handle_types(kind);
        let info = image_info(format, width, height)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .push_next(&mut layout)
            .push_next(&mut outside);
        let fd = fds[0].try_clone_to_owned();
        let fd = fd.map_err(|_| Error::Cannot("keep an app's buffer open"))?;
        // SAFETY: the driver checks the layout against the format. The memory
        // is only used if it is as large as the image needs.
        let made = unsafe {
            let mut about = vk::MemoryFdPropertiesKHR::default();
            gpu.memory_fd
                .get_memory_fd_properties(kind, fd.as_raw_fd(), &mut about)?;
            let size = libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END);
            libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_SET);
            let image = gpu.device.create_image(&info, None)?;
            let mut needs = gpu.device.get_image_memory_requirements(image);
            needs.memory_type_bits &= about.memory_type_bits;
            let memory = if u64::try_from(size).is_ok_and(|size| size >= needs.size) {
                let mut own = vk::MemoryDedicatedAllocateInfo::default().image(image);
                let any = vk::MemoryPropertyFlags::empty();
                gpu.allocate(needs, any, &mut own, Some(fd))
            } else {
                Err(Error::Cannot("use a buffer smaller than its picture"))
            };
            Self::finish(gpu, image, memory, code, &info)?
        };
        let mut image = Arc::into_inner(made.0).expect("just made");
        image.upside_down = buffer.y_inverted();
        image.shared = Some(Shared {
            buffer: buffer.weak(),
            fresh: AtomicBool::new(true),
        });
        // Whoever made it keeps it like this.
        *image.layout.get_mut() = vk::ImageLayout::GENERAL.as_raw();
        Ok(Self(Arc::new(image)))
    }

    pub fn has_alpha(&self) -> bool {
        has_alpha(self.0.code)
    }
}

fn image_info(format: vk::Format, width: u32, height: u32) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
}

fn use_of(layout: vk::ImageLayout) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
    use vk::{AccessFlags2 as A, ImageLayout as L, PipelineStageFlags2 as S};
    match layout {
        L::SHADER_READ_ONLY_OPTIMAL => (S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ),
        L::COLOR_ATTACHMENT_OPTIMAL => (
            S::COLOR_ATTACHMENT_OUTPUT,
            A::from_raw(A::COLOR_ATTACHMENT_READ.as_raw() | A::COLOR_ATTACHMENT_WRITE.as_raw()),
        ),
        L::TRANSFER_SRC_OPTIMAL => (S::ALL_TRANSFER, A::TRANSFER_READ),
        L::TRANSFER_DST_OPTIMAL => (S::ALL_TRANSFER, A::TRANSFER_WRITE),
        // Waiting for the picture is what comes before these.
        _ => (S::ALL_COMMANDS, A::NONE),
    }
}

impl Image {
    /// What has to happen before it is used in this way, in the order that
    /// commands are recorded.
    pub fn turn(
        &self,
        to: vk::ImageLayout,
        list: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    ) -> bool {
        let from = vk::ImageLayout::from_raw(self.layout.swap(to.as_raw(), Relaxed));
        let reading = to == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        if from == to && reading {
            return false;
        }
        let ((before, wrote), (after, access)) = (use_of(from), use_of(to));
        let mut barrier = vk::ImageMemoryBarrier2::default()
            .image(self.image)
            .old_layout(from)
            .new_layout(to)
            .src_stage_mask(before)
            .src_access_mask(wrote)
            .dst_stage_mask(after)
            .dst_access_mask(access)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(WHOLE);
        if self.shared.is_some() {
            let (ours, theirs) = (self.gpu.family, vk::QUEUE_FAMILY_FOREIGN_EXT);
            if from == vk::ImageLayout::GENERAL {
                (
                    barrier.src_queue_family_index,
                    barrier.dst_queue_family_index,
                ) = (theirs, ours);
            } else if to == vk::ImageLayout::GENERAL {
                (
                    barrier.src_queue_family_index,
                    barrier.dst_queue_family_index,
                ) = (ours, theirs);
            }
        }
        list.push(barrier);
        true
    }
}
