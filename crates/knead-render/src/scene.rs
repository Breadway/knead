use std::collections::HashMap;

use smithay::{
    backend::renderer::{
        RendererSuper, Texture,
        element::{
            Element, Id, Kind, RenderElement, UnderlyingStorage,
            memory::MemoryRenderBufferRenderElement,
            surface::{
                WaylandSurfaceRenderElement, WaylandSurfaceTexture,
                render_elements_from_surface_tree,
            },
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::GlesRenderer,
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    desktop::PopupManager,
    input::pointer::CursorIcon,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{
        Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap,
    },
    wayland::compositor::with_states,
};
use tracing::warn;

use crate::{
    blur::{Backdrop, Behind, Blur},
    colour::ColourSpace,
    gfx::{Fx, Gfx, Look, Place},
    hidden::Shared,
    pointers::Pointers,
    shaders::{Rows, Shape},
    text::TextCache,
    tint::Tint,
};

/// Something to draw, front to back in the order given.
#[derive(Debug, Clone)]
pub enum Item {
    Window(Window),
    Panel(Panel),
    Label(Label),
    /// A desktop that is drawn on another thread.
    Mirror(Mirror),
    /// Behind everything, wherever it comes in the order.
    Wallpaper(Wallpaper),
    /// Where the pointer is pointing. Drawn by itself, so that moving it costs
    /// next to nothing.
    Pointer(Pointer),
}

#[derive(Debug, Clone)]
pub struct Mirror {
    pub frame: Shared,
    /// Another one for every frame.
    pub turn: u64,
    pub area: Rectangle<f64, Logical>,
}

#[derive(Debug, Clone)]
pub struct Pointer {
    pub at: Point<f64, Logical>,
    pub shape: CursorIcon,
    /// Drawn by an app instead, with the part of it that points.
    pub surface: Option<(WlSurface, Point<i32, Logical>)>,
}

/// The picture last given to the renderer, cut to fill `area`.
#[derive(Debug, Clone, Copy)]
pub struct Wallpaper {
    pub area: Rectangle<f64, Logical>,
    /// While below 1, the picture before it shows through.
    pub alpha: f32,
}

/// A plain rounded shape.
#[derive(Debug, Clone)]
pub struct Panel {
    /// Different from every other panel's, and the same from frame to frame.
    pub key: (&'static str, u64),
    pub rect: Rectangle<f64, Logical>,
    pub radius: f64,
    /// Premultiplied.
    pub colour: [f32; 4],
    pub alpha: f32,
    /// Drawn around the outside.
    pub border: Option<Border>,
    /// Flows into whatever is next to it, with curves on both sides.
    pub join: Option<Join>,
}

/// How a shape hangs from what is above it, or stands on or beside it. It
/// flows into the edges of the screen that it touches as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Join {
    /// It touches the left edge, or the top one if it is upright.
    pub start: bool,
    pub end: bool,
    /// What it hangs from is below it, or on its right.
    pub back: bool,
    /// What it hangs from is on its left or right.
    pub upright: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Centre,
}

/// One line of text, centred vertically on `at`.
#[derive(Debug, Clone)]
pub struct Label {
    pub key: (&'static str, u64),
    pub text: String,
    pub at: Point<f64, Logical>,
    pub align: Align,
    pub size: f64,
    /// Space between the letters, as a part of the size.
    pub spacing: f64,
    /// Longer text is cut short. Before scaling.
    pub width: f64,
    /// Shrinks the finished text, so that zooming does not draw it again.
    pub scale: f64,
    /// Premultiplied.
    pub colour: [f32; 4],
    pub alpha: f32,
}

#[derive(Debug, Clone)]
pub struct Window {
    /// Stays the same for as long as the window exists.
    pub key: u64,
    /// Without one, the last picture is drawn: the window has closed.
    pub surface: Option<WlSurface>,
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
    /// Scales the corners, border and shadow.
    pub frame_scale: f64,
    /// Blur what is behind its see-through parts.
    /// How solid the app itself is. What is blurred behind it stays whole.
    pub opacity: f32,
    pub blur: bool,
    /// If not like every other window's.
    pub rounding: Option<f64>,
    pub shadow: bool,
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

/// The look shared by every window and by the rest of the scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Effects {
    pub rounding: f64,
    pub shadow: Option<Shadow>,
    pub blur: Option<Blur>,
    /// What shows where nothing has been drawn yet.
    pub clear: [f32; 4],
    /// The family Knead's own text is drawn in.
    pub font: String,
    /// The pointer's theme and size. Empty and 0 are what the environment says.
    pub pointer: (String, u32),
    /// Size of the curves where a joined shape meets its neighbours.
    pub curve: f64,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            rounding: 0.0,
            shadow: None,
            blur: None,
            clear: [0.043, 0.063, 0.075, 1.0],
            pointer: (String::new(), 0),
            font: "Varela Round".into(),
            curve: 16.0,
        }
    }
}

type Surface<R> = WaylandSurfaceRenderElement<R>;
type Fitted<R> = CropRenderElement<RescaleRenderElement<Surface<R>>>;
type FrameOf<'a, 'b, R> = <R as RendererSuper>::Frame<'a, 'b>;
type ErrorOf<R> = <R as RendererSuper>::Error;
type TextureOf<R> = <R as RendererSuper>::TextureId;

#[allow(clippy::large_enum_variant)]
pub(crate) enum Drawable<R: Gfx> {
    Window(Content<R>),
    Popup(Painted<R>),
    Ring(Ring<R>),
    Backdrop(Backdrop<R>),
    Picture(Picture<R>),
    Tint(Tint),
    Pointer(PointerPaint<R>),
    Final(Final<R>),
}

macro_rules! each {
    ($self:ident, $e:ident => $does:expr) => {
        match $self {
            Self::Window($e) => $does,
            Self::Popup($e) => $does,
            Self::Ring($e) => $does,
            Self::Backdrop($e) => $does,
            Self::Picture($e) => $does,
            Self::Tint($e) => $does,
            Self::Pointer($e) => $does,
            Self::Final($e) => $does,
        }
    };
}

impl<R: Gfx> Element for Drawable<R> {
    fn id(&self) -> &Id {
        each!(self, e => e.id())
    }

    fn current_commit(&self) -> CommitCounter {
        each!(self, e => e.current_commit())
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        each!(self, e => e.src())
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        each!(self, e => e.geometry(scale))
    }

    fn transform(&self) -> Transform {
        each!(self, e => e.transform())
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        each!(self, e => e.damage_since(scale, commit))
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        each!(self, e => e.opaque_regions(scale))
    }

    fn alpha(&self) -> f32 {
        each!(self, e => e.alpha())
    }

    fn kind(&self) -> Kind {
        each!(self, e => e.kind())
    }

    fn is_framebuffer_effect(&self) -> bool {
        each!(self, e => e.is_framebuffer_effect())
    }
}

impl<R: Gfx> RenderElement<R> for Drawable<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        each!(self, e => RenderElement::<R>::draw(e, frame, src, dst, damage, opaque, cache))
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        each!(self, e => RenderElement::<R>::underlying_storage(e, renderer))
    }

    fn capture_framebuffer(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), ErrorOf<R>> {
        each!(self, e => RenderElement::<R>::capture_framebuffer(e, frame, src, dst, cache))
    }
}

