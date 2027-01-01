#version 450
// The same sums as shaders.rs and blur.rs. Rebuild after a change: see VULKAN.md.
layout(constant_id = 0) const int OP = 0;
layout(constant_id = 1) const bool HDR = false;

layout(push_constant) uniform Push {
    vec4 quad;
    vec4 turn;
    vec4 shift;
    vec4 place;
    vec4 rect;
    vec4 colour;
    vec4 look;  // radius, opacity, dither, colour space
    vec4 more;  // width, range, curve or reach; power; which sides are joined
} p;
#ifndef SHAPE
layout(set = 0, binding = 0) uniform sampler2D tex;
#endif
#ifdef MERGED
layout(set = 0, binding = 1) uniform sampler2D behind;
#endif
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 result;

const int PLAIN = 0, ROUNDED = 1, SOLID = 2, FILL = 3, BORDER = 4, SHADOW = 5, JOINED = 6,
    DOWN = 7, UP = 8, FINAL = 9;

const float M1 = 2610.0 / 16384.0;
const float M2 = 2523.0 / 32.0;
const float C1 = 3424.0 / 4096.0;
const float C2 = 2413.0 / 128.0;
const float C3 = 2392.0 / 128.0;

float distance_to(vec4 r, float rounding) {
    vec2 half_size = r.zw * 0.5;
    vec2 q = abs(gl_FragCoord.xy - r.xy - half_size) - half_size + rounding;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rounding;
}

float coverage(float d) {
    return clamp(0.5 - d, 0.0, 1.0);
}

vec3 srgb_to_light(vec3 c) {
    vec3 low = c / 12.92;
    vec3 high = pow((c + 0.055) / 1.055, vec3(2.4));
    vec3 l = mix(low, high, step(vec3(0.04045), c)) * (203.0 / 10000.0);
    return vec3(
        dot(l, vec3(0.6274, 0.3293, 0.0433)),
        dot(l, vec3(0.0691, 0.9195, 0.0114)),
        dot(l, vec3(0.0164, 0.0880, 0.8956)));
}

vec3 pq_decode(vec3 e) {
    vec3 l = pow(max(e, vec3(0.0)), vec3(1.0 / M2));
    vec3 d = max(C2 - C3 * l, vec3(1e-6));
    return pow(max(l - C1, vec3(0.0)) / d, vec3(1.0 / M1));
}

vec4 to_light(vec4 c, float space) {
    if (!HDR || space > 1.5) {
        return c;
    }
    float a = max(c.a, 1e-6);
    vec3 e = c.rgb / a;
    return vec4((space > 0.5 ? pq_decode(e) : srgb_to_light(e)) * a, c.a);
}

float noise() {
    // A nested window's own target starts at the bottom, a DRM target at the top.
    vec2 at = gl_FragCoord.xy;
    if (p.more.w > 0.5) {
        at.y = 2.0 / p.shift.w - at.y;
    }
    return fract(52.9829189 * fract(dot(at, vec2(0.06711056, 0.00583715)))) - 0.5;
}

float hollow(vec2 at, vec2 corner, vec2 centre) {
    float curve = p.more.x;
    vec2 inside = step(corner, at) * step(at, corner + curve);
    return inside.x * inside.y * clamp(length(at - centre) - curve + 0.5, 0.0, 1.0);
}

