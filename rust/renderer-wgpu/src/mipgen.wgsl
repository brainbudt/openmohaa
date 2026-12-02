@group(0) @binding(0) var src_tex: texture_2d<f32>;

@vertex fn triangle(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn opaque(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let src_size = textureDimensions(src_tex, 0);
    let sw = src_size.x;
    let sh = src_size.y;
    let dw = max(sw >> 1u, 1u);
    let dh = max(sh >> 1u, 1u);
    let dst = min(vec2<u32>(p.xy), vec2<u32>(dw - 1u, dh - 1u));

    let left = dst.x * sw;
    let right = (dst.x + 1u) * sw;
    let top = dst.y * sh;
    let bottom = (dst.y + 1u) * sh;

    let sx_end = (right + dw - 1u) / dw;
    let sy_end = (bottom + dh - 1u) / dh;

    let inv_sw = 1.0 / f32(sw);
    let inv_sh = 1.0 / f32(sh);

    var color = vec4<f32>(0.0);
    var total = 0.0;
    for (var sy = top / dh; sy < sy_end; sy++) {
        let dy = min(bottom, (sy + 1u) * dh) - max(top, sy * dh);
        let wy = f32(dy) * inv_sh;
        for (var sx = left / dw; sx < sx_end; sx++) {
            let dx = min(right, (sx + 1u) * dw) - max(left, sx * dw);
            let w = (f32(dx) * inv_sw) * wy;
            color += w * textureLoad(src_tex, vec2<i32>(i32(sx), i32(sy)), 0);
            total += w;
        }
    }
    return clamp(color / max(total, 1e-20), vec4<f32>(0.0), vec4<f32>(1.0));
}

@fragment fn alpha_weighted(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let src_size = textureDimensions(src_tex, 0);
    let sw = src_size.x;
    let sh = src_size.y;
    let dw = max(sw >> 1u, 1u);
    let dh = max(sh >> 1u, 1u);
    let dst = min(vec2<u32>(p.xy), vec2<u32>(dw - 1u, dh - 1u));

    let left = dst.x * sw;
    let right = (dst.x + 1u) * sw;
    let top = dst.y * sh;
    let bottom = (dst.y + 1u) * sh;

    let sx_end = (right + dw - 1u) / dw;
    let sy_end = (bottom + dh - 1u) / dh;

    let inv_sw = 1.0 / f32(sw);
    let inv_sh = 1.0 / f32(sh);

    var weighted_rgb = vec3<f32>(0.0);
    var plain_rgb = vec3<f32>(0.0);
    var alpha_sum = 0.0;
    var coverage_sum = 0.0;
    for (var sy = top / dh; sy < sy_end; sy++) {
        let dy = min(bottom, (sy + 1u) * dh) - max(top, sy * dh);
        let wy = f32(dy) * inv_sh;
        for (var sx = left / dw; sx < sx_end; sx++) {
            let dx = min(right, (sx + 1u) * dw) - max(left, sx * dw);
            let coverage = (f32(dx) * inv_sw) * wy;
            let pixel = textureLoad(src_tex, vec2<i32>(i32(sx), i32(sy)), 0);
            let opacity = coverage * pixel.a;
            alpha_sum += opacity;
            weighted_rgb += opacity * pixel.rgb;
            plain_rgb += coverage * pixel.rgb;
            coverage_sum += coverage;
        }
    }
    let norm = max(coverage_sum, 1e-20);
    let out_alpha = clamp(alpha_sum / norm, 0.0, 1.0);
    if alpha_sum > 0.0 {
        let rgb = clamp(weighted_rgb / alpha_sum, vec3<f32>(0.0), vec3<f32>(1.0));
        return vec4<f32>(rgb, out_alpha);
    }
    let rgb = clamp(plain_rgb / norm, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, out_alpha);
}
