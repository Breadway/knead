//! Bars, wallpapers, launchers and the panel: anything using layer-shell.
//!
//! Surfaces whose name starts with `bread-shell` are part of the panel. Their
//! app draws only the contents. Knead draws the shape around them and moves
//! it, so an animation costs the app nothing.

use knead_core::{Motion, Placed, Rect, spring::Spring, tree::Side};
use knead_render::{Border, Item, Join, Panel, Window};
use serde_json::{Value, json};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{LayerSurface, PopupKind, WindowSurfaceType, layer_map_for_output},
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        shell::{
            wlr_layer::{
                Anchor, KeyboardInteractivity, Layer, LayerSurface as WlrLayer, LayerSurfaceData,
                WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::PopupSurface,
        },
    },
};

use crate::state::{Hit, Knead, tell_scale};

const PANEL: &str = "bread-shell";
/// A notification. It stays when the bar leaves, and moves up in its place.
const TOAST: &str = "bread-shell-toast";
/// The part of the shell that can show a workspace.
const PREVIEWER: &str = "bread-shell-panel";
/// Added to a window's own render key for its small copy.
const SMALL: u64 = 1 << 52;
/// Render keys for layers start here, well clear of window ids.
const FIRST_KEY: u64 = 1 << 40;

struct Entry {
    surface: LayerSurface,
    key: u64,
    layer: Layer,
    panel: bool,
    toast: bool,
    /// Rises from the bottom of the screen.
    low: bool,
    anchor: Anchor,
    motion: Motion,
    alpha: Spring,
    /// It has something to show. If not, it is on its way out.
    mapped: bool,
}

#[derive(Default)]
pub struct Layers {
    entries: Vec<Entry>,
    next: u64,
    /// The one that was clicked, if it takes the keyboard on demand.
    clicked: Option<LayerSurface>,
    /// How far bars have moved out of the way of a full screen window.
    away: Option<Spring>,
}

impl Layers {
    fn away(&self) -> f64 {
        self.away.map_or(0.0, |s| s.value)
    }

    pub fn animating(&self) -> bool {
        self.away.is_some_and(|s| !s.settled())
            || self
                .entries
                .iter()
                .any(|e| !e.mapped || e.motion.moving() || !e.alpha.settled())
    }

    pub fn step(&mut self, spring: knead_core::spring::SpringConfig, dt: f64) -> bool {
        if let Some(away) = &mut self.away {
            away.step(spring, dt);
        }
        for e in &mut self.entries {
            e.motion.step(spring, dt);
            e.alpha.step(spring, dt);
        }
        self.entries.retain(|e| {
            e.mapped
                || if e.low {
                    e.motion.moving()
                } else if e.panel {
                    e.motion.now().h.min(e.motion.now().w) > 1.0
                } else {
                    e.alpha.value > 0.004
                }
        });
        self.animating()
    }
}

/// Which part of the shell a surface of its is.
fn part_of(name: &str) -> &'static str {
    match name {
        TOAST => "notices",
        PREVIEWER => "panel",
        "bread-shell-hints" => "hints",
        _ => "bar",
    }
}

/// The edge of the screen that a layer hangs from. `bar` is where ours is, and
/// all that comes out of it.
fn hangs_from(anchor: Anchor, panel: bool, bar: Side) -> Side {
    let without = |side| anchor == Anchor::all().difference(side);
    if without(Anchor::RIGHT) {
        Side::Left
    } else if without(Anchor::LEFT) {
        Side::Right
    } else if panel && !without(Anchor::TOP) && !without(Anchor::BOTTOM) {
        bar
    } else if anchor.contains(Anchor::BOTTOM) && !anchor.contains(Anchor::TOP) {
        Side::Bottom
    } else {
        Side::Top
    }
}

/// A panel that is still, or again, in the edge it hangs from.
fn folded(r: Rect, side: Side, depth: f64) -> Rect {
    match side {
        Side::Top => Rect { h: depth, ..r },
        Side::Bottom => Rect::new(r.x, r.y + r.h, r.w, depth),
        Side::Left => Rect { w: depth, ..r },
        Side::Right => Rect::new(r.x + r.w, r.y, depth, r.h),
    }
}

