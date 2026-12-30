struct Params {
    dst: vec4f,
    src: vec4f,
    rect: vec4f,
    colour: vec4f,
    style: vec4f, // operation, radius, opacity, colour space
    extra: vec4f, // width/range/reach, power, dither, force opaque
    join: vec4f,
    screen: vec4f, // width, height, transform, inverted
}
var<immediate> p: Params;
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var linear: sampler;

@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let q = array(vec2f(0,0),vec2f(1,0),vec2f(0,1),vec2f(1,1))[i];
    let xy = (p.dst.xy + q*p.dst.zw) / p.screen.xy;
    return vec4f(xy*vec2f(2,-2)+vec2f(-1,1),0,1);
}

fn rounded(pos: vec2f, rect: vec4f, radius: f32) -> f32 {
    let half_size = rect.zw * 0.5;
    let q = abs(pos - rect.xy - half_size) - half_size + radius;
    return min(max(q.x,q.y),0.) + length(max(q,vec2f(0))) - radius;
}

fn hollow(pos: vec2f, corner: vec2f, centre: vec2f, c: f32) -> f32 {
    let inside = step(corner,pos)*step(pos,corner+c);
    return inside.x*inside.y*saturate(length(pos-centre)-c+0.5);
}

fn joined(pos: vec2f) -> f32 {
    let vertical = p.join.w > 0.;
    let a = select(p.rect.xy,p.rect.yx,vertical);
    let b = a + select(p.rect.zw,p.rect.wz,vertical);
    var q = select(pos,pos.yx,vertical);
    if p.join.z > 0. { q.y = a.y+b.y-q.y; }
    let flat = select(p.join.y,p.join.x,q.x < (a.x+b.x)*0.5);
    let d = rounded(q,vec4f(a-vec2f(0,100),b-a+vec2f(0,100)),p.style.y*(1.-flat));
    var mask = saturate(0.5-d)*saturate(q.y-a.y+0.5);
    let c = p.extra.x;
    mask = max(mask,select(hollow(q,a-vec2f(c,0),a+vec2f(-c,c),c),
        hollow(q,vec2f(a.x,b.y),vec2f(a.x,b.y)+c,c),p.join.x>0.));
    return max(mask,select(hollow(q,vec2f(b.x,a.y),vec2f(b.x,a.y)+c,c),
        hollow(q,b-vec2f(c,0),b+vec2f(-c,c),c),p.join.y>0.));
}

const m1 = 2610./16384.;
const m2 = 2523./32.;
const c1 = 3424./4096.;
const c2 = 2413./128.;
const c3 = 2392./128.;

fn light(c: vec4f) -> vec4f {
    if p.style.w < 0. || p.style.w > 1.5 { return c; }
    let a = max(c.a,1e-6);
    let e = c.rgb/a;
    if p.style.w > 0.5 {
        let t = pow(max(e,vec3f(0)),vec3f(1./m2));
        return vec4f(a*pow(max(t-c1,vec3f(0))/max(c2-c3*t,vec3f(1e-6)),vec3f(1./m1)),c.a);
    }
    let l = select(e/12.92,pow((e+0.055)/1.055,vec3f(2.4)),e>=vec3f(0.04045));
    let rgb = vec3f(dot(l,vec3f(0.6274,0.3293,0.0433)),dot(l,vec3f(0.0691,0.9195,0.0114)),
        dot(l,vec3f(0.0164,0.0880,0.8956)));
    return vec4f(rgb*a*0.0203,c.a);
}

fn sample_at(xy: vec2f) -> vec4f {
    return textureSampleLevel(image,linear,xy/vec2f(textureDimensions(image)),0.);
}

fn tap(xy: vec2f, x: f32, y: f32) -> vec4f {
    return sample_at(clamp(xy + vec2f(x,y)*p.extra.x,vec2f(0.5),p.src.zw-0.5));
}

@fragment fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let pos = position.xy;
    var uv = (pos-p.dst.xy)/p.dst.zw;
    switch u32(p.screen.z) {
        case 1u: { uv = vec2f(uv.y,1.-uv.x); }
        case 2u: { uv = 1.-uv; }
        case 3u: { uv = vec2f(1.-uv.y,uv.x); }
        case 4u: { uv.x = 1.-uv.x; }
        case 5u: { uv = uv.yx; }
        case 6u: { uv.y = 1.-uv.y; }
        case 7u: { uv = 1.-uv.yx; }
        default: {}
    }
    var xy = p.src.xy+uv*p.src.zw;
    if p.screen.w > 0. { xy.y = f32(textureDimensions(image).y)-xy.y; }
    let r = p.style.y;
    let d = rounded(pos,p.rect,r);
    let noise = fract(52.9829189*fract(dot(pos,vec2f(0.06711056,0.00583715))))-0.5;
    var mask = saturate(0.5-d);
    var c = p.colour;
    switch u32(p.style.x) {
        case 0u: {
            if p.extra.z > 0. { xy = clamp(xy,vec2f(0.5),p.src.zw-0.5); }
            c = sample_at(xy);
            if p.extra.w > 0. { c.a = 1.; }
            if p.style.w < 0. { c += vec4f(vec3f(noise*p.extra.z/255.),0.); }
        }
        case 2u: {
            let w = p.extra.x;
            let outer = p.rect+vec4f(-w,-w,2.*w,2.*w);
            mask = (1.-step(1.,mask))*saturate(0.5-rounded(pos,outer,select(0.,r+w,r>0.)));
        }
        case 3u: { mask = (1.-step(1.,mask))*pow(1.-saturate(d/p.extra.x),p.extra.y); }
        case 4u: { mask = joined(pos); }
        case 5u: { return (sample_at(xy)*4.+tap(xy,-1,-1)+tap(xy,1,-1)+tap(xy,-1,1)+tap(xy,1,1))/8.; }
        case 6u: { return (tap(xy,-1,0)+tap(xy,1,0)+tap(xy,0,-1)+tap(xy,0,1)+
            2.*(tap(xy,-0.5,-0.5)+tap(xy,0.5,-0.5)+tap(xy,-0.5,0.5)+tap(xy,0.5,0.5)))/12.; }
        case 7u: {
            let t = pow(saturate(sample_at(xy).rgb),vec3f(m1));
            return vec4f(pow((c1+c2*t)/(1.+c3*t),vec3f(m2))+noise/1023.,1.);
        }
        default: {}
    }
    return light(c)*p.style.z*mask;
}
