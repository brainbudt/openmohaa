struct Light { position_radius: vec4<f32>, color: vec4<f32> }
struct Scene {
    view_projection: mat4x4<f32>,
    lights: array<Light,32>,
    counts: vec4<u32>,
    fog_color: vec4<f32>,
    fog: vec2<f32>,
    foliage: vec2<f32>,
    camera_pos: vec4<f32>,
}
struct DrawInstance {
    model_row0: vec4<f32>,
    model_row1: vec4<f32>,
    model_row2: vec4<f32>,
    uv_row0: vec4<f32>,    // [m00, m01, m02, turb_amp]
    uv_row1: vec4<f32>,    // [m10, m11, m12, turb_phase]
    rt_mat: vec4<f32>,
    extra: vec4<u32>,      // [tc_gen, color_offset, bone_offset, light_offset]
}
struct GpuBone {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
}
struct GpuEntityLighting {
    ambient_count: vec4<f32>,
    shader_rgba: vec4<f32>,
    light_axis: array<vec4<f32>, 8>,
    light_color: array<vec4<f32>, 8>,
}
@group(0) @binding(0) var diffuse: texture_2d<f32>;
@group(0) @binding(1) var diffuse_sampler: sampler;
@group(1) @binding(0) var lightmap: texture_2d<f32>;
@group(1) @binding(1) var lightmap_sampler: sampler;
@group(2) @binding(0) var<uniform> scene: Scene;
@group(2) @binding(1) var reflection_hits: texture_2d<f32>;
@group(2) @binding(2) var light_visibility: texture_2d<f32>;
@group(2) @binding(3) var local_aux: texture_2d<f32>;
@group(2) @binding(4) var<storage, read> instances: array<DrawInstance>;
@group(2) @binding(5) var<storage, read> prop_colors: array<u32>;
@group(2) @binding(6) var<storage, read> bone_palettes: array<GpuBone>;
@group(2) @binding(7) var<storage, read> entity_lights: array<GpuEntityLighting>;
struct Output {
    @builtin(position) clip: vec4<f32>,
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) lm: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) rt_mat: vec4<f32>,
    @location(5) @interpolate(flat) inst_id: u32,
    @location(6) @interpolate(flat) env_mode: u32,
    @location(7) clip_w: f32,
}
fn world_unit(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len2 = dot(v, v);
    if len2 <= 1e-20 { return fallback; }
    return v * inverseSqrt(len2);
}
fn apply_uv_mod(base_uv: vec2<f32>, world_pos: vec3<f32>, uv_row0: vec4<f32>, uv_row1: vec4<f32>) -> vec2<f32> {
    var uv = vec2<f32>(
        uv_row0.x * base_uv.x + uv_row0.y * base_uv.y + uv_row0.z,
        uv_row1.x * base_uv.x + uv_row1.y * base_uv.y + uv_row1.z,
    );
    if uv_row0.w != 0.0 {
        // Matches GL1 RB_CalcTurbulentTexCoords: (1/128) * 0.125 * TAU = TAU / 1024.0
        let k = 0.00613592315;
        uv.x += sin((world_pos.x + world_pos.z) * k + uv_row1.w) * uv_row0.w;
        uv.y += sin(world_pos.y * k + uv_row1.w) * uv_row0.w;
    }
    return uv;
}
fn resolve_fragment_uv(v: Output, geom_n: vec3<f32>, view_dir: vec3<f32>) -> vec2<f32> {
    if v.env_mode == 0u {
        return v.uv;
    }
    let inst = instances[v.inst_id];
    let refl = geom_n * (2.0 * dot(geom_n, view_dir)) - view_dir;
    return apply_uv_mod(vec2<f32>(0.5 + refl.y * 0.5, 0.5 - refl.z * 0.5), v.position, inst.uv_row0, inst.uv_row1);
}
@vertex fn vs(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) lm: vec2<f32>,
    @location(3) color: vec4<f32>,
) -> Output {
    let inst = instances[instance_index];
    let world_pos = vec3<f32>(
        dot(inst.model_row0.xyz, position) + inst.model_row0.w,
        dot(inst.model_row1.xyz, position) + inst.model_row1.w,
        dot(inst.model_row2.xyz, position) + inst.model_row2.w,
    );
    var vcolor = color;
    let color_offset = inst.extra.y;
    if color_offset != 0xFFFFFFFFu {
        let idx = color_offset + vertex_index;
        if idx < arrayLength(&prop_colors) {
            vcolor = unpack4x8unorm(prop_colors[idx]);
        }
    }
    let tc_gen = inst.extra.x;
    let base_uv = select(uv, lm, tc_gen == 1u);
    let out_uv = apply_uv_mod(base_uv, world_pos, inst.uv_row0, inst.uv_row1);
    let env_mode = select(0u, 1u, tc_gen == 2u);
    let clip = scene.view_projection * vec4<f32>(world_pos, 1.0);
    return Output(
        clip,
        world_pos,
        out_uv,
        lm,
        vcolor,
        inst.rt_mat,
        instance_index,
        env_mode,
        clip.w,
    );
}
@vertex fn vs_skinned(
    @builtin(instance_index) instance_index: u32,
    @location(0) off0: vec4<f32>,
    @location(1) off1: vec4<f32>,
    @location(2) off2: vec4<f32>,
    @location(3) off3: vec4<f32>,
    @location(4) bones: vec4<u32>,
    @location(5) normal: vec3<f32>,
    @location(6) uv: vec2<f32>,
) -> Output {
    let inst = instances[instance_index];
    let bone_base = inst.extra.z;
    let max_bone = arrayLength(&bone_palettes) - 1u;
    let b0 = bone_palettes[min(bone_base + bones.x, max_bone)];
    var local_pos = vec3<f32>(
        dot(b0.row0.xyz, off0.xyz) + b0.row0.w,
        dot(b0.row1.xyz, off0.xyz) + b0.row1.w,
        dot(b0.row2.xyz, off0.xyz) + b0.row2.w,
    ) * off0.w;
    if off1.w != 0.0 {
        let b1 = bone_palettes[min(bone_base + bones.y, max_bone)];
        local_pos += vec3<f32>(
            dot(b1.row0.xyz, off1.xyz) + b1.row0.w,
            dot(b1.row1.xyz, off1.xyz) + b1.row1.w,
            dot(b1.row2.xyz, off1.xyz) + b1.row2.w,
        ) * off1.w;
    }
    if off2.w != 0.0 {
        let b2 = bone_palettes[min(bone_base + bones.z, max_bone)];
        local_pos += vec3<f32>(
            dot(b2.row0.xyz, off2.xyz) + b2.row0.w,
            dot(b2.row1.xyz, off2.xyz) + b2.row1.w,
            dot(b2.row2.xyz, off2.xyz) + b2.row2.w,
        ) * off2.w;
    }
    if off3.w != 0.0 {
        let b3 = bone_palettes[min(bone_base + bones.w, max_bone)];
        local_pos += vec3<f32>(
            dot(b3.row0.xyz, off3.xyz) + b3.row0.w,
            dot(b3.row1.xyz, off3.xyz) + b3.row1.w,
            dot(b3.row2.xyz, off3.xyz) + b3.row2.w,
        ) * off3.w;
    }
    let world_pos = vec3<f32>(
        dot(inst.model_row0.xyz, local_pos) + inst.model_row0.w,
        dot(inst.model_row1.xyz, local_pos) + inst.model_row1.w,
        dot(inst.model_row2.xyz, local_pos) + inst.model_row2.w,
    );
    // Matches SkelVertGetNormal: weight 0's bone transforms the vertex normal.
    let local_n = vec3<f32>(
        dot(b0.row0.xyz, normal),
        dot(b0.row1.xyz, normal),
        dot(b0.row2.xyz, normal),
    );
    let raw_world_n = vec3<f32>(
        dot(inst.model_row0.xyz, local_n),
        dot(inst.model_row1.xyz, local_n),
        dot(inst.model_row2.xyz, local_n),
    );
    let world_n = world_unit(raw_world_n, vec3<f32>(0.0, 0.0, 1.0));

    var vcolor = vec4<f32>(1.0);
    let light_idx = inst.extra.w;
    if light_idx != 0xFFFFFFFFu && light_idx < arrayLength(&entity_lights) {
        let lit = entity_lights[light_idx];
        var light = lit.ambient_count.xyz;
        let count = min(u32(lit.ambient_count.w), 8u);
        for (var j = 0u; j < count; j++) {
            let strength = max(0.0, dot(world_n, lit.light_axis[j].xyz));
            light += strength * lit.light_color[j].xyz;
        }
        let clamped = clamp(light, vec3<f32>(0.0), vec3<f32>(255.0)) * (1.0 / 255.0);
        vcolor = vec4<f32>(lit.shader_rgba.rgb * clamped, lit.shader_rgba.a);
    }

    let tc_gen = inst.extra.x;
    var base_uv = uv;
    if tc_gen == 2u {
        let viewer = world_unit(scene.camera_pos.xyz - world_pos, vec3<f32>(0.0, 0.0, 1.0));
        let refl = world_n * (2.0 * dot(world_n, viewer)) - viewer;
        base_uv = vec2<f32>(0.5 + refl.y * 0.5, 0.5 - refl.z * 0.5);
    }
    let out_uv = apply_uv_mod(base_uv, world_pos, inst.uv_row0, inst.uv_row1);
    let clip = scene.view_projection * vec4<f32>(world_pos, 1.0);
    return Output(
        clip,
        world_pos,
        out_uv,
        vec2<f32>(0.0),
        vcolor,
        inst.rt_mat,
        instance_index,
        0u,
        clip.w,
    );
}
override fog_mode: u32 = 0u;
override alpha_test: u32 = 0u;
override rt_enabled: bool = true;
override rt_reflective: bool = true;
override rt_cached: bool = false;
override rt_rough_cache: bool = false;
// The frontmost reflector in each low-resolution texel seeds its full-resolution rays.
@fragment fn reflection_seed(v:Output)->@location(0) vec4<f32> {
    let view = rt_unit(rt.camera_pos.xyz-v.position,vec3<f32>(0,0,1));
    let n = rt_geom_normal(v.position,view);
    let env_view = rt_unit(scene.camera_pos.xyz-v.position,vec3<f32>(0,0,1));
    let sample_uv = resolve_fragment_uv(v, n, env_view);
    let texel = textureSample(diffuse,diffuse_sampler,sample_uv);
    let base = texel*v.color;
    let bump_n = rt_bump(v.position,n,texel.rgb);
    let alpha = base.a;
    if alpha_fails(alpha_test, alpha, scene.foliage) { discard; }
    let dir = rt_reflected_direction(v.position,n,bump_n,view,v.rt_mat).xyz;
    let hit = rt_trace_closest(v.position+n*rt_ray_bias(v.position),dir,0.01,6144.0);
    // Rough surfaces integrate radiance. Sharp glass and water validate the actual
    // triangle against their full-resolution ray to retain parallax and seams.
    let inv_w = 1.0 / v.clip_w;
    let payload = select(hit.index+1u,pack4x8unorm(vec4<f32>(hit.color,0)),v.rt_mat.z==2.0);
    return vec4<f32>(n.xy,select(-inv_w,inv_w,n.z>=0.0),select(0.0,1.0+f32(payload),hit.hit));
}