/// Along the whole edge, as a bar is.
fn spans(r: Rect, side: Side, screen: Rect) -> bool {
    match side {
        Side::Top | Side::Bottom => r.w >= screen.w,
        Side::Left | Side::Right => r.h >= screen.h,
    }
}

fn has_content(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
}

impl WlrLayerShellHandler for Knead {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayer,
        output: Option<WlOutput>,
        _: Layer,
        namespace: String,
    ) {
        let layer = LayerSurface::new(surface, namespace);
        let output = output.and_then(|o| Output::from_resource(&o));
        let output = output.as_ref().unwrap_or(&self.output);
        let _ = layer_map_for_output(output).map_layer(&layer);
        let scale = output.current_scale().fractional_scale();
        layer.with_surfaces(|surface, states| tell_scale(surface, states, scale));
    }

    fn new_popup(&mut self, _: WlrLayer, popup: PopupSurface) {
        self.keep_on_screen(&popup);
        let _ = self.popups.track_popup(PopupKind::Xdg(popup));
    }

    fn layer_destroyed(&mut self, surface: WlrLayer) {
        let root = surface.wl_surface().clone();
        self.on_screen_of(&root, |state| state.forget_layer(&surface));
    }
}

impl Knead {
    /// The bars and panels on one screen, and where they are on it.
    pub fn describe_layers(layers: &Layers) -> Value {
        let shown = layers.entries.iter().filter(|e| e.mapped);
        shown
            .map(|e| json!({ "name": e.surface.namespace(), "rect": e.motion.target() }))
            .collect()
    }

    /// The names of the bars and panels on every screen.
    pub fn layer_names(&self) -> Vec<String> {
        let others = self.others.iter().flat_map(|m| &m.layers.entries);
        let all = self.layers.entries.iter().chain(others);
        let shown = all.filter(|e| e.mapped);
        let mut names: Vec<String> = shown.map(|e| e.surface.namespace().to_owned()).collect();
        names.sort();
        names
    }

    fn forget_layer(&mut self, surface: &WlrLayer) {
        let found = {
            let mut map = layer_map_for_output(&self.output);
            let found = map.layers().find(|l| l.layer_surface() == surface).cloned();
            if let Some(layer) = &found {
                map.unmap_layer(layer);
            }
            found
        };
        if let Some(layer) = found {
            self.hide_layer(&layer);
            self.layers_changed();
        }
    }
}

impl Knead {
    /// Returns false if the surface does not belong to a layer.
    pub fn commit_layer(&mut self, root: &WlSurface) -> bool {
        let layer = layer_map_for_output(&self.output)
            .layer_for_surface(root, WindowSurfaceType::TOPLEVEL)
            .cloned();
        let Some(layer) = layer else {
            return false;
        };
        layer_map_for_output(&self.output).arrange();
        let configured = with_states(root, |states| {
            states
                .data_map
                .get::<LayerSurfaceData>()
                .and_then(|d| d.lock().ok().map(|d| d.initial_configure_sent))
                .unwrap_or(false)
        });
        let shown = self.layers.entries.iter();
        let shown = shown.filter(|e| e.mapped).any(|e| e.surface == layer);
        if shown && !has_content(root) {
            // Hidden, which also makes it unconfigured again.
            self.hide_layer(&layer);
        } else if !configured {
            layer.layer_surface().send_configure();
        } else if has_content(root) {
            self.show_layer(&layer);
        } else {
            self.hide_layer(&layer);
        }
        self.layers_changed();
        true
    }

