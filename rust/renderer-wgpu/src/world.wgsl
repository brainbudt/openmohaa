struct Light { position_radius: vec4<f32>, color: vec4<f32> }
struct Scene {
    view_projection: mat4x4<f32>,
    lights: array<Light,32>,
    counts: vec4<u32>,
    fog_color: vec4<f32>,
    fog: vec2<f32>,
    foliage: vec2<f32>,
    camera_pos: vec4<f32>,
    fog_params: vec4<f32>,
}
struct DrawInstance {
    model_row0: vec4<f32>,
    model_row1: vec4<f32>,
    model_row2: vec4<f32>,
    uv_row0: vec4<f32>,    // [m00, m01, m02, turb_amp]
    uv_row1: vec4<f32>,    // [m10, m11, m12, turb_phase]
    extra: vec4<u32>,      // static: [tc_gen, color_offset, vertex_base, unused]
                           // skinned: [tc_gen, morph_offset, bone_offset, light_offset]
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
struct GpuMorphDelta {
    offset: vec3<f32>,
    slot: u32,
}
struct GpuExtraWeight {
    offset_weight: vec4<f32>, // xyz = offset, w = weight
    bone_pad: vec4<u32>,      // x = bone, yzw = pad
}
@group(0) @binding(0) var diffuse: texture_2d<f32>;
@group(0) @binding(1) var diffuse_sampler: sampler;
@group(1) @binding(0) var lightmap: texture_2d<f32>;
@group(1) @binding(1) var lightmap_sampler: sampler;
@group(2) @binding(0) var<uniform> scene: Scene;
@group(2) @binding(1) var<storage, read> instances: array<DrawInstance>;
@group(2) @binding(2) var<storage, read> prop_colors: array<u32>;
@group(2) @binding(3) var<storage, read> bone_palettes: array<GpuBone>;
@group(2) @binding(4) var<storage, read> entity_lights: array<GpuEntityLighting>;
@group(2) @binding(5) var<storage, read> entity_morph_weights: array<f32>;
@group(2) @binding(6) var<storage, read> morph_deltas: array<GpuMorphDelta>;
@group(2) @binding(7) var<storage, read> extra_weights: array<GpuExtraWeight>;

struct VertData {
    clip: vec4<f32>,
    world_pos: vec3<f32>,
    out_uv: vec2<f32>,
    lm: vec2<f32>,
    vcolor: vec4<f32>,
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

fn eval_vs(
    vertex_index: u32,
    instance_index: u32,
    position: vec3<f32>,
    uv: vec2<f32>,
    lm: vec2<f32>,
    color: vec4<f32>,
) -> VertData {
    let inst = instances[instance_index];
    let world_pos = vec3<f32>(
        dot(inst.model_row0.xyz, position) + inst.model_row0.w,
        dot(inst.model_row1.xyz, position) + inst.model_row1.w,
        dot(inst.model_row2.xyz, position) + inst.model_row2.w,
    );
    var vcolor = color;
    let color_offset = inst.extra.y;
    if color_offset != 0xFFFFFFFFu && vertex_index >= inst.extra.z {
        let local_vi = vertex_index - inst.extra.z;
        let idx = color_offset + local_vi;
        if idx >= color_offset && idx < arrayLength(&prop_colors) {
            vcolor = unpack4x8unorm(prop_colors[idx]);
        }
    }
    let tc_gen = inst.extra.x;
    let base_uv = select(uv, lm, tc_gen == 1u);
    let out_uv = apply_uv_mod(base_uv, world_pos, inst.uv_row0, inst.uv_row1);
    let clip = scene.view_projection * vec4<f32>(world_pos, 1.0);
    return VertData(clip, world_pos, out_uv, lm, vcolor);
}

fn eval_vs_skinned(
    instance_index: u32,
    off0: vec4<f32>,
    off1: vec4<f32>,
    off2: vec4<f32>,
    off3: vec4<f32>,
    bones: vec4<u32>,
    normal: vec3<f32>,
    uv: vec2<f32>,
    morph_span: u32,
    extra_weight_span: u32,
) -> VertData {
    let inst = instances[instance_index];
    var off0_pos = off0.xyz;
    let morph_base = inst.extra.y;
    if morph_base != 0xFFFFFFFFu && morph_span != 0u {
        let m_start = morph_span >> 8u;
        let m_count = morph_span & 0xFFu;
        let m_end = min(m_start + m_count, arrayLength(&morph_deltas));
        let w_len = arrayLength(&entity_morph_weights);
        for (var m = m_start; m < m_end; m++) {
            let md = morph_deltas[m];
            let w_idx = morph_base + md.slot;
            if w_idx >= morph_base && w_idx < w_len {
                off0_pos += md.offset * entity_morph_weights[w_idx];
            }
        }
    }
    let bone_base = inst.extra.z;
    let max_bone = arrayLength(&bone_palettes) - 1u;
    let b0 = bone_palettes[min(bone_base + bones.x, max_bone)];
    var local_pos = vec3<f32>(
        dot(b0.row0.xyz, off0_pos) + b0.row0.w,
        dot(b0.row1.xyz, off0_pos) + b0.row1.w,
        dot(b0.row2.xyz, off0_pos) + b0.row2.w,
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
    if extra_weight_span != 0u {
        let e_start = extra_weight_span >> 8u;
        let e_count = extra_weight_span & 0xFFu;
        let e_end = min(e_start + e_count, arrayLength(&extra_weights));
        for (var e = e_start; e < e_end; e++) {
            let ew = extra_weights[e];
            let be = bone_palettes[min(bone_base + ew.bone_pad.x, max_bone)];
            local_pos += vec3<f32>(
                dot(be.row0.xyz, ew.offset_weight.xyz) + be.row0.w,
                dot(be.row1.xyz, ew.offset_weight.xyz) + be.row1.w,
                dot(be.row2.xyz, ew.offset_weight.xyz) + be.row2.w,
            ) * ew.offset_weight.w;
        }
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
    return VertData(clip, world_pos, out_uv, vec2<f32>(0.0), vcolor);
}

struct RasterOutput {
    @builtin(position) clip: vec4<f32>,
    @location(0) pos_w: vec4<f32>,
    @location(1) uv_lm: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) @interpolate(flat) inst_id: u32,
}

@vertex fn vs(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) lm: vec2<f32>,
    @location(3) color: vec4<f32>,
) -> RasterOutput {
    let d = eval_vs(vertex_index, instance_index, position, uv, lm, color);
    return RasterOutput(
        d.clip,
        vec4<f32>(d.world_pos, d.clip.w),
        vec4<f32>(d.out_uv, d.lm),
        d.vcolor,
        instance_index,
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
    @location(7) morph_span: u32,
    @location(8) extra_weight_span: u32,
) -> RasterOutput {
    let d = eval_vs_skinned(
        instance_index,
        off0,
        off1,
        off2,
        off3,
        bones,
        normal,
        uv,
        morph_span,
        extra_weight_span,
    );
    return RasterOutput(
        d.clip,
        vec4<f32>(d.world_pos, d.clip.w),
        vec4<f32>(d.out_uv, d.lm),
        d.vcolor,
        instance_index,
    );
}

override fog_mode: u32 = 0u;
override alpha_test: u32 = 0u;
override env_mode: bool = false;
override has_lightmap: bool = true;
override has_dlights: bool = true;

@fragment fn fs(v: RasterOutput) -> @location(0) vec4<f32> {
    var sample_uv = v.uv_lm.xy;
    if env_mode {
        let env_view = world_unit(scene.camera_pos.xyz - v.pos_w.xyz, vec3<f32>(0.0, 0.0, 1.0));
        let n_raw = world_unit(cross(dpdx(v.pos_w.xyz), dpdy(v.pos_w.xyz)), vec3<f32>(0.0, 0.0, 1.0));
        let geom_n = select(n_raw, -n_raw, dot(n_raw, env_view) < 0.0);
        let inst = instances[v.inst_id];
        let refl = geom_n * (2.0 * dot(geom_n, env_view)) - env_view;
        sample_uv = apply_uv_mod(
            vec2<f32>(0.5 + refl.y * 0.5, 0.5 - refl.z * 0.5),
            v.pos_w.xyz,
            inst.uv_row0,
            inst.uv_row1,
        );
    }
    let base = textureSample(diffuse, diffuse_sampler, sample_uv) * v.color;
    if alpha_fails(alpha_test, base.a, scene.foliage) { discard; }
    var lighting = vec3<f32>(1.0);
    if has_lightmap {
        lighting = textureSampleLevel(lightmap, lightmap_sampler, v.uv_lm.zw, 0.0).rgb;
    }
    if has_dlights {
        let count = min(scene.counts.x, 32u);
        for (var i = 0u; i < count; i++) {
            let light = scene.lights[i];
            let delta = v.pos_w.xyz - light.position_radius.xyz;
            let d2 = dot(delta, delta);
            let r = light.position_radius.w;
            if r > 0.0 && d2 < r * r {
                let attenuation = max(0.0, 1.0 - sqrt(d2) / r);
                lighting += light.color.rgb * attenuation;
            }
        }
    }
    var rgb = base.rgb * lighting;
    if fog_mode != 3u && scene.fog_params.z > 0.0 {
        let amount = clamp(fma(v.pos_w.w, scene.fog_params.x, scene.fog_params.y), 0.0, 1.0);
        var fog_color = scene.fog_color.rgb;
        if fog_mode == 1u { fog_color = vec3<f32>(0.0); }
        if fog_mode == 2u { fog_color = vec3<f32>(1.0); }
        rgb = mix(rgb, fog_color, amount);
    }
    return vec4<f32>(rgb, base.a);
}

// RB_ShadowFinish uses GL_DST_COLOR, GL_ZERO and constant vertex color.
@fragment fn shadow_finish(v: RasterOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(0.6, 0.6, 0.6, 1.0);
}
