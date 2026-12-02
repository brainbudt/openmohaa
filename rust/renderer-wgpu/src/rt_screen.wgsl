struct Screen {
    inv_view_proj: mat4x4<f32>,
    viewport: vec4<u32>,
    size: vec2<u32>,
    fog: vec2<f32>,
}
@group(1) @binding(0) var<uniform> screen: Screen;
@group(1) @binding(1) var depth_tex: texture_depth_2d;
@group(1) @binding(3) var depth_ms: texture_depth_multisampled_2d;
@group(1) @binding(2) var field: texture_2d<f32>;

@group(1) @binding(4) var bounce: texture_2d<f32>;

@group(1) @binding(5) var local_light: texture_2d<f32>;

@group(1) @binding(6) var visibility: texture_2d<f32>;

struct LightingFields {
    @location(0) light: vec4<f32>,
    @location(1) gi: vec4<f32>,
}

@vertex fn triangle(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
}

fn ndc(pixel: vec2<i32>) -> vec2<f32> {
    let uv = (vec2<f32>(pixel) + 0.5 - vec2<f32>(screen.viewport.xy)) / vec2<f32>(screen.viewport.zw);
    return uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
}
fn position_at(pixel: vec2<i32>, depth: f32) -> vec4<f32> {
    let h = screen.inv_view_proj * vec4<f32>(ndc(pixel), depth, 1.0);
    return vec4<f32>(h.xyz, 1.0) / h.w;
}
struct Pixels {
    p: vec2<i32>, left: vec2<i32>, right: vec2<i32>, up: vec2<i32>, down: vec2<i32>,
}
fn pixels(p: vec2<f32>) -> Pixels {
    let lo = vec2<i32>(screen.viewport.xy);
    let hi = lo + vec2<i32>(screen.viewport.zw) - 1;
    let c = clamp(lo + vec2<i32>(p * vec2<f32>(screen.viewport.zw) / vec2<f32>(screen.size)), lo, hi);
    let x = vec2<i32>(1,0);
    let y = vec2<i32>(0,1);
    return Pixels(c, max(lo,c-x), min(hi,c+x), max(lo,c-y), min(hi,c+y));
}
fn derivative(pixel: vec2<i32>, center: vec3<f32>, depth: f32, a: vec2<i32>, da: f32,
              b: vec2<i32>, db: f32) -> vec3<f32> {
    if all(b == pixel) || (any(a != pixel) && abs(da-depth) < abs(db-depth)) {
        return center - position_at(a, da).xyz;
    }
    return position_at(b, db).xyz - center;
}
// The material pass already traced the sun at receivers in its visibility cache.
struct SurfaceLight {
    sun: f32, baked: f32, reflective: f32, weight: f32,
}
fn surface_light(uv: vec2<f32>, z: f32, normal: vec3<f32>) -> SurfaceLight {
    let size = vec2<i32>(textureDimensions(visibility));
    var light: SurfaceLight;
    if size.x <= 1 { return light; }
    let coord = uv*vec2<f32>(size)-0.5;
    let base = vec2<i32>(floor(coord));
    let f = fract(coord);
    for (var i=0; i<4; i++) {
        let corner = vec2<i32>(i & 1, i >> 1);
        let c = clamp(base+corner,vec2<i32>(0),size-1);
        let tap = textureLoad(visibility,c,0);
        let guide = u32(tap.x);
        let b = select(1.0-f,f,corner!=vec2<i32>(0));
        let w = b.x*b.y*exp(-abs(tap.y*z-1.0)*40.0)*max(0.15,dot(normal,rt_guide_normal(guide)));
        light.sun += w*f32((guide>>17u)&1u);
        light.reflective += w*f32((guide>>23u)&1u);
        light.baked += w*textureLoad(local_light,c,0).a;
        light.weight += w;
    }
    light.sun /= max(light.weight,1e-8);
    light.reflective /= max(light.weight,1e-8);
    light.baked /= max(light.weight,1e-8);
    return light;
}
fn evaluate(p: vec2<f32>, g: Pixels, depth: f32, neighbors: vec4<f32>) -> LightingFields {
    if depth >= 0.9999 { return LightingFields(vec4<f32>(1,0,1,65504), vec4<f32>(0,0,0,65504)); }
    let pos = position_at(g.p, depth);
    let dx = derivative(g.p, pos.xyz, depth, g.left, neighbors.x, g.right, neighbors.y);
    let dy = derivative(g.p, pos.xyz, depth, g.up, neighbors.z, g.down, neighbors.w);
    let face = rt_unit(cross(dx, dy), vec3<f32>(0,0,1));
    let n = select(-face, face, dot(face, rt.camera_pos.xyz-pos.xyz) >= 0.0);
    let origin = pos.xyz + n * rt_ray_bias(pos.xyz);
    let angle = rt_ign(p.xy) * (2.0 * RT_PI);
    let azimuth = vec2<f32>(cos(angle), sin(angle));
    var shadow = 1.0;
    var sun = 0.0;
    let surface = surface_light(p/vec2<f32>(screen.size),pos.w,n);
    let ndotl = dot(n, rt.sun_dir.xyz);
    if rt.params.x > 0.001 && rt.sun_dir.w > 0.01 {
        let control = rt.params.x / 0.75;
        shadow = 1.0 - min(0.70, 0.35 * control * rt_gain());
        if ndotl > 0.0 {
            var clear = surface.sun;
            if surface.weight < 0.05 {
                let radius = 0.048 * sqrt(rt_ign(p.yx + vec2<f32>(17,37)));
                let dir = normalize(rt_tangent_basis(rt.sun_dir.xyz) * vec3<f32>(azimuth * radius, 1.0));
                clear = select(1.0,0.0,rt_trace_any(origin,dir,0.01,8192.0));
            }
            let blocked = 1.0 - min(0.85, select(0.58, 0.70, rt.counts.x >= 2u) * control);
            shadow = mix(blocked, mix(shadow, 1.0, smoothstep(0.0, 0.18, ndotl)), clear);
            sun = clear * select(0.95, 1.30, rt.counts.x >= 2u) * control * rt.sun_dir.w * ndotl;
        }
    }
    var occ = 0.0;
    var gi = vec3<f32>(0);
    if rt.params.y > 0.001 || rt.effects.x > 0.001 {
        let basis = rt_tangent_basis(n);
        for (var i = 0; i < 2; i++) {
            let dir = basis * vec3<f32>(select(azimuth, -azimuth, i==1) * 0.8, 0.6);
            let hit = rt_trace(origin, dir, 0.01, 180.0, false, 48u);
            if hit.hit {
                occ += 1.0 - smoothstep(2.0,44.0,hit.t);
                gi += hit.color;
            } else if rt.effects.x > 0.0 {
                gi += rt_sample_sky(dir) * 0.65;
            }
        }
    }
    let daylight = smoothstep(0.08,0.45,rt.effects.w);
    let headroom = 1.0 - daylight * (0.32 + 0.63*smoothstep(0.45,0.92,surface.baked));
    // Overcast sky light already reaches water and rough metal via reflection.
    let overcast = surface.reflective*daylight*(1.0-rt.effects.z);
    sun *= headroom*(1.0-0.82*overcast);
    gi *= headroom*(1.0-0.42*overcast);
    let depth_hint = min(pos.w,65504.0);
    let ao = 1.0 - min(0.85, occ*0.36*rt.params.y*rt_gain());
    return LightingFields(vec4<f32>(shadow,sun,ao,depth_hint),vec4<f32>(0.5*gi,depth_hint));
}

