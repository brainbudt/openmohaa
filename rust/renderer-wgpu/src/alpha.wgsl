// AlphaTest discriminants match the material parser.
fn alpha_fails(mode: u32, alpha: f32, foliage: vec2<f32>) -> bool {
    switch mode {
        case 1u: { return alpha <= 0.05; }
        case 2u: { return alpha >= 0.5; }
        case 3u: { return alpha < 0.5; }
        case 4u: { return alpha >= foliage.x; }
        case 5u: { return alpha < foliage.x; }
        case 6u: { return alpha >= foliage.y; }
        case 7u: { return alpha < foliage.y; }
        default: { return false; }
    }
}
