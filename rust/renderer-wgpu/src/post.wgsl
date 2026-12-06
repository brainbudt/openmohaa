struct Settings {
    viewport: vec4<u32>,
    quarter: vec2<u32>,
    bloom: f32,
    sharpen: f32,
    gamma: f32,
}
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var glow: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var bloom_dst: texture_storage_2d<rgba16float, write>;
@group(1) @binding(0) var<uniform> settings: Settings;

@vertex fn triangle(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn seed(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(p.xy), 0);
}

fn finite_rgb(rgb: vec3<f32>) -> vec3<f32> {
    return clamp(select(vec3(0.0), rgb, rgb == rgb), vec3(0.0), vec3(65504.0));
}

override srgb_surface: bool = false;

fn tone_and_gamma_finite(rgb_in: vec3<f32>) -> vec3<f32> {
    var rgb = rgb_in;
    let peak = max(rgb.r, max(rgb.g, rgb.b));
    if peak > 1.0 {
        // Keep SDR exact. Beyond white, preserve hue and ease chroma toward white.
        let excess = peak - 1.0;
        rgb = mix(rgb / peak, vec3(1.0), excess * excess / (1.0 + excess * excess));
    }
    rgb = clamp(rgb, vec3(0.0), vec3(1.0));
    if settings.gamma != 1.0 {
        rgb = pow(rgb, vec3(1.0 / max(settings.gamma, 0.5)));
    }
    if srgb_surface {
        // The intermediate already contains GL1's display-space colors.
        rgb = select(pow((rgb + 0.055) / 1.055, vec3(2.4)), rgb / 12.92, rgb <= vec3(0.04045));
    }
    return rgb;
}

fn tone_and_gamma(rgb_in: vec3<f32>) -> vec3<f32> {
    return tone_and_gamma_finite(finite_rgb(rgb_in));
}

@fragment fn present(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = textureLoad(source, vec2<i32>(p.xy), 0);
    return vec4(tone_and_gamma(pixel.rgb), pixel.a);
}

fn highlight_at(
    coord: vec2<f32>,
    lo: vec2<f32>,
    hi: vec2<f32>,
    inv_src_dim: vec2<f32>,
) -> vec3<f32> {
    let uv = clamp(coord, lo, hi) * inv_src_dim;
    let rgb = min(
        finite_rgb(textureSampleLevel(source, linear_sampler, uv, 0.0).rgb),
        vec3(16.0),
    );
    let luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    let knee = clamp(luma - 0.75, 0.0, 0.2);
    let contribution = max(luma - 0.85, knee * knee * 2.5);
    return rgb * (contribution / max(luma, 0.0001));
}

fn extract_quarter(
    qx: i32,
    qy: i32,
    vp_origin: vec2<f32>,
    step: vec2<f32>,
    d: vec2<f32>,
    lo: vec2<f32>,
    hi: vec2<f32>,
    inv_src_dim: vec2<f32>,
) -> vec3<f32> {
    let p = vec2<f32>(f32(qx) + 0.5, f32(qy) + 0.5);
    let center = vp_origin + p * step;
    let rgb = highlight_at(center - d, lo, hi, inv_src_dim)
        + highlight_at(center + d, lo, hi, inv_src_dim)
        + highlight_at(center + vec2(d.x, -d.y), lo, hi, inv_src_dim)
        + highlight_at(center + vec2(-d.x, d.y), lo, hi, inv_src_dim);
    return rgb * 0.25;
}

var<workgroup> h_tile: array<array<vec3<f32>, 68>, 4>;
var<workgroup> v_tile: array<array<vec3<f32>, 36>, 8>;

// Fused highlight extract + 5-tap [1, 4, 6, 4, 1]/16 horizontal binomial blur in shared memory.
@compute @workgroup_size(64, 4, 1)
fn cs_extract_hblur(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let lx = lid.x;
    let ly = lid.y;
    let gx = wg.x * 64u + lx;
    let gy = wg.y * 4u + ly;
    let q = min(settings.quarter, textureDimensions(bloom_dst));
    if gy < q.y {
        let max_x = i32(q.x) - 1;
        let vp_origin = vec2<f32>(settings.viewport.xy);
        let vp_size = vec2<f32>(settings.viewport.zw);
        let lo = vp_origin + 0.5;
        let hi = max(lo, vp_origin + vp_size - 0.5);
        let inv_src_dim = vec2<f32>(1.0) / vec2<f32>(textureDimensions(source));
        let step = vp_size / vec2<f32>(settings.quarter);
        let d = step * 0.25;
        let qy = i32(gy);
        if lx < 2u {
            h_tile[ly][lx] = extract_quarter(
                clamp(i32(gx) - 2, 0, max_x),
                qy,
                vp_origin,
                step,
                d,
                lo,
                hi,
                inv_src_dim,
            );
        }
        if gx < q.x + 2u {
            h_tile[ly][lx + 2u] = extract_quarter(
                min(i32(gx), max_x),
                qy,
                vp_origin,
                step,
                d,
                lo,
                hi,
                inv_src_dim,
            );
        }
        if lx >= 62u && gx < q.x {
            h_tile[ly][lx + 4u] = extract_quarter(
                min(i32(gx) + 2, max_x),
                qy,
                vp_origin,
                step,
                d,
                lo,
                hi,
                inv_src_dim,
            );
        }
    }
    workgroupBarrier();
    if gx < q.x && gy < q.y {
        let rgb = (h_tile[ly][lx] + h_tile[ly][lx + 4u]) * 0.0625
            + (h_tile[ly][lx + 1u] + h_tile[ly][lx + 3u]) * 0.25
            + h_tile[ly][lx + 2u] * 0.375;
        textureStore(bloom_dst, vec2<i32>(i32(gx), i32(gy)), vec4<f32>(rgb, 1.0));
    }
}

