//! Blur behind translucent windows (dual Kawase: shrink a few times, then grow
//! back, sampling a small ring at each step).
//!
//! The result is kept per window and only made again when something behind the
//! window changes, so typing in a translucent terminal does not redo it.

use std::{cell::RefCell, rc::Rc};

use anyhow::{Result, bail};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Offscreen, Texture,
            element::{Element, Id, RenderElement},
            gles::{
                Capability, GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture,
                Uniform, ffi,
            },
            utils::CommitCounter,
        },
    },
    utils::{Buffer, Physical, Rectangle, Scale, Size, Transform, user_data::UserDataMap},
};

use crate::shaders::{Rows, Shape};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blur {
    /// How far each step reaches.
    pub size: f64,
    /// How many times to shrink.
    pub passes: usize,
}

const MAX_PASSES: usize = 5;
/// Textures grow in steps of this, so resizing a window does not make a new
/// one every frame.
const STEP: i32 = 128;

const VERTEX: &str = "#version 300 es
out vec2 uv;
void main() {
    uv = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    gl_Position = vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}";

const SAMPLE: &str = "#version 300 es
precision highp float;
in vec2 uv;
out vec4 result;
uniform sampler2D tex;
uniform vec2 used;
uniform vec2 full;
uniform float reach;
vec4 at(float x, float y) {
    vec2 p = uv * used + vec2(x, y) * reach;
    return texture(tex, clamp(p, vec2(0.5), used - 0.5) / full);
}
";

const DOWN: &str = "void main() {
    result = (at(0.0, 0.0) * 4.0 + at(-1.0, -1.0) + at(1.0, -1.0) + at(-1.0, 1.0) + at(1.0, 1.0)) / 8.0;
}";

const UP: &str = "void main() {
    result = (at(-1.0, 0.0) + at(1.0, 0.0) + at(0.0, -1.0) + at(0.0, 1.0)
        + (at(-0.5, -0.5) + at(0.5, -0.5) + at(-0.5, 0.5) + at(0.5, 0.5)) * 2.0) / 12.0;
}";

struct Pass {
    program: u32,
    used: i32,
    full: i32,
    reach: i32,
}

/// The programs and scratch space every window shares.
pub(crate) struct Pipeline {
    gl: ffi::Gles2,
    down: Pass,
    up: Pass,
    framebuffer: u32,
    levels: Vec<GlesTexture>,
    /// Whether the textures hold linear HDR light rather than sRGB.
    pub hdr: bool,
    /// Blurs made so far.
    pub made: u64,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline").finish_non_exhaustive()
    }
}

pub(crate) type SharedPipeline = Rc<RefCell<Pipeline>>;

type Pixels = Size<i32, Physical>;

fn shrink(size: Pixels, times: usize) -> Pixels {
    let by = 1 << times;
    ((size.w + by - 1) / by, (size.h + by - 1) / by).into()
}

/// Make sure `slot` can hold `size`, without keeping one that is far too big.
fn reserve(
    renderer: &mut GlesRenderer,
    slot: &mut Option<GlesTexture>,
    size: Pixels,
    hdr: bool,
) -> Result<GlesTexture, GlesError> {
    let round = |n: i32| (n.max(1) + STEP - 1) / STEP * STEP;
    let want = (round(size.w), round(size.h));
    if let Some(texture) = slot {
        let have = texture.size();
        let fits = have.w >= size.w && have.h >= size.h;
        if fits && have.w * have.h <= 4 * want.0 * want.1 {
            return Ok(texture.clone());
        }
    }
    let format = if hdr {
        Fourcc::Abgr16161616f
    } else {
        Fourcc::Abgr8888
    };
    let texture: GlesTexture = renderer.create_buffer(format, want.into())?;
    *slot = Some(texture.clone());
    Ok(texture)
}