    fn show_layer(&mut self, layer: &LayerSurface) {
        let Some(at) = layer_map_for_output(&self.output).layer_geometry(layer) else {
            return;
        };
        let state = layer.cached_state();
        let rect = Rect::new(
            f64::from(at.loc.x),
            f64::from(at.loc.y),
            f64::from(at.size.w.max(1)),
            f64::from(at.size.h.max(1)),
        );
        let entries = &mut self.layers.entries;
        if let Some(e) = entries.iter_mut().find(|e| e.surface == *layer) {
            e.layer = state.layer;
            e.anchor = state.anchor;
            e.mapped = true;
            e.alpha.target = 1.0;
            if e.panel {
                e.motion.aim(rect);
            } else {
                e.motion = Motion::at(rect);
            }
            return;
        }
        let panel = layer.namespace().starts_with(PANEL);
        let screen = self.screen_size();
        // With the bar down there it rises out of that, like any other panel.
        let low =
            panel && state.anchor == Anchor::BOTTOM && self.world.look.bar_side != Side::Bottom;
        let side = hangs_from(state.anchor, panel, self.world.look.bar_side);
        let mut motion = Motion::at(rect);
        if low {
            motion = Motion::at(Rect {
                y: screen.h,
                ..rect
            });
            motion.aim(rect);
        } else if panel {
            // Comes out of the bar, or of the screen's edge if it is the bar.
            let mut from = folded(rect, side, 1.0);
            if !spans(rect, side, Rect::new(0.0, 0.0, screen.w, screen.h)) {
                match side {
                    Side::Top | Side::Bottom => {
                        from.w *= 0.7;
                        from.x += rect.w * 0.15;
                    }
                    Side::Left | Side::Right => {
                        from.h *= 0.7;
                        from.y += rect.h * 0.15;
                    }
                }
            }
            motion = Motion::at(from);
            motion.aim(rect);
        }
        self.layers.next += 1;
        let mut alpha = Spring::at(if panel { 1.0 } else { 0.0 }, 0.0005);
        alpha.target = 1.0;
        self.output.enter(layer.wl_surface());
        self.layers.entries.push(Entry {
            surface: layer.clone(),
            key: FIRST_KEY + self.layers.next,
            layer: state.layer,
            panel,
            toast: layer.namespace() == TOAST,
            low,
            anchor: state.anchor,
            motion,
            alpha,
            mapped: true,
        });
    }

    fn hide_layer(&mut self, layer: &LayerSurface) {
        let bottom = self.screen_size().h;
        let bar = self.world.look.bar_side;
        if self.layers.clicked.as_ref() == Some(layer) {
            self.layers.clicked = None;
        }
        if let Some(e) = self
            .layers
            .entries
            .iter_mut()
            .find(|e| e.surface == *layer && e.mapped)
        {
            if e.surface.namespace() == PREVIEWER {
                self.preview_of = None;
            }
            e.mapped = false;
            if e.low {
                let r = e.motion.target();
                e.motion.aim(Rect { y: bottom, ..r });
            } else if e.panel {
                let r = e.motion.target();
                e.motion
                    .aim(folded(r, hangs_from(e.anchor, true, bar), 0.0));
            } else {
                e.alpha.target = 0.0;
            }
        }
    }

    /// Room for windows, and who has the keyboard, may both be different now.
    pub fn layers_changed(&mut self) {
        let zone = layer_map_for_output(&self.output).non_exclusive_zone();
        let size = self.screen_size();
        let mut reserved = [
            f64::from(zone.loc.y),
            size.w - f64::from(zone.loc.x + zone.size.w),
            size.h - f64::from(zone.loc.y + zone.size.h),
            f64::from(zone.loc.x),
        ];
        // A bar that comes and goes passes over the windows.
        if self.world.look.bar_autohide {
            reserved[match self.world.look.bar_side {
                Side::Top => 0,
                Side::Right => 1,
                Side::Bottom => 2,
                Side::Left => 3,
            }] = 0.0;
        }
        reserved[2] = reserved[2].max(self.keys_room());
        self.world.set_reserved(reserved);
        self.changed();
        self.refocus();
    }

    pub fn arrange_layers(&mut self) {
        layer_map_for_output(&self.output).arrange();
        let layers: Vec<_> = self
            .layers
            .entries
            .iter()
            .filter(|e| e.mapped)
            .map(|e| e.surface.clone())
            .collect();
        for layer in layers {
            self.show_layer(&layer);
        }
        self.layers_changed();
    }

