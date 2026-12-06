@fragment fn fs(v: Output) -> @location(0) vec4<f32> {
    let env_view = world_unit(scene.camera_pos.xyz - v.position, vec3<f32>(0.0, 0.0, 1.0));
    let n_raw = world_unit(cross(dpdx(v.position), dpdy(v.position)), vec3<f32>(0.0, 0.0, 1.0));
    let geom_n = select(n_raw, -n_raw, dot(n_raw, env_view) < 0.0);
    let sample_uv = resolve_fragment_uv(v, geom_n, env_view);
    let base = textureSample(diffuse, diffuse_sampler, sample_uv) * v.color;
    var lighting = textureSample(lightmap, lightmap_sampler, v.lm).rgb;
    if alpha_fails(alpha_test, base.a, scene.foliage) { discard; }
    for (var i = 0u; i < scene.counts.x; i++) {
        let light = scene.lights[i];
        let attenuation = max(0.0, 1.0 - distance(v.position, light.position_radius.xyz) / light.position_radius.w);
        lighting += light.color.rgb * attenuation;
    }
    var rgb = base.rgb * lighting;
    if fog_mode != 3u && scene.fog.y > scene.fog.x {
        let amount = clamp((v.clip_w - scene.fog.x) / (scene.fog.y - scene.fog.x), 0.0, 1.0);
        var fog_color = scene.fog_color.rgb;
        if fog_mode == 1u { fog_color = vec3<f32>(0.0); }
        if fog_mode == 2u { fog_color = vec3<f32>(1.0); }
        rgb = mix(rgb, fog_color, amount);
    }
    return vec4<f32>(rgb, base.a);
}

// RB_ShadowFinish uses GL_DST_COLOR, GL_ZERO and constant vertex color.
@fragment fn shadow_finish(v: Output) -> @location(0) vec4<f32> {
    return vec4<f32>(0.6, 0.6, 0.6, 1.0);
}