float joined() {
    float curve = p.more.x;
    int sides = int(p.more.z);
    bool start = (sides & 1) != 0, end = (sides & 2) != 0;
    vec2 at = gl_FragCoord.xy;
    vec2 a = p.rect.xy;
    vec2 b = p.rect.xy + p.rect.zw;
    if ((sides & 8) != 0) {
        at = at.yx;
        a = a.yx;
        b = b.yx;
    }
    if ((sides & 4) != 0) {
        at.y = a.y + b.y - at.y;
    }
    bool flat_side = at.x < (a.x + b.x) * 0.5 ? start : end;
    float rounding = flat_side ? 0.0 : p.look.x;
    vec2 half_size = vec2(b.x - a.x, b.y - a.y + 100.0) * 0.5;
    vec2 q = abs(at - vec2(a.x, a.y - 100.0) - half_size) - half_size + rounding;
    float shape = coverage(min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - rounding);
    shape *= clamp(at.y - a.y + 0.5, 0.0, 1.0);
    shape = max(shape, start
        ? hollow(at, vec2(a.x, b.y), b * vec2(0, 1) + vec2(a.x, 0) + curve)
        : hollow(at, vec2(a.x - curve, a.y), vec2(a.x - curve, a.y + curve)));
    return max(shape, end
        ? hollow(at, vec2(b.x - curve, b.y), vec2(b.x - curve, b.y + curve))
        : hollow(at, vec2(b.x, a.y), vec2(b.x + curve, a.y + curve)));
}

#ifndef SHAPE
// For a blur, rect holds the used and whole size of what is read, and colour
// how much larger or smaller that is than what is drawn.
vec4 at(float x, float y) {
    vec2 used = p.rect.xy;
    vec2 from = gl_FragCoord.xy * p.colour.xy + vec2(x, y) * p.more.x;
    return textureLod(tex, clamp(from, vec2(0.5), used - 0.5) / p.rect.zw, 0.0);
}
#endif

void main() {
    float radius = p.look.x;
    float alpha = p.look.y;
#ifdef MERGED
    // A window and the blur behind it at once, where neither is cut off.
    // colour says where in the blur a pixel is.
    vec4 under = textureLod(behind, gl_FragCoord.xy * p.colour.xy + p.colour.zw, 0.0);
    under.rgb += p.look.z * noise() / 255.0;
    vec4 over = textureLod(tex, uv, 0.0) * alpha;
    result = over + under * (1.0 - over.a);
#elif defined(SHAPE)
    if (OP == SOLID) {
        result = p.colour;
    } else if (OP == FILL) {
        result = to_light(p.colour, 0.0) * alpha * coverage(distance_to(p.rect, radius));
    } else if (OP == BORDER) {
        float width = p.more.x;
        vec4 outer = vec4(p.rect.xy - width, p.rect.zw + 2.0 * width);
        float inside = step(1.0, coverage(distance_to(p.rect, radius)));
        float edge = coverage(distance_to(outer, radius > 0.0 ? radius + width : 0.0));
        result = to_light(p.colour, 0.0) * alpha * edge * (1.0 - inside);
    } else if (OP == SHADOW) {
        float d = distance_to(p.rect, radius);
        float inside = step(1.0, coverage(d));
        float strength = pow(1.0 - clamp(d / p.more.x, 0.0, 1.0), p.more.y);
        result = to_light(p.colour, 0.0) * alpha * strength * (1.0 - inside);
    } else {
        result = to_light(p.colour, 0.0) * alpha * joined();
    }
#else
    if (OP == PLAIN) {
        result = textureLod(tex, uv, 0.0) * alpha;
    } else if (OP == ROUNDED) {
        vec4 colour = to_light(textureLod(tex, uv, 0.0), p.look.w);
        if (!HDR) {
            colour.rgb += p.look.z * noise() / 255.0;
        }
        result = colour * alpha * coverage(distance_to(p.rect, radius));
    } else if (OP == DOWN) {
        result = (at(0, 0) * 4.0 + at(-1, -1) + at(1, -1) + at(-1, 1) + at(1, 1)) / 8.0;
    } else if (OP == UP) {
        result = (at(-1, 0) + at(1, 0) + at(0, -1) + at(0, 1)
            + (at(-0.5, -0.5) + at(0.5, -0.5) + at(-0.5, 0.5) + at(0.5, 0.5)) * 2.0) / 12.0;
    } else {
        vec3 l = pow(clamp(textureLod(tex, uv, 0.0).rgb, 0.0, 1.0), vec3(M1));
        result = vec4(pow((C1 + C2 * l) / (1.0 + C3 * l), vec3(M2)) + noise() / 1023.0, 1.0);
    }
#endif
}
