//! What the scene asks of a graphics API, beyond what Smithay does.

use std::{fmt::Debug, rc::Rc};

use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        renderer::{
            Bind, ExportMem, ImportAll, ImportDma, ImportMem, ImportMemWl, Offscreen, Renderer,
            RendererSuper, Texture,
            gles::{
                GlesError, GlesFrame, GlesRenderer, GlesTarget, GlesTexProgram, GlesTexture,
                Uniform, ffi,
            },
        },
    },
    utils::{Buffer, Physical, Rectangle, Size, Transform},
};

use crate::{
    blur::{Blur, Pipeline, SharedPipeline, sample_smoothly, shrink},
    shaders::{Rows, Shaders, Shape},
};

/// How to draw a picture that does not go to the screen as it is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fx {
    pub shape: Shape,
    /// Present in an HDR scene: how its pixels count colour.
    pub space: Option<f32>,
    pub dither: f32,
}

/// A shape without a picture. Lengths are in pixels.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Look {
    Fill,
    Border {
        width: f32,
    },
    Shadow {
        range: f32,
        power: f32,
    },
    Joined {
        curve: f32,
        start: f32,
        end: f32,
        back: f32,
        upright: f32,
    },
}

/// Where a picture comes from and goes to.
pub(crate) struct Place<'a> {
    pub src: Rectangle<f64, Buffer>,
    pub dst: Rectangle<i32, Physical>,
    pub damage: &'a [Rectangle<i32, Physical>],
    pub transform: Transform,
    pub alpha: f32,
}

pub(crate) trait Gfx:
    Renderer
    + RendererSuper<TextureId: Clone + Send + 'static, Error: Send + Sync + 'static>
    + ImportAll
    + ImportDma
    + ImportMem
    + ImportMemWl
    + Bind<Dmabuf>
    + 'static
{
    type Shaders: Clone + Debug;
    /// Turns a finished HDR scene into PQ.
    type Final: Clone + Debug;
    /// Draws a window and its blur at once, for a renderer that has to be told.
    type Merged: Clone;
    /// What the blurs of one scene share.
    type Blurs: Clone + Debug;
    /// Measures GPU time between a frame's begin and end.
    type Timer;

    fn shaders(&mut self, hdr: bool) -> Result<Self::Shaders, Self::Error>;

    /// Draw every picture this way until told to stop.
    fn begin_fx(frame: &mut Self::Frame<'_, '_>, shaders: &Self::Shaders, fx: &Fx);
    fn end_fx(frame: &mut Self::Frame<'_, '_>);

    fn picture(
        frame: &mut Self::Frame<'_, '_>,
        texture: &Self::TextureId,
        place: Place,
        fx: Option<(&Self::Shaders, &Fx)>,
    ) -> Result<(), Self::Error>;

    fn shape(
        frame: &mut Self::Frame<'_, '_>,
        shaders: &Self::Shaders,
        look: Look,
        shape: &Shape,
        colour: [f32; 4],
        place: Place,
    ) -> Result<(), Self::Error>;

    /// Draw a finished HDR scene to the screen.
    fn last(
        frame: &mut Self::Frame<'_, '_>,
        texture: &Self::TextureId,
        place: Place,
        program: &Self::Final,
        rows: Rows,
    ) -> Result<(), Self::Error>;

    /// Whether the renderer records its own encode, submit and fence timings.
    fn reports_draw_phases(&self) -> bool {
        false
    }

    /// Compiles the PQ pass used for an HDR scene.
    fn final_shader(&mut self) -> Result<Self::Final, Self::Error>;

    /// Starts timing a frame, if this renderer can measure GPU time.
    fn new_timer(&mut self) -> Option<Self::Timer>;
    fn timer_begin(&mut self, timer: &mut Self::Timer) -> Result<(), Self::Error>;
    fn timer_end(&mut self, timer: &mut Self::Timer, shown: bool) -> Result<(), Self::Error>;
    fn timer_take(&mut self, timer: &mut Self::Timer) -> Option<(f64, f64)>;

    /// Multiply what is there by a colour.
    fn tint(
        frame: &mut Self::Frame<'_, '_>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        keep: [f32; 3],
    ) -> Result<(), Self::Error>;

    /// Something to draw on, to one side.
    fn canvas(
        &mut self,
        code: Fourcc,
        size: Size<i32, Buffer>,
    ) -> Result<Self::TextureId, Self::Error>;

    fn onto<'a>(
        &mut self,
        texture: &'a mut Self::TextureId,
    ) -> Result<Self::Framebuffer<'a>, Self::Error>;

    /// Read back what was drawn: rows from the first, blue first.
    fn pixels(
        &mut self,
        target: &Self::Framebuffer<'_>,
        region: Rectangle<i32, Buffer>,
    ) -> Result<Vec<u8>, Self::Error>;

    /// Get textures ready for a blur. Must happen before the frame begins.
    fn backdrop(
        &mut self,
        blurs: &mut Option<Self::Blurs>,
        kept: &mut Option<Self::TextureId>,
        size: Size<i32, Physical>,
        blur: Blur,
        hdr: bool,
    ) -> anyhow::Result<(Self::Blurs, Self::TextureId)>;

    /// Blur what has been drawn so far.
    fn capture(
        frame: &mut Self::Frame<'_, '_>,
        blurs: &Self::Blurs,
        result: &Self::TextureId,
        area: Rectangle<i32, Physical>,
        rows: Rows,
        blur: Blur,
    ) -> Result<(), Self::Error>;

    /// Blurs made so far.
    fn made(blurs: &Self::Blurs) -> u64;

    fn merged(blurs: &Self::Blurs) -> Option<Self::Merged>;

    /// Draw every picture over the blur that goes to `area`, instead of over
    /// what is there, until told to stop.
    fn begin_merged(
        frame: &mut Self::Frame<'_, '_>,
        program: &Self::Merged,
        blur: &Self::TextureId,
        area: Rectangle<i32, Physical>,
        rows: Rows,
    ) -> Result<(), Self::Error>;
    fn end_merged(frame: &mut Self::Frame<'_, '_>) -> Result<(), Self::Error>;
}

