//! Lighting for skinned vertices. Static props carry their baked lighting in the BSP.
use crate::{
    abi::{RefImport, trace_t},
    world::{V3, dot},
};
use std::array;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Directional {
    axis: V3,
    color: V3,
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
struct Point {
    origin: V3,
    color: V3,
    intensity: f32,
    trace: bool,
    cone: Option<(V3, f32)>,
}
pub struct MapLights {
    pub fog_color: V3,
    ambient: V3,
    sun: Option<Directional>,
    points: Vec<Point>,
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
}
