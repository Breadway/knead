//! Shape shaders work in screen pixels, taken from `gl_FragCoord`, so they do
//! not care how an app's picture is scaled, cropped or rotated.

use smithay::backend::renderer::gles::{
    GlesError, GlesPixelProgram, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
};
use smithay::utils::{Physical, Rectangle};

/// `fb` maps a framebuffer row to a screen row: `fb.x * row + fb.y`.
const SHAPE: &str = "
uniform vec2 fb;
uniform vec4 rect;
uniform float radius;

float distance_to(vec4 r, float rounding) {
    vec2 p = vec2(gl_FragCoord.x, fb.x * gl_FragCoord.y + fb.y);
    vec2 half_size = r.zw * 0.5;
    vec2 q = abs(p - r.xy - half_size) - half_size + rounding;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rounding;
}

float coverage(float d) {
    return clamp(0.5 - d, 0.0, 1.0);
}
";

const TEXTURE: &str = "
varying vec2 v_coords;
uniform float alpha;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 colour = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    colour.a = 1.0;
#endif
    // Hides the banding that eight bits leave in a smooth blur.
    // Avoids the usual sin() trick: AMD's sin() fails on numbers this large.
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
    colour.rgb += dither * noise / 255.0;
    gl_FragColor = colour * alpha * coverage(distance_to(rect, radius));
}
";

/// Solid wherever the window inside does not fully cover it, so nothing behind
/// shows through at the smoothed corners.
const BORDER: &str = "
uniform float alpha;
uniform vec4 colour;
uniform float width;

void main() {
    vec4 outer = vec4(rect.xy - width, rect.zw + 2.0 * width);
    float outer_radius = radius > 0.0 ? radius + width : 0.0;
    float inside = step(1.0, coverage(distance_to(rect, radius)));
    gl_FragColor = colour * alpha * coverage(distance_to(outer, outer_radius)) * (1.0 - inside);
}
";

const FILL: &str = "
uniform float alpha;
uniform vec4 colour;

void main() {
    gl_FragColor = colour * alpha * coverage(distance_to(rect, radius));
}
";

/// Hangs from whatever is above: square at the top with a curve on each side,
/// or a curve below where it runs along the edge of the screen. The other way
/// round if it is `up`.
const JOINED: &str = "
uniform float alpha;
uniform vec4 colour;
uniform float curve;
uniform float start;
uniform float end;
uniform float back;
uniform float upright;

float hollow(vec2 p, vec2 corner, vec2 centre) {
    vec2 inside = step(corner, p) * step(p, corner + curve);
    return inside.x * inside.y * clamp(length(p - centre) - curve + 0.5, 0.0, 1.0);
}

void main() {
    vec2 p = vec2(gl_FragCoord.x, fb.x * gl_FragCoord.y + fb.y);
    vec2 a = rect.xy;
    vec2 b = rect.xy + rect.zw;
    // Turned so that it always hangs from something above it.
    p = mix(p, p.yx, upright);
    a = mix(a, a.yx, upright);
    b = mix(b, b.yx, upright);
    p.y = mix(p.y, a.y + b.y - p.y, back);
    float flat_side = p.x < (a.x + b.x) * 0.5 ? start : end;
    float rounding = radius * (1.0 - flat_side);
    vec2 half_size = vec2(b.x - a.x, b.y - a.y + 100.0) * 0.5;
    vec2 q = abs(p - vec2(a.x, a.y - 100.0) - half_size) - half_size + rounding;
    float shape = coverage(min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rounding);
    // Only from its edge on, not into what it hangs from.
    shape *= clamp(p.y - a.y + 0.5, 0.0, 1.0);
    shape = max(shape, start > 0.5
        ? hollow(p, vec2(a.x, b.y), vec2(a.x + curve, b.y + curve))
        : hollow(p, vec2(a.x - curve, a.y), vec2(a.x - curve, a.y + curve)));
    shape = max(shape, end > 0.5
        ? hollow(p, vec2(b.x - curve, b.y), vec2(b.x - curve, b.y + curve))
        : hollow(p, vec2(b.x, a.y), vec2(b.x + curve, a.y + curve)));
    gl_FragColor = colour * alpha * shape;
}
";

const SHADOW: &str = "
uniform float alpha;
uniform vec4 colour;
uniform float range;
uniform float power;

void main() {
    float d = distance_to(rect, radius);
    float inside = step(1.0, coverage(d));
    float strength = pow(1.0 - clamp(d / range, 0.0, 1.0), power);
    gl_FragColor = colour * alpha * strength * (1.0 - inside);
}
";

#[derive(Debug, Clone)]
pub(crate) struct Shaders {
    pub rounded: GlesTexProgram,
    pub border: GlesPixelProgram,
    pub shadow: GlesPixelProgram,
    pub fill: GlesPixelProgram,
    pub joined: GlesPixelProgram,
}

impl Shaders {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let with = |extra: &[&'static str]| -> Vec<UniformName<'static>> {
            let mut names = vec![
                UniformName::new("fb", UniformType::_2f),
                UniformName::new("rect", UniformType::_4f),
                UniformName::new("radius", UniformType::_1f),
            ];
            names.extend(extra.iter().map(|name| {
                let kind = match *name {
                    "colour" => UniformType::_4f,
                    _ => UniformType::_1f,
                };
                UniformName::new(*name, kind)
            }));
            names
        };
        let texture = format!(
            "#version 100\n//_DEFINES_\n\
             #if defined(EXTERNAL)\n#extension GL_OES_EGL_image_external : require\n#endif\n\
             precision highp float;\nuniform float dither;\n{SHAPE}{TEXTURE}"
        );
        let pixel = |body: &str| format!("precision highp float;\n{SHAPE}{body}");
        Ok(Self {
            rounded: renderer.compile_custom_texture_shader(texture, &with(&["dither"]))?,
            border: renderer
                .compile_custom_pixel_shader(pixel(BORDER), &with(&["colour", "width"]))?,
            joined: renderer.compile_custom_pixel_shader(
                pixel(JOINED),
                &with(&["colour", "curve", "start", "end", "back", "upright"]),
            )?,
            fill: renderer.compile_custom_pixel_shader(pixel(FILL), &with(&["colour"]))?,
            shadow: renderer
                .compile_custom_pixel_shader(pixel(SHADOW), &with(&["colour", "range", "power"]))?,
        })
    }
}

/// How screen rows map to framebuffer rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rows {
    pub sign: i32,
    pub offset: i32,
}

/// A rounded rectangle in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shape {
    pub rect: Rectangle<i32, Physical>,
    pub radius: f32,
    pub rows: Rows,
}

impl Shape {
    pub fn uniforms(&self) -> Vec<Uniform<'static>> {
        let r = self.rect;
        vec![
            Uniform::new("fb", (self.rows.sign as f32, self.rows.offset as f32)),
            Uniform::new(
                "rect",
                (
                    r.loc.x as f32,
                    r.loc.y as f32,
                    r.size.w as f32,
                    r.size.h as f32,
                ),
            ),
            Uniform::new("radius", self.radius),
        ]
    }

    pub fn grown(&self, by: i32) -> Self {
        let r = self.rect;
        Self {
            rect: Rectangle::new(
                (r.loc.x - by, r.loc.y - by).into(),
                (r.size.w + 2 * by, r.size.h + 2 * by).into(),
            ),
            radius: if self.radius > 0.0 {
                self.radius + by as f32
            } else {
                0.0
            },
            rows: self.rows,
        }
    }
}
