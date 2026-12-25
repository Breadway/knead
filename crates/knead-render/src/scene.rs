use std::collections::HashMap;

use smithay::{
    backend::renderer::{
        element::{
            Element, Id, Kind, RenderElement, UnderlyingStorage,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::{
            GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture,
            Uniform,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    desktop::PopupManager,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_elements,
    utils::{
        Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap,
    },
};
use tracing::warn;

use crate::{
    blur::{Backdrop, Blur, Pipeline, SharedPipeline},
    shaders::{Rows, Shaders, Shape},
};

/// One window, front to back in the order given.
#[derive(Debug, Clone)]
pub struct Item {
    /// Stays the same for as long as the window exists.
    pub key: u64,
    pub surface: WlSurface,
    /// Where the window's content goes, inside any border.
    pub rect: Rectangle<f64, Logical>,
    /// The part of the surface the app counts as its window.
    pub geometry: Rectangle<i32, Logical>,
    /// Stretch the last picture to fit while the app catches up.
    pub stretch: bool,
    pub alpha: f32,
    /// Windows without a border fill the screen, and get no corners or shadow.
    pub border: Option<Border>,
    /// Above the tiled windows, so its shadow falls on them.
    pub lifted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    pub width: f64,
    /// Premultiplied.
    pub colour: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub range: f64,
    /// How quickly it fades. Higher is tighter.
    pub power: f64,
    /// Premultiplied.
    pub colour: [f32; 4],
}

/// The look shared by every window.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Effects {
    pub rounding: f64,
    pub shadow: Option<Shadow>,
    pub blur: Option<Blur>,
}

type Surface = WaylandSurfaceRenderElement<GlesRenderer>;
type Fitted = CropRenderElement<RescaleRenderElement<Surface>>;

render_elements! {
    pub(crate) Drawable<=GlesRenderer>;
    Window=Content,
    Popup=Surface,
    Ring=Ring,
    Backdrop=Backdrop,
}

struct WindowState {
    border: [Id; 4],
    colour: [f32; 4],
    commit: CommitCounter,
    shadow: [Id; 4],
    blur: Id,
    blurred: Option<GlesTexture>,
    seen: bool,
}

/// Pieces keep their identity between frames so that only what changed is
/// drawn again.
pub(crate) struct SceneBuilder {
    windows: HashMap<u64, WindowState>,
    shaders: Shaders,
    pub effects: Effects,
    pipeline: Option<SharedPipeline>,
    blur_failed: bool,
}

impl SceneBuilder {
    pub fn new(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        Ok(Self {
            windows: HashMap::new(),
            shaders: Shaders::compile(renderer)?,
            effects: Effects::default(),
            pipeline: None,
            blur_failed: false,
        })
    }

    pub fn blurs(&self) -> u64 {
        self.pipeline.as_ref().map_or(0, |p| p.borrow().made)
    }

    pub fn build(
        &mut self,
        renderer: &mut GlesRenderer,
        items: &[Item],
        scale: f64,
        screen: Size<i32, Physical>,
        rows: Rows,
    ) -> Vec<Drawable> {
        let output_scale = Scale::from(scale);
        let screen = Rectangle::from_size(screen);
        let areas: Vec<_> = items.iter().map(|i| physical(i.rect, scale)).collect();
        let (mut out, mut under) = (Vec::new(), Vec::new());
        for state in self.windows.values_mut() {
            state.seen = false;
        }
        for (index, (item, area)) in items.iter().zip(areas.iter().copied()).enumerate() {
            let state = self.windows.entry(item.key).or_insert_with(|| WindowState {
                border: std::array::from_fn(|_| Id::new()),
                colour: [0.0; 4],
                commit: CommitCounter::default(),
                shadow: std::array::from_fn(|_| Id::new()),
                blur: Id::new(),
                blurred: None,
                seen: true,
            });
            state.seen = true;

            let rounding = if item.border.is_some() {
                (self.effects.rounding * scale)
                    .min(f64::from(area.size.w.min(area.size.h)) / 2.0)
                    .max(0.0)
            } else {
                0.0
            };
            let shape = Shape {
                rect: area,
                radius: rounding as f32,
                rows,
            };

            popups(renderer, item, area, scale, &mut out);
            let before = out.len();
            contents(
                renderer,
                item,
                shape,
                scale,
                &self.shaders.rounded,
                &mut out,
            );
            let see_through = !Rectangle::subtract_rects_many(
                [area],
                out[before..].iter().flat_map(|piece| {
                    let at = piece.geometry(output_scale).loc;
                    piece
                        .opaque_regions(output_scale)
                        .into_iter()
                        .map(move |mut r| {
                            r.loc += at;
                            r
                        })
                }),
            )
            .into_iter()
            .all(|left| in_a_corner(left, shape));

            let mut outer = shape;
            if let Some(border) = item.border.filter(|b| b.width > 0.0) {
                let width = ((border.width * scale).round() as i32).max(1);
                if state.colour != border.colour {
                    state.colour = border.colour;
                    state.commit.increment();
                }
                outer = shape.grown(width);
                let mut uniforms = shape.uniforms();
                uniforms.push(Uniform::new("colour", border.colour));
                uniforms.push(Uniform::new("width", width as f32));
                out.extend(ring(
                    &self.shaders.border,
                    &state.border,
                    state.commit,
                    outer.rect,
                    width,
                    shape.radius.ceil() as i32,
                    item.alpha,
                    &uniforms,
                ));
            }

            if let Some(shadow) = self.effects.shadow.filter(|s| s.range > 0.0)
                && item.border.is_some()
            {
                let range = ((shadow.range * scale).round() as i32).max(1);
                let mut uniforms = outer.uniforms();
                uniforms.push(Uniform::new("colour", shadow.colour));
                uniforms.push(Uniform::new("range", range as f32));
                uniforms.push(Uniform::new("power", shadow.power as f32));
                let around = outer.grown(range).rect;
                let pieces = ring(
                    &self.shaders.shadow,
                    &state.shadow,
                    CommitCounter::default(),
                    around,
                    range,
                    outer.radius.ceil() as i32,
                    item.alpha,
                    &uniforms,
                );
                if item.lifted {
                    out.extend(pieces);
                } else {
                    under.extend(pieces);
                }
            }

            // With nothing behind the window there is only flat colour to blur.
            let behind = areas[index + 1..].iter().any(|other| other.overlaps(area));
            let visible = area.intersection(screen).filter(|v| !v.is_empty());
            match (self.effects.blur, visible) {
                (Some(blur), Some(visible)) if see_through && behind && !self.blur_failed => {
                    match backdrop(renderer, &mut self.pipeline, state, visible, blur) {
                        Ok((pipeline, texture)) => {
                            out.push(Drawable::Backdrop(Backdrop {
                                id: state.blur.clone(),
                                pipeline,
                                texture,
                                program: self.shaders.rounded.clone(),
                                area: visible,
                                shape,
                                blur,
                                alpha: item.alpha,
                            }));
                        }
                        Err(error) => {
                            warn!("blur is off: {error:#}");
                            self.blur_failed = true;
                        }
                    }
                }
                _ => state.blurred = None,
            }
        }
        self.windows.retain(|_, state| state.seen);
        if self.effects.blur.is_none() {
            self.pipeline = None;
        }
        out.extend(under);
        out
    }
}

fn backdrop(
    renderer: &mut GlesRenderer,
    pipeline: &mut Option<SharedPipeline>,
    state: &mut WindowState,
    area: Rectangle<i32, Physical>,
    blur: Blur,
) -> anyhow::Result<(SharedPipeline, GlesTexture)> {
    let shared = match pipeline {
        Some(shared) => shared.clone(),
        None => pipeline.insert(Pipeline::new(renderer)?).clone(),
    };
    let texture = shared
        .borrow_mut()
        .prepare(renderer, &mut state.blurred, area.size, blur)?;
    Ok((shared, texture))
}

fn popups(
    renderer: &mut GlesRenderer,
    item: &Item,
    area: Rectangle<i32, Physical>,
    scale: f64,
    out: &mut Vec<Drawable>,
) {
    for (popup, offset) in PopupManager::popups_for_surface(&item.surface) {
        let at = area.loc.to_f64() + (offset - popup.geometry().loc).to_f64().to_physical(scale);
        out.extend(render_elements_from_surface_tree::<_, Drawable>(
            renderer,
            popup.wl_surface(),
            at.to_i32_round(),
            Scale::from(scale),
            item.alpha,
            Kind::Unspecified,
        ));
    }
}

fn contents(
    renderer: &mut GlesRenderer,
    item: &Item,
    shape: Shape,
    scale: f64,
    program: &GlesTexProgram,
    out: &mut Vec<Drawable>,
) {
    let area = shape.rect;
    let output_scale = Scale::from(scale);
    let origin = area.loc.to_f64() - item.geometry.loc.to_f64().to_physical(scale);
    let content = item.geometry.size.to_f64().to_physical(scale);
    let fit = if item.stretch && content.w > 0.0 && content.h > 0.0 {
        Scale::from((
            f64::from(area.size.w) / content.w,
            f64::from(area.size.h) / content.h,
        ))
    } else {
        Scale::from(1.0)
    };
    let surfaces: Vec<Surface> = render_elements_from_surface_tree(
        renderer,
        &item.surface,
        origin.to_i32_round(),
        output_scale,
        item.alpha,
        Kind::Unspecified,
    );
    out.extend(surfaces.into_iter().filter_map(|surface| {
        let fitted = RescaleRenderElement::from_element(surface, area.loc, fit);
        let inner = CropRenderElement::from_element(fitted, output_scale, area)?;
        Some(Drawable::Window(Content {
            inner,
            rounded: (shape.radius > 0.0).then(|| (program.clone(), shape)),
        }))
    }));
}

/// Round edges, not sizes, so windows that touch still touch when scaled.
fn physical(r: Rectangle<f64, Logical>, scale: f64) -> Rectangle<i32, Physical> {
    let from: Point<i32, Physical> = r.loc.to_physical(scale).to_i32_round();
    let to: Point<i32, Physical> = (r.loc + r.size.to_point())
        .to_physical(scale)
        .to_i32_round();
    Rectangle::new(
        from,
        ((to.x - from.x).max(1), (to.y - from.y).max(1)).into(),
    )
}

fn corners(shape: Shape) -> [Rectangle<i32, Physical>; 4] {
    let r = shape.rect;
    let c = shape.radius.ceil() as i32;
    let (right, bottom) = (r.loc.x + r.size.w - c, r.loc.y + r.size.h - c);
    [
        (r.loc.x, r.loc.y),
        (right, r.loc.y),
        (r.loc.x, bottom),
        (right, bottom),
    ]
    .map(|at| Rectangle::new(at.into(), (c, c).into()))
}

fn in_a_corner(r: Rectangle<i32, Physical>, shape: Shape) -> bool {
    r.is_empty() || corners(shape).iter().any(|c| c.contains_rect(r))
}

/// An app's picture, with the window's corners cut off.
#[derive(Debug)]
pub(crate) struct Content {
    inner: Fitted,
    rounded: Option<(GlesTexProgram, Shape)>,
}

impl Element for Content {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let regions = self.inner.opaque_regions(scale);
        let Some((_, shape)) = &self.rounded else {
            return regions;
        };
        let at = self.inner.geometry(scale).loc;
        let cut = corners(*shape).map(|mut c| {
            c.loc -= at;
            c
        });
        Rectangle::subtract_rects_many(regions, cut)
            .into_iter()
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for Content {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        if let Some((program, shape)) = &self.rounded {
            let mut uniforms = shape.uniforms();
            uniforms.push(Uniform::new("dither", 0.0f32));
            frame.override_default_tex_program(program.clone(), uniforms);
        }
        let result = RenderElement::<GlesRenderer>::draw(
            &self.inner,
            frame,
            src,
            dst,
            damage,
            opaque_regions,
            cache,
        );
        frame.clear_tex_program_override();
        result
    }

    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        match self.rounded {
            Some(_) => None,
            None => self.inner.underlying_storage(renderer),
        }
    }
}

/// One side of a border or shadow. Four strips, so the middle of the window is
/// never drawn for them.
#[derive(Debug)]
pub(crate) struct Ring {
    program: GlesPixelProgram,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Physical>,
    alpha: f32,
    uniforms: Vec<Uniform<'static>>,
}

/// `thickness` is the width of the sides, and `corner` how much further the top
/// and bottom strips reach in to hold the curve.
#[allow(clippy::too_many_arguments)]
fn ring(
    program: &GlesPixelProgram,
    ids: &[Id; 4],
    commit: CommitCounter,
    outer: Rectangle<i32, Physical>,
    thickness: i32,
    corner: i32,
    alpha: f32,
    uniforms: &[Uniform<'static>],
) -> Vec<Drawable> {
    let (x, y, w, h) = (outer.loc.x, outer.loc.y, outer.size.w, outer.size.h);
    let cap = (thickness + corner).min(h / 2);
    let sides = [
        ((x, y), (w, cap)),
        ((x, y + h - cap), (w, cap)),
        ((x, y + cap), (thickness, h - 2 * cap)),
        ((x + w - thickness, y + cap), (thickness, h - 2 * cap)),
    ];
    ids.iter()
        .zip(sides)
        .map(|(id, (loc, size))| {
            Drawable::Ring(Ring {
                program: program.clone(),
                id: id.clone(),
                commit,
                area: Rectangle::new(loc.into(), size.into()),
                alpha,
                uniforms: uniforms.to_vec(),
            })
        })
        .collect()
}

impl Element for Ring {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((f64::from(self.area.size.w), f64::from(self.area.size.h)).into())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }
}

impl RenderElement<GlesRenderer> for Ring {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        frame.render_pixel_shader_to(
            &self.program,
            src,
            dst,
            (self.area.size.w, self.area.size.h).into(),
            Some(damage),
            self.alpha,
            &self.uniforms,
        )
    }
}
