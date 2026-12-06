struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) alpha_test: u32,
    @location(3) @interpolate(flat) foliage: vec2<f32>,
}
@vertex fn vs(@location(0) xy: vec2<f32>, @location(1) uv: vec2<f32>,
              @location(2) color: vec4<f32>, @location(3) alpha_test: u32, @location(4) foliage: vec2<f32>) -> VertexOut {
    return VertexOut(vec4<f32>(xy, 0.0, 1.0), uv, color, alpha_test, foliage);
}
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;
@fragment fn fs_no_alpha_test(v: VertexOut) -> @location(0) vec4<f32> {
    return textureSampleLevel(picture, filtering, v.uv, 0.0) * v.color;
}
@fragment fn fs(v: VertexOut) -> @location(0) vec4<f32> {
    let color = textureSampleLevel(picture, filtering, v.uv, 0.0) * v.color;
    if alpha_fails(v.alpha_test, color.a, v.foliage) { discard; }
    return color;
}