@fragment fn evaluate_1x(@builtin(position) p: vec4<f32>) -> LightingFields {
    let g = pixels(p.xy);
    return evaluate(p.xy, g, textureLoad(depth_tex, g.p, 0), vec4<f32>(
        textureLoad(depth_tex, g.left, 0), textureLoad(depth_tex, g.right, 0),
        textureLoad(depth_tex, g.up, 0), textureLoad(depth_tex, g.down, 0)));
}
@fragment fn evaluate_msaa(@builtin(position) p: vec4<f32>) -> LightingFields {
    let g = pixels(p.xy);
    return evaluate(p.xy, g, textureLoad(depth_ms, g.p, 0), vec4<f32>(
        textureLoad(depth_ms, g.left, 0), textureLoad(depth_ms, g.right, 0),
        textureLoad(depth_ms, g.up, 0), textureLoad(depth_ms, g.down, 0)));
}

fn field_at(p: vec2<i32>) -> LightingFields {
    let hi = max(min(vec2<i32>(screen.size), vec2<i32>(textureDimensions(field))) - 1, vec2<i32>(0));
    let c = clamp(p, vec2<i32>(0), hi);
    return LightingFields(textureLoad(field,c,0), textureLoad(bounce,c,0));
}
fn bilateral(delta: f32, depth: f32) -> f32 {
    return exp(-abs(delta) / max(depth * 0.04, 8.0));
}
fn blur(p: vec2<i32>, axis: vec2<i32>) -> LightingFields {
    let center = field_at(p);
    var sum = center.light.rgb * 6.0;
    var gi = center.gi.rgb * 6.0;
    var weights = 6.0;
    for (var i = -2; i <= 2; i++) {
        if i == 0 { continue; }
        let tap = field_at(p + axis*i);
        let w = select(1.0, 4.0, abs(i)==1) * bilateral(tap.light.a-center.light.a, center.light.a);
        sum += w*tap.light.rgb;
        gi += w*tap.gi.rgb;
        weights += w;
    }
    return LightingFields(vec4<f32>(sum / weights, center.light.a), vec4<f32>(gi / weights, center.light.a));
}
@fragment fn horizontal(@builtin(position) p: vec4<f32>) -> LightingFields {
    return blur(vec2<i32>(p.xy), vec2<i32>(1,0));
}
@fragment fn vertical(@builtin(position) p: vec4<f32>) -> LightingFields {
    return blur(vec2<i32>(p.xy), vec2<i32>(0,1));
}
fn composite(p: vec4<f32>, depth: f32) -> vec4<f32> {
    let pixel = vec2<i32>(p.xy);
    if depth >= 0.9999 { discard; }
    let z = position_at(pixel, depth).w;
    var fog_fade = 1.0;
    if screen.fog.y > screen.fog.x {
        fog_fade = 1.0 - clamp((z-screen.fog.x)/(screen.fog.y-screen.fog.x), 0.0, 1.0);
        if fog_fade == 0.0 { discard; }
    }
    let uv = (p.xy - vec2<f32>(screen.viewport.xy)) / vec2<f32>(screen.viewport.zw);
    let coord = uv * vec2<f32>(screen.size) - 0.5;
    let base = vec2<i32>(floor(coord));
    let f = fract(coord);
    var sum = vec3<f32>(0.0);
    var weights = 0.0;
    var gi = vec3<f32>(0);
    for (var i = 0; i < 4; i++) {
        let corner = vec2<i32>(i & 1, i >> 1);
        let tap = field_at(base + corner);
        let bilinear = select(1.0 - f, f, corner != vec2<i32>(0));
        let w = bilinear.x * bilinear.y * bilateral(tap.light.a - z, z);
        sum += tap.light.rgb*w;
        gi += tap.gi.rgb*w;
        weights += w;
    }
    let light = (sum + vec3<f32>(1,0,1)*0.0001) / (weights+0.0001);
    // Dst*Src + Src*Dst allows even an unorm target to brighten by up to 2x.
    let shadow = mix(1.0,light.x,fog_fade);
    let ao = mix(1.0,light.z,fog_fade);
    let sun = light.y*fog_fade;
    let ambient = gi * (fog_fade/(weights+0.0001));
    let shade = mix(vec3<f32>(1),vec3<f32>(0.86,0.94,1.0), (1.0-shadow)*rt.effects.x);
    return vec4<f32>(0.5*(shade*shadow*ao + rt.sun_color.rgb*sun + ambient*rt.effects.x*rt_gain()), 1.0);
}
@fragment fn composite_1x(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return composite(p,textureLoad(depth_tex,vec2<i32>(p.xy),0));
}
@fragment fn composite_msaa(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return composite(p,textureLoad(depth_ms,vec2<i32>(p.xy),0));
}