    /// Bars leave when a window fills the screen, unless a panel is open.
    pub fn aim_bars(&mut self) {
        let screen = self.screen_size();
        let screen = Rect::new(0.0, 0.0, screen.w, screen.h);
        let bar = self.world.look.bar_side;
        let open = self.layers.entries.iter().any(|e| {
            let side = hangs_from(e.anchor, true, bar);
            let is_bar = spans(e.motion.target(), side, screen);
            e.panel && !e.toast && !e.low && e.mapped && !is_bar
        });
        let full = self.world.is_covered();
        // Something in the hand may be meant for the bar.
        let away = (full || self.world.look.bar_autohide && !self.at_bar)
            && !open
            && !self.world.zoomed()
            && self.carrying.is_none();
        self.layers
            .away
            .get_or_insert_with(|| Spring::at(0.0, 0.0005))
            .target = f64::from(u8::from(away));
    }

    /// The layer that has the keyboard instead of a window.
    pub fn layer_focus(&self) -> Option<WlSurface> {
        let exclusive = self.layers.entries.iter().rev().find(|e| {
            e.mapped
                && matches!(e.layer, Layer::Top | Layer::Overlay)
                && e.surface.cached_state().keyboard_interactivity
                    == KeyboardInteractivity::Exclusive
        });
        exclusive
            .map(|e| &e.surface)
            .or(self.layers.clicked.as_ref())
            .map(|l| l.wl_surface().clone())
    }

    /// A press landed on `surface`, or on no layer at all.
    pub fn click_layer(&mut self, surface: Option<&WlSurface>) {
        let layer = surface.and_then(|surface| {
            layer_map_for_output(&self.output)
                .layer_for_surface(surface, WindowSurfaceType::ALL)
                .cloned()
        });
        if layer.is_none() {
            self.broadcast("dismiss", &serde_json::Value::Null);
        }
        self.layers.clicked = layer.filter(|l| l.can_receive_keyboard_focus());
        self.refocus();
    }