// 5-tap [1, 4, 6, 4, 1]/16 vertical binomial blur in shared memory (bloom_b -> bloom_a).
@compute @workgroup_size(8, 32, 1)
fn cs_vblur(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let lx = lid.x;
    let ly = lid.y;
    let gx = wg.x * 8u + lx;
    let gy = wg.y * 32u + ly;
    let q = min(settings.quarter, min(textureDimensions(source), textureDimensions(bloom_dst)));
    if gx < q.x {
        let max_y = i32(q.y) - 1;
        let qx = i32(gx);
        if ly < 2u {
            v_tile[lx][ly] =
                textureLoad(source, vec2<i32>(qx, clamp(i32(gy) - 2, 0, max_y)), 0).rgb;
        }
        if gy < q.y + 2u {
            v_tile[lx][ly + 2u] =
                textureLoad(source, vec2<i32>(qx, min(i32(gy), max_y)), 0).rgb;
        }
        if ly >= 30u && gy < q.y {
            v_tile[lx][ly + 4u] =
                textureLoad(source, vec2<i32>(qx, min(i32(gy) + 2, max_y)), 0).rgb;
        }
    }
    workgroupBarrier();
    if gx < q.x && gy < q.y {
        let rgb = (v_tile[lx][ly] + v_tile[lx][ly + 4u]) * 0.0625
            + (v_tile[lx][ly + 1u] + v_tile[lx][ly + 3u]) * 0.25
            + v_tile[lx][ly + 2u] * 0.375;
        textureStore(bloom_dst, vec2<i32>(i32(gx), i32(gy)), vec4<f32>(rgb, 1.0));
    }
}

fn composite_pixel(p: vec2<f32>) -> vec4<f32> {
    let pos = vec2<i32>(p);
    let pixel = textureLoad(source, pos, 0);
    var rgb = finite_rgb(pixel.rgb);
    if settings.sharpen > 0.0 {
        // FidelityFX CAS, five-tap sharpen-only kernel with per-channel weights.
        let vp_lo = vec2<i32>(settings.viewport.xy);
        let vp_hi = max(vp_lo, vp_lo + vec2<i32>(settings.viewport.zw) - 1);
        let n = finite_rgb(textureLoad(source, clamp(pos + vec2(0, -1), vp_lo, vp_hi), 0).rgb);
        let s = finite_rgb(textureLoad(source, clamp(pos + vec2(0, 1), vp_lo, vp_hi), 0).rgb);
        let e = finite_rgb(textureLoad(source, clamp(pos + vec2(1, 0), vp_lo, vp_hi), 0).rgb);
        let w = finite_rgb(textureLoad(source, clamp(pos + vec2(-1, 0), vp_lo, vp_hi), 0).rgb);
        let lo = min(rgb, min(min(n, s), min(e, w)));
        let hi = max(rgb, max(max(n, s), max(e, w)));
        let amp = clamp(min(lo, 1.0 - hi) / max(hi, vec3(0.0001)), vec3(0.0), vec3(1.0));
        let weight = -sqrt(amp) / mix(8.0, 5.0, settings.sharpen);
        rgb = max((rgb + weight * (n + s + e + w)) / (1.0 + 4.0 * weight), vec3(0.0));
    }
    if settings.bloom > 0.0 {
        let local = (p - vec2<f32>(settings.viewport.xy)) / vec2<f32>(settings.viewport.zw);
        let q = vec2<f32>(settings.quarter);
        let texel = clamp(local * q, vec2(0.5), q - 0.5);
        rgb += settings.bloom * textureSampleLevel(glow, linear_sampler, texel / vec2<f32>(textureDimensions(glow)), 0.0).rgb;
    }
    return vec4(rgb, pixel.a);
}

@fragment fn composite(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return composite_pixel(p.xy);
}

@fragment fn composite_present(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = composite_pixel(p.xy);
    return vec4(tone_and_gamma_finite(pixel.rgb), pixel.a);
}