// A compact mask shares the same rays between all full-resolution material samples.
struct LocalLighting {
    @location(0) visibility: vec4<f32>,
    @location(1) aux: vec4<f32>,
}
// RGB occupies the 24 exact integer bits in an f32. The reversible tone curve
// keeps bright lamps in range while preserving precision in the shadows.
fn pack_light(rgb: vec3<f32>) -> f32 {
    return f32(pack4x8unorm(vec4<f32>(rgb/(1.0+rgb),0)));
}
fn unpack_light(code: f32) -> vec3<f32> {
    let v = unpack4x8unorm(u32(code)).rgb;
    return v / max(1.0-v,vec3<f32>(1.0/255.0));
}
@fragment fn visibility_seed(v: Output) -> LocalLighting {
    let n = rt_geom_normal(v.position, rt.camera_pos.xyz-v.position);
    let env_view = rt_unit(scene.camera_pos.xyz-v.position, n);
    let sample_uv = resolve_fragment_uv(v, n, env_view);
    let texel = textureSample(diffuse,diffuse_sampler,sample_uv);
    let base = texel*v.color;
    let bump_n = rt_bump(v.position,n,texel.rgb);
    let view = rt_unit(rt.camera_pos.xyz-v.position,n);
    let alpha = base.a;
    if alpha_fails(alpha_test, alpha, scene.foliage) { discard; }
    let origin = v.position + n*rt_ray_bias(v.position);
    var sun = 0u;
    var incident = vec3<f32>(0);
    var specular = vec3<f32>(0);
    var dominant_id = 0u;
    var dominant_clear = false;
    var dominant_power = 0.0;
    var dominant_diffuse = vec3<f32>(0);
    var dominant_specular = vec3<f32>(0);
    if rt.params.x > 0.001 && dot(n,rt.sun_dir.xyz)>0.0 && rt.sun_dir.w>0.01 {
        let angle = rt_ign(v.clip.xy) * (2.0 * RT_PI);
        let radius = 0.048 * sqrt(rt_ign(v.clip.yx + vec2<f32>(17,37)));
        let dir = normalize(rt_tangent_basis(rt.sun_dir.xyz) * vec3<f32>(vec2<f32>(cos(angle),sin(angle))*radius, 1));
        if !rt_trace_any(origin,dir,0.01,8192.0) { sun = 1u; }
    }
    for (var i=0u; i<rt.counts.w; i++) {
        let light = rt.points[i];
        let delta = light.position_radius.xyz-v.position;
        let d2 = dot(delta,delta);
        if d2 < light.position_radius.w*light.position_radius.w && dot(n,delta)>0.0 {
            let cone = rt.cones[i];
            if dot(-rt_unit(delta,n),cone.xyz) >= cone.w {
                let ray = light.position_radius.xyz-origin;
                let clear = rt.params.x <= 0.001 || !rt_trace_any(origin,rt_unit(ray,n),0.01,length(ray));
                let l = rt_unit(delta,n);
                let d = d2/(light.position_radius.w*light.position_radius.w);
                let radiance = light.color.rgb * (2.1*rt_gain()*(1.0-d)/(1.0+8.0*d)) * select(1.0-rt.params.x,1.0,clear);
                let lambert = radiance * max(dot(bump_n,l),0.0);
                let gloss = radiance * rt_ggx(bump_n,view,l,v.rt_mat)*rt.effects.y*rt_gain();
                incident += lambert;
                specular += gloss;
                let power = dot(lambert+gloss,vec3<f32>(0.299,0.587,0.114));
                if power > dominant_power {
                    dominant_power = power;
                    dominant_id = i+1u;
                    dominant_clear = clear;
                    dominant_diffuse = lambert;
                    dominant_specular = gloss;
                }
            }
        }
    }
    var dynamic = 0u;
    for (var i=0u; i<scene.counts.x; i++) {
        let light = scene.lights[i];
        let delta = light.position_radius.xyz-v.position;
        if dot(delta,delta) < light.position_radius.w*light.position_radius.w && dot(n,delta)>0.0 {
            let ray = light.position_radius.xyz-origin;
            if !rt_trace_any(origin,rt_unit(ray,n),0.01,length(ray)) { dynamic |= 1u << i; }
        }
    }
    // Each integer fits in 24 bits, the exact integer range of an f32 attachment.
    let xy = vec2<u32>(round((n.xy*0.5+0.5)*255.0));
    let guide = xy.x | (xy.y<<8u) | (u32(n.z>=0.0)<<16u) | (sun<<17u) |
        (dominant_id<<18u) | (u32(dominant_clear)<<22u) | (u32(v.rt_mat.z>=1.0)<<23u);
    let flags = vec4<f32>(f32(guide),1.0/v.clip_w,
        pack_light(incident-dominant_diffuse),pack_light(specular-dominant_specular));
    let baked = base.rgb * textureSampleLevel(lightmap,lightmap_sampler,v.lm,0.0).rgb;
    // Every 11-bit chunk of the visibility mask is exactly representable in binary16.
    let bits = vec3<f32>(f32(dynamic & 2047u), f32((dynamic>>11u) & 2047u), f32(dynamic>>22u));
    return LocalLighting(flags,vec4<f32>(bits,dot(baked,vec3<f32>(0.299,0.587,0.114))));
}

