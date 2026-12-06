//! Lighting for skinned vertices. Static props carry their baked lighting in the BSP.
use crate::{
    abi::{RefImport, trace_t},
    world::{V3, dot},
    world_gpu::Light,
};
use std::{array, cmp::Ordering};

pub type GatheredLightsArray = ([([f32; 3], [f32; 3]); MAX_GATHERED_LIGHTS], usize);

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Directional {
    pub(crate) axis: V3,
    pub(crate) color: V3,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelLighting {
    pub ambient: V3,
    lights: [Directional; 8],
    count: u32,
}
impl ModelLighting {
    pub fn ambient(rgb: V3) -> Self {
        Self {
            ambient: rgb,
            lights: Default::default(),
            count: 0,
        }
    }
    fn add(&mut self, axis: V3, color: V3) {
        self.lights[self.count as usize] = Directional { axis, color };
        self.count += 1;
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Point {
    pub(crate) origin: V3,
    pub(crate) color: V3,
    pub(crate) intensity: f32,
    pub(crate) trace: bool,
    pub(crate) cone: Option<(V3, f32)>,
}
/// Alias matching the world-lighting terminology used by scene/stubs callers.
#[allow(dead_code)]
pub type WorldLighting = MapLights;

const OVERBRIGHT_MULT: f32 = 2.0;
const MAX_GATHERED_LIGHTS: usize = 8;
const CELL_SIZE: f32 = 512.0;
const INV_CELL_SIZE: f32 = 1.0 / CELL_SIZE;
const MAX_GRID_AXIS: usize = 64;
const MAX_CELLS_PER_LIGHT: usize = 512;
const MODEL_LIGHTING_CACHE_SIZE: usize = 2048;
const MODEL_LIGHTING_CACHE_MASK: usize = MODEL_LIGHTING_CACHE_SIZE - 1;

#[inline]
fn insert_top_k_gathered(
    top: &mut [(f32, V3, V3); MAX_GATHERED_LIGHTS],
    len: &mut usize,
    limit: usize,
    strength: f32,
    origin: V3,
    intensity: V3,
) {
    if *len == limit && top[limit - 1].0.total_cmp(&strength) != Ordering::Less {
        return;
    }
    let at = top[..*len].partition_point(|&(s, _, _)| s.total_cmp(&strength) != Ordering::Less);
    if at < limit {
        let new_len = (*len + 1).min(limit);
        for i in (at + 1..new_len).rev() {
            top[i] = top[i - 1];
        }
        top[at] = (strength, origin, intensity);
        *len = new_len;
    }
}

#[inline]
fn accumulate_smoke_dlight(light: &mut [f32; 3], origin: V3, dl_pos: V3, dl_radius: f32, dl_color: V3) {
    if !dl_radius.is_finite() || dl_radius <= 0. {
        return;
    }
    let delta = [
        dl_pos[0] - origin[0],
        dl_pos[1] - origin[1],
        dl_pos[2] - origin[2],
    ];
    let d_sq = dot(delta, delta);
    if !d_sq.is_finite() || d_sq > dl_radius * dl_radius {
        return;
    }
    let factor = dl_radius * 7500. / d_sq.max(1.);
    for i in 0..3 {
        if dl_color[i].is_finite() && dl_color[i] > 0. {
            light[i] += factor * dl_color[i];
        }
    }
}

#[inline]
fn accumulate_decal_dlight(
    light: &mut [f32; 3],
    origin: V3,
    facing_unit: Option<V3>,
    dl_pos: V3,
    dl_radius: f32,
    dl_color: V3,
) {
    if !dl_radius.is_finite() || dl_radius <= 0. {
        return;
    }
    let delta = [
        dl_pos[0] - origin[0],
        dl_pos[1] - origin[1],
        dl_pos[2] - origin[2],
    ];
    let d_sq = dot(delta, delta);
    if !d_sq.is_finite() || d_sq > dl_radius * dl_radius {
        return;
    }
    let atten = match facing_unit {
        Some(n) if d_sq > 1e-12 => (dot(delta, n) / d_sq.sqrt()).max(0.),
        _ => 1.,
    };
    if atten <= 0. {
        return;
    }
    let factor = dl_radius * 7500. / d_sq.max(1.) * atten;
    for i in 0..3 {
        if dl_color[i].is_finite() && dl_color[i] > 0. {
            light[i] += factor * dl_color[i];
        }
    }
}

#[inline]
fn accumulate_gathered_dlight(
    top: &mut [(f32, V3, V3); MAX_GATHERED_LIGHTS],
    len: &mut usize,
    limit: usize,
    pos: V3,
    dl_pos: V3,
    dl_radius: f32,
    dl_color: V3,
) {
    if !dl_radius.is_finite() || dl_radius <= 0. {
        return;
    }
    let delta = [dl_pos[0] - pos[0], dl_pos[1] - pos[1], dl_pos[2] - pos[2]];
    let d_sq = dot(delta, delta);
    if !d_sq.is_finite() || d_sq > dl_radius * dl_radius {
        return;
    }
    let falloff = dl_radius * 7500. / d_sq.max(1.);
    if !falloff.is_finite() || falloff < 5. {
        return;
    }
    let scale = falloff / 200.;
    let raw = dl_color.map(|c| if c.is_finite() { c.max(0.) * scale } else { 0. });
    let strength = raw[0].max(raw[1]).max(raw[2]);
    if strength > 0. {
        insert_top_k_gathered(top, len, limit, strength, dl_pos, normalize_rgb_to(raw, 1.));
    }
}

fn normalize_rgb_to(mut rgb: [f32; 3], limit: f32) -> [f32; 3] {
    for c in &mut rgb {
        *c = if c.is_finite() { c.max(0.) } else { 0. };
    }
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    if max_c > limit && max_c > 0. {
        let scale = limit / max_c;
        for c in &mut rgb {
            *c *= scale;
        }
    }
    rgb
}

fn unit_or(v: V3, fallback: V3) -> V3 {
    let len_sq = dot(v, v);
    if len_sq.is_finite() && len_sq > 1e-12 {
        let inv = 1. / len_sq.sqrt();
        v.map(|c| c * inv)
    } else {
        fallback
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MapLights {
    pub fog_color: V3,
    pub(crate) ambient: V3,
    pub(crate) sun: Option<Directional>,
    pub(crate) points: Vec<Point>,
}
impl MapLights {
    /// Builds the precomputed 3D spatial grid accelerator for fast per-entity/per-point queries.
    #[allow(dead_code)]
    pub fn build_accel(&self) -> MapLightsAccel {
        MapLightsAccel::build(self)
    }
    pub fn parse(entities: &[u8], data: &[u8]) -> Self {
        let worldspawn = entities.split(|&b| b == b'}').next().unwrap_or_default();
        let words = crate::assets::tokens(worldspawn);
        let mut fog_color = [0.; 3];
        let mut ambient = [0.; 3];
        let mut direction = None;
        let mut sun_color = [70.; 3];
        for kv in words.get(1..).unwrap_or_default().as_chunks::<2>().0 {
            let mut args = kv[1]
                .split_whitespace()
                .filter_map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite()));
            let (Some(x), Some(y), Some(z)) = (args.next(), args.next(), args.next()) else {
                continue;
            };
            match kv[0].as_str() {
                "farplane_color" | "farplanecolor" => fog_color = [x, y, z],
                "ambientlight" => ambient = [x, y, z],
                "sunlight" | "suncolor" => sun_color = [x, y, z],
                "sundirection" => {
                    let (sp, cp) = x.to_radians().sin_cos();
                    let (sy, cy) = y.to_radians().sin_cos();
                    direction = Some([cp * cy, cp * sy, -sp]);
                }
                _ => {}
            }
        }
        let points = data
            .as_chunks::<56>()
            .0
            .iter()
            .map(|record| {
                let f = |i| f32::from_le_bytes(record[i..i + 4].try_into().unwrap());
                let vec = |i| array::from_fn(|j| f(i + j * 4));
                Point {
                    origin: vec(0),
                    color: vec(12),
                    intensity: f(24),
                    trace: record[32] != 0,
                    cone: (record[36] != 0).then(|| (vec(40), f(52))),
                }
            })
            .collect();
        Self {
            fog_color,
            ambient,
            sun: direction.map(|axis| Directional {
                axis,
                color: sun_color,
            }),
            points,
        }
    }
    #[allow(dead_code)]
    pub fn sample(
        &self,
        ri: &RefImport,
        point: V3,
        trace_origin: V3,
        grid: [u8; 3],
        scale: f32,
    ) -> ModelLighting {
        let trace = |end: V3, mask| -> Option<trace_t> {
            let cast = ri.CM_BoxTrace?;
            let mut hit = unsafe { std::mem::zeroed() };
            let zero = [0.; 3];
            unsafe {
                cast(
                    &mut hit,
                    trace_origin.as_ptr(),
                    end.as_ptr(),
                    zero.as_ptr(),
                    zero.as_ptr(),
                    0,
                    mask,
                    0,
                )
            };
            Some(hit)
        };
        let mut lights = ModelLighting::ambient(array::from_fn(|i| {
            scale * (self.ambient[i] + 0.18 * f32::from(grid[i]))
        }));
        if let Some(sun) = self.sun
            && trace(
                array::from_fn(|i| trace_origin[i] + 16384. * sun.axis[i]),
                0x2001,
            )
            .is_none_or(|t| t.surfaceFlags & 4 != 0 || t.fraction >= 1.)
        {
            lights.add(sun.axis, sun.color.map(|c| c * scale));
        }
        let mut stack_nearby = [(0.0f32, [0.0f32; 3], 0usize); 16];
        let mut stack_len = 0usize;
        let mut overflow: Option<Vec<(f32, V3, usize)>> = None;
        for (idx, light) in self.points.iter().enumerate() {
            if !light.intensity.is_finite() || light.intensity <= 0. {
                continue;
            }
            let delta = [
                light.origin[0] - point[0],
                light.origin[1] - point[1],
                light.origin[2] - point[2],
            ];
            let squared = dot(delta, delta).max(1.);
            let max_dist_sq = light.intensity * 1500.;
            if squared > max_dist_sq + 1e-3 {
                continue;
            }
            let strength = light.intensity * 7500. / squared;
            if !strength.is_finite() || strength < 5. {
                continue;
            }
            let inv_len = 1. / squared.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if let Some((dir, slope)) = light.cone
                && -dot(axis, dir) < 1. / (1. + slope * slope).sqrt()
            {
                continue;
            }
            if let Some(vec) = overflow.as_mut() {
                vec.push((strength, axis, idx));
            } else if stack_len < stack_nearby.len() {
                stack_nearby[stack_len] = (strength, axis, idx);
                stack_len += 1;
            } else {
                let mut vec = Vec::with_capacity(32);
                vec.extend_from_slice(&stack_nearby);
                vec.push((strength, axis, idx));
                overflow = Some(vec);
            }
        }
        let slice: &mut [(f32, V3, usize)] = match overflow.as_mut() {
            Some(vec) => vec.as_mut_slice(),
            None => &mut stack_nearby[..stack_len],
        };
        slice.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        for &(strength, axis, idx) in slice.iter() {
            if lights.count as usize == lights.lights.len() {
                break;
            }
            let light = &self.points[idx];
            if !light.trace || trace(light.origin, 1).is_none_or(|t| t.fraction >= 1.) {
                lights.add(axis, light.color.map(|c| c * strength * scale));
            }
        }
        lights
    }

    fn base_grid_rgb(&self, grid_rgb: [f32; 3]) -> [f32; 3] {
        let grid = grid_rgb.map(|c| if c.is_finite() { c.max(0.) } else { 0. });
        if grid.iter().any(|&c| c > 0.) {
            grid
        } else {
            self.ambient
                .map(|c| if c.is_finite() { c.max(0.) } else { 0. })
        }
    }

    /// Matches GL1 `R_GetLightingForSmoke`: combines lightgrid/ambient (`grid_rgb` in `0..=255`)
    /// with active dynamic lights `(origin, radius, rgb_0_to_1)`, applies overbright (`2x`) with
    /// hue-preserving saturation, and returns normalized `[0..1]` RGB.
    #[allow(dead_code)]
    pub fn lighting_for_smoke(
        &self,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            accumulate_smoke_dlight(&mut light, origin, dl_pos, dl_radius, dl_color);
        }
        let shifted = normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.);
        shifted.map(|c| (c / 255.).clamp(0., 1.))
    }

    /// Zero-allocation overload taking scene `world_gpu::Light` slices directly.
    #[allow(dead_code)]
    pub fn lighting_for_smoke_lights(
        &self,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[Light],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        for dl in dynamic_lights {
            accumulate_smoke_dlight(
                &mut light,
                origin,
                [
                    dl.position_radius[0],
                    dl.position_radius[1],
                    dl.position_radius[2],
                ],
                dl.position_radius[3],
                [dl.color[0], dl.color[1], dl.color[2]],
            );
        }
        let shifted = normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.);
        shifted.map(|c| (c / 255.).clamp(0., 1.))
    }

    /// Matches GL1 `R_GetLightingForDecal`: combines lightgrid/ambient (`grid_rgb` in `0..=255`)
    /// with optional facing-attenuated dynamic lights, applies overbright (`2x`) with
    /// hue-preserving saturation, and returns `[0..255]` RGB as expected by `cg_marks.c`.
    #[allow(dead_code)]
    pub fn lighting_for_decal(
        &self,
        facing: V3,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        let facing_len_sq = dot(facing, facing);
        let facing_unit = (facing_len_sq.is_finite() && facing_len_sq > 1e-12).then(|| {
            let inv = 1. / facing_len_sq.sqrt();
            facing.map(|c| c * inv)
        });
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            accumulate_decal_dlight(&mut light, origin, facing_unit, dl_pos, dl_radius, dl_color);
        }
        normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.)
    }

    /// Zero-allocation overload taking scene `world_gpu::Light` slices directly.
    #[allow(dead_code)]
    pub fn lighting_for_decal_lights(
        &self,
        facing: V3,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[Light],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        let facing_len_sq = dot(facing, facing);
        let facing_unit = (facing_len_sq.is_finite() && facing_len_sq > 1e-12).then(|| {
            let inv = 1. / facing_len_sq.sqrt();
            facing.map(|c| c * inv)
        });
        for dl in dynamic_lights {
            accumulate_decal_dlight(
                &mut light,
                origin,
                facing_unit,
                [
                    dl.position_radius[0],
                    dl.position_radius[1],
                    dl.position_radius[2],
                ],
                dl.position_radius[3],
                [dl.color[0], dl.color[1], dl.color[2]],
            );
        }
        normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.)
    }

    /// Matches Quake 3 / GL1 `R_LightForPoint`: returns `(ambient, directed, light_dir)`
    /// where `ambient` and `directed` are in `[0..255]` RGB and `light_dir` is a unit vector
    /// pointing toward the dominant light source (defaulting to `+Z`).
    #[allow(dead_code)]
    pub fn light_for_point(
        &self,
        origin: V3,
        grid_rgb: [f32; 3],
    ) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let ambient = normalize_rgb_to(
            self.base_grid_rgb(grid_rgb).map(|c| c * OVERBRIGHT_MULT),
            255.,
        );
        let mut directed = [0.; 3];
        let mut dir_accum = [0.; 3];
        if let Some(sun) = self.sun {
            let sun_rgb = sun
                .color
                .map(|c| if c.is_finite() { c.max(0.) } else { 0. });
            let weight = sun_rgb[0].max(sun_rgb[1]).max(sun_rgb[2]);
            if weight > 0. {
                for i in 0..3 {
                    directed[i] += sun_rgb[i];
                    dir_accum[i] += sun.axis[i] * weight;
                }
            }
        }
        for point in &self.points {
            if !point.intensity.is_finite() || point.intensity <= 0. {
                continue;
            }
            let delta = [
                point.origin[0] - origin[0],
                point.origin[1] - origin[1],
                point.origin[2] - origin[2],
            ];
            let d_sq = dot(delta, delta).max(1.);
            if d_sq > point.intensity * 1500. + 1e-3 {
                continue;
            }
            let strength = point.intensity * 7500. / d_sq;
            if !strength.is_finite() || strength < 5. {
                continue;
            }
            let inv_len = 1. / d_sq.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if let Some((dir, slope)) = point.cone
                && -dot(axis, dir) < 1. / (1. + slope * slope).sqrt()
            {
                continue;
            }
            let contrib = point.color.map(|c| {
                if c.is_finite() {
                    c.max(0.) * strength
                } else {
                    0.
                }
            });
            let weight = contrib[0].max(contrib[1]).max(contrib[2]);
            if weight > 0. {
                for i in 0..3 {
                    directed[i] += contrib[i];
                    dir_accum[i] += axis[i] * weight;
                }
            }
        }
        (
            ambient,
            normalize_rgb_to(directed, 255.),
            unit_or(dir_accum, [0., 0., 1.]),
        )
    }

    /// Matches GL1 `R_GatherLightSources` (`tr_sphere_shade.cpp`) for `CG_CastFootShadow`:
    /// returns up to `max_lights.min(8)` `(light_pos, light_intensity_0_to_1)` pairs sorted
    /// by strongest contribution.
    #[allow(dead_code)]
    pub fn gather_light_sources(
        &self,
        pos: V3,
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
        max_lights: usize,
    ) -> Vec<([f32; 3], [f32; 3])> {
        self.gather_light_sources_with_sun_test(pos, dynamic_lights, max_lights, |_| true)
    }

    /// Variant of `gather_light_sources` allowing the caller to supply a sky-visibility
    /// trace test for the map sun (`sun_visible(sun_end_pos)`).
    #[allow(dead_code)]
    pub fn gather_light_sources_with_sun_test(
        &self,
        pos: V3,
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
        max_lights: usize,
        sun_visible: impl FnOnce(V3) -> bool,
    ) -> Vec<([f32; 3], [f32; 3])> {
        let limit = max_lights.min(MAX_GATHERED_LIGHTS);
        if limit == 0 {
            return Vec::new();
        }
        let mut top = [(0.0f32, [0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let mut len = 0usize;
        if let Some(sun) = self.sun {
            let sun_pos = array::from_fn(|i| pos[i] + 16384. * sun.axis[i]);
            let raw = sun
                .color
                .map(|c| if c.is_finite() { c.max(0.) / 510. } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. && sun_visible(sun_pos) {
                insert_top_k_gathered(
                    &mut top,
                    &mut len,
                    limit,
                    strength,
                    sun_pos,
                    normalize_rgb_to(raw, 1.),
                );
            }
        }
        for light in &self.points {
            if !light.intensity.is_finite() || light.intensity <= 0. {
                continue;
            }
            let delta = [
                light.origin[0] - pos[0],
                light.origin[1] - pos[1],
                light.origin[2] - pos[2],
            ];
            let d_sq = dot(delta, delta).max(1.);
            if d_sq > light.intensity * 1500. + 1e-3 {
                continue;
            }
            let falloff = light.intensity * 7500. / d_sq;
            if !falloff.is_finite() || falloff < 5. {
                continue;
            }
            let inv_len = 1. / d_sq.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if let Some((dir, slope)) = light.cone
                && -dot(axis, dir) < 1. / (1. + slope * slope).sqrt()
            {
                continue;
            }
            let scale = falloff / 200.;
            let raw = light
                .color
                .map(|c| if c.is_finite() { c.max(0.) * scale } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. {
                insert_top_k_gathered(
                    &mut top,
                    &mut len,
                    limit,
                    strength,
                    light.origin,
                    normalize_rgb_to(raw, 1.),
                );
            }
        }
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            accumulate_gathered_dlight(&mut top, &mut len, limit, pos, dl_pos, dl_radius, dl_color);
        }
        let mut out = Vec::with_capacity(len);
        for &(_, origin, intensity) in &top[..len] {
            out.push((origin, intensity));
        }
        out
    }

    /// Zero-allocation overload taking `world_gpu::Light` slices directly and returning a stack array.
    #[allow(dead_code)]
    pub fn gather_light_sources_lights(
        &self,
        pos: V3,
        dynamic_lights: &[Light],
        max_lights: usize,
        sun_visible: impl FnOnce(V3) -> bool,
    ) -> GatheredLightsArray {
        let mut result = [([0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let limit = max_lights.min(MAX_GATHERED_LIGHTS);
        if limit == 0 {
            return (result, 0);
        }
        let mut top = [(0.0f32, [0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let mut len = 0usize;
        if let Some(sun) = self.sun {
            let sun_pos = array::from_fn(|i| pos[i] + 16384. * sun.axis[i]);
            let raw = sun
                .color
                .map(|c| if c.is_finite() { c.max(0.) / 510. } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. && sun_visible(sun_pos) {
                insert_top_k_gathered(
                    &mut top,
                    &mut len,
                    limit,
                    strength,
                    sun_pos,
                    normalize_rgb_to(raw, 1.),
                );
            }
        }
        for light in &self.points {
            if !light.intensity.is_finite() || light.intensity <= 0. {
                continue;
            }
            let delta = [
                light.origin[0] - pos[0],
                light.origin[1] - pos[1],
                light.origin[2] - pos[2],
            ];
            let d_sq = dot(delta, delta).max(1.);
            if d_sq > light.intensity * 1500. + 1e-3 {
                continue;
            }
            let falloff = light.intensity * 7500. / d_sq;
            if !falloff.is_finite() || falloff < 5. {
                continue;
            }
            let inv_len = 1. / d_sq.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if let Some((dir, slope)) = light.cone
                && -dot(axis, dir) < 1. / (1. + slope * slope).sqrt()
            {
                continue;
            }
            let scale = falloff / 200.;
            let raw = light
                .color
                .map(|c| if c.is_finite() { c.max(0.) * scale } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. {
                insert_top_k_gathered(
                    &mut top,
                    &mut len,
                    limit,
                    strength,
                    light.origin,
                    normalize_rgb_to(raw, 1.),
                );
            }
        }
        for dl in dynamic_lights {
            accumulate_gathered_dlight(
                &mut top,
                &mut len,
                limit,
                pos,
                [
                    dl.position_radius[0],
                    dl.position_radius[1],
                    dl.position_radius[2],
                ],
                dl.position_radius[3],
                [dl.color[0], dl.color[1], dl.color[2]],
            );
        }
        for (dst, &(_, origin, intensity)) in result.iter_mut().zip(&top[..len]) {
            *dst = (origin, intensity);
        }
        (result, len)
    }
}

/// Precomputed point light record with spot cosine cutoff and squared cutoff distance.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrecomputedPoint {
    pub origin: V3,
    pub color: V3,
    pub intensity: f32,
    pub trace: bool,
    pub has_cone: bool,
    pub cone_dir: V3,
    pub cos_cutoff: f32,
    pub max_dist_sq: f32,
    pub valid_sample: bool,
}

/// Uniform 3D spatial cell grid (`512`-unit cells, CSR `cell_lights`) + precomputed point light
/// parameters built once from `MapLights` at map load.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MapLightsAccel {
    pub fog_color: V3,
    pub ambient: V3,
    pub sun: Option<Directional>,
    pub points: Vec<PrecomputedPoint>,
    pub grid_min: V3,
    pub grid_dims: [usize; 3],
    pub cell_offsets: Vec<u32>,
    pub cell_lights: Vec<u32>,
    /// Valid lights whose influence sphere is oversized or outside the clamped spatial grid.
    pub global_lights: Vec<u32>,
}

/// Alias matching callers referring to `LightAccel`.
#[allow(dead_code)]
pub type LightAccel = MapLightsAccel;

#[allow(dead_code)]
impl MapLightsAccel {
    pub fn build(src: &MapLights) -> Self {
        let mut points = Vec::with_capacity(src.points.len());
        let mut gmin = [f32::INFINITY; 3];
        let mut gmax = [f32::NEG_INFINITY; 3];
        let mut any_bounded = false;

        for p in &src.points {
            let origin_ok = p.origin.iter().all(|v| v.is_finite());
            let intensity_ok = p.intensity.is_finite() && p.intensity > 0.;
            let valid_sample = origin_ok && intensity_ok;
            let max_dist_sq = if valid_sample {
                p.intensity * 1500.
            } else {
                0.
            };
            let (has_cone, cone_dir, cos_cutoff) = match p.cone {
                Some((dir, slope)) => (true, dir, 1. / (1. + slope * slope).sqrt()),
                None => (false, [0.; 3], -2.),
            };
            if valid_sample {
                let r = max_dist_sq.sqrt() + 1.;
                if r.is_finite()
                    && r <= 4096.
                    && p.origin.iter().all(|&v| (-32768.0..=32768.0).contains(&v))
                {
                    any_bounded = true;
                    for k in 0..3 {
                        gmin[k] = gmin[k].min(p.origin[k] - r);
                        gmax[k] = gmax[k].max(p.origin[k] + r);
                    }
                }
            }
            points.push(PrecomputedPoint {
                origin: p.origin,
                color: p.color,
                intensity: p.intensity,
                trace: p.trace,
                has_cone,
                cone_dir,
                cos_cutoff,
                max_dist_sq,
                valid_sample,
            });
        }

        if !any_bounded {
            let global_lights = points
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.valid_sample.then_some(i as u32))
                .collect();
            return Self {
                fog_color: src.fog_color,
                ambient: src.ambient,
                sun: src.sun,
                points,
                grid_min: [0.; 3],
                grid_dims: [0; 3],
                cell_offsets: vec![0],
                cell_lights: Vec::new(),
                global_lights,
            };
        }

        let grid_min: V3 = array::from_fn(|k| (gmin[k] * INV_CELL_SIZE).floor() * CELL_SIZE);
        let grid_dims: [usize; 3] = array::from_fn(|k| {
            (((gmax[k] - grid_min[k]) * INV_CELL_SIZE).floor() as isize + 1)
                .clamp(1, MAX_GRID_AXIS as isize) as usize
        });
        let [nx, ny, nz] = grid_dims;
        let num_cells = nx * ny * nz;
        let mut counts = vec![0u32; num_cells];
        let mut global_lights = Vec::new();
        let mut pairs: Vec<(u32, u32)> = Vec::new();

        for (i, p) in points.iter().enumerate() {
            if !p.valid_sample {
                continue;
            }
            let r = p.max_dist_sq.sqrt() + 1.;
            if !r.is_finite() {
                global_lights.push(i as u32);
                continue;
            }
            let mut lo = [0usize; 3];
            let mut hi = [0usize; 3];
            let mut fits = true;
            for k in 0..3 {
                let lo_f = ((p.origin[k] - r - grid_min[k]) * INV_CELL_SIZE).floor();
                let hi_f = ((p.origin[k] + r - grid_min[k]) * INV_CELL_SIZE).floor();
                if !(lo_f >= 0. && hi_f < grid_dims[k] as f32 && lo_f <= hi_f) {
                    fits = false;
                    break;
                }
                lo[k] = lo_f as usize;
                hi[k] = hi_f as usize;
            }
            if !fits {
                global_lights.push(i as u32);
                continue;
            }
            let span_cells = (hi[0] - lo[0] + 1) * (hi[1] - lo[1] + 1) * (hi[2] - lo[2] + 1);
            if span_cells > MAX_CELLS_PER_LIGHT {
                global_lights.push(i as u32);
                continue;
            }
            let r_sq = r * r;
            for cx in lo[0]..=hi[0] {
                let x0 = grid_min[0] + cx as f32 * CELL_SIZE;
                let dx = p.origin[0] - p.origin[0].clamp(x0, x0 + CELL_SIZE);
                let dx2 = dx * dx;
                if dx2 > r_sq {
                    continue;
                }
                for cy in lo[1]..=hi[1] {
                    let y0 = grid_min[1] + cy as f32 * CELL_SIZE;
                    let dy = p.origin[1] - p.origin[1].clamp(y0, y0 + CELL_SIZE);
                    let dxy2 = dx2 + dy * dy;
                    if dxy2 > r_sq {
                        continue;
                    }
                    for cz in lo[2]..=hi[2] {
                        let z0 = grid_min[2] + cz as f32 * CELL_SIZE;
                        let dz = p.origin[2] - p.origin[2].clamp(z0, z0 + CELL_SIZE);
                        if dxy2 + dz * dz <= r_sq {
                            let cell = (cx * ny + cy) * nz + cz;
                            counts[cell] += 1;
                            pairs.push((cell as u32, i as u32));
                        }
                    }
                }
            }
        }

        let mut cell_offsets = Vec::with_capacity(num_cells + 1);
        let mut running = 0u32;
        cell_offsets.push(0);
        for &c in &counts {
            running += c;
            cell_offsets.push(running);
        }
        let mut cell_lights = vec![0u32; running as usize];
        let mut cursors = cell_offsets[..num_cells].to_vec();
        for (cell, light_idx) in pairs {
            let slot = cursors[cell as usize] as usize;
            cell_lights[slot] = light_idx;
            cursors[cell as usize] += 1;
        }

        Self {
            fog_color: src.fog_color,
            ambient: src.ambient,
            sun: src.sun,
            points,
            grid_min,
            grid_dims,
            cell_offsets,
            cell_lights,
            global_lights,
        }
    }

    #[inline]
    pub fn cell_slice(&self, point: V3) -> &[u32] {
        let [nx, ny, nz] = self.grid_dims;
        if nx == 0 {
            return &[];
        }
        let cx = ((point[0] - self.grid_min[0]) * INV_CELL_SIZE).floor();
        let cy = ((point[1] - self.grid_min[1]) * INV_CELL_SIZE).floor();
        let cz = ((point[2] - self.grid_min[2]) * INV_CELL_SIZE).floor();
        if !(cx >= 0.
            && cx < nx as f32
            && cy >= 0.
            && cy < ny as f32
            && cz >= 0.
            && cz < nz as f32)
        {
            return &[];
        }
        let cell = ((cx as usize) * ny + (cy as usize)) * nz + (cz as usize);
        let start = self.cell_offsets[cell] as usize;
        let end = self.cell_offsets[cell + 1] as usize;
        &self.cell_lights[start..end]
    }

    fn base_grid_rgb(&self, grid_rgb: [f32; 3]) -> [f32; 3] {
        let grid = grid_rgb.map(|c| if c.is_finite() { c.max(0.) } else { 0. });
        if grid.iter().any(|&c| c > 0.) {
            grid
        } else {
            self.ambient
                .map(|c| if c.is_finite() { c.max(0.) } else { 0. })
        }
    }

    /// Spatial-grid-accelerated equivalent of `MapLights::sample` (zero heap allocations in the
    /// common case of <= 16 lights in range).
    #[allow(dead_code)]
    pub fn sample(
        &self,
        ri: &RefImport,
        point: V3,
        trace_origin: V3,
        grid: [u8; 3],
        scale: f32,
    ) -> ModelLighting {
        let trace = |end: V3, mask| -> Option<trace_t> {
            let cast = ri.CM_BoxTrace?;
            let mut hit = unsafe { std::mem::zeroed() };
            let zero = [0.; 3];
            unsafe {
                cast(
                    &mut hit,
                    trace_origin.as_ptr(),
                    end.as_ptr(),
                    zero.as_ptr(),
                    zero.as_ptr(),
                    0,
                    mask,
                    0,
                )
            };
            Some(hit)
        };
        let mut lights = ModelLighting::ambient(array::from_fn(|i| {
            scale * (self.ambient[i] + 0.18 * f32::from(grid[i]))
        }));
        if let Some(sun) = self.sun
            && trace(
                array::from_fn(|i| trace_origin[i] + 16384. * sun.axis[i]),
                0x2001,
            )
            .is_none_or(|t| t.surfaceFlags & 4 != 0 || t.fraction >= 1.)
        {
            lights.add(sun.axis, sun.color.map(|c| c * scale));
        }

        let mut stack_nearby = [(0.0f32, [0.0f32; 3], 0usize); 16];
        let mut stack_len = 0usize;
        let mut overflow: Option<Vec<(f32, V3, usize)>> = None;
        for &raw_idx in self.cell_slice(point).iter().chain(&self.global_lights) {
            let idx = raw_idx as usize;
            let light = &self.points[idx];
            let delta = [
                light.origin[0] - point[0],
                light.origin[1] - point[1],
                light.origin[2] - point[2],
            ];
            let squared = dot(delta, delta).max(1.);
            if squared > light.max_dist_sq + 1e-3 {
                continue;
            }
            let strength = light.intensity * 7500. / squared;
            if !strength.is_finite() || strength < 5. {
                continue;
            }
            let inv_len = 1. / squared.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if light.has_cone && -dot(axis, light.cone_dir) < light.cos_cutoff {
                continue;
            }
            if let Some(vec) = overflow.as_mut() {
                vec.push((strength, axis, idx));
            } else if stack_len < stack_nearby.len() {
                stack_nearby[stack_len] = (strength, axis, idx);
                stack_len += 1;
            } else {
                let mut vec = Vec::with_capacity(32);
                vec.extend_from_slice(&stack_nearby);
                vec.push((strength, axis, idx));
                overflow = Some(vec);
            }
        }
        let slice: &mut [(f32, V3, usize)] = match overflow.as_mut() {
            Some(vec) => vec.as_mut_slice(),
            None => &mut stack_nearby[..stack_len],
        };
        slice.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        for &(strength, axis, idx) in slice.iter() {
            if lights.count as usize == lights.lights.len() {
                break;
            }
            let light = &self.points[idx];
            if !light.trace || trace(light.origin, 1).is_none_or(|t| t.fraction >= 1.) {
                lights.add(axis, light.color.map(|c| c * strength * scale));
            }
        }
        lights
    }

    /// Spatial-grid-accelerated `sample` fronted by a 2048-entry `ModelLightingCache`.
    pub fn sample_cached(
        &self,
        cache: &mut ModelLightingCache,
        ri: &RefImport,
        point: V3,
        trace_origin: V3,
        grid: [u8; 3],
        scale: f32,
    ) -> ModelLighting {
        if let Some(hit) = cache.get(point, trace_origin, grid, scale) {
            return hit;
        }
        let val = self.sample(ri, point, trace_origin, grid, scale);
        cache.insert(point, trace_origin, grid, scale, val);
        val
    }

    pub fn light_for_point(
        &self,
        origin: V3,
        grid_rgb: [f32; 3],
    ) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let ambient = normalize_rgb_to(
            self.base_grid_rgb(grid_rgb).map(|c| c * OVERBRIGHT_MULT),
            255.,
        );
        let mut directed = [0.; 3];
        let mut dir_accum = [0.; 3];
        if let Some(sun) = self.sun {
            let sun_rgb = sun
                .color
                .map(|c| if c.is_finite() { c.max(0.) } else { 0. });
            let weight = sun_rgb[0].max(sun_rgb[1]).max(sun_rgb[2]);
            if weight > 0. {
                for i in 0..3 {
                    directed[i] += sun_rgb[i];
                    dir_accum[i] += sun.axis[i] * weight;
                }
            }
        }
        for &raw_idx in self.cell_slice(origin).iter().chain(&self.global_lights) {
            let point = &self.points[raw_idx as usize];
            let delta = [
                point.origin[0] - origin[0],
                point.origin[1] - origin[1],
                point.origin[2] - origin[2],
            ];
            let d_sq = dot(delta, delta).max(1.);
            if d_sq > point.max_dist_sq + 1e-3 {
                continue;
            }
            let strength = point.intensity * 7500. / d_sq;
            if !strength.is_finite() || strength < 5. {
                continue;
            }
            let inv_len = 1. / d_sq.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if point.has_cone && -dot(axis, point.cone_dir) < point.cos_cutoff {
                continue;
            }
            let contrib = point.color.map(|c| {
                if c.is_finite() {
                    c.max(0.) * strength
                } else {
                    0.
                }
            });
            let weight = contrib[0].max(contrib[1]).max(contrib[2]);
            if weight > 0. {
                for i in 0..3 {
                    directed[i] += contrib[i];
                    dir_accum[i] += axis[i] * weight;
                }
            }
        }
        (
            ambient,
            normalize_rgb_to(directed, 255.),
            unit_or(dir_accum, [0., 0., 1.]),
        )
    }

    pub fn lighting_for_smoke(
        &self,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            accumulate_smoke_dlight(&mut light, origin, dl_pos, dl_radius, dl_color);
        }
        let shifted = normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.);
        shifted.map(|c| (c / 255.).clamp(0., 1.))
    }

    pub fn lighting_for_smoke_lights(
        &self,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[Light],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        for dl in dynamic_lights {
            accumulate_smoke_dlight(
                &mut light,
                origin,
                [
                    dl.position_radius[0],
                    dl.position_radius[1],
                    dl.position_radius[2],
                ],
                dl.position_radius[3],
                [dl.color[0], dl.color[1], dl.color[2]],
            );
        }
        let shifted = normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.);
        shifted.map(|c| (c / 255.).clamp(0., 1.))
    }

    pub fn lighting_for_decal(
        &self,
        facing: V3,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        let facing_len_sq = dot(facing, facing);
        let facing_unit = (facing_len_sq.is_finite() && facing_len_sq > 1e-12).then(|| {
            let inv = 1. / facing_len_sq.sqrt();
            facing.map(|c| c * inv)
        });
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            accumulate_decal_dlight(&mut light, origin, facing_unit, dl_pos, dl_radius, dl_color);
        }
        normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.)
    }

    pub fn lighting_for_decal_lights(
        &self,
        facing: V3,
        origin: V3,
        grid_rgb: [f32; 3],
        dynamic_lights: &[Light],
    ) -> [f32; 3] {
        let mut light = self.base_grid_rgb(grid_rgb);
        let facing_len_sq = dot(facing, facing);
        let facing_unit = (facing_len_sq.is_finite() && facing_len_sq > 1e-12).then(|| {
            let inv = 1. / facing_len_sq.sqrt();
            facing.map(|c| c * inv)
        });
        for dl in dynamic_lights {
            accumulate_decal_dlight(
                &mut light,
                origin,
                facing_unit,
                [
                    dl.position_radius[0],
                    dl.position_radius[1],
                    dl.position_radius[2],
                ],
                dl.position_radius[3],
                [dl.color[0], dl.color[1], dl.color[2]],
            );
        }
        normalize_rgb_to(light.map(|c| c * OVERBRIGHT_MULT), 255.)
    }

    fn gather_static_into(
        &self,
        pos: V3,
        limit: usize,
        sun_visible: impl FnOnce(V3) -> bool,
        top: &mut [(f32, V3, V3); MAX_GATHERED_LIGHTS],
        len: &mut usize,
    ) {
        if let Some(sun) = self.sun {
            let sun_pos = array::from_fn(|i| pos[i] + 16384. * sun.axis[i]);
            let raw = sun
                .color
                .map(|c| if c.is_finite() { c.max(0.) / 510. } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. && sun_visible(sun_pos) {
                insert_top_k_gathered(
                    top,
                    len,
                    limit,
                    strength,
                    sun_pos,
                    normalize_rgb_to(raw, 1.),
                );
            }
        }
        for &raw_idx in self.cell_slice(pos).iter().chain(&self.global_lights) {
            let light = &self.points[raw_idx as usize];
            let delta = [
                light.origin[0] - pos[0],
                light.origin[1] - pos[1],
                light.origin[2] - pos[2],
            ];
            let d_sq = dot(delta, delta).max(1.);
            if d_sq > light.max_dist_sq + 1e-3 {
                continue;
            }
            let falloff = light.intensity * 7500. / d_sq;
            if !falloff.is_finite() || falloff < 5. {
                continue;
            }
            let inv_len = 1. / d_sq.sqrt();
            let axis = [
                delta[0] * inv_len,
                delta[1] * inv_len,
                delta[2] * inv_len,
            ];
            if light.has_cone && -dot(axis, light.cone_dir) < light.cos_cutoff {
                continue;
            }
            let scale = falloff / 200.;
            let raw = light
                .color
                .map(|c| if c.is_finite() { c.max(0.) * scale } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. {
                insert_top_k_gathered(
                    top,
                    len,
                    limit,
                    strength,
                    light.origin,
                    normalize_rgb_to(raw, 1.),
                );
            }
        }
    }

    pub fn gather_light_sources_with_sun_test(
        &self,
        pos: V3,
        dynamic_lights: &[([f32; 3], f32, [f32; 3])],
        max_lights: usize,
        sun_visible: impl FnOnce(V3) -> bool,
    ) -> GatheredLightsArray {
        let mut out = [([0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let limit = max_lights.min(MAX_GATHERED_LIGHTS);
        if limit == 0 {
            return (out, 0);
        }
        let mut top = [(0.0f32, [0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let mut len = 0usize;
        self.gather_static_into(pos, limit, sun_visible, &mut top, &mut len);
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            accumulate_gathered_dlight(&mut top, &mut len, limit, pos, dl_pos, dl_radius, dl_color);
        }
        for (dst, &(_, origin, intensity)) in out.iter_mut().zip(&top[..len]) {
            *dst = (origin, intensity);
        }
        (out, len)
    }

    pub fn gather_light_sources_lights(
        &self,
        pos: V3,
        dynamic_lights: &[Light],
        max_lights: usize,
        sun_visible: impl FnOnce(V3) -> bool,
    ) -> GatheredLightsArray {
        let mut out = [([0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let limit = max_lights.min(MAX_GATHERED_LIGHTS);
        if limit == 0 {
            return (out, 0);
        }
        let mut top = [(0.0f32, [0.0f32; 3], [0.0f32; 3]); MAX_GATHERED_LIGHTS];
        let mut len = 0usize;
        self.gather_static_into(pos, limit, sun_visible, &mut top, &mut len);
        for dl in dynamic_lights {
            accumulate_gathered_dlight(
                &mut top,
                &mut len,
                limit,
                pos,
                [
                    dl.position_radius[0],
                    dl.position_radius[1],
                    dl.position_radius[2],
                ],
                dl.position_radius[3],
                [dl.color[0], dl.color[1], dl.color[2]],
            );
        }
        for (dst, &(_, origin, intensity)) in out.iter_mut().zip(&top[..len]) {
            *dst = (origin, intensity);
        }
        (out, len)
    }
}

#[derive(Clone, Copy)]
struct ModelLightingCacheEntry {
    generation: u32,
    origin_bits: [u32; 3],
    trace_origin_bits: [u32; 3],
    grid: [u8; 3],
    value: ModelLighting,
}

/// 2048-entry direct-mapped cache for `ModelLighting`, keyed by exact bit patterns of
/// `(origin, trace_origin)` (and lightgrid RGB), automatically invalidated whenever
/// `r_entlight_scale` (`scale`) changes.
#[allow(dead_code)]
pub struct ModelLightingCache {
    entries: Vec<ModelLightingCacheEntry>,
    generation: u32,
    scale_bits: u32,
}

#[allow(dead_code)]
impl Default for ModelLightingCache {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl ModelLightingCache {
    pub fn new() -> Self {
        let empty = ModelLightingCacheEntry {
            generation: 0,
            origin_bits: [0; 3],
            trace_origin_bits: [0; 3],
            grid: [0; 3],
            value: ModelLighting::ambient([0.; 3]),
        };
        Self {
            entries: vec![empty; MODEL_LIGHTING_CACHE_SIZE],
            generation: 1,
            scale_bits: 0,
        }
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            for e in &mut self.entries {
                e.generation = 0;
            }
            self.generation = 1;
        }
    }

    #[inline]
    fn check_scale(&mut self, scale: f32) {
        let bits = scale.to_bits();
        if bits != self.scale_bits {
            self.scale_bits = bits;
            self.clear();
        }
    }

    #[inline]
    fn slot(origin_bits: [u32; 3], trace_bits: [u32; 3]) -> usize {
        let mut h = u64::from(origin_bits[0]) | (u64::from(origin_bits[1]) << 32);
        h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= u64::from(origin_bits[2]) | (u64::from(trace_bits[0]) << 32);
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= u64::from(trace_bits[1]) | (u64::from(trace_bits[2]) << 32);
        h = (h ^ (h >> 30)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((h ^ (h >> 31)) as usize) & MODEL_LIGHTING_CACHE_MASK
    }

    #[inline]
    pub fn get(
        &mut self,
        origin: V3,
        trace_origin: V3,
        grid: [u8; 3],
        scale: f32,
    ) -> Option<ModelLighting> {
        self.check_scale(scale);
        let o = origin.map(f32::to_bits);
        let t = trace_origin.map(f32::to_bits);
        let e = &self.entries[Self::slot(o, t)];
        (e.generation == self.generation
            && e.origin_bits == o
            && e.trace_origin_bits == t
            && e.grid == grid)
            .then_some(e.value)
    }

    #[inline]
    pub fn insert(
        &mut self,
        origin: V3,
        trace_origin: V3,
        grid: [u8; 3],
        scale: f32,
        value: ModelLighting,
    ) {
        self.check_scale(scale);
        let o = origin.map(f32::to_bits);
        let t = trace_origin.map(f32::to_bits);
        let slot = Self::slot(o, t);
        self.entries[slot] = ModelLightingCacheEntry {
            generation: self.generation,
            origin_bits: o,
            trace_origin_bits: t,
            grid,
            value,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lighting_for_smoke_uses_grid_ambient_dlights_and_never_zeroes_lit_space() {
        let map = MapLights::parse(b"{ \"ambientlight\" \"30 20 10\" }", &[]);
        // Even if the lightgrid voxel is zero, worldspawn ambient keeps smoke visible.
        let ambient_only = map.lighting_for_smoke([0.; 3], [0.; 3], &[]);
        assert!((ambient_only[0] - 60. / 255.).abs() < 1e-4);
        assert!((ambient_only[1] - 40. / 255.).abs() < 1e-4);
        assert!((ambient_only[2] - 20. / 255.).abs() < 1e-4);

        // Normal lightgrid (128) overbrights cleanly to full white [1, 1, 1].
        let bright = map.lighting_for_smoke([0.; 3], [128.; 3], &[]);
        assert_eq!(bright, [1., 1., 1.]);

        // Dynamic light within radius boosts smoke color with hue-preserving clamp to [0..1].
        let dlights = [([0., 0., 50.], 200., [1., 0.5, 0.])];
        let lit = map.lighting_for_smoke([0.; 3], [32., 32., 32.], &dlights);
        assert!((lit[0] - 1.).abs() < 1e-4);
        assert!(lit[1] > 0.45 && lit[1] < 0.65);
        assert!(lit[2] > 0. && lit[2] < 0.15);

        // Out-of-range dynamic light does not affect smoke.
        let far_dlight = [([500., 0., 0.], 100., [1., 1., 1.])];
        let dim = map.lighting_for_smoke([0.; 3], [64., 48., 32.], &far_dlight);
        assert!((dim[0] - 128. / 255.).abs() < 1e-4);
        assert!((dim[1] - 96. / 255.).abs() < 1e-4);
        assert!((dim[2] - 64. / 255.).abs() < 1e-4);
    }

    #[test]
    fn lighting_for_decal_returns_overbright_255_scale_and_respects_facing() {
        let map = MapLights::parse(b"{ \"ambientlight\" \"20 20 20\" }", &[]);
        let grid = map.lighting_for_decal([0., 0., 1.], [0.; 3], [64., 32., 16.], &[]);
        assert_eq!(grid, [128., 64., 32.]);

        // Saturation preserves hue in [0..255].
        let sat = map.lighting_for_decal([0., 0., 1.], [0.; 3], [200., 100., 50.], &[]);
        assert!((sat[0] - 255.).abs() < 1e-3);
        assert!((sat[1] - 127.5).abs() < 1e-3);
        assert!((sat[2] - 63.75).abs() < 1e-3);

        // Front-side dlight illuminates decal, back-side dlight is rejected.
        let front = map.lighting_for_decal(
            [0., 0., 1.],
            [0.; 3],
            [20., 20., 20.],
            &[([0., 0., 50.], 200., [1., 0., 0.])],
        );
        let back = map.lighting_for_decal(
            [0., 0., 1.],
            [0.; 3],
            [20., 20., 20.],
            &[([0., 0., -50.], 200., [1., 0., 0.])],
        );
        assert!(front[0] > 200.);
        assert_eq!(back, [40., 40., 40.]);
    }

    #[test]
    fn light_for_point_combines_ambient_sun_and_point_lights() {
        let mut map = MapLights::parse(
            b"{ \"ambientlight\" \"25 25 25\" \"suncolor\" \"100 80 60\" \"sundirection\" \"-90 0 0\" }",
            &[],
        );
        // -90 pitch => sun direction [0, 0, +1].
        let (amb, dir_col, dir) = map.light_for_point([0.; 3], [50., 40., 30.]);
        assert_eq!(amb, [100., 80., 60.]);
        assert_eq!(dir_col, [100., 80., 60.]);
        assert!(dir[2] > 0.999);

        // A strong nearby point light along +X pulls light_dir toward +X.
        map.points.push(Point {
            origin: [10., 0., 0.],
            color: [1., 1., 1.],
            intensity: 40.,
            trace: false,
            cone: None,
        });
        let (_, dir_col2, dir2) = map.light_for_point([0.; 3], [50., 40., 30.]);
        assert!(dir_col2[0] >= 254.9);
        assert!(dir2[0] > 0.95);
    }

    #[test]
    fn gather_light_sources_sorts_by_strength_respects_cones_and_caps_at_limit() {
        let mut map = MapLights::parse(
            b"{ \"suncolor\" \"102 102 102\" \"sundirection\" \"-90 0 0\" }",
            &[],
        );
        // Strong overhead point light (falloff = 20 * 7500 / 2500 = 60 -> raw = 0.30 > sun 0.20)
        map.points.push(Point {
            origin: [0., 0., 50.],
            color: [1., 0.8, 0.6],
            intensity: 20.,
            trace: false,
            cone: None,
        });
        // Weak distant point light (falloff = 1 * 7500 / 10000 = 0.75 < 5.0 -> skipped)
        map.points.push(Point {
            origin: [100., 0., 0.],
            color: [1., 1., 1.],
            intensity: 1.,
            trace: false,
            cone: None,
        });
        // Spotlight pointing away from pos -> skipped
        map.points.push(Point {
            origin: [0., 0., 20.],
            color: [1., 1., 1.],
            intensity: 50.,
            trace: false,
            cone: Some(([0., 0., 1.], 0.5)),
        });
        // Very strong nearby dynamic light (falloff = 200 * 7500 / 900 = 1666 -> raw > 1 -> clamped 1.0)
        let dlights = [([0., 0., 30.], 200., [1., 0.5, 0.25])];
        let gathered = map.gather_light_sources([0.; 3], &dlights, 8);
        assert_eq!(gathered.len(), 3);
        // 1st: dynamic light (strongest)
        assert_eq!(gathered[0].0, [0., 0., 30.]);
        assert!((gathered[0].1[0] - 1.).abs() < 1e-4);
        assert!((gathered[0].1[1] - 0.5).abs() < 1e-4);
        // 2nd: overhead point light (0.30)
        assert_eq!(gathered[1].0, [0., 0., 50.]);
        assert!((gathered[1].1[0] - 0.30).abs() < 1e-4);
        // 3rd: sun (0.20) at pos + 16384 * +Z
        assert!((gathered[2].0[2] - 16384.).abs() < 1.);
        assert!((gathered[2].1[0] - 0.20).abs() < 1e-4);

        // Respects max_lights cap and sun_visible filter.
        assert_eq!(map.gather_light_sources([0.; 3], &dlights, 1).len(), 1);
        assert!(map.gather_light_sources([0.; 3], &dlights, 0).is_empty());
        let indoor = map.gather_light_sources_with_sun_test([0.; 3], &[], 8, |_| false);
        assert_eq!(indoor.len(), 1);
        assert_eq!(indoor[0].0, [0., 0., 50.]);
    }

    #[test]
    fn spatial_grid_accel_and_model_lighting_cache_match_reference() {
        let mut map = MapLights::parse(
            b"{ \"ambientlight\" \"15 20 25\" \"suncolor\" \"90 80 70\" \"sundirection\" \"-45 30 0\" }",
            &[],
        );
        for i in 0..24 {
            let x = (i as f32 - 12.) * 180.;
            let y = ((i % 5) as f32 - 2.) * 210.;
            map.points.push(Point {
                origin: [x, y, 40.],
                color: [1.0, 0.7, 0.4],
                intensity: 30. + (i as f32) * 15.,
                trace: false,
                cone: (i % 3 == 0).then_some(([0., 0., -1.], 0.75)),
            });
        }
        let accel = map.build_accel();
        let ri: RefImport = unsafe { std::mem::zeroed() };
        let mut cache = ModelLightingCache::new();

        for probe in [[0., 0., 10.], [700., -300., 20.], [-1500., 200., 0.]] {
            let expected = map.sample(&ri, probe, probe, [64, 64, 64], 2.6);
            let got = accel.sample_cached(&mut cache, &ri, probe, probe, [64, 64, 64], 2.6);
            assert_eq!(got, expected);
            // Second query hits cache identically.
            assert_eq!(
                cache.get(probe, probe, [64, 64, 64], 2.6),
                Some(expected)
            );
            // Scale change invalidates cache.
            assert_eq!(cache.get(probe, probe, [64, 64, 64], 2.0), None);
            // Re-populate at 2.6 for next checks.
            let _ = accel.sample_cached(&mut cache, &ri, probe, probe, [64, 64, 64], 2.6);

            assert_eq!(
                accel.light_for_point(probe, [50., 40., 30.]),
                map.light_for_point(probe, [50., 40., 30.])
            );
            let dlights = [Light {
                position_radius: [probe[0] + 20., probe[1], probe[2] + 10., 180.],
                color: [0.8, 0.4, 0.2, 1.],
            }];
            let dtuples = [([probe[0] + 20., probe[1], probe[2] + 10.], 180., [0.8, 0.4, 0.2])];
            assert_eq!(
                accel.lighting_for_smoke_lights(probe, [40., 40., 40.], &dlights),
                map.lighting_for_smoke(probe, [40., 40., 40.], &dtuples)
            );
            assert_eq!(
                accel.lighting_for_decal_lights([0., 0., 1.], probe, [40., 40., 40.], &dlights),
                map.lighting_for_decal([0., 0., 1.], probe, [40., 40., 40.], &dtuples)
            );
            let (g_arr, g_len) = accel.gather_light_sources_lights(probe, &dlights, 8, |_| true);
            assert_eq!(
                &g_arr[..g_len],
                map.gather_light_sources(probe, &dtuples, 8).as_slice()
            );
        }
    }
}