impl Pipeline {
    pub fn new(renderer: &mut GlesRenderer, hdr: bool) -> Result<SharedPipeline> {
        if !renderer.capabilities().contains(&Capability::Blit) {
            bail!("blur needs OpenGL ES 3");
        }
        let gl = renderer.with_context(|gl| gl.clone())?;
        // SAFETY: `with_context` left this renderer's context current.
        let (down, up, framebuffer) = unsafe {
            let mut framebuffer = 0;
            gl.GenFramebuffers(1, &mut framebuffer);
            (Pass::new(&gl, DOWN)?, Pass::new(&gl, UP)?, framebuffer)
        };
        Ok(Rc::new(RefCell::new(Self {
            gl,
            down,
            up,
            framebuffer,
            levels: Vec::new(),
            hdr,
            made: 0,
        })))
    }

    /// Get textures ready for a window. Must happen before the frame begins.
    pub fn prepare(
        &mut self,
        renderer: &mut GlesRenderer,
        result: &mut Option<GlesTexture>,
        size: Pixels,
        blur: Blur,
    ) -> Result<GlesTexture, GlesError> {
        for level in 0..=blur.passes.clamp(1, MAX_PASSES) {
            let mut slot = self.levels.get(level).cloned();
            let need = shrink(size, level + 1);
            // Shared, so only ever grow: another window may need the room.
            let need = match &slot {
                Some(t) => (need.w.max(t.size().w), need.h.max(t.size().h)).into(),
                None => need,
            };
            let texture = reserve(renderer, &mut slot, need, self.hdr)?;
            match self.levels.get_mut(level) {
                Some(have) => *have = texture,
                None => self.levels.push(texture),
            }
        }
        reserve(renderer, result, shrink(size, 1), self.hdr)
    }

    /// Copy what is on screen behind `area`, and blur it into `result`.
    ///
    /// # Safety
    /// The context these textures belong to must be current, with the frame's
    /// framebuffer bound.
    unsafe fn run(
        &mut self,
        result: &GlesTexture,
        area: Rectangle<i32, Physical>,
        rows: Rows,
        blur: Blur,
    ) {
        self.made += 1;
        let gl = &self.gl;
        let passes = blur
            .passes
            .clamp(1, MAX_PASSES)
            .min(self.levels.len().saturating_sub(1));
        let reach = (blur.size * 0.5).clamp(0.5, 8.0) as f32;
        unsafe {
            let (mut screen, mut viewport) = (0, [0; 4]);
            gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut screen);
            gl.GetIntegerv(ffi::VIEWPORT, viewport.as_mut_ptr());
            gl.Disable(ffi::SCISSOR_TEST);
            gl.Disable(ffi::BLEND);

            let first = shrink(area.size, 1);
            let row = |y: i32| rows.offset + rows.sign * y;
            gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, screen as u32);
            // Taking a screenshot leaves this switched off.
            gl.ReadBuffer(if screen == 0 {
                ffi::BACK
            } else {
                ffi::COLOR_ATTACHMENT0
            });
            gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, self.framebuffer);
            attach(gl, &self.levels[0]);
            gl.BlitFramebuffer(
                area.loc.x,
                row(area.loc.y),
                area.loc.x + area.size.w,
                row(area.loc.y + area.size.h),
                0,
                0,
                first.w,
                first.h,
                ffi::COLOR_BUFFER_BIT,
                ffi::LINEAR,
            );

            gl.ActiveTexture(ffi::TEXTURE0);
            for level in 0..passes {
                let (from, to) = (&self.levels[level], &self.levels[level + 1]);
                let (used, size) = (shrink(area.size, level + 1), shrink(area.size, level + 2));
                self.down.draw(gl, from, used, to, size, reach);
            }
            for level in (0..passes).rev() {
                let to = if level == 0 {
                    result
                } else {
                    &self.levels[level]
                };
                let (used, size) = (shrink(area.size, level + 2), shrink(area.size, level + 1));
                self.up
                    .draw(gl, &self.levels[level + 1], used, to, size, reach);
            }

            gl.BindTexture(ffi::TEXTURE_2D, 0);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, screen as u32);
            gl.Viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.Enable(ffi::SCISSOR_TEST);
            gl.Enable(ffi::BLEND);
        }
    }
}

unsafe fn attach(gl: &ffi::Gles2, texture: &GlesTexture) {
    unsafe {
        gl.FramebufferTexture2D(
            ffi::DRAW_FRAMEBUFFER,
            ffi::COLOR_ATTACHMENT0,
            ffi::TEXTURE_2D,
            texture.tex_id(),
            0,
        );
    }
}

