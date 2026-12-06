//! Lighting for skinned vertices. Static props carry their baked lighting in the BSP.
use crate::{
    abi::{RefImport, trace_t},
    world::{V3, dot},
};
use std::array;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Directional {
    pub(crate) axis: V3,
    pub(crate) color: V3,
}
#[repr(C)]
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
    pub fn sun(&self) -> Option<(V3, V3)> {
        self.sun.map(|sun| (sun.axis, sun.color))
    }
    /// The fourth color component identifies the source record for its optional spot cone.
    pub fn nearest_points(
        &self,
        camera: V3,
        max_count: usize,
        mut keep: impl FnMut(V3, f32) -> bool,
    ) -> Vec<([f32; 4], [f32; 4])> {
        let mut ranked = Vec::with_capacity(8);
        let limit = max_count.min(8);
        if limit == 0 {
            return vec![];
        }
        for (index, point) in self.points.iter().enumerate() {
            let offset = array::from_fn(|i| point.origin[i] - camera[i]);
            let power = point.intensity / dot(offset, offset).max(1.);
            if !power.is_finite()
                || power <= 0.
                || !point.origin.iter().all(|v| v.is_finite())
                || !point.color.iter().all(|v| v.is_finite())
                || !point.color.iter().any(|&v| v > 0.)
            {
                continue;
            }
            // Radius at which retail inverse-square model lighting falls below 1/32 white.
            let radius = (point.intensity.sqrt() * 30.6).min(1600.);
            if !keep(point.origin, radius) {
                continue;
            }
            let at = ranked.partition_point(|&(strength, _)| strength >= power);
            if at < limit {
                if ranked.len() == limit {
                    ranked.pop();
                }
                ranked.insert(at, (power, index));
            }
        }
        ranked
            .into_iter()
            .map(|(_, i)| {
                let p = &self.points[i];
                let [x, y, z] = p.origin;
                let [r, g, b] = p.color.map(|v| v.clamp(0., 1.));
                let radius = (p.intensity.sqrt() * 30.6).min(1600.);
                ([x, y, z, radius], [r, g, b, i as f32])
            })
            .collect()
    }
    pub fn spot_cone(&self, index: usize) -> [f32; 4] {
        self.points[index]
            .cone
            .map_or([0., 0., 0., -1.], |([x, y, z], slope)| {
                [x, y, z, 1. / (1. + slope * slope).sqrt()]
            })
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
        let mut nearby = Vec::new();
        for light in &self.points {
            let delta = array::from_fn(|i| light.origin[i] - point[i]);
            let squared = dot(delta, delta).max(1.);
            let strength = light.intensity * 7500. / squared;
            if !strength.is_finite() || strength < 5. {
                continue;
            }
            let axis = delta.map(|x| x / squared.sqrt());
            if let Some((dir, slope)) = light.cone
                && -dot(axis, dir) < 1. / (1. + slope * slope).sqrt()
            {
                continue;
            }
            nearby.push((strength, axis, light));
        }
        nearby.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        for (strength, axis, light) in nearby {
            if lights.count as usize == lights.lights.len() {
                break;
            }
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
            if !dl_radius.is_finite() || dl_radius <= 0. {
                continue;
            }
            let delta = array::from_fn(|i| dl_pos[i] - origin[i]);
            let d_sq = dot(delta, delta);
            if !d_sq.is_finite() || d_sq > dl_radius * dl_radius {
                continue;
            }
            let factor = dl_radius * 7500. / d_sq.max(1.);
            for i in 0..3 {
                if dl_color[i].is_finite() && dl_color[i] > 0. {
                    light[i] += factor * dl_color[i];
                }
            }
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
            if !dl_radius.is_finite() || dl_radius <= 0. {
                continue;
            }
            let delta = array::from_fn(|i| dl_pos[i] - origin[i]);
            let d_sq = dot(delta, delta);
            if !d_sq.is_finite() || d_sq > dl_radius * dl_radius {
                continue;
            }
            let atten = match facing_unit {
                Some(n) if d_sq > 1e-12 => (dot(delta, n) / d_sq.sqrt()).max(0.),
                _ => 1.,
            };
            if atten <= 0. {
                continue;
            }
            let factor = dl_radius * 7500. / d_sq.max(1.) * atten;
            for i in 0..3 {
                if dl_color[i].is_finite() && dl_color[i] > 0. {
                    light[i] += factor * dl_color[i];
                }
            }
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
            let delta = array::from_fn(|i| point.origin[i] - origin[i]);
            let d_sq = dot(delta, delta).max(1.);
            let strength = point.intensity * 7500. / d_sq;
            if !strength.is_finite() || strength < 5. {
                continue;
            }
            let axis = delta.map(|c| c / d_sq.sqrt());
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
        let mut candidates: Vec<(f32, [f32; 3], [f32; 3])> = Vec::new();
        if let Some(sun) = self.sun {
            let sun_pos = array::from_fn(|i| pos[i] + 16384. * sun.axis[i]);
            let raw = sun
                .color
                .map(|c| if c.is_finite() { c.max(0.) / 510. } else { 0. });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. && sun_visible(sun_pos) {
                candidates.push((strength, sun_pos, normalize_rgb_to(raw, 1.)));
            }
        }
        for light in &self.points {
            if !light.intensity.is_finite() || light.intensity <= 0. {
                continue;
            }
            let delta = array::from_fn(|i| light.origin[i] - pos[i]);
            let d_sq = dot(delta, delta).max(1.);
            let falloff = light.intensity * 7500. / d_sq;
            if !falloff.is_finite() || falloff < 5. {
                continue;
            }
            let axis = delta.map(|c| c / d_sq.sqrt());
            if let Some((dir, slope)) = light.cone
                && -dot(axis, dir) < 1. / (1. + slope * slope).sqrt()
            {
                continue;
            }
            let raw = light.color.map(|c| {
                if c.is_finite() {
                    c.max(0.) * (falloff / 200.)
                } else {
                    0.
                }
            });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. {
                candidates.push((strength, light.origin, normalize_rgb_to(raw, 1.)));
            }
        }
        for &(dl_pos, dl_radius, dl_color) in dynamic_lights {
            if !dl_radius.is_finite() || dl_radius <= 0. {
                continue;
            }
            let delta = array::from_fn(|i| dl_pos[i] - pos[i]);
            let d_sq = dot(delta, delta);
            if !d_sq.is_finite() || d_sq > dl_radius * dl_radius {
                continue;
            }
            let falloff = dl_radius * 7500. / d_sq.max(1.);
            if !falloff.is_finite() || falloff < 5. {
                continue;
            }
            let raw = dl_color.map(|c| {
                if c.is_finite() {
                    c.max(0.) * (falloff / 200.)
                } else {
                    0.
                }
            });
            let strength = raw[0].max(raw[1]).max(raw[2]);
            if strength > 0. {
                candidates.push((strength, dl_pos, normalize_rgb_to(raw, 1.)));
            }
        }
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        candidates.truncate(limit);
        candidates
            .into_iter()
            .map(|(_, origin, intensity)| (origin, intensity))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nearest_points_rank_active_lights_by_incident_power() {
        let mut map = MapLights::parse(&[], &[]);
        for (x, intensity) in [(2., 4.), (0., 0.), (4., 48.), (1., 2.), (5., f32::NAN)] {
            map.points.push(Point {
                origin: [x, 0., 0.],
                color: [1., 0.5, 0.],
                intensity,
                trace: true,
                cone: None,
            });
        }
        assert!(map.nearest_points([0.; 3], 0, |_, _| true).is_empty());
        let points = map.nearest_points([0.; 3], 2, |_, _| true);
        assert_eq!(points.iter().map(|p| p.0[0]).collect::<Vec<_>>(), [4., 1.]);
        assert_eq!(points[0].1[..3], [1., 0.5, 0.]);
        assert!(points[0].0[3] > points[1].0[3]);
        assert_eq!(map.nearest_points([0.; 3], 99, |_, _| true).len(), 3);
        let visible_only = map.nearest_points([0.; 3], 2, |origin, _| origin[0] != 4.);
        assert_eq!(
            visible_only.iter().map(|p| p.0[0]).collect::<Vec<_>>(),
            [1., 2.]
        );
    }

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
}
