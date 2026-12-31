#version 450
// Rebuild after a change: see VULKAN.md.
layout(push_constant) uniform Push {
    vec4 quad;   // the part to draw, from the corner of the whole
    vec4 turn;   // the texture matrix, column by column
    vec4 shift;  // the rest of it, and two over the size of the target
    vec4 place;  // the corner of the whole, and its size
    vec4 rect;
    vec4 colour;
    vec4 look;
    vec4 more;
} p;
layout(location = 0) out vec2 uv;

void main() {
    vec2 at = p.quad.xy + vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1) * p.quad.zw;
    uv = mat2(p.turn.xy, p.turn.zw) * at + p.shift.xy;
    gl_Position = vec4((p.place.xy + at) * p.shift.zw - 1.0, 0.0, 1.0);
}