impl Pass {
    unsafe fn new(gl: &ffi::Gles2, body: &str) -> Result<Self> {
        unsafe {
            let program = gl.CreateProgram();
            for (kind, source) in [
                (ffi::VERTEX_SHADER, VERTEX.to_owned()),
                (ffi::FRAGMENT_SHADER, format!("{SAMPLE}{body}")),
            ] {
                let shader = gl.CreateShader(kind);
                gl.ShaderSource(shader, 1, &source.as_ptr().cast(), &(source.len() as i32));
                gl.CompileShader(shader);
                gl.AttachShader(program, shader);
                gl.DeleteShader(shader);
            }
            gl.LinkProgram(program);
            let mut linked = 0;
            gl.GetProgramiv(program, ffi::LINK_STATUS, &mut linked);
            if linked == 0 {
                gl.DeleteProgram(program);
                bail!("a blur shader did not compile");
            }
            let find = |name: &std::ffi::CStr| gl.GetUniformLocation(program, name.as_ptr().cast());
            Ok(Self {
                program,
                used: find(c"used"),
                full: find(c"full"),
                reach: find(c"reach"),
            })
        }
    }

    unsafe fn draw(
        &self,
        gl: &ffi::Gles2,
        from: &GlesTexture,
        used: Pixels,
        to: &GlesTexture,
        size: Pixels,
        reach: f32,
    ) {
        unsafe {
            attach(gl, to);
            gl.Viewport(0, 0, size.w, size.h);
            gl.BindTexture(ffi::TEXTURE_2D, from.tex_id());
            for (name, value) in [
                (ffi::TEXTURE_MIN_FILTER, ffi::LINEAR),
                (ffi::TEXTURE_MAG_FILTER, ffi::LINEAR),
                (ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE),
                (ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE),
            ] {
                gl.TexParameteri(ffi::TEXTURE_2D, name, value as i32);
            }
            gl.UseProgram(self.program);
            let full = from.size();
            gl.Uniform2f(self.used, used.w as f32, used.h as f32);
            gl.Uniform2f(self.full, full.w as f32, full.h as f32);
            gl.Uniform1f(self.reach, reach);
            gl.DrawArrays(ffi::TRIANGLES, 0, 3);
        }
    }
}

/// The blurred picture behind one window.
#[derive(Debug)]
pub(crate) struct Backdrop {
    pub id: Id,
    pub gles: Option<(SharedPipeline, GlesTexture, GlesTexProgram)>,
    /// The part of the window that is on screen.
    pub area: Rectangle<i32, Physical>,
    pub shape: Shape,
    /// Present when drawn in an HDR scene: how its pixels count colour.
    pub space: Option<f32>,
    pub blur: Blur,
    pub alpha: f32,
}

impl Element for Backdrop {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        CommitCounter::default()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        let size = shrink(self.area.size, 1);
        Rectangle::from_size((f64::from(size.w), f64::from(size.h)).into())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn is_framebuffer_effect(&self) -> bool {
        true
    }
}

impl RenderElement<GlesRenderer> for Backdrop {
    fn capture_framebuffer(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        _: &UserDataMap,
    ) -> Result<(), GlesError> {
        frame.with_context(|_| {
            // SAFETY: we are inside a frame of the renderer that made all of
            // this, so its context and framebuffer are the current ones.
            unsafe {
                let (pipeline, texture, _) = self.gles.as_ref().expect("GLES backdrop");
                pipeline
                    .borrow_mut()
                    .run(texture, dst, self.shape.rows, self.blur);
            }
        })
    }

    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        let mut uniforms = self.shape.uniforms();
        uniforms.push(Uniform::new("dither", 1.0f32));
        if let Some(space) = self.space {
            uniforms.push(Uniform::new("space", space));
        }
        let (_, texture, program) = self.gles.as_ref().expect("GLES backdrop");
        frame.render_texture_from_to(
            texture,
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            self.alpha,
            Some(program),
            &uniforms,
        )
    }
}
