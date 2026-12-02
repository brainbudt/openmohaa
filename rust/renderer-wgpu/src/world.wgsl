struct Light { position_radius: vec4<f32>, color: vec4<f32> }
struct Scene {
    view_projection: mat4x4<f32>,
    lights: array<Light,32>,
    counts: vec4<u32>,
    fog_color:vec4<f32>,
    fog:vec2<f32>,
    foliage:vec2<f32>,
}
@group(0) @binding(0) var diffuse: texture_2d<f32>;
@group(0) @binding(1) var diffuse_sampler: sampler;
@group(1) @binding(0) var lightmap: texture_2d<f32>;
@group(1) @binding(1) var lightmap_sampler: sampler;
@group(2) @binding(0) var<uniform> scene: Scene;
@group(2) @binding(1) var reflection_hits: texture_2d<f32>;
@group(2) @binding(2) var light_visibility: texture_2d<f32>;
@group(2) @binding(3) var local_aux: texture_2d<f32>;
struct Output {
    @builtin(position) clip: vec4<f32>,
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) lm: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) rt_mat: vec4<f32>,
}
@vertex fn vs(@location(0) position:vec3<f32>, @location(1) uv:vec2<f32>,
              @location(2) lm:vec2<f32>, @location(3) color:vec4<f32>, @location(4) tc:vec4<f32>, @location(5) rt_mat:vec4<f32>) -> Output {
    return Output(scene.view_projection * vec4<f32>(position,1), position, uv*tc.xy+tc.zw, lm, color, rt_mat);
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
    let texel = textureSample(diffuse,diffuse_sampler,v.uv);
    let base = texel*v.color;
    let bump_n = rt_bump(v.position,n,texel.rgb);
    let alpha = base.a;
    if alpha_fails(alpha_test, alpha, scene.foliage) { discard; }
    let dir = rt_reflected_direction(v.position,n,bump_n,view,v.rt_mat).xyz;
    let hit = rt_trace_closest(v.position+n*rt_ray_bias(v.position),dir,0.01,6144.0);
    // Rough surfaces integrate radiance. Sharp glass and water validate the actual
    // triangle against their full-resolution ray to retain parallax and seams.
    let payload = select(hit.index+1u,pack4x8unorm(vec4<f32>(hit.color,0)),v.rt_mat.z==2.0);
    return vec4<f32>(n.xy,select(-v.clip.w,v.clip.w,n.z>=0.0),select(0.0,1.0+f32(payload),hit.hit));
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
    let texel = textureSample(diffuse,diffuse_sampler,v.uv);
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
    let flags = vec4<f32>(f32(guide),v.clip.w,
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
    let a = light_tap(lo,n,v.clip.w,(1.0-f.x)*(1.0-f.y));
    let b = light_tap(vec2<i32>(hi.x,lo.y),n,v.clip.w,f.x*(1.0-f.y));
    let c = light_tap(vec2<i32>(lo.x,hi.y),n,v.clip.w,(1.0-f.x)*f.y);
    let d = light_tap(hi,n,v.clip.w,f.x*f.y);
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
        let expected = v.clip.w + dot(depth_gradient,vec2<f32>(pixel)-coord);
        let dz = abs(abs(tap.z)-expected)/max(v.clip.w,1e-8);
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
    var texel = textureSample(diffuse, diffuse_sampler, v.uv);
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
    let depth_gradient = vec2<f32>(dpdx(v.clip.w),dpdy(v.clip.w)) /
        max(abs(vec2<f32>(dpdx(uv.x),dpdy(uv.y))*extent),vec2<f32>(1e-8));
    var lighting = textureSample(lightmap, lightmap_sampler, v.lm).rgb;
    if alpha_fails(alpha_test, base.a, scene.foliage) { discard; }
    let receiver = rt_enabled && rt.counts.x != 0u && v.rt_mat.w > 0.0;
    let bump_strength = rt.effects.y * rt_gain();
    var spec = vec3<f32>(0);
    var vis: Visibility;
    let has_mask = textureDimensions(light_visibility).x > 1u;
    let detail = receiver && v.rt_mat.w != 0.35 && v.clip.w > 1.0/2048.0;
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
        fog_amount = clamp((1.0/v.clip.w-scene.fog.x)/(scene.fog.y-scene.fog.x), 0.0, 1.0);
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