    /// Where a layer or one of its popups starts on screen.
    pub fn layer_origin(&self, root: &WlSurface) -> Option<Point<i32, Logical>> {
        let map = layer_map_for_output(&self.output);
        let layer = map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)?;
        map.layer_geometry(layer).map(|r| r.loc)
    }

    pub fn layer_under(&self, at: Point<f64, Logical>, levels: &[Layer]) -> Option<Hit> {
        for level in levels {
            for e in self.layers.entries.iter().rev() {
                let away = *level == Layer::Top && self.layers.away() > 0.5;
                if e.layer != *level || !e.mapped || (away && !e.toast) {
                    continue;
                }
                let mut r = e.motion.target();
                if away {
                    let screen = self.screen_size();
                    match hangs_from(e.anchor, e.panel, self.world.look.bar_side) {
                        Side::Top => r.y = 0.0,
                        Side::Bottom => r.y = screen.h - r.h,
                        Side::Left => r.x = 0.0,
                        Side::Right => r.x = screen.w - r.w,
                    }
                }
                let origin = Point::from((r.x, r.y));
                if let Some((surface, offset)) =
                    e.surface.surface_under(at - origin, WindowSurfaceType::ALL)
                {
                    return Some(Hit::Layer(surface, offset.to_f64() + origin));
                }
            }
        }
        None
    }

    pub fn release_layers(&self, time: std::time::Duration) {
        for e in self.layers.entries.iter().filter(|e| e.mapped) {
            e.surface
                .send_frame(&self.output, time, None, |_, _| Some(self.output.clone()));
        }
    }

    /// The windows in the preview, placed from the corner of the panel.
    pub fn previewed(&self) -> Vec<Placed> {
        self.preview_of
            .map(|(number, into)| self.world.miniature(number, into))
            .unwrap_or_default()
    }

    /// `panel` is where the panel is now, on its way to `full`.
    fn draw_preview(&self, panel: Rect, full: Rect, items: &mut Vec<Item>) {
        // Only once there is room, since these are not cut off by the panel.
        let part = (panel.h / full.h.max(1.0)).min(panel.w / full.w.max(1.0));
        let alpha = ((part - 0.9) * 10.0).clamp(0.0, 1.0);
        if alpha == 0.0 {
            return;
        }
        let look = &self.world.look;
        for placed in self.previewed() {
            let Some(window) = self.windows.get(&placed.id) else {
                continue;
            };
            let Some(surface) = window.wl_surface() else {
                continue;
            };
            let r = placed.rect;
            let at = (r.x + panel.x, r.y + panel.y);
            items.push(Item::Window(Window {
                key: placed.id.0 | SMALL,
                surface: Some(surface.into_owned()),
                rect: Rectangle::new(at.into(), (r.w, r.h).into()),
                geometry: window.geometry(),
                stretch: true,
                alpha: alpha as f32,
                border: Some(Border {
                    width: 0.0,
                    colour: look.inactive_border,
                }),
                lifted: false,
                frame_scale: placed.scale.max(0.4),
                opacity: 1.0,
                rounding: None,
                shadow: true,
                blur: false,
            }));
        }
    }

    pub fn draw_layers(&self, levels: &[Layer], items: &mut Vec<Item>) {
        let screen = self.screen_size();
        for level in levels {
            for e in self
                .layers
                .entries
                .iter()
                .rev()
                .filter(|e| e.layer == *level)
            {
                let mut r = e.motion.now();
                let side = hangs_from(e.anchor, e.panel, self.world.look.bar_side);
                if *level == Layer::Top {
                    let away = self.layers.away();
                    if e.low {
                        // Above everything, wherever the bar is.
                    } else if e.toast {
                        match side {
                            Side::Top => r.y -= r.y * away,
                            Side::Bottom => r.y += (screen.h - r.h - r.y) * away,
                            Side::Left => r.x -= r.x * away,
                            Side::Right => r.x += (screen.w - r.w - r.x) * away,
                        }
                    } else {
                        // Far enough to take the curves beside a bar with it.
                        match side {
                            Side::Top => r.y -= (r.y + r.h + 20.0) * away,
                            Side::Bottom => r.y += (screen.h + 20.0 - r.y) * away,
                            Side::Left => r.x -= (r.x + r.w + 20.0) * away,
                            Side::Right => r.x += (screen.w + 20.0 - r.x) * away,
                        }
                    }
                }
                if e.surface.namespace() == PREVIEWER && e.mapped {
                    self.draw_preview(r, e.motion.target(), items);
                }
                items.push(Item::Window(Window {
                    key: e.key,
                    surface: e.mapped.then(|| e.surface.wl_surface().clone()),
                    rect: Rectangle::new((r.x, r.y).into(), (r.w, r.h).into()),
                    geometry: Rectangle::from_size(e.surface.geometry().size),
                    stretch: false,
                    alpha: e.alpha.value.clamp(0.0, 1.0) as f32,
                    border: None,
                    lifted: false,
                    frame_scale: 1.0,
                    opacity: 1.0,
                    rounding: None,
                    shadow: true,
                    blur: self.rules.blurs_layer(e.surface.namespace()),
                }));
                let look = self.world.look.part(part_of(e.surface.namespace()));
                let radius = look.theme.panel_radius;
                if e.low {
                    // Reaches past the screen, so only its top is rounded.
                    r.h += 2.0 * radius;
                }
                if e.panel {
                    items.push(Item::Panel(Panel {
                        key: ("layer", e.key),
                        rect: Rectangle::new((r.x, r.y).into(), (r.w, r.h).into()),
                        radius,
                        colour: look.panel,
                        alpha: 1.0,
                        border: None,
                        join: (!e.low).then(|| {
                            let upright = matches!(side, Side::Left | Side::Right);
                            let (from, to, end) = match upright {
                                true => (r.y, r.y + r.h, screen.h),
                                false => (r.x, r.x + r.w, screen.w),
                            };
                            Join {
                                start: from < 1.0,
                                end: to > end - 1.0,
                                back: matches!(side, Side::Bottom | Side::Right),
                                upright,
                            }
                        }),
                    }));
                }
            }
        }
    }
}