fn uniforms(fx: &Fx) -> Vec<Uniform<'static>> {
    let mut uniforms = fx.shape.uniforms();
    uniforms.push(Uniform::new("dither", fx.dither));
    if let Some(space) = fx.space {
        uniforms.push(Uniform::new("space", space));
    }
    uniforms
}

impl Gfx for GlesRenderer {
    type Shaders = Rc<Shaders>;
    type Final = GlesTexProgram;
    type Merged = GlesTexProgram;
    type Blurs = SharedPipeline;
    type Timer = crate::timer::GpuTimer;

    fn final_shader(&mut self) -> Result<GlesTexProgram, GlesError> {
        Shaders::compile_final(self)
    }

    fn new_timer(&mut self) -> Option<crate::timer::GpuTimer> {
        crate::timer::GpuTimer::new(self)
    }

    fn timer_begin(&mut self, timer: &mut crate::timer::GpuTimer) -> Result<(), GlesError> {
        self.with_context(|_| timer.begin())
    }

    fn timer_end(
        &mut self,
        timer: &mut crate::timer::GpuTimer,
        shown: bool,
    ) -> Result<(), GlesError> {
        self.with_context(|_| timer.end(shown))
    }

    fn timer_take(&mut self, timer: &mut crate::timer::GpuTimer) -> Option<(f64, f64)> {
        self.with_context(|_| timer.take()).ok()
    }

    fn shaders(&mut self, hdr: bool) -> Result<Rc<Shaders>, GlesError> {
        let made = if hdr {
            Shaders::compile_hdr(self)
        } else {
            Shaders::compile(self)
        };
        made.map(Rc::new)
    }

    fn begin_fx(frame: &mut GlesFrame<'_, '_>, shaders: &Rc<Shaders>, fx: &Fx) {
        frame.override_default_tex_program(shaders.rounded.clone(), uniforms(fx));
    }

    fn end_fx(frame: &mut GlesFrame<'_, '_>) {
        frame.clear_tex_program_override();
    }

    fn picture(
        frame: &mut GlesFrame<'_, '_>,
        texture: &GlesTexture,
        place: Place,
        fx: Option<(&Rc<Shaders>, &Fx)>,
    ) -> Result<(), GlesError> {
        let uniforms = fx.map(|(_, fx)| uniforms(fx));
        frame.render_texture_from_to(
            texture,
            place.src,
            place.dst,
            place.damage,
            &[],
            place.transform,
            place.alpha,
            fx.map(|(shaders, _)| &shaders.rounded),
            uniforms.as_deref().unwrap_or(&[]),
        )
    }

    fn shape(
        frame: &mut GlesFrame<'_, '_>,
        shaders: &Rc<Shaders>,
        look: Look,
        shape: &Shape,
        colour: [f32; 4],
        place: Place,
    ) -> Result<(), GlesError> {
        let mut uniforms = shape.uniforms();
        uniforms.push(Uniform::new("colour", colour));
        let mut add = |name, value: f32| uniforms.push(Uniform::new(name, value));
        let program = match look {
            Look::Fill => &shaders.fill,
            Look::Border { width } => {
                add("width", width);
                &shaders.border
            }
            Look::Shadow { range, power } => {
                add("range", range);
                add("power", power);
                &shaders.shadow
            }
            Look::Joined {
                curve,
                start,
                end,
                back,
                upright,
            } => {
                add("curve", curve);
                add("start", start);
                add("end", end);
                add("back", back);
                add("upright", upright);
                &shaders.joined
            }
        };
        let size = (place.dst.size.w, place.dst.size.h).into();
        frame.render_pixel_shader_to(
            program,
            place.src,
            place.dst,
            size,
            Some(place.damage),
            place.alpha,
            &uniforms,
        )
    }