// Keep each tap's light IDs discrete and interpolate their contributions.
struct Visibility {
    dominant: vec4<u32>, lit_weights: vec4<f32>, weights: vec4<f32>, dynamic: vec4<u32>, sun: f32, diffuse: vec3<f32>, specular: vec3<f32>,
}
fn visible_taps(bits: vec4<u32>, mask: u32) -> vec4<f32> {
    return select(vec4<f32>(0),vec4<f32>(1),(bits & vec4<u32>(mask)) != vec4<u32>(0));
}
struct LightTap {
    dominant: u32, lit_weight: f32, weight: f32, sun: f32, dynamic: u32, diffuse: vec3<f32>, specular: vec3<f32>,
}
fn light_tap(c: vec2<i32>, n: vec3<f32>, depth: f32, bilinear: f32) -> LightTap {
    let v = textureLoad(light_visibility,c,0);
    let packed = u32(v.x);
    let normal = rt_guide_normal(packed);
    let w = bilinear * max(0.15,dot(n,normal)) * exp(-abs(v.y/depth-1.0)*20.0);
    var mask = 0u;
    if scene.counts.x != 0u {
        let bits = vec3<u32>(textureLoad(local_aux,c,0).rgb);
        mask = bits.x | (bits.y<<11u) | (bits.z<<22u);
    }
    let id = (packed>>18u)&15u;
    let lit_weight = w*select(1.0-rt.params.x,1.0,(packed & (1u<<22u))!=0u);
    return LightTap((1u<<id)>>1u,lit_weight,w,w*f32((packed>>17u)&1u),mask,w*unpack_light(v.z),w*unpack_light(v.w));
}
fn visibility_at(v:Output, n:vec3<f32>) -> Visibility {
    let clip = scene.view_projection*vec4<f32>(v.position,1.0);
    let size = vec2<i32>(textureDimensions(light_visibility));
    let coord = (clip.xy/clip.w*vec2<f32>(0.5,-0.5)+0.5)*vec2<f32>(size)-0.5;
    let base = vec2<i32>(floor(coord));
    let lo = clamp(base,vec2<i32>(0),size-1);
    let hi = clamp(base+1,vec2<i32>(0),size-1);
    let f = fract(coord);
    let inv_w = 1.0 / v.clip_w;
    let a = light_tap(lo,n,inv_w,(1.0-f.x)*(1.0-f.y));
    let b = light_tap(vec2<i32>(hi.x,lo.y),n,inv_w,f.x*(1.0-f.y));
    let c = light_tap(vec2<i32>(lo.x,hi.y),n,inv_w,(1.0-f.x)*f.y);
    let d = light_tap(hi,n,inv_w,f.x*f.y);
    let weights = vec4<f32>(a.weight,b.weight,c.weight,d.weight);
    let inv = 1.0/(dot(weights,vec4<f32>(1))+0.001);
    return Visibility(vec4<u32>(a.dominant,b.dominant,c.dominant,d.dominant),
        vec4<f32>(a.lit_weight,b.lit_weight,c.lit_weight,d.lit_weight)*inv,weights*inv,vec4<u32>(a.dynamic,b.dynamic,c.dynamic,d.dynamic),
        (a.sun+b.sun+c.sun+d.sun+0.001)*inv,(a.diffuse+b.diffuse+c.diffuse+d.diffuse)*inv,
        (a.specular+b.specular+c.specular+d.specular)*inv);
}

