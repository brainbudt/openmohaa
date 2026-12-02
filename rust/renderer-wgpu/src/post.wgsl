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

@fragment fn present(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = textureLoad(source, vec2<i32>(p.xy), 0);
    var rgb = finite_rgb(pixel.rgb);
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
    return vec4(rgb, pixel.a);
}

fn highlight(coord: vec2<f32>) -> vec3<f32> {
    let lo = vec2<f32>(settings.viewport.xy) + 0.5;
    let hi = vec2<f32>(settings.viewport.xy + settings.viewport.zw) - 0.5;
    let uv = clamp(coord, lo, hi) / vec2<f32>(textureDimensions(source));
    let rgb = min(finite_rgb(textureSampleLevel(source, linear_sampler, uv, 0.0).rgb), vec3(16.0));
    let luma = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    let knee = clamp(luma - 0.85 + 0.1, 0.0, 0.2);
    let contribution = max(luma - 0.85, knee * knee / 0.4);
    return rgb * (contribution / max(luma, 0.0001));
}

@fragment fn extract(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let step = vec2<f32>(settings.viewport.zw) / vec2<f32>(settings.quarter);
    let center = vec2<f32>(settings.viewport.xy) + p.xy * step;
    let d = step * 0.25;
    let rgb = highlight(center - d) + highlight(center + d)
        + highlight(center + vec2(d.x, -d.y)) + highlight(center + vec2(-d.x, d.y));
    return vec4(rgb * 0.25, 1.0);
}

fn quarter_pixel(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(source, clamp(p, vec2(0), vec2<i32>(settings.quarter) - 1), 0);
}

fn blur(p: vec2<i32>, axis: vec2<i32>) -> vec4<f32> {
    return (quarter_pixel(p) * 6.0
        + (quarter_pixel(p - axis) + quarter_pixel(p + axis)) * 4.0
        + quarter_pixel(p - 2 * axis) + quarter_pixel(p + 2 * axis)) / 16.0;
}

@fragment fn horizontal(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return blur(vec2<i32>(p.xy), vec2(1, 0));
}

@fragment fn vertical(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return blur(vec2<i32>(p.xy), vec2(0, 1));
}

fn scene_pixel(p: vec2<i32>) -> vec3<f32> {
    let lo = vec2<i32>(settings.viewport.xy);
    let hi = lo + vec2<i32>(settings.viewport.zw) - 1;
    return finite_rgb(textureLoad(source, clamp(p, lo, hi), 0).rgb);
}

@fragment fn composite(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let pos = vec2<i32>(p.xy);
    let pixel = textureLoad(source, pos, 0);
    var rgb = finite_rgb(pixel.rgb);
    if settings.sharpen > 0.0 {
        // FidelityFX CAS, five-tap sharpen-only kernel with per-channel weights.
        let n = scene_pixel(pos + vec2(0, -1));
        let s = scene_pixel(pos + vec2(0, 1));
        let e = scene_pixel(pos + vec2(1, 0));
        let w = scene_pixel(pos + vec2(-1, 0));
        let lo = min(rgb, min(min(n, s), min(e, w)));
        let hi = max(rgb, max(max(n, s), max(e, w)));
        let amp = clamp(min(lo, 1.0 - hi) / max(hi, vec3(0.0001)), vec3(0.0), vec3(1.0));
        let weight = -sqrt(amp) / mix(8.0, 5.0, settings.sharpen);
        rgb = max((rgb + weight * (n + s + e + w)) / (1.0 + 4.0 * weight), vec3(0.0));
    }
    if settings.bloom > 0.0 {
        let local = (p.xy - vec2<f32>(settings.viewport.xy)) / vec2<f32>(settings.viewport.zw);
        let texel = clamp(local * vec2<f32>(settings.quarter), vec2(0.5), vec2<f32>(settings.quarter) - 0.5);
        rgb += settings.bloom * textureSampleLevel(glow, linear_sampler, texel / vec2<f32>(textureDimensions(glow)), 0.0).rgb;
    }
    return vec4(rgb, pixel.a);
}