    fn last(
        frame: &mut GlesFrame<'_, '_>,
        texture: &GlesTexture,
        place: Place,
        program: &GlesTexProgram,
        _rows: Rows,
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            texture,
            place.src,
            place.dst,
            place.damage,
            &[],
            place.transform,
            place.alpha,
            Some(program),
            &[],
        )
    }

    fn tint(
        frame: &mut GlesFrame<'_, '_>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        [r, g, b]: [f32; 3],
    ) -> Result<(), GlesError> {
        // SAFETY: only the way colours are mixed changes, and it is put back.
        frame.with_context(|gl| unsafe { gl.BlendFunc(ffi::DST_COLOR, ffi::ZERO) })?;
        let drawn = frame.draw_solid(dst, damage, [r, g, b, 1.0].into());
        // SAFETY: as above.
        frame.with_context(|gl| unsafe { gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA) })?;
        drawn
    }

    fn canvas(&mut self, code: Fourcc, size: Size<i32, Buffer>) -> Result<GlesTexture, GlesError> {
        self.create_buffer(code, size)
    }

    fn onto<'a>(&mut self, texture: &'a mut GlesTexture) -> Result<GlesTarget<'a>, GlesError> {
        self.bind(texture)
    }

    fn pixels(
        &mut self,
        target: &GlesTarget<'_>,
        region: Rectangle<i32, Buffer>,
    ) -> Result<Vec<u8>, GlesError> {
        let copy = self.copy_framebuffer(target, region, Fourcc::Argb8888)?;
        Ok(self.map_texture(&copy)?.to_vec())
    }

    fn backdrop(
        &mut self,
        blurs: &mut Option<SharedPipeline>,
        kept: &mut Option<GlesTexture>,
        size: Size<i32, Physical>,
        blur: Blur,
        hdr: bool,
    ) -> anyhow::Result<(SharedPipeline, GlesTexture)> {
        if blurs.as_ref().is_none_or(|b| b.borrow().hdr != hdr) {
            *blurs = Some(Pipeline::new(self, hdr)?);
            *kept = None;
        }
        let shared = blurs.as_ref().expect("just made").clone();
        let texture = shared.borrow_mut().prepare(self, kept, size, blur)?;
        Ok((shared, texture))
    }

    fn capture(
        frame: &mut GlesFrame<'_, '_>,
        blurs: &SharedPipeline,
        result: &GlesTexture,
        area: Rectangle<i32, Physical>,
        rows: Rows,
        blur: Blur,
    ) -> Result<(), GlesError> {
        frame.with_context(|_| {
            // SAFETY: we are inside a frame of the renderer that made all of
            // this, so its context and framebuffer are the current ones.
            unsafe { blurs.borrow_mut().run(result, area, rows, blur) }
        })
    }

    fn made(blurs: &SharedPipeline) -> u64 {
        blurs.borrow().made
    }

    fn merged(blurs: &SharedPipeline) -> Option<GlesTexProgram> {
        blurs.borrow().merged.clone()
    }

    fn begin_merged(
        frame: &mut GlesFrame<'_, '_>,
        program: &GlesTexProgram,
        blur: &GlesTexture,
        area: Rectangle<i32, Physical>,
        rows: Rows,
    ) -> Result<(), GlesError> {
        let (at, size) = (area.loc, area.size);
        let (used, full) = (shrink(size, 1), blur.size());
        let scale = |used: i32, size: i32, full: i32| used as f32 / (size as f32 * full as f32);
        let uniforms = vec![
            Uniform::new("behind", 1i32),
            Uniform::new("fb", (rows.sign as f32, rows.offset as f32)),
            Uniform::new(
                "area",
                (
                    at.x as f32,
                    at.y as f32,
                    scale(used.w, size.w, full.w),
                    scale(used.h, size.h, full.h),
                ),
            ),
        ];
        frame.with_context(|gl| {
            // SAFETY: the texture belongs to this context, and `end` puts the
            // rest back.
            unsafe {
                gl.ActiveTexture(ffi::TEXTURE1);
                gl.BindTexture(ffi::TEXTURE_2D, blur.tex_id());
                sample_smoothly(gl);
                gl.ActiveTexture(ffi::TEXTURE0);
                // Nothing shows through a blur.
                gl.Disable(ffi::BLEND);
            }
        })?;
        frame.override_default_tex_program(program.clone(), uniforms);
        Ok(())
    }

    fn end_merged(frame: &mut GlesFrame<'_, '_>) -> Result<(), GlesError> {
        frame.clear_tex_program_override();
        frame.with_context(|gl| {
            // SAFETY: as above.
            unsafe {
                gl.ActiveTexture(ffi::TEXTURE1);
                gl.BindTexture(ffi::TEXTURE_2D, 0);
                gl.ActiveTexture(ffi::TEXTURE0);
                gl.Enable(ffi::BLEND);
            }
        })
    }
}