fn reflection_candidate(v:Output, n:vec3<f32>, depth_gradient:vec2<f32>) -> ReflectionFootprint {
    let extent = textureDimensions(reflection_hits);
    var result = ReflectionFootprint(0u,0.0,vec3<f32>(0));
    if extent.x == 1u { return result; }
    let size = vec2<i32>(i32(extent.x), i32(extent.y)/3);
    let layer = vec2<i32>(0,size.y*i32(v.rt_mat.z));
    let clip = scene.view_projection*vec4<f32>(v.position,1.0);
    let coord = (clip.xy/clip.w*vec2<f32>(0.5,-0.5)+0.5)*vec2<f32>(size)-0.5;
    let base = vec2<i32>(floor(coord));
    let f = fract(coord);
    var best = 0.0;
    var hit_weight = 0.0;
    var sky_weight = 0.0;
    var total = 0.0;
    for (var i=0; i<4; i++) {
        let corner=vec2<i32>(i & 1, i >> 1);
        let pixel=clamp(base+corner,vec2<i32>(0),size-1);
        let tap=textureLoad(reflection_hits,pixel+layer,0);
        let normal=vec3<f32>(tap.xy,sign(tap.z)*sqrt(max(0.0,1.0-dot(tap.xy,tap.xy))));
        // Predict reciprocal W on grazing surfaces so the footprint follows their plane.
        let inv_w = 1.0 / v.clip_w;
        let expected = inv_w + dot(depth_gradient,vec2<f32>(pixel)-coord);
        let dz = abs(abs(tap.z)-expected)/max(inv_w,1e-8);
        let bilinear = select(1.0-f,f,corner!=vec2<i32>(0));
        let w = select(0.0,bilinear.x*bilinear.y * exp(-32.0*dz)*max(0.15,dot(n,normal)),tap.z!=0.0);
        total += w;
        let code = u32(tap.w);
        if w > best {
            result.candidate = max(code,1u);
            best = w;
        }
        if code == 0u {
            sky_weight += w;
        } else {
            hit_weight += w;
            if rt_rough_cache {
                result.radiance += w*unpack4x8unorm(code-1u).rgb;
            } else if code>=2u && code-2u<rt.counts.z {
                result.radiance += w*rt_tris[code-2u].color;
            }
        }
    }
    if rt_rough_cache || best<0.001 || (sky_weight>0.001 && hit_weight>0.001) {
        result.candidate = 1u;
    }
    result.coverage = hit_weight/max(total,0.001);
    result.radiance /= max(hit_weight,1e-8);
    return result;
}
// Two wind directions sample the authored wave texture at independent scales.
fn ocean_texel(p: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, time: f32) -> vec3<f32> {
    let a = mat2x2<f32>(vec2<f32>(0.87,0.49), vec2<f32>(-0.49,0.87))*0.006;
    let b = mat2x2<f32>(vec2<f32>(0.39,-0.92), vec2<f32>(0.92,0.39))*0.013;
    let warp = vec2<f32>(sin(dot(p,vec2<f32>(0.006,0.011))+time*0.17),
                          sin(dot(p,vec2<f32>(-0.009,0.004))-time*0.13))*0.12;
    let swell = textureSampleGrad(diffuse,diffuse_sampler,a*p + warp + time*vec2<f32>(0.012,0.021),a*dx,a*dy);
    let chop = textureSampleGrad(diffuse,diffuse_sampler,b*p - warp + time*vec2<f32>(-0.024,0.01),b*dx,b*dy);
    return mix(swell.rgb,chop.rgb,0.38);
}
@fragment fn fs(v:Output)->@location(0) vec4<f32> {
    let view_dir = rt_unit(rt.camera_pos.xyz - v.position, vec3<f32>(0.0, 0.0, 1.0));
    let geom_n = rt_geom_normal(v.position, view_dir);
    let env_view = rt_unit(scene.camera_pos.xyz - v.position, vec3<f32>(0.0, 0.0, 1.0));
    let sample_uv = resolve_fragment_uv(v, geom_n, env_view);
    var texel = textureSample(diffuse, diffuse_sampler, sample_uv);
    let dx = dpdx(v.position.xy);
    let dy = dpdy(v.position.xy);
    if rt.counts.x != 0u && rt.params.z > 0.001 && v.rt_mat.z == 1.0 {
        let water = ocean_texel(v.position.xy, dx, dy, rt.camera_pos.w);
        // Add only wave crests over the reflected body in the second texture stage.
        let rgb = select(max(water-0.35,vec3<f32>(0))*0.28,water,v.rt_mat.w > 0.0);
        texel = vec4<f32>(mix(texel.rgb,rgb,smoothstep(0.0,0.75,rt.params.z)),texel.a);
    }
    let base = texel * v.color;
    let bump_n = rt_bump(v.position, geom_n, texel.rgb);
    let projected = scene.view_projection*vec4<f32>(v.position,1.0);
    let uv = projected.xy/projected.w*vec2<f32>(0.5,-0.5);
    let atlas = vec2<f32>(textureDimensions(reflection_hits));
    let extent = vec2<f32>(atlas.x,max(1.0,atlas.y/3.0));
    let inv_w = 1.0 / v.clip_w;
    let depth_gradient = vec2<f32>(dpdx(inv_w),dpdy(inv_w)) /
        max(abs(vec2<f32>(dpdx(uv.x),dpdy(uv.y))*extent),vec2<f32>(1e-8));
    var lighting = textureSample(lightmap, lightmap_sampler, v.lm).rgb;
    if alpha_fails(alpha_test, base.a, scene.foliage) { discard; }
    let receiver = rt_enabled && rt.counts.x != 0u && v.rt_mat.w > 0.0;
    let bump_strength = rt.effects.y * rt_gain();
    var spec = vec3<f32>(0);
    var vis: Visibility;
    let has_mask = textureDimensions(light_visibility).x > 1u;
    let detail = receiver && v.rt_mat.w != 0.35 && inv_w > 1.0/2048.0;
    if has_mask && receiver && (detail || rt.counts.w > 0u || scene.counts.x > 0u) {
        vis = visibility_at(v,geom_n);
    }
    for (var i=0u; i<scene.counts.x; i++) {
        let light=scene.lights[i];
        let delta = light.position_radius.xyz - v.position;
        let dist = length(delta);
        var attenuation = max(0.0, 1.0 - dist / light.position_radius.w);
        if attenuation > 0.0 && receiver {
            let l = delta / max(0.001, dist);
            if dot(geom_n,l) > 0.0 {
                if has_mask {
                    attenuation *= mix(1.0,(1.0-dot(vis.weights,1.0-visible_taps(vis.dynamic,1u<<i))),rt.params.x);
                }
                spec += light.color.rgb*attenuation*rt_ggx(bump_n,view_dir,l,v.rt_mat)*bump_strength;
                attenuation *= max(0.0, 1.0 + bump_strength*(dot(bump_n,l)-dot(geom_n,l)));
            } else {
                attenuation *= 1.0 - rt.params.x;
            }
        }
        lighting += light.color.rgb * attenuation;
    }
    var local_irradiance = vec3<f32>(0);
    if receiver {
        local_irradiance += vis.diffuse;
        spec += vis.specular;
        // Re-evaluate the dominant BRDF on the original texture normal. Neighboring
        // samples can select different lights at a boundary; blend their contributions.
        var mask = vis.dominant.x | vis.dominant.y | vis.dominant.z | vis.dominant.w;
        while mask != 0u {
            let i = firstTrailingBit(mask);
            let bit = 1u<<i;
            mask ^= bit;
            let light = rt.points[i];
            let delta = light.position_radius.xyz-v.position;
            let l = rt_unit(delta,geom_n);
            let cone = rt.cones[i];
            let d = dot(delta,delta)/(light.position_radius.w*light.position_radius.w);
            let falloff = select(0.0,max(0.0,1.0-d)/(1.0+8.0*d),dot(-l,cone.xyz)>=cone.w && dot(geom_n,l)>0.0);
            let visibility = dot(vis.lit_weights,visible_taps(vis.dominant,bit));
            let radiance = light.color.rgb * (2.1*falloff*visibility*rt_gain());
            local_irradiance += radiance*max(0.0,dot(bump_n,l));
            spec += radiance*rt_ggx(bump_n,view_dir,l,v.rt_mat)*bump_strength;
        }
        let l = rt.sun_dir.xyz;
        let facing = dot(geom_n,l);
        if detail && facing > 0.0 && bump_strength > 0.0 && rt.params.x > 0.0 && rt.sun_dir.w > 0.0 {
            let glint = rt_ggx(bump_n,view_dir,l,v.rt_mat);
            let relief = dot(bump_n,l) - facing;
            let response = (vec3<f32>(glint) + base.rgb*relief*0.65) * bump_strength;
            spec += response * rt.sun_color.rgb * rt.sun_dir.w * (rt.params.x/0.75) * vis.sun;
        }
    }
    // Static props already carry baked lighting in vertex RGB. Illuminate their
    // diffuse albedo with local rays without attenuating that light a second time.
    var rgb = base.rgb * lighting + texel.rgb * local_irradiance + spec;
    var fog_amount = 0.0;
    var fog_color = scene.fog_color.rgb;
    if fog_mode == 1u { fog_color = vec3<f32>(0.0); }
    if fog_mode == 2u { fog_color = vec3<f32>(1.0); }
    if fog_mode != 3u && scene.fog.y > scene.fog.x {
        fog_amount = clamp((v.clip_w-scene.fog.x)/(scene.fog.y-scene.fog.x), 0.0, 1.0);
    }
    if rt_reflective && rt_enabled && rt.counts.x != 0u && rt.params.z > 0.001 && v.rt_mat.x > 0.01 {
        let reflected = rt_reflected_direction(v.position,geom_n,bump_n,view_dir,v.rt_mat);
        rgb = rt_apply_reflection(v.position, geom_n, reflected, texel.rgb, rgb, v.rt_mat, fog_color, fog_amount,
            reflection_candidate(v,geom_n,depth_gradient), rt_cached, rt_rough_cache);
    }
    if fog_mode != 3u && scene.fog.y > scene.fog.x {
        rgb = mix(rgb, fog_color, fog_amount);
    }
    return vec4<f32>(rgb,base.a);
}

// RB_ShadowFinish uses GL_DST_COLOR, GL_ZERO and constant vertex color.
@fragment fn shadow_finish(v:Output)->@location(0) vec4<f32> {
    return vec4<f32>(0.6, 0.6, 0.6, 1.0);
}
