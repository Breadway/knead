# Experimental Vulkan renderer

`KNEAD_RENDERER=vulkan` draws nested windows, hidden desktops and real screens
with Vulkan. OpenGL ES stays the default, and is used as a fallback when a
Vulkan device or screen cannot be set up. Real screens, with night light, were
previously OpenGL ES only; they now try Vulkan when asked and fall back to
OpenGL ES on failure. The nodrm screen path and the hidden path share the same
`Gfx` scene and `copy` code as nested windows.

It needs Vulkan 1.3, and the extensions listed in `vulkan/gpu.rs`. Nested
windows need a Wayland desktop around Knead; real screens use the DRM device
and its render node directly. If something is missing Knead says so and falls
back to OpenGL ES for screens and hidden desktops.

- `gfx.rs` is what the scene asks of either renderer. Elements, damage and
  opaque regions are the same code for both.
- `vulkan.rs` is a Smithay `Renderer`. Draws are kept until the picture has to
  be read, for a blur, or is done. A frame is one submission.
- `vulkan/gpu.rs` has the device, images and memory. Apps' buffers are used
  where they are, with any layout the driver knows. Shared memory is copied
  only where it changed.
- `vulkan/window.rs` has the swapchain, with the age of each picture so that
  only the damage is drawn, and tells the desktop outside what changed.
- `vulkan/nested.rs` is the window. Smithay's winit backend starts EGL for
  every window. The context is dropped at once, but its libraries stay loaded.

Fences of apps' buffers are taken from and given back to the kernel
(`DMA_BUF_IOCTL_EXPORT_SYNC_FILE` and `IMPORT_SYNC_FILE`, Linux 6.0). Explicit
sync is not offered by Knead with either renderer.

The shaders do the same sums as `shaders.rs` and `blur.rs`. They are kept
compiled, so that a build needs no shader compiler. After a change:

```sh
cd crates/knead-render/src/vulkan
g="glslc --target-env=vulkan1.3 -O"
$g quad.vert -o vertex.spv; $g quad.frag -o picture.spv; $g -DSHAPE quad.frag -o shape.spv
$g -DMERGED quad.frag -o merged.spv
```

This test needs a graphics card, but no display:

```sh
cargo test -p knead-render vulkan -- --ignored
```

It uses ash (MIT or Apache-2.0) and libc (MIT or Apache-2.0). No code was taken
from another renderer.
