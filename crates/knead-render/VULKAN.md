# Experimental nested Vulkan renderer

Use `KNEAD_RENDERER=vulkan` with `scripts/hidden.sh` or `scripts/panel.sh`.
The default remains GLES. The nested renderer requires a Vulkan adapter with
128 bytes of immediate data, a BGRA8 window surface and an EGL context for
Smithay. The selected adapter appears in the log. Initialization errors are
reported rather than benchmarking a fallback by mistake.

`scene/vk.rs` translates the existing scene from front-to-back Smithay elements
to textured and solid rectangles. `vulkan.rs` draws them back to front, in
screen pixels with a top-left origin. A backdrop ends the current pass so it
can sample the scene accumulated so far. Unchanged backdrops are reused.
`vulkan.wgsl` implements the decoration, filtering and colour operations. The
working image is BGRA8 for SDR and linear BT.2020 RGBA16F for forced HDR.
Only the presentation pass encodes linear light to PQ. As with GLES, capture
requests draw an SDR scene. Output damage suppresses idle frames; a changed
frame currently redraws the full scene.

The window and Wayland import machinery still come from Smithay's GLES winit
backend. The Vulkan swapchain presents directly. Common 32-bit shm buffers are
uploaded from the client pool. Other textures, including dma-bufs, need a
readable GLES texture and are staged as RGBA8. This can lose precision and
does not support external-only textures. Native dma-buf import with explicit
ownership and synchronization remains work for a Smithay Vulkan backend.
Pixel copies use Vulkan offscreen rendering and padded buffer readback. Shared
dma-buf destinations and real screens (including night light) use GLES.

The adapter test runs without a display:

```sh
cargo test -p knead-render mixed_hdr_and_sdr -- --ignored
```

The Vulkan implementation uses wgpu (MIT or Apache-2.0), pollster (Apache-2.0
or MIT) and bytemuck (Zlib, Apache-2.0 or MIT). The shader math is ported from
Knead's own `shaders.rs` and `blur.rs`.