/// How a surface's pixels are to be read: 0 is sRGB, 1 is HDR10 PQ/BT.2020,
/// 2 is linear BT.2020 light already (only inside Knead).
fn surface_space(surface: &WlSurface) -> f32 {
    with_states(surface, |states| {
        states
            .data_map
            .get::<std::cell::Cell<ColourSpace>>()
            .map(std::cell::Cell::get)
    })
    .map(|space| match space {
        ColourSpace::Srgb => 0.0,
        ColourSpace::Hdr10 => 1.0,
        ColourSpace::Linear => 2.0,
    })
    .unwrap_or(0.0)
}

/// The shaders to draw with, for something that has to go through them.
type Through<R> = Option<(<R as Gfx>::Shaders, Fx)>;

/// A whole screen from virtual colours to pixels: used for the final PQ pass.
pub(crate) struct Final<R: Gfx> {
    pub id: Id,
    pub commit: CommitCounter,
    pub texture: TextureOf<R>,
    pub area: Rectangle<i32, Physical>,
    pub program: R::Final,
    pub rows: Rows,
}

impl<R: Gfx> Element for Final<R> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn alpha(&self) -> f32 {
        1.0
    }
}

impl<R: Gfx> RenderElement<R> for Final<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        let place = Place {
            src,
            dst,
            damage,
            transform: Transform::Normal,
            alpha: 1.0,
        };
        R::last(frame, &self.texture, place, &self.program, self.rows)
    }
}

/// A surface drawn with no clipping of its own, such as a menu or pointer.
pub(crate) struct Painted<R: Gfx> {
    inner: Surface<R>,
    fx: Through<R>,
}

impl<R: Gfx> Element for Painted<R> {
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
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
}

impl<R: Gfx> RenderElement<R> for Painted<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        if let Some((shaders, fx)) = &self.fx {
            R::begin_fx(frame, shaders, fx);
        }
        let result =
            RenderElement::<R>::draw(&self.inner, frame, src, dst, damage, opaque_regions, cache);
        if self.fx.is_some() {
            R::end_fx(frame);
        }
        result
    }
    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        match self.fx {
            Some(_) => None,
            None => self.inner.underlying_storage(renderer),
        }
    }
}

pub(crate) struct PointerPaint<R: Gfx> {
    inner: MemoryRenderBufferRenderElement<R>,
    fx: Through<R>,
}

impl<R: Gfx> Element for PointerPaint<R> {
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
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
}

impl<R: Gfx> RenderElement<R> for PointerPaint<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        if let Some((shaders, fx)) = &self.fx {
            R::begin_fx(frame, shaders, fx);
        }
        let result =
            RenderElement::<R>::draw(&self.inner, frame, src, dst, damage, opaque_regions, cache);
        if self.fx.is_some() {
            R::end_fx(frame);
        }
        result
    }
}

struct WindowState<R: Gfx> {
    border: [Id; 4],
    colour: [f32; 4],
    commit: CommitCounter,
    shadow: [Id; 4],
    blur: Id,
    blurred: Option<TextureOf<R>>,
    /// What it looked like last, for when it closes.
    last: Vec<Snapshot<R>>,
    seen: bool,
}

struct Snapshot<R: Gfx> {
    id: Id,
    texture: TextureOf<R>,
    src: Rectangle<f64, Buffer>,
    transform: Transform,
    /// As fractions of the window: x, y, width and height.
    place: [f64; 4],
    /// The same in pixels, before it was cut to fit.
    full: Rectangle<i32, Physical>,
    full_src: Rectangle<f64, Buffer>,
    /// How its pixels count colour, for an HDR screen.
    space: f32,
}

