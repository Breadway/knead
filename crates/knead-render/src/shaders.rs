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

/// Operations for HDR output: ordinary colours become linear light in BT.2020
/// where 1.0 is 10,000 cd/m². A surface marked Hdr10 already holds PQ.
const HDR: &str = "
#ifdef HDR
const float WHITE_NITS = 203.0;
const float PEAK_NITS = 10000.0;
vec3 srgb_linear(vec3 c) {
    vec3 low = c / 12.92;
    vec3 high = pow((c + 0.055) / 1.055, vec3(2.4));
    return mix(low, high, step(vec3(0.04045), c));
}
vec3 to_2020(vec3 c) {
    return vec3(
        dot(c, vec3(0.6274, 0.3293, 0.0433)),
        dot(c, vec3(0.0691, 0.9195, 0.0114)),
        dot(c, vec3(0.0164, 0.0880, 0.8956)));
}
vec3 pq_decode(vec3 e) {
    const float m1 = 2610.0 / 16384.0;
    const float m2 = 2523.0 / 32.0;
    const float c1 = 3424.0 / 4096.0;
    const float c2 = 2413.0 / 128.0;
    const float c3 = 2392.0 / 128.0;
    vec3 p = pow(max(e, vec3(0.0)), vec3(1.0 / m2));
    vec3 d = max(c2 - c3 * p, vec3(1e-6));
    return pow(max(p - c1, vec3(0.0)) / d, vec3(1.0 / m1));
}
vec3 premultiplied_to_hdr(vec4 c, float space) {
    if (space > 1.5) {
        return c.rgb;
    }
    float a = max(c.a, 1e-6);
    vec3 e = c.rgb / a;
    vec3 lin = space > 0.5 ? pq_decode(e) : to_2020(srgb_linear(e) * (WHITE_NITS / PEAK_NITS));
    return lin * a;
}
vec4 solid_to_hdr(vec4 c) {
    float a = max(c.a, 1e-6);
    vec3 lin = to_2020(srgb_linear(c.rgb / a) * (WHITE_NITS / PEAK_NITS));
    return vec4(lin * a, c.a);
}
#else
vec4 solid_to_hdr(vec4 c) {
    return c;
}
#endif
";

const TEXTURE: &str = "
varying vec2 v_coords;
uniform float alpha;
#ifdef HDR
uniform float space;
#endif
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
#ifdef HDR
    colour = vec4(premultiplied_to_hdr(colour, space), colour.a);
#else
    // Hides the banding that eight bits leave in a smooth blur.
    // Avoids the usual sin() trick: AMD's sin() fails on numbers this large.
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
    colour.rgb += dither * noise / 255.0;
#endif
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
    gl_FragColor = solid_to_hdr(colour) * alpha * coverage(distance_to(outer, outer_radius)) * (1.0 - inside);
}
";

const FILL: &str = "
uniform float alpha;
uniform vec4 colour;

void main() {
    gl_FragColor = solid_to_hdr(colour) * alpha * coverage(distance_to(rect, radius));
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
    gl_FragColor = solid_to_hdr(colour) * alpha * shape;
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
    gl_FragColor = solid_to_hdr(colour) * alpha * strength * (1.0 - inside);
}
";

/// A window and the blur behind it at once, where neither is cut off. Drawing
/// one after the other fills all of those pixels twice.
const MERGED: &str = "#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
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
uniform sampler2D behind;
uniform vec2 fb;
uniform vec4 area;

void main() {
    vec2 p = vec2(gl_FragCoord.x, fb.x * gl_FragCoord.y + fb.y);
    vec4 under = texture2D(behind, (p - area.xy) * area.zw);
    // As in TEXTURE.
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;
    under.rgb += noise / 255.0;
    vec4 over = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    over.a = 1.0;
#endif
    over *= alpha;
    gl_FragColor = over + under * (1.0 - over.a);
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
        Self::compile_with(renderer, false)
    }

    pub fn compile_hdr(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        Self::compile_with(renderer, true)
    }

    fn compile_with(renderer: &mut GlesRenderer, hdr: bool) -> Result<Self, GlesError> {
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
        let define = if hdr { "#define HDR 1\n" } else { "" };
        let texture = format!(
            "#version 100\n{define}//_DEFINES_\n\
             #if defined(EXTERNAL)\n#extension GL_OES_EGL_image_external : require\n#endif\n\
             precision highp float;\nuniform float dither;\n{SHAPE}{HDR}{TEXTURE}"
        );
        let pixel = |body: &str| format!("{define}precision highp float;\n{SHAPE}{HDR}{body}");
        let texture_uniforms: &[&str] = if hdr {
            &["dither", "space"]
        } else {
            &["dither"]
        };
        Ok(Self {
            rounded: renderer.compile_custom_texture_shader(texture, &with(texture_uniforms))?,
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

    pub fn compile_merged(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
        let uniforms = [
            UniformName::new("behind", UniformType::_1i),
            UniformName::new("fb", UniformType::_2f),
            UniformName::new("area", UniformType::_4f),
        ];
        renderer.compile_custom_texture_shader(MERGED, &uniforms)
    }

    /// Linear light in BT.2020, 1.0 being 10,000 cd/m², to HDR10's PQ code.
    pub fn compile_final(renderer: &mut GlesRenderer) -> Result<GlesTexProgram, GlesError> {
        const FINAL: &str = "#version 100\n//_DEFINES_\nprecision highp float;\n\
            uniform float alpha;\nvarying vec2 v_coords;\nuniform sampler2D tex;\n\
            float pq(float l) {\n\
                const float m1 = 2610.0 / 16384.0;\n\
                const float m2 = 2523.0 / 32.0;\n\
                const float c1 = 3424.0 / 4096.0;\n\
                const float c2 = 2413.0 / 128.0;\n\
                const float c3 = 2392.0 / 128.0;\n\
                float p = pow(clamp(l, 0.0, 1.0), m1);\n\
                return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);\n\
            }\n\
            void main() {\n\
                vec3 l = texture2D(tex, v_coords).rgb;\n\
                vec3 code = vec3(pq(l.r), pq(l.g), pq(l.b));\n\
                float n = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5;\n\
                gl_FragColor = vec4(code + n / 1023.0, 1.0);\n\
            }";
        renderer.compile_custom_texture_shader(FINAL, &[])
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
