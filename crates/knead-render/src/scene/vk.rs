//! Translate the same fitted surfaces and decoration strips that GLES draws.

use super::*;
use crate::vulkan::{Params, Source};
use smithay::backend::renderer::gles::UniformValue;

impl Drawable {
    pub(crate) fn layer(&self, scale: f64, hdr: bool) -> (Params, Source<'_>) {
        let dst = self.geometry(scale.into());
        let mut p = Params::new(dst, self.alpha(), hdr);
        let src = self.src();
        p.src = [
            src.loc.x as f32,
            src.loc.y as f32,
            src.size.w as f32,
            src.size.h as f32,
        ];
        p.screen[2] = match self.transform() {
            Transform::Normal => 0.,
            Transform::_90 => 1.,
            Transform::_180 => 2.,
            Transform::_270 => 3.,
            Transform::Flipped => 4.,
            Transform::Flipped90 => 5.,
            Transform::Flipped180 => 6.,
            Transform::Flipped270 => 7.,
        };
        let surface = match self {
            Self::Window(c) => Some((&c.source, &c.fx, &c.buffer)),
            Self::Popup(c) => Some((c.inner.texture(), &c.fx, c.inner.buffer())),
            _ => None,
        };
        if let Some((texture, fx, buffer)) = surface {
            if let Some(fx) = fx {
                p.clip(fx.shape, fx.space);
            }
            return match texture {
                WaylandSurfaceTexture::Texture(t) => (p, Source::Texture(t, Some(buffer))),
                WaylandSurfaceTexture::SolidColor(c) => {
                    p.style[0] = 1.;
                    p.colour = c.components();
                    (p, Source::Solid)
                }
            };
        }
        let source = match self {
            Self::Picture(pic) => {
                if let Some((_, shape)) = pic.rounded.as_ref() {
                    p.clip(*shape, pic.space);
                }
                Source::Texture(&pic.texture, None)
            }
            Self::Pointer(cursor) => Source::Pixels(&cursor.pixels),
            Self::Ring(ring) => {
                p.style[0] = 1.;
                for u in &ring.uniforms {
                    use UniformValue::{_1f, _4f};
                    match (u.name.as_ref(), &u.value) {
                        ("rect", _4f(x, y, w, h)) => p.rect = [*x, *y, *w, *h],
                        ("colour", _4f(r, g, b, a)) => p.colour = [*r, *g, *b, *a],
                        ("radius", _1f(r)) => p.style[1] = *r,
                        ("width", _1f(w)) => {
                            p.style[0] = 2.;
                            p.extra[0] = *w;
                        }
                        ("range", _1f(r)) => {
                            p.style[0] = 3.;
                            p.extra[0] = *r;
                        }
                        ("power", _1f(n)) => p.extra[1] = *n,
                        ("curve", _1f(c)) => {
                            p.style[0] = 4.;
                            p.extra[0] = *c;
                        }
                        ("start", _1f(v)) => p.join[0] = *v,
                        ("end", _1f(v)) => p.join[1] = *v,
                        ("back", _1f(v)) => p.join[2] = *v,
                        ("upright", _1f(v)) => p.join[3] = *v,
                        _ => (),
                    }
                }
                Source::Solid
            }
            Self::Backdrop(b) => {
                p.clip(b.shape, b.space);
                p.extra[2] = 1.;
                Source::Blur(b)
            }
            _ => unreachable!("only nested scene elements are translated"),
        };
        (p, source)
    }
}

impl Params {
    fn clip(&mut self, shape: Shape, space: Option<f32>) {
        let r = shape.rect;
        self.rect = [
            r.loc.x as f32,
            r.loc.y as f32,
            r.size.w as f32,
            r.size.h as f32,
        ];
        self.style[1] = shape.radius;
        self.style[3] = space.unwrap_or(-1.);
    }
}