struct PanelState {
    ids: [Id; 5],
    look: ([f32; 4], [f32; 4], f64),
    commit: CommitCounter,
    seen: bool,
}

struct LabelState {
    id: Id,
    text: (String, [f32; 4]),
    font: String,
    commit: CommitCounter,
    seen: bool,
}

/// Pieces keep their identity between frames so that only what changed is
/// drawn again.
pub(crate) struct SceneBuilder<R: Gfx = GlesRenderer> {
    windows: HashMap<u64, WindowState<R>>,
    panels: HashMap<(&'static str, u64), PanelState>,
    labels: HashMap<(&'static str, u64), LabelState>,
    text: TextCache<R>,
    shaders: R::Shaders,
    /// Made when first needed.
    hdr_shaders: Option<R::Shaders>,
    pub effects: Effects,
    blurs: Option<R::Blurs>,
    blur_failed: bool,
    /// Newest first.
    pub wallpapers: Vec<(Id, TextureOf<R>)>,
    pointers: Option<Pointers>,
    mirror: (Id, CommitCounter, u64),
}

impl<R: Gfx> SceneBuilder<R> {
    pub fn set_wallpaper(&mut self, texture: TextureOf<R>) {
        self.wallpapers.insert(0, (Id::new(), texture));
        self.wallpapers.truncate(2);
    }

    pub fn new(renderer: &mut R) -> Result<Self, ErrorOf<R>> {
        Ok(Self {
            windows: HashMap::new(),
            panels: HashMap::new(),
            labels: HashMap::new(),
            text: TextCache::new(&Effects::default().font),
            shaders: renderer.shaders(false)?,
            hdr_shaders: None,
            effects: Effects::default(),
            blurs: None,
            blur_failed: false,
            wallpapers: Vec::new(),
            pointers: None,
            mirror: (Id::new(), CommitCounter::default(), 0),
        })
    }

    pub fn blurs(&self) -> u64 {
        self.blurs.as_ref().map_or(0, R::made)
    }

    /// One window by itself, from its top left corner, with its menus.
    pub fn alone(
        &mut self,
        renderer: &mut R,
        surface: &WlSurface,
        geometry: Rectangle<i32, Logical>,
        pointer: Option<&Pointer>,
        scale: f64,
    ) -> Vec<Drawable<R>> {
        let mut out = Vec::new();
        let shaders = self.shaders.clone();
        if let Some(pointer) = pointer {
            self.pointer(renderer, pointer, scale, &shaders, false, &mut out);
        }
        let rows = Rows { sign: 1, offset: 0 };
        let mut draw = |surface: &WlSurface, at: Point<i32, Logical>| {
            let at = at.to_f64().to_physical(scale).to_i32_round();
            let kind = Kind::Unspecified;
            let made: Vec<Surface<R>> =
                render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, kind);
            out.extend(
                made.into_iter()
                    .map(|inner| Drawable::Popup(Painted { inner, fx: None })),
            );
            let _ = rows;
        };
        for (popup, at) in PopupManager::popups_for_surface(surface) {
            draw(popup.wl_surface(), at - popup.geometry().loc);
        }
        draw(surface, Point::default() - geometry.loc);
        out
    }

    pub fn build(
        &mut self,
        renderer: &mut R,
        items: &[Item],
        scale: f64,
        screen: Size<i32, Physical>,
        rows: Rows,
        hdr: bool,
    ) -> Vec<Drawable<R>> {
        let shaders = if hdr {
            if self.hdr_shaders.is_none() {
                match renderer.shaders(true) {
                    Ok(made) => self.hdr_shaders = Some(made),
                    Err(error) => warn!("a shader did not compile: {error}"),
                }
            }
            self.hdr_shaders.as_ref().unwrap_or(&self.shaders).clone()
        } else {
            self.shaders.clone()
        };
        let output_scale = Scale::from(scale);
        let screen = Rectangle::from_size(screen);
        let areas: Vec<_> = items
            .iter()
            .map(|item| match item {
                Item::Window(w) => {
                    let area = physical(w.rect, scale);
                    if w.stretch {
                        area
                    } else {
                        exact(area, w.geometry.size, scale)
                    }
                }
                Item::Panel(p) => physical(p.rect, scale),
                Item::Mirror(m) => physical(m.area, scale),
                Item::Label(_) => Rectangle::default(),
                Item::Wallpaper(w) => physical(w.area, scale),
                Item::Pointer(_) => Rectangle::default(),
            })
            .collect();
        let (mut out, mut under, mut back) = (Vec::new(), Vec::new(), Vec::new());
        for state in self.windows.values_mut() {
            state.seen = false;
        }
        for (index, (item, area)) in items.iter().zip(areas.iter().copied()).enumerate() {
            let item = match item {
                Item::Window(window) => window,
                Item::Panel(panel) => {
                    self.panel(&shaders, panel, area, scale, rows, &mut out);
                    continue;
                }
                Item::Label(label) => {
                    self.label(renderer, &shaders, label, scale, rows, hdr, &mut out);
                    continue;
                }
                Item::Pointer(pointer) => {
                    self.pointer(renderer, pointer, scale, &shaders, hdr, &mut out);
                    continue;
                }
                Item::Mirror(mirror) => {
                    let texture = match renderer.import_dmabuf(&mirror.frame, None) {
                        Ok(texture) => texture,
                        Err(error) => {
                            warn!("a desktop cannot be shown: {error}");
                            continue;
                        }
                    };
                    if self.mirror.2 != mirror.turn {
                        self.mirror.2 = mirror.turn;
                        self.mirror.1.increment();
                    }
                    let shape = Shape {
                        rect: area,
                        radius: 0.0,
                        rows,
                    };
                    out.push(Drawable::Picture(Picture {
                        id: self.mirror.0.clone(),
                        commit: self.mirror.1,
                        src: Rectangle::from_size(texture.size().to_f64()),
                        texture,
                        area,
                        transform: Transform::Normal,
                        alpha: 1.0,
                        fx: hdr.then(|| {
                            (
                                shaders.clone(),
                                Fx {
                                    shape,
                                    space: Some(0.0),
                                    dither: 0.0,
                                },
                            )
                        }),
                    }));
                    continue;
                }
                Item::Wallpaper(wall) => {
                    let alphas = [wall.alpha, 1.0];
                    for ((id, texture), alpha) in self.wallpapers.iter().zip(alphas) {
                        back.push(Drawable::Picture(Picture {
                            id: id.clone(),
                            commit: CommitCounter::default(),
                            src: filling(texture.size().to_f64(), area),
                            texture: texture.clone(),
                            area,
                            transform: Transform::Normal,
                            alpha,
                            fx: hdr.then(|| {
                                (
                                    shaders.clone(),
                                    Fx {
                                        shape: Shape {
                                            rect: area,
                                            radius: 0.0,
                                            rows,
                                        },
                                        space: Some(0.0),
                                        dither: 0.0,
                                    },
                                )
                            }),
                        }));
                    }
                    continue;
                }
            };
            let state = self.windows.entry(item.key).or_insert_with(|| WindowState {
                border: std::array::from_fn(|_| Id::new()),
                colour: [0.0; 4],
                commit: CommitCounter::default(),
                shadow: std::array::from_fn(|_| Id::new()),
                blur: Id::new(),
                blurred: None,
                last: Vec::new(),
                seen: true,
            });
            state.seen = true;

            let rounding = if item.border.is_some() {
                (item.rounding.unwrap_or(self.effects.rounding) * scale * item.frame_scale)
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

            let app = Window {
                alpha: item.alpha * item.opacity,
                ..item.clone()
            };
            let before = match &item.surface {
                Some(surface) => {
                    if item.frame_scale == 1.0 {
                        popups(
                            renderer, &shaders, hdr, rows, &app, surface, area, scale, &mut out,
                        );
                    }
                    let before = out.len();
                    state.last = contents(
                        renderer,
                        &shaders,
                        hdr,
                        rows,
                        &app,
                        surface,
                        shape,
                        scale,
                        std::mem::take(&mut state.last),
                        &mut out,
                    );
                    before
                }
                None => {
                    let before = out.len();
                    out.extend(state.last.iter().filter_map(|shot| {
                        shot.draw(
                            shape,
                            app.alpha,
                            item.stretch,
                            &shaders,
                            hdr.then_some(shot.space),
                        )
                    }));
                    before
                }
            };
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

            let lowest = out.len().checked_sub(1).filter(|last| *last >= before);

            let mut outer = shape;
            if let Some(border) = item.border.filter(|b| b.width > 0.0) {
                let width = ((border.width * scale).round() as i32).max(1);
                if state.colour != border.colour {
                    state.colour = border.colour;
                    state.commit.increment();
                }
                outer = shape.grown(width);
                let paint = Paint {
                    shaders: &shaders,
                    look: Look::Border {
                        width: width as f32,
                    },
                    shape,
                    colour: border.colour,
                };
                out.extend(ring(
                    paint,
                    &state.border,
                    state.commit,
                    outer.rect,
                    width,
                    shape.radius.ceil() as i32,
                    item.alpha,
                ));
            }

            if let Some(shadow) = self.effects.shadow.filter(|s| s.range > 0.0)
                && item.border.is_some()
                && item.shadow
            {
                let range = ((shadow.range * scale * item.frame_scale).round() as i32).max(1);
                let paint = Paint {
                    shaders: &shaders,
                    look: Look::Shadow {
                        range: range as f32,
                        power: shadow.power as f32,
                    },
                    shape: outer,
                    colour: shadow.colour,
                };
                let around = outer.grown(range).rect;
                let pieces = ring(
                    paint,
                    &state.shadow,
                    CommitCounter::default(),
                    around,
                    range,
                    outer.radius.ceil() as i32,
                    item.alpha,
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
                (Some(blur), Some(visible))
                    if item.blur && see_through && behind && !self.blur_failed =>
                {
                    let made = renderer.backdrop(
                        &mut self.blurs,
                        &mut state.blurred,
                        visible.size,
                        blur,
                        hdr,
                    );
                    match made {
                        Ok((blurs, texture)) => {
                            let mut backdrop = Backdrop {
                                id: state.blur.clone(),
                                blurs,
                                texture,
                                shaders: shaders.clone(),
                                area: visible,
                                fx: Fx {
                                    shape,
                                    space: hdr.then_some(2.0),
                                    dither: 1.0,
                                },
                                blur,
                                alpha: item.alpha,
                                left_out: Vec::new(),
                            };
                            // Only a border and shadow come in between, and
                            // they leave the inside of the window alone.
                            if self.effects.clear[3] == 1.0
                                && let Some(Drawable::Window(content)) =
                                    lowest.map(|lowest| &mut out[lowest])
                                && !content.flat
                            {
                                let at = content.inner.geometry(output_scale);
                                let parts = uncut(shape, at, visible);
                                let behind = backdrop.hand_over(parts);
                                content.behind = behind.map(|behind| (at.loc, behind));
                            }
                            out.push(Drawable::Backdrop(backdrop));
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
            self.blurs = None;
        }
        self.panels
            .retain(|_, state| std::mem::take(&mut state.seen));
        self.labels
            .retain(|_, state| std::mem::take(&mut state.seen));
        self.text.sweep();
        out.extend(under);
        out.extend(back);
        out
    }

    fn pointer(
        &mut self,
        renderer: &mut R,
        pointer: &Pointer,
        scale: f64,
        shaders: &R::Shaders,
        hdr: bool,
        out: &mut Vec<Drawable<R>>,
    ) {
        let at = pointer.at.to_physical(scale);
        let cover = |rows| Shape {
            rect: Rectangle::new((0, 0).into(), (32768, 32768).into()),
            radius: 0.0,
            rows,
        };
        if let Some((surface, tip)) = &pointer.surface {
            let at = at - tip.to_f64().to_physical(scale);
            let space = surface_space(surface);
            let made: Vec<Surface<R>> = render_elements_from_surface_tree(
                renderer,
                surface,
                at.to_i32_round(),
                Scale::from(scale),
                1.0,
                Kind::Cursor,
            );
            out.extend(made.into_iter().map(|inner| {
                let fx = hdr.then(|| {
                    (
                        shaders.clone(),
                        Fx {
                            shape: cover(Rows { sign: 1, offset: 0 }),
                            space: Some(space),
                            dither: 0.0,
                        },
                    )
                });
                Drawable::Popup(Painted { inner, fx })
            }));
            return;
        }
        let wanted = &self.effects.pointer;
        if self.pointers.as_ref().is_some_and(|p| p.asked != *wanted) {
            self.pointers = None;
        }
        let pointers = self
            .pointers
            .get_or_insert_with(|| Pointers::new(wanted.clone()));
        let shape = pointers.get(pointer.shape, scale);
        let made = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            (at - shape.tip.to_f64()).to_i32_round::<i32>().to_f64(),
            &shape.picture,
            None,
            None,
            None,
            Kind::Cursor,
        );
        match made {
            Ok(element) => out.push(Drawable::Pointer(PointerPaint {
                inner: element,
                fx: hdr.then(|| {
                    (
                        shaders.clone(),
                        Fx {
                            shape: cover(Rows { sign: 1, offset: 0 }),
                            space: Some(0.0),
                            dither: 0.0,
                        },
                    )
                }),
            })),
            Err(error) => warn!("pointer: {error}"),
        }
    }

    fn panel(
        &mut self,
        shaders: &R::Shaders,
        panel: &Panel,
        area: Rectangle<i32, Physical>,
        scale: f64,
        rows: Rows,
        out: &mut Vec<Drawable<R>>,
    ) {
        let border = panel.border.filter(|b| b.width > 0.0);
        let look = (
            panel.colour,
            border.map_or([0.0; 4], |b| b.colour),
            panel.radius,
        );
        let state = self.panels.entry(panel.key).or_insert_with(|| PanelState {
            ids: std::array::from_fn(|_| Id::new()),
            look,
            commit: CommitCounter::default(),
            seen: true,
        });
        state.seen = true;
        if state.look != look {
            state.look = look;
            state.commit.increment();
        }
        let shape = Shape {
            rect: area,
            radius: (panel.radius * scale)
                .min(f64::from(area.size.w.min(area.size.h)) / 2.0)
                .max(0.0) as f32,
            rows,
        };
        let [fill, sides @ ..] = &state.ids;
        if let Some(border) = border {
            let width = ((border.width * scale).round() as i32).max(1);
            let paint = Paint {
                shaders,
                look: Look::Border {
                    width: width as f32,
                },
                shape,
                colour: border.colour,
            };
            out.extend(ring(
                paint,
                sides,
                state.commit,
                shape.grown(width).rect,
                width,
                shape.radius.ceil() as i32,
                panel.alpha,
            ));
        }
        if let Some(join) = panel.join {
            let curve = (self.effects.curve * scale).round() as i32;
            let curve = curve.min(if join.upright {
                area.size.w
            } else {
                area.size.h
            });
            let on = |on| f32::from(u8::from(on));
            let look = Look::Joined {
                curve: curve as f32,
                start: on(join.start),
                end: on(join.end),
                back: on(join.back),
                upright: on(join.upright),
            };
            let before = if join.back { curve } else { 0 };
            let (dx, dy, dw, dh) = match join.upright {
                true => (before, curve, curve, 2 * curve),
                false => (curve, before, 2 * curve, curve),
            };
            out.push(Drawable::Ring(Ring {
                shaders: shaders.clone(),
                look,
                shape,
                colour: panel.colour,
                id: fill.clone(),
                commit: state.commit,
                area: Rectangle::new(
                    (area.loc.x - dx, area.loc.y - dy).into(),
                    (area.size.w + dw, area.size.h + dh).into(),
                ),
                alpha: panel.alpha,
            }));
            return;
        }
        out.push(Drawable::Ring(Ring {
            shaders: shaders.clone(),
            look: Look::Fill,
            shape,
            colour: panel.colour,
            id: fill.clone(),
            commit: state.commit,
            area,
            alpha: panel.alpha,
        }));
    }

    #[allow(clippy::too_many_arguments)]
    fn label(
        &mut self,
        renderer: &mut R,
        shaders: &R::Shaders,
        label: &Label,
        scale: f64,
        rows: Rows,
        hdr: bool,
        out: &mut Vec<Drawable<R>>,
    ) {
        let font = &self.effects.font;
        let Some(texture) = self.text.get(
            renderer,
            font,
            &label.text,
            (label.size * scale) as f32,
            (label.width * scale) as f32,
            (label.spacing * label.size * scale) as f32,
            label.colour,
        ) else {
            return;
        };
        let state = self.labels.entry(label.key).or_insert_with(|| LabelState {
            id: Id::new(),
            text: (label.text.clone(), label.colour),
            font: font.clone(),
            commit: CommitCounter::default(),
            seen: true,
        });
        state.seen = true;
        if state.text.0 != label.text || state.text.1 != label.colour || state.font != *font {
            state.text = (label.text.clone(), label.colour);
            state.font.clone_from(font);
            state.commit.increment();
        }
        let full = texture.size();
        let w = (f64::from(full.w) * label.scale).round().max(1.0) as i32;
        let h = (f64::from(full.h) * label.scale).round().max(1.0) as i32;
        let at: Point<f64, Physical> = label.at.to_physical(scale);
        let x = match label.align {
            Align::Left => at.x.round() as i32,
            Align::Centre => at.x.round() as i32 - w / 2,
        };
        let area = Rectangle::new((x, at.y.round() as i32 - h / 2).into(), (w, h).into());
        out.push(Drawable::Picture(Picture {
            id: state.id.clone(),
            commit: state.commit,
            src: Rectangle::from_size(full.to_f64()),
            texture,
            area,
            transform: Transform::Normal,
            alpha: label.alpha,
            fx: hdr.then(|| {
                (
                    shaders.clone(),
                    Fx {
                        shape: Shape {
                            rect: area,
                            radius: 0.0,
                            rows,
                        },
                        space: Some(0.0),
                        dither: 0.0,
                    },
                )
            }),
        }));
    }
}

/// The middle part of a picture that has the same shape as `area`.
fn filling(size: Size<f64, Buffer>, area: Rectangle<i32, Physical>) -> Rectangle<f64, Buffer> {
    let (w, h) = (f64::from(area.size.w), f64::from(area.size.h));
    let k = (size.w / w).min(size.h / h);
    let (cut_w, cut_h) = (w * k, h * k);
    Rectangle::new(
        ((size.w - cut_w) / 2.0, (size.h - cut_h) / 2.0).into(),
        (cut_w, cut_h).into(),
    )
}

#[allow(clippy::too_many_arguments)]
fn popups<R: Gfx>(
    renderer: &mut R,
    shaders: &R::Shaders,
    hdr: bool,
    rows: Rows,
    item: &Window,
    surface: &WlSurface,
    area: Rectangle<i32, Physical>,
    scale: f64,
    out: &mut Vec<Drawable<R>>,
) {
    let cover = Shape {
        rect: Rectangle::new((0, 0).into(), (32768, 32768).into()),
        radius: 0.0,
        rows,
    };
    for (popup, offset) in PopupManager::popups_for_surface(surface) {
        let at = area.loc.to_f64() + (offset - popup.geometry().loc).to_f64().to_physical(scale);
        let space = surface_space(popup.wl_surface());
        let made: Vec<Surface<R>> = render_elements_from_surface_tree(
            renderer,
            popup.wl_surface(),
            at.to_i32_round(),
            Scale::from(scale),
            item.alpha,
            Kind::Unspecified,
        );
        out.extend(made.into_iter().map(|inner| {
            Drawable::Popup(Painted {
                inner,
                fx: hdr.then(|| {
                    (
                        shaders.clone(),
                        Fx {
                            shape: cover,
                            space: Some(space),
                            dither: 0.0,
                        },
                    )
                }),
            })
        }));
    }
}

/// Returns what was drawn, to show again if the window closes.
#[allow(clippy::too_many_arguments)]
fn contents<R: Gfx>(
    renderer: &mut R,
    shaders: &R::Shaders,
    hdr: bool,
    rows: Rows,
    item: &Window,
    surface: &WlSurface,
    shape: Shape,
    scale: f64,
    old: Vec<Snapshot<R>>,
    out: &mut Vec<Drawable<R>>,
) -> Vec<Snapshot<R>> {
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
    let surfaces: Vec<Surface<R>> = render_elements_from_surface_tree(
        renderer,
        surface,
        origin.to_i32_round(),
        output_scale,
        item.alpha,
        Kind::Unspecified,
    );
    let mut ids = old.into_iter().map(|shot| shot.id);
    let mut shots = Vec::with_capacity(surfaces.len());
    let space = surface_space(surface);
    let _ = rows;
    out.extend(surfaces.into_iter().filter_map(|surface| {
        let texture = match surface.texture() {
            WaylandSurfaceTexture::Texture(texture) => Some(texture.clone()),
            WaylandSurfaceTexture::SolidColor(_) => None,
        };
        let flat = texture.is_none();
        let (mut full, full_src) = (surface.geometry(output_scale), surface.src());
        full.loc -= area.loc;
        let fitted = RescaleRenderElement::from_element(surface, area.loc, fit);
        let inner = CropRenderElement::from_element(fitted, output_scale, area)?;
        if let Some(texture) = texture {
            let at = inner.geometry(output_scale);
            let (w, h) = (f64::from(area.size.w), f64::from(area.size.h));
            shots.push(Snapshot {
                id: ids.next().unwrap_or_else(Id::new),
                texture,
                src: inner.src(),
                transform: inner.transform(),
                place: [
                    f64::from(at.loc.x - area.loc.x) / w,
                    f64::from(at.loc.y - area.loc.y) / h,
                    f64::from(at.size.w) / w,
                    f64::from(at.size.h) / h,
                ],
                full,
                full_src,
                space,
            });
        }
        let fx = if hdr {
            Some((
                shaders.clone(),
                Fx {
                    shape,
                    space: Some(space),
                    dither: 0.0,
                },
            ))
        } else {
            (shape.radius > 0.0).then(|| {
                (
                    shaders.clone(),
                    Fx {
                        shape,
                        space: None,
                        dither: 0.0,
                    },
                )
            })
        };
        Some(Drawable::Window(Content {
            inner,
            fx,
            flat,
            behind: None,
        }))
    }));
    shots
}

impl<R: Gfx> Snapshot<R> {
    fn draw(
        &self,
        shape: Shape,
        alpha: f32,
        stretch: bool,
        shaders: &R::Shaders,
        hdr: Option<f32>,
    ) -> Option<Drawable<R>> {
        if !stretch && self.transform == Transform::Normal {
            return self.cut(shape, alpha, shaders, hdr);
        }
        let [x, y, w, h] = self.place;
        let area = shape.rect;
        let along =
            |from: i32, by: f64, length: i32| from + (by * f64::from(length)).round() as i32;
        let (left, top) = (
            along(area.loc.x, x, area.size.w),
            along(area.loc.y, y, area.size.h),
        );
        let size = (
            (along(area.loc.x, x + w, area.size.w) - left).max(1),
            (along(area.loc.y, y + h, area.size.h) - top).max(1),
        );
        let area = Rectangle::new((left, top).into(), size.into());
        Some(Drawable::Picture(Picture {
            id: self.id.clone(),
            commit: CommitCounter::default(),
            texture: self.texture.clone(),
            src: self.src,
            area,
            transform: self.transform,
            alpha,
            fx: Some((
                shaders.clone(),
                Fx {
                    shape: if hdr.is_some() {
                        Shape {
                            rect: area,
                            radius: 0.0,
                            rows: shape.rows,
                        }
                    } else {
                        shape
                    },
                    space: hdr,
                    dither: 0.0,
                },
            )),
        }))
    }

    /// At its own size, cut off where the shape ends.
    fn cut(
        &self,
        shape: Shape,
        alpha: f32,
        shaders: &R::Shaders,
        hdr: Option<f32>,
    ) -> Option<Drawable<R>> {
        let mut full = self.full;
        full.loc += shape.rect.loc;
        let area = full.intersection(shape.rect).filter(|a| !a.is_empty())?;
        let kx = self.full_src.size.w / f64::from(full.size.w);
        let ky = self.full_src.size.h / f64::from(full.size.h);
        let src = Rectangle::new(
            (
                self.full_src.loc.x + f64::from(area.loc.x - full.loc.x) * kx,
                self.full_src.loc.y + f64::from(area.loc.y - full.loc.y) * ky,
            )
                .into(),
            (f64::from(area.size.w) * kx, f64::from(area.size.h) * ky).into(),
        );
        Some(Drawable::Picture(Picture {
            id: self.id.clone(),
            commit: CommitCounter::default(),
            texture: self.texture.clone(),
            src,
            area,
            transform: self.transform,
            alpha,
            fx: hdr.map(|_| {
                (
                    shaders.clone(),
                    Fx {
                        shape: Shape {
                            rect: area,
                            radius: 0.0,
                            rows: shape.rows,
                        },
                        space: hdr,
                        dither: 0.0,
                    },
                )
            }),
        }))
    }
}

/// A texture of our own: text, or the last picture of a closed window.
pub(crate) struct Picture<R: Gfx> {
    pub id: Id,
    pub commit: CommitCounter,
    pub texture: TextureOf<R>,
    pub src: Rectangle<f64, Buffer>,
    pub area: Rectangle<i32, Physical>,
    pub transform: Transform,
    pub alpha: f32,
    pub fx: Through<R>,
}

impl<R: Gfx> Element for Picture<R> {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn transform(&self) -> Transform {
        self.transform
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }
}

impl<R: Gfx> RenderElement<R> for Picture<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        let place = Place {
            src,
            dst,
            damage,
            transform: self.transform,
            alpha: self.alpha,
        };
        let fx = self.fx.as_ref().map(|(shaders, fx)| (shaders, fx));
        R::picture(frame, &self.texture, place, fx)
    }
}

/// As large as the picture an app drew for it, if rounding put it a pixel out.
/// An app rounds its size, and so do we, but our edges are rounded apart.
fn exact(
    mut area: Rectangle<i32, Physical>,
    drawn: Size<i32, Logical>,
    scale: f64,
) -> Rectangle<i32, Physical> {
    let drawn: Size<i32, Physical> = drawn.to_f64().to_physical(scale).to_i32_round();
    if (drawn.w - area.size.w).abs() == 1 {
        area.size.w = drawn.w.max(1);
    }
    if (drawn.h - area.size.h).abs() == 1 {
        area.size.h = drawn.h.max(1);
    }
    area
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

/// Where a window's picture at `content` and its blur over `blurred` are both
/// drawn, and rounding cuts nothing off. Not in the last row and column of the
/// blur, which mix with what is past its end and can be see-through.
fn uncut(
    shape: Shape,
    content: Rectangle<i32, Physical>,
    blurred: Rectangle<i32, Physical>,
) -> Vec<Rectangle<i32, Physical>> {
    let mut blurred = blurred;
    blurred.size.w = (blurred.size.w - 1).max(0);
    blurred.size.h = (blurred.size.h - 1).max(0);
    let both = content.intersection(blurred);
    let both = both.and_then(|both| both.intersection(shape.rect));
    let mut parts = Rectangle::subtract_rects_many(both, corners(shape));
    parts.retain(|part| !part.is_empty());
    parts
}

fn in_a_corner(r: Rectangle<i32, Physical>, shape: Shape) -> bool {
    r.is_empty() || corners(shape).iter().any(|c| c.contains_rect(r))
}

/// An app's picture, with the window's corners cut off.
pub(crate) struct Content<R: Gfx> {
    inner: Fitted<R>,
    fx: Through<R>,
    /// One colour, without a picture.
    flat: bool,
    /// Where this was placed, and the blur to draw along with it.
    behind: Option<(Point<i32, Physical>, Behind<R>)>,
}

impl<R: Gfx> Element for Content<R> {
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
        let Some(fx) = self
            .fx
            .as_ref()
            .map(|(_, fx)| fx)
            .filter(|fx| fx.shape.radius > 0.0)
        else {
            return regions;
        };
        let shape = fx.shape;
        let at = self.inner.geometry(scale).loc;
        let cut = corners(shape).map(|mut c| {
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

impl<R: Gfx> RenderElement<R> for Content<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        let rest;
        let mut damage = damage;
        if let Some((at, behind)) = self.behind.as_ref().filter(|(at, _)| *at == dst.loc) {
            // Whatever hides part of this hides the blur too, so all of the
            // blur that has to be drawn again is in this damage.
            let parts = || {
                behind.parts.iter().map(|part| {
                    let mut part = *part;
                    part.loc -= *at;
                    part
                })
            };
            let both: Vec<_> = parts()
                .flat_map(|part| damage.iter().filter_map(move |d| d.intersection(part)))
                .collect();
            if !both.is_empty() {
                behind.begin(frame)?;
                let result =
                    RenderElement::<R>::draw(&self.inner, frame, src, dst, &both, &[], cache);
                behind.end(frame)?;
                result?;
                rest = Rectangle::subtract_rects_many(damage.iter().copied(), parts());
                damage = &rest;
            }
            if damage.is_empty() {
                return Ok(());
            }
        }
        if let Some((shaders, fx)) = &self.fx {
            R::begin_fx(frame, shaders, fx);
        }
        let result =
            RenderElement::<R>::draw(&self.inner, frame, src, dst, damage, opaque_regions, cache);
        if self.fx.is_some() {
            R::end_fx(frame);
        }
        result
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        // Shown by itself, it would leave a hole where its blur goes.
        if self.fx.is_some() || self.behind.is_some() {
            return None;
        }
        self.inner.underlying_storage(renderer)
    }
}

/// One side of a border or shadow. Four strips, so the middle of the window is
/// never drawn for them.
pub(crate) struct Ring<R: Gfx> {
    shaders: R::Shaders,
    look: Look,
    shape: Shape,
    colour: [f32; 4],
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Physical>,
    alpha: f32,
}

struct Paint<'a, R: Gfx> {
    shaders: &'a R::Shaders,
    look: Look,
    shape: Shape,
    colour: [f32; 4],
}

/// `thickness` is the width of the sides, and `corner` how much further the top
/// and bottom strips reach in to hold the curve.
#[allow(clippy::too_many_arguments)]
fn ring<R: Gfx>(
    paint: Paint<R>,
    ids: &[Id; 4],
    commit: CommitCounter,
    outer: Rectangle<i32, Physical>,
    thickness: i32,
    corner: i32,
    alpha: f32,
) -> Vec<Drawable<R>> {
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
                shaders: paint.shaders.clone(),
                look: paint.look,
                shape: paint.shape,
                colour: paint.colour,
                id: id.clone(),
                commit,
                area: Rectangle::new(loc.into(), size.into()),
                alpha,
            })
        })
        .collect()
}

impl<R: Gfx> Element for Ring<R> {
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

impl<R: Gfx> RenderElement<R> for Ring<R> {
    fn draw(
        &self,
        frame: &mut FrameOf<'_, '_, R>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), ErrorOf<R>> {
        let place = Place {
            src,
            dst,
            damage,
            transform: Transform::Normal,
            alpha: self.alpha,
        };
        let shape = &self.shape;
        R::shape(frame, &self.shaders, self.look, shape, self.colour, place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blur_is_left_to_the_window_only_where_nothing_is_cut_off() {
        let rect = |x, y, w, h| Rectangle::<i32, Physical>::new((x, y).into(), (w, h).into());
        let shape = Shape {
            rect: rect(10, 20, 300, 200),
            radius: 11.5,
            rows: Rows { sign: 1, offset: 0 },
        };
        let whole = shape.rect;
        let area = |parts: &[Rectangle<i32, Physical>]| -> i32 {
            parts.iter().map(|p| p.size.w * p.size.h).sum()
        };
        let parts = uncut(shape, whole, whole);
        assert_eq!(area(&parts), 299 * 199 - 12 * 12 - 2 * 12 * 11 - 11 * 11);
        let apart = |p: &Rectangle<i32, Physical>| corners(shape).iter().all(|c| !c.overlaps(*p));
        assert!(parts.iter().all(apart), "{parts:?}");

        // Half off the screen, with a picture smaller than the window.
        let (content, seen) = (rect(10, 20, 300, 100), rect(100, 20, 210, 200));
        let parts = uncut(shape, content, seen);
        assert_eq!(area(&parts), 209 * 100 - 11 * 12);
        assert!(uncut(shape, rect(400, 0, 9, 9), whole).is_empty());
    }
}
