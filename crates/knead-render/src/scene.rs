use std::collections::HashMap;

use smithay::{
    backend::renderer::{
        element::{
            Id, Kind,
            solid::SolidColorRenderElement,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::GlesRenderer,
        utils::CommitCounter,
    },
    desktop::PopupManager,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_elements,
    utils::{Logical, Physical, Point, Rectangle, Scale},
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
    pub border: Option<Border>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    pub width: f64,
    /// Premultiplied.
    pub colour: [f32; 4],
}

type Surface = WaylandSurfaceRenderElement<GlesRenderer>;

render_elements! {
    pub(crate) Drawable<=GlesRenderer>;
    Window=CropRenderElement<RescaleRenderElement<Surface>>,
    Popup=Surface,
    Solid=SolidColorRenderElement,
}

/// Border pieces keep their identity between frames so that only what
/// changed is drawn again.
struct BorderState {
    ids: [Id; 4],
    colour: [f32; 4],
    commit: CommitCounter,
    seen: bool,
}

#[derive(Default)]
pub(crate) struct SceneBuilder {
    borders: HashMap<u64, BorderState>,
}

impl SceneBuilder {
    pub fn build(
        &mut self,
        renderer: &mut GlesRenderer,
        items: &[Item],
        scale: f64,
    ) -> Vec<Drawable> {
        let output_scale = Scale::from(scale);
        let mut out = Vec::new();
        for state in self.borders.values_mut() {
            state.seen = false;
        }
        for item in items {
            let area = physical(item.rect, scale);
            let origin = area.loc.to_f64() - item.geometry.loc.to_f64().to_physical(scale);

            for (popup, offset) in PopupManager::popups_for_surface(&item.surface) {
                let at =
                    area.loc.to_f64() + (offset - popup.geometry().loc).to_f64().to_physical(scale);
                out.extend(render_elements_from_surface_tree::<_, Drawable>(
                    renderer,
                    popup.wl_surface(),
                    at.to_i32_round(),
                    output_scale,
                    item.alpha,
                    Kind::Unspecified,
                ));
            }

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
                CropRenderElement::from_element(fitted, output_scale, area).map(Drawable::Window)
            }));

            if let Some(border) = item.border.filter(|b| b.width > 0.0) {
                self.border(item, border, area, scale, &mut out);
            }
        }
        self.borders.retain(|_, state| state.seen);
        out
    }

    fn border(
        &mut self,
        item: &Item,
        border: Border,
        inner: Rectangle<i32, Physical>,
        scale: f64,
        out: &mut Vec<Drawable>,
    ) {
        let colour = border.colour.map(|c| c * item.alpha);
        let state = self.borders.entry(item.key).or_insert_with(|| BorderState {
            ids: std::array::from_fn(|_| Id::new()),
            colour,
            commit: CommitCounter::default(),
            seen: true,
        });
        state.seen = true;
        if state.colour != colour {
            state.colour = colour;
            state.commit.increment();
        }
        let b = ((border.width * scale).round() as i32).max(1);
        let (x, y) = (inner.loc.x, inner.loc.y);
        let (w, h) = (inner.size.w, inner.size.h);
        let sides = [
            ((x - b, y - b), (w + 2 * b, b)),
            ((x - b, y + h), (w + 2 * b, b)),
            ((x - b, y), (b, h)),
            ((x + w, y), (b, h)),
        ];
        for (id, (loc, size)) in state.ids.iter().zip(sides) {
            out.push(Drawable::Solid(SolidColorRenderElement::new(
                id.clone(),
                Rectangle::new(loc.into(), size.into()),
                state.commit,
                colour,
                Kind::Unspecified,
            )));
        }
    }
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
