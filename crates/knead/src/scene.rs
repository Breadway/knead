//! Describes the screen for knead-render, front to back.

use knead_core::{Placed, Rect, WindowId};
use knead_render::{Align, Border, Item, Label, Panel, Pointer, Window};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::Resource,
    utils::{Logical, Point, Rectangle},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        shell::{wlr_layer::Layer, xdg::XdgToplevelSurfaceData},
    },
};

use crate::state::Knead;

/// Render key for what is being dragged, clear of windows and layers.
const CARRIED: u64 = 1 << 51;

fn area(r: Rect) -> Rectangle<f64, Logical> {
    Rectangle::new((r.x, r.y).into(), (r.w, r.h).into())
}

fn faded(colour: [f32; 4], by: f32) -> [f32; 4] {
    colour.map(|c| c * by)
}

impl Knead {
    /// An app's name and its window's title.
    pub fn names(&self, id: WindowId) -> (Option<String>, Option<String>) {
        self.windows
            .get(&id)
            .map(Self::names_of)
            .unwrap_or_default()
    }

    pub fn names_of(window: &smithay::desktop::Window) -> (Option<String>, Option<String>) {
        if let Some(x11) = window.x11_surface() {
            return (Some(x11.class()), Some(x11.title()));
        }
        window
            .toplevel()
            .and_then(|toplevel| {
                with_states(toplevel.wl_surface(), |states| {
                    let data = states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()?
                        .lock()
                        .ok()?;
                    Some((data.app_id.clone(), data.title.clone()))
                })
            })
            .unwrap_or_default()
    }

    pub fn scene(&self) -> Vec<Item> {
        let carried = self.carried().filter(|_| self.is_active());
        let mut items: Vec<Item> = carried.into_iter().collect();
        self.draw_layers(&[Layer::Overlay, Layer::Top], &mut items);
        self.draw_loose_x11(&mut items);
        let mut preview = self.preview();
        for placed in self.world.visible() {
            // The preview goes over the windows it is about to move, and
            // under the one in the hand.
            if !placed.picture || self.world.zoomed() && !placed.lifted {
                items.append(&mut preview);
            }
            self.tabs(&placed, &mut items);
            items.extend(self.window(&placed).map(Item::Window));
        }
        items.append(&mut preview);
        self.plates(&mut items);
        self.draw_layers(&[Layer::Bottom, Layer::Background], &mut items);
        self.draw_wallpaper(&mut items);
        items
    }

    /// The mouse pointer, unless the desktop outside draws it.
    pub fn pointer_item(&self) -> Option<Item> {
        let (shape, surface) = match &self.cursor {
            _ if !self.gfx.draws_pointer() || self.touch.last => return None,
            CursorImageStatus::Hidden => return None,
            CursorImageStatus::Named(icon) => (*icon, None),
            CursorImageStatus::Surface(surface) if surface.is_alive() => {
                let tip = with_states(surface, |states| {
                    let data = states.data_map.get::<CursorImageSurfaceData>();
                    data.and_then(|d| Some(d.lock().ok()?.hotspot))
                });
                (
                    CursorIcon::Default,
                    Some((surface.clone(), tip.unwrap_or_default())),
                )
            }
            CursorImageStatus::Surface(_) => (CursorIcon::Default, None),
        };
        Some(Item::Pointer(Pointer {
            at: self.pointer_at,
            shape,
            surface,
        }))
    }

    /// The picture an app gave of what is being dragged.
    fn carried(&self) -> Option<Item> {
        let surface = self.carrying.clone()??;
        let size = with_renderer_surface_state(&surface, |s| s.surface_size())??;
        // Beside the pointer, so that it hides nothing below.
        let at = self.pointer_at + Point::from((12.0, 10.0));
        Some(Item::Window(Window {
            key: CARRIED,
            surface: Some(surface),
            rect: Rectangle::new(at, size.to_f64()),
            geometry: Rectangle::from_size(size),
            stretch: false,
            alpha: 1.0,
            border: None,
            lifted: false,
            frame_scale: 1.0,
            opacity: 1.0,
            rounding: None,
            shadow: true,
            blur: false,
        }))
    }

    fn window(&self, placed: &Placed) -> Option<Window> {
        let look = &self.world.look;
        let border = (!placed.fullscreen).then_some(Border {
            width: self.border_of(placed.id) * placed.scale,
            colour: if placed.focused && self.is_active() {
                look.active_border
            } else {
                look.inactive_border
            },
        });
        let r = placed.rect.inset(border.map_or(0.0, |b| b.width));
        let window = self.windows.get(&placed.id).filter(|_| !placed.closed);
        if window.is_none() && !placed.closed {
            return None;
        }
        let drawn = self.drawn.get(&placed.id).copied().unwrap_or_default();
        Some(Window {
            key: placed.id.0,
            surface: match window {
                Some(window) => Some(window.wl_surface()?.into_owned()),
                None => None,
            },
            rect: area(r),
            geometry: window.map(|w| w.geometry()).unwrap_or_default(),
            stretch: placed.moving || placed.picture,
            alpha: placed.alpha,
            border,
            lifted: placed.lifted,
            frame_scale: placed.scale,
            // Nothing is behind one that fills the screen.
            opacity: if placed.fullscreen {
                1.0
            } else {
                drawn.opacity
            },
            blur: drawn.blur,
            rounding: drawn.rounding,
            shadow: drawn.shadow,
        })
    }

    fn tabs(&self, placed: &Placed, items: &mut Vec<Item>) {
        let Some(tabs) = self.world.tabs(placed.id) else {
            return;
        };
        let look = &self.world.look;
        let theme = &look.theme;
        for (id, r) in &tabs.tabs {
            let front = *id == tabs.active;
            let (class, title) = self.names(*id);
            let s = tabs.scale;
            items.push(Item::Label(Label {
                key: ("tab", id.0),
                text: title.or(class).unwrap_or_default(),
                at: (r.x + theme.tab_pad * s, r.y + r.h / 2.0).into(),
                align: Align::Left,
                size: theme.tab_text,
                spacing: 0.0,
                width: r.w / s - 2.0 * theme.tab_pad,
                scale: s,
                colour: if front {
                    look.on_accent()
                } else {
                    faded(look.text, theme.tab_label_alpha as f32)
                },
                alpha: placed.alpha,
            }));
            items.push(Item::Panel(Panel {
                key: ("tab", id.0),
                rect: area(*r),
                radius: theme.tab_radius * s,
                colour: if front {
                    look.active_border
                } else {
                    faded(look.panel, theme.tab_plate_alpha as f32)
                },
                alpha: placed.alpha,
                border: None,
                join: None,
            }));
        }
    }

    fn preview(&self) -> Vec<Item> {
        let Some(preview) = self.world.preview() else {
            return Vec::new();
        };
        let look = &self.world.look;
        let theme = &look.theme;
        let (r, s) = (preview.rect, preview.scale);
        let mut items = Vec::new();
        if preview.stack {
            let middle = r.centre();
            items.push(Item::Label(Label {
                key: ("drop", 0),
                text: "Stack as tabs".into(),
                at: (middle.x, middle.y).into(),
                align: Align::Centre,
                size: theme.drop_text,
                spacing: 0.0,
                width: 400.0,
                scale: 1.0,
                colour: look.on_accent(),
                alpha: preview.alpha,
            }));
            items.push(Item::Panel(Panel {
                key: ("drop", 1),
                rect: area(Rect::new(
                    middle.x - theme.drop_width / 2.0,
                    middle.y - theme.drop_height / 2.0,
                    theme.drop_width,
                    theme.drop_height,
                )),
                radius: theme.drop_radius,
                colour: look.active_border,
                alpha: preview.alpha,
                border: None,
                join: None,
            }));
        }
        items.push(Item::Panel(Panel {
            key: ("drop", 0),
            rect: area(r.inset(theme.preview_border)),
            radius: look.rounding * s,
            colour: faded(look.active_border, theme.preview_fill_alpha as f32),
            alpha: preview.alpha,
            border: Some(Border {
                width: theme.preview_border,
                colour: look.active_border,
            }),
            join: None,
        }));
        items
    }

    fn plates(&self, items: &mut Vec<Item>) {
        let look = &self.world.look;
        let theme = &look.theme;
        for plate in self.world.plates() {
            let (r, s, n) = (plate.rect, plate.scale, plate.number as u64);
            let mut apps: Vec<String> = Vec::new();
            for id in &plate.windows {
                if let Some(app) = self.names(*id).0
                    && !apps.contains(&app)
                {
                    apps.push(app);
                }
            }
            let names = match (&plate.name, apps.is_empty()) {
                (None, true) => "Empty".into(),
                (None, false) => apps.join(", "),
                (Some(name), true) => name.clone(),
                (Some(name), false) => format!("{name}: {}", apps.join(", ")),
            };
            let (tall, wide) = (theme.overview_number_height, theme.overview_number_width);
            let inset = theme.overview_number_inset;
            let y = r.y - theme.overview_plate_gap - tall / 2.0;
            items.push(Item::Label(Label {
                key: ("plate", n),
                text: n.to_string(),
                at: (r.x + wide / 2.0 + inset, y).into(),
                align: Align::Centre,
                size: theme.overview_number_size,
                spacing: 0.0,
                width: 60.0,
                scale: 1.0,
                colour: if plate.lit {
                    look.on_accent()
                } else {
                    look.text
                },
                alpha: plate.alpha,
            }));
            items.push(Item::Panel(Panel {
                key: ("plate number", n),
                rect: area(Rect::new(r.x + inset, y - tall / 2.0, wide, tall)),
                radius: theme.overview_number_radius,
                colour: if plate.lit {
                    look.active_border
                } else {
                    look.panel
                },
                alpha: plate.alpha,
                border: None,
                join: None,
            }));
            items.push(Item::Label(Label {
                key: ("plate names", n),
                text: names,
                at: (r.x + wide + theme.overview_name_gap, y).into(),
                align: Align::Left,
                size: theme.overview_name_size,
                spacing: 0.0,
                width: r.w - wide - theme.overview_name_pad,
                scale: 1.0,
                colour: look.text,
                alpha: plate.alpha,
            }));
            items.push(Item::Panel(Panel {
                key: ("plate", n),
                rect: area(r),
                radius: theme.overview_plate_radius * s,
                colour: faded(look.panel, theme.overview_plate_alpha as f32),
                alpha: plate.alpha,
                border: plate.lit.then_some(Border {
                    width: theme.overview_border,
                    colour: look.active_border,
                }),
                join: None,
            }));
        }
    }
}
