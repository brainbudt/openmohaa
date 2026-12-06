//! CPU preparation of the geometry, material parameters and sky used by rt.wgsl.

use bytemuck::{Pod, Zeroable};
use image::RgbaImage;
use std::array;
use std::f32::consts::{PI, TAU};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default, PartialEq)]
pub struct BvhNode {
    pub bmin: [f32; 3],
    /// First triangle of a leaf, or the right child (the left child follows this node).
    pub first_or_right: u32,
    pub bmax: [f32; 3],
    pub count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default, PartialEq)]
pub struct BvhTri {
    pub v0: [f32; 3],
    pub flags: u32,
    pub e1: [f32; 3],
    pub _pad0: u32,
    pub e2: [f32; 3],
    pub _pad1: u32,
    pub color: [f32; 3],
    pub _pad2: u32,
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default, PartialEq)]
pub struct RtUniform {
    pub camera_pos: [f32; 4],
    pub sun_dir: [f32; 4],
    pub sun_color: [f32; 4],
    pub sky_zenith: [f32; 4],
    pub sky_horizon: [f32; 4],
    pub params: [f32; 4],
    pub counts: [u32; 4],
    pub effects: [f32; 4], // GI, bump, reserved
    pub points: [crate::world_gpu::Light; 8],
    pub cones: [[f32; 4]; 8],
}

const _: () = {
    assert!(size_of::<BvhNode>() == 32);
    assert!(size_of::<BvhTri>() == 64);
    assert!(size_of::<RtUniform>() == 512);
    // rt.wgsl uses a fixed 20-entry traversal stack; keep depth headroom enforced.
    assert!(MAX_DEPTH as usize + 2 <= 20);
};

fn points(tri: &BvhTri) -> Option<[[f32; 3]; 3]> {
    let v1: [f32; 3] = array::from_fn(|i| tri.v0[i] + tri.e1[i]);
    let v2: [f32; 3] = array::from_fn(|i| tri.v0[i] + tri.e2[i]);
    if !tri
        .color
        .into_iter()
        .chain(v1)
        .chain(v2)
        .all(f32::is_finite)
    {
        return None;
    }
    // f64 avoids overflow in the area test for long but finite edges.
    let [a, b, c] = tri.e1.map(f64::from);
    let [d, e, f] = tri.e2.map(f64::from);
    let normal = [b * f - c * e, c * d - a * f, a * e - b * d];
    (normal.iter().map(|n| n * n).sum::<f64>() >= 1e-6).then_some([tri.v0, v1, v2])
}

/// Twice the triangle area is the length of the edge cross product.
pub fn prop_casts(tri: &BvhTri) -> bool {
    let [a, b, c] = tri.e1;
    let [d, e, f] = tri.e2;
    (b * f - c * e).powi(2) + (c * d - a * f).powi(2) + (a * e - b * d).powi(2) >= 16.0 * 16.0
}

#[allow(dead_code)]
pub const TRI_FLAG_DYNAMIC: u32 = 1 << 0;

pub fn triangle(
    v0: [f32; 3],
    v1: [f32; 3],
    v2: [f32; 3],
    color: [f32; 3],
    flags: u32,
) -> Option<BvhTri> {
    let tri = BvhTri {
        v0,
        flags,
        e1: array::from_fn(|i| v1[i] - v0[i]),
        e2: array::from_fn(|i| v2[i] - v0[i]),
        color,
        ..BvhTri::default()
    };
    points(&tri).map(|_| tri)
}

#[allow(dead_code)]
const BOX_FACES: [[usize; 4]; 6] = [
    [0, 2, 3, 1], // -Z
    [4, 5, 7, 6], // +Z
    [0, 1, 5, 4], // -Y
    [2, 6, 7, 3], // +Y
    [0, 4, 6, 2], // -X
    [1, 3, 7, 5], // +X
];

#[allow(dead_code)]
fn append_corners_proxy(out: &mut Vec<BvhTri>, corners: [[f32; 3]; 8], color: [f32; 3]) -> usize {
    let start = out.len();
    out.reserve(12);
    for [a, b, c, d] in BOX_FACES {
        if let Some(t) = triangle(corners[a], corners[b], corners[c], color, TRI_FLAG_DYNAMIC) {
            out.push(t);
        }
        if let Some(t) = triangle(corners[a], corners[c], corners[d], color, TRI_FLAG_DYNAMIC) {
            out.push(t);
        }
    }
    out.len() - start
}

/// Append an axis-aligned box (up to 12 triangles) as a lightweight shadow/reflection
/// proxy for a dynamic entity. Returns the number of triangles appended.
#[allow(dead_code)]
pub fn append_box_proxy(
    out: &mut Vec<BvhTri>,
    mins: [f32; 3],
    maxs: [f32; 3],
    color: [f32; 3],
) -> usize {
    if !(0..3).all(|k| mins[k].is_finite() && maxs[k].is_finite() && mins[k] <= maxs[k])
        || !color.iter().all(|v| v.is_finite())
    {
        return 0;
    }
    let corners: [[f32; 3]; 8] = array::from_fn(|bits| {
        array::from_fn(|k| {
            if (bits >> k) & 1 == 0 {
                mins[k]
            } else {
                maxs[k]
            }
        })
    });
    append_corners_proxy(out, corners, color)
}

/// Append an oriented box (up to 12 triangles) transformed by `origin` and `axis`
/// (`world = origin + x*axis[0] + y*axis[1] + z*axis[2]`, matching `refEntity_t`).
#[allow(dead_code)]
pub fn append_obb_proxy(
    out: &mut Vec<BvhTri>,
    origin: [f32; 3],
    axis: [[f32; 3]; 3],
    mins: [f32; 3],
    maxs: [f32; 3],
    color: [f32; 3],
) -> usize {
    if !(0..3).all(|k| mins[k].is_finite() && maxs[k].is_finite() && mins[k] <= maxs[k])
        || !origin
            .into_iter()
            .chain(axis.into_iter().flatten())
            .chain(color)
            .all(f32::is_finite)
    {
        return 0;
    }
    let corners: [[f32; 3]; 8] = array::from_fn(|bits| {
        let local: [f32; 3] = array::from_fn(|k| {
            if (bits >> k) & 1 == 0 {
                mins[k]
            } else {
                maxs[k]
            }
        });
        array::from_fn(|k| {
            origin[k] + local[0] * axis[0][k] + local[1] * axis[1][k] + local[2] * axis[2][k]
        })
    });
    append_corners_proxy(out, corners, color)
}

#[derive(Clone, Copy)]
struct Bounds {
    lo: [f32; 3],
    hi: [f32; 3],
}

impl Bounds {
    const EMPTY: Self = Self {
        lo: [f32::INFINITY; 3],
        hi: [f32::NEG_INFINITY; 3],
    };

    fn union(self, other: Self) -> Self {
        Self {
            lo: array::from_fn(|i| self.lo[i].min(other.lo[i])),
            hi: array::from_fn(|i| self.hi[i].max(other.hi[i])),
        }
    }

    fn extent(self, axis: usize) -> f64 {
        f64::from(self.hi[axis]) - f64::from(self.lo[axis])
    }

    fn half_area(self) -> f64 {
        let [x, y, z] = [0, 1, 2].map(|i| self.extent(i));
        x * y + x * z + y * z
    }
}

struct Primitive {
    bounds: Bounds,
    center: [f32; 3],
    source: u32,
}

const BINS: usize = 8;
const LEAF_SIZE: usize = 4;
const MAX_DEPTH: u32 = 18;
const MAX_LEAF_SIZE: usize = 8;

#[derive(Clone, Copy)]
struct Bin {
    bounds: Bounds,
    count: usize,
}

impl Bin {
    const EMPTY: Self = Self {
        bounds: Bounds::EMPTY,
        count: 0,
    };

    fn union(self, rhs: Self) -> Self {
        Self {
            bounds: self.bounds.union(rhs.bounds),
            count: self.count + rhs.count,
        }
    }
}

/// Pick the lowest-area partition that still fits both subtrees in the shader stack.
fn split(prims: &mut [Primitive], centers: Bounds, depth: u32) -> usize {
    let ex = centers.extent(0);
    let ey = centers.extent(1);
    let ez = centers.extent(2);
    let axis = if ex >= ey && ex >= ez {
        0
    } else if ey >= ez {
        1
    } else {
        2
    };
    let middle = prims.len() / 2;
    if centers.hi[axis] == centers.lo[axis] {
        return middle;
    }
    let scale = BINS as f64 / centers.extent(axis);
    let index = |p: &Primitive| {
        let offset = f64::from(p.center[axis]) - f64::from(centers.lo[axis]);
        ((offset * scale) as usize).min(BINS - 1)
    };

    let mut bins = [Bin::EMPTY; BINS];
    for p in &*prims {
        let bin = &mut bins[index(p)];
        bin.count += 1;
        bin.bounds = bin.bounds.union(p.bounds);
    }
    let mut suffix = bins;
    for i in (0..BINS - 1).rev() {
        suffix[i] = suffix[i].union(suffix[i + 1]);
    }

    // One child has this many leaf slots left under a balanced median split.
    let child_capacity = (MAX_LEAF_SIZE as u64) << (MAX_DEPTH - depth - 1);
    let mut left = Bin::EMPTY;
    let mut lowest = f64::INFINITY;
    let mut best = None;
    for i in 0..BINS - 1 {
        left = left.union(bins[i]);
        let right = suffix[i + 1];
        if left.count == 0
            || right.count == 0
            || left.count.max(right.count) as u64 > child_capacity
        {
            continue;
        }
        let cost = left.count as f64 * left.bounds.half_area()
            + right.count as f64 * right.bounds.half_area();
        if cost < lowest {
            lowest = cost;
            best = Some(i);
        }
    }
    if let Some(bin) = best {
        let mut pivot = 0;
        for i in 0..prims.len() {
            if index(&prims[i]) <= bin {
                prims.swap(i, pivot);
                pivot += 1;
            }
        }
        pivot
    } else {
        prims.select_nth_unstable_by(middle, |a, b| a.center[axis].total_cmp(&b.center[axis]));
        middle
    }
}

fn build_node(
    nodes: &mut Vec<BvhNode>,
    prims: &mut [Primitive],
    first: u32,
    depth: u32,
) -> Option<()> {
    let mut bounds = Bounds::EMPTY;
    let mut centers = Bounds::EMPTY;
    for p in &*prims {
        bounds = bounds.union(p.bounds);
        centers = centers.union(Bounds {
            lo: p.center,
            hi: p.center,
        });
    }
    const EPS: f32 = 1e-3;
    let node = nodes.len();
    let count = u32::try_from(prims.len()).ok()?;
    nodes.push(BvhNode {
        bmin: bounds
            .lo
            .map(|v| (v - EPS).min(v.next_down()).max(f32::MIN)),
        first_or_right: first,
        bmax: bounds.hi.map(|v| (v + EPS).max(v.next_up()).min(f32::MAX)),
        count,
    });
    if prims.len() > LEAF_SIZE && depth < MAX_DEPTH {
        let pivot = split(prims, centers, depth);
        let pivot_u32 = u32::try_from(pivot).ok()?;
        let right_first = first.checked_add(pivot_u32)?;
        let (left, right) = prims.split_at_mut(pivot);
        nodes[node].count = 0;
        build_node(nodes, left, first, depth + 1)?;
        nodes[node].first_or_right = u32::try_from(nodes.len()).ok()?;
        build_node(nodes, right, right_first, depth + 1)?;
    }
    Some(())
}

pub struct Bvh {
    pub nodes: Vec<BvhNode>,
    pub tris: Vec<BvhTri>,
    /// Upload as counts.z even when the storage buffers contain only sentinels.
    pub real_tris: u32,
}

impl Bvh {
    pub const MAX_TRIS: usize = MAX_LEAF_SIZE << MAX_DEPTH;

    #[allow(dead_code)]
    pub fn empty() -> Self {
        Self {
            nodes: vec![BvhNode::default()],
            tris: vec![BvhTri::default()],
            real_tris: 0,
        }
    }

    pub fn build(tris: Vec<BvhTri>) -> Self {
        Self::build_with_dynamic(&tris, &[])
    }

    /// Build a BVH combining static map triangles and per-frame dynamic caster triangles.
    pub fn build_with_dynamic(static_tris: &[BvhTri], dynamic_tris: &[BvhTri]) -> Self {
        let mut bvh = Self {
            nodes: Vec::new(),
            tris: Vec::new(),
            real_tris: 0,
        };
        bvh.rebuild_with_dynamic(static_tris, dynamic_tris);
        bvh
    }

    /// Rebuild this BVH in place from static + dynamic triangles, reusing allocations.
    pub fn rebuild_with_dynamic(&mut self, static_tris: &[BvhTri], dynamic_tris: &[BvhTri]) {
        self.nodes.clear();
        self.tris.clear();
        self.real_tris = 0;

        let static_len = static_tris.len();
        let mut prims = Vec::with_capacity(
            static_len
                .saturating_add(dynamic_tris.len())
                .min(Self::MAX_TRIS),
        );
        let mut overflow = false;
        for (source, tri) in static_tris.iter().chain(dynamic_tris.iter()).enumerate() {
            let Some([a, b, c]) = points(tri) else {
                continue;
            };
            let Ok(source) = u32::try_from(source) else {
                overflow = true;
                break;
            };
            // Even the triangle buffer alone would exceed the 128 MiB storage binding limit.
            if prims.len() >= Self::MAX_TRIS {
                overflow = true;
                break;
            }
            prims.push(Primitive {
                bounds: Bounds {
                    lo: array::from_fn(|i| a[i].min(b[i]).min(c[i])),
                    hi: array::from_fn(|i| a[i].max(b[i]).max(c[i])),
                },
                center: array::from_fn(|i| {
                    ((f64::from(a[i]) + f64::from(b[i]) + f64::from(c[i])) / 3.) as f32
                }),
                source,
            });
        }

        let real_tris = u32::try_from(prims.len()).ok();
        if overflow || prims.is_empty() || real_tris.is_none() {
            if overflow || (!prims.is_empty() && real_tris.is_none()) {
                crate::log("wgpu rt: map exceeds BVH capacity\n");
            }
            self.nodes.push(BvhNode::default());
            self.tris.push(BvhTri::default());
            return;
        }
        self.nodes.reserve(prims.len());
        if build_node(&mut self.nodes, &mut prims, 0, 0).is_none() {
            crate::log("wgpu rt: map exceeds BVH capacity\n");
            self.nodes.clear();
            self.nodes.push(BvhNode::default());
            self.tris.push(BvhTri::default());
            return;
        }
        self.tris.reserve(prims.len());
        self.tris.extend(prims.iter().map(|p| {
            let idx = p.source as usize;
            if idx < static_len {
                static_tris[idx]
            } else {
                dynamic_tris[idx - static_len]
            }
        }));
        self.real_tris = real_tris.unwrap_or(0);
    }

    pub fn is_empty(&self) -> bool {
        self.real_tris == 0
    }
}

pub const CONTENTS_WATER: u32 = 0x0020;
pub const SURF_METAL: u32 = 0x8000;
pub const SURF_GRILL: u32 = 0x40000;
pub const SURF_PUDDLE: u32 = 0x200000;
pub const SURF_GLASS: u32 = 0x400000;
pub const SURF_FOLIAGE: u32 = 0x2000000;

enum Material {
    Water,
    Glass,
    Wet,
    Metal,
    Foliage,
    Matte,
}

fn material(name: &str, surface: u32, contents: u32) -> Material {
    let has = |hints: &[&str]| hints.iter().any(|hint| name.contains(hint));
    let words = || name.split(|c: char| !c.is_ascii_alphanumeric());
    if contents & CONTENTS_WATER != 0
        || has(&[
            "water",
            "river",
            "ocean",
            "deepbluesea",
            "pond",
            "canal",
            "brook",
            "stream",
            "sewer",
            "pool",
            "liquid",
        ])
    {
        Material::Water
    } else if surface & SURF_GLASS != 0
        || has(&["glass", "window", "mirror"])
        || words().any(|w| w.starts_with("ice"))
    {
        Material::Glass
    } else if surface & SURF_PUDDLE != 0 || has(&["puddle", "wet", "marble", "tile", "polished"]) {
        Material::Wet
    } else if surface & (SURF_METAL | SURF_GRILL) != 0
        || has(&[
            "metal",
            "flak88",
            "higgins",
            "cannon",
            "hull",
            "grill",
            "tank",
            "vehicle",
            "weapon",
            "chrome",
            "iron",
            "steel",
            "brass",
            "barrel",
            "pipe",
            "viewmodel",
        ])
    {
        Material::Metal
    } else if surface & SURF_FOLIAGE != 0
        || has(&[
            "foliage", "leaf", "leaves", "bush", "branch", "hedge", "grass", "fern", "vine",
        ])
        || words().any(|w| w.contains("tree") && !w.contains("street"))
    {
        Material::Foliage
    } else {
        Material::Matte
    }
}

pub fn classify_material(
    shader_name: &str,
    surface_flags: u32,
    content_flags: u32,
    blend_is_opaque: bool,
    is_viewmodel: bool,
) -> [f32; 4] {
    let name = shader_name.to_ascii_lowercase();
    let mat = material(&name, surface_flags, content_flags);
    if !blend_is_opaque {
        // Omaha's wake and splash sprites overlap the boats. They carry spray
        // color and alpha, not a second reflective ocean surface.
        let water_surface = matches!(mat, Material::Water)
            && (content_flags & CONTENTS_WATER != 0
                || !["splash", "wake", "spray"]
                    .iter()
                    .any(|word| name.contains(word)));
        if !water_surface && !matches!(mat, Material::Glass) {
            return [0., 0.04, 0., 0.];
        }
    }
    if is_viewmodel {
        return [0.30, 0.12, 2., 0.5];
    }
    match mat {
        Material::Water => [1.0, 0.095, 1., 1.],
        Material::Glass => [0.85, 0.10, 0., 1.],
        Material::Wet => [0.85, 0.10, 0., 1.],
        Material::Metal => [0.24, 0.08, 2., 1.],
        Material::Foliage => [0., 0.04, 0., 0.35],
        Material::Matte => [0., 0.04, 0., 1.],
    }
}

pub fn is_foliage(name: &str, surface: u32, contents: u32) -> bool {
    matches!(
        material(&name.to_ascii_lowercase(), surface, contents),
        Material::Foliage
    )
}

pub fn casts_shadow(
    shader_name: &str,
    surface_flags: u32,
    content_flags: u32,
    blend_is_opaque: bool,
) -> bool {
    const SKY_NODRAW_HINT: u32 = 0x4 | 0x80 | 0x4000_0000;
    if !blend_is_opaque || surface_flags & (SKY_NODRAW_HINT | SURF_GLASS) != 0 {
        return false;
    }
    let name = shader_name.to_ascii_lowercase();
    !["sky", "skies", "nodraw", "hint"]
        .iter()
        .any(|s| name.contains(s))
        && !matches!(
            material(&name, surface_flags, content_flags),
            Material::Water | Material::Glass
        )
}

/// Compute alpha-weighted average visible RGB and whether any pixel has alpha `< 255` in one pass.
pub fn analyze_rgba(rgba: &[u8]) -> ([f32; 3], bool) {
    let mut sum = [0u64; 3];
    let mut alpha = 0u64;
    let mut transparent = false;
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        transparent |= a < 255;
        let weight = u64::from(a);
        alpha += weight;
        sum[0] += u64::from(r) * weight;
        sum[1] += u64::from(g) * weight;
        sum[2] += u64::from(b) * weight;
    }
    let denom = 255. * alpha.max(1) as f64;
    (sum.map(|v| (v as f64 / denom) as f32), transparent)
}

/// Average visible texels, returning black when the image has no coverage.
#[allow(dead_code)]
pub fn average_rgb(img: &RgbaImage) -> [f32; 3] {
    analyze_rgba(img.as_raw()).0
}

/// Missing or truncated lightmaps leave the diffuse color unscaled.
pub fn sample_lightmap_rgb(maps: &[u8], lm_index: usize, uv: [f32; 2]) -> [f32; 3] {
    const SIDE: usize = 128;
    const STRIDE: usize = SIDE * SIDE * 3;
    if lm_index >= maps.len() / STRIDE {
        return [1.; 3];
    }
    let [x, y] = uv.map(|v| ((v.clamp(0., 1.) * SIDE as f32) as usize).min(SIDE - 1));
    let offset = lm_index * STRIDE + (y * SIDE + x) * 3;
    array::from_fn(|i| f32::from(maps[offset + i]) / 255.)
}

pub const SKY_PROBE_W: u32 = 128;
pub const SKY_PROBE_H: u32 = 64;

pub struct SkyEnvironment {
    pub sun_dir: [f32; 3],
    pub sun_strength: f32,
    pub sun_disk: f32,
    pub sun_color: [f32; 3],
    pub zenith: [f32; 3],
    pub horizon: [f32; 3],
    /// At least one real sky face contributed. The probe is populated either way.
    pub has_sky_tex: bool,
    pub rgba: Vec<u8>,
}

fn probe_rays() -> impl Iterator<Item = [f32; 3]> {
    let meridians: [_; SKY_PROBE_W as usize] =
        array::from_fn(|x| (TAU * ((x as f32 + 0.5) / SKY_PROBE_W as f32 - 0.5)).sin_cos());
    (0..SKY_PROBE_H).flat_map(move |y| {
        let (r, z) = (PI * (y as f32 + 0.5) / SKY_PROBE_H as f32).sin_cos();
        meridians
            .into_iter()
            .map(move |(sy, cx)| [r * cx, r * sy, z])
    })
}

// Inverse of sky.rs::direction and skybox's (1+s, 1-t)/2 vertex UVs.
fn sample_face(faces: &[Option<&RgbaImage>; 6], [x, y, z]: [f32; 3]) -> Option<[u8; 3]> {
    let (face, s, t, normal) = if x.abs() >= y.abs() && x.abs() >= z.abs() {
        if x >= 0. {
            (0, -y, z, x)
        } else {
            (1, y, z, -x)
        }
    } else if y.abs() >= z.abs() {
        if y >= 0. {
            (2, x, z, y)
        } else {
            (3, -x, z, -y)
        }
    } else if z >= 0. {
        (4, -y, -x, z)
    } else {
        (5, -y, x, -z)
    };
    let img = faces[face]?;
    let coord = |uv: f32, size: u32| {
        let p = (uv * size as f32 - 0.5).clamp(0., (size - 1) as f32);
        let i = p as u32;
        (i, (i + 1).min(size - 1), p.fract())
    };
    let (x0, x1, fx) = coord(0.5 * (1. + s / normal), img.width());
    let (y0, y1, fy) = coord(0.5 * (1. - t / normal), img.height());
    let [a, b, c, d] =
        [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(px, py)| img.get_pixel(px, py));
    Some(array::from_fn(|i| {
        let top = (1. - fx) * f32::from(a[i]) + fx * f32::from(b[i]);
        let bottom = (1. - fx) * f32::from(c[i]) + fx * f32::from(d[i]);
        ((1. - fy) * top + fy * bottom).round() as u8
    }))
}

pub fn luminance([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn toward_sun(dir: [f32; 3]) -> Option<[f32; 3]> {
    let len = dir
        .iter()
        .map(|&v| f64::from(v).powi(2))
        .sum::<f64>()
        .sqrt();
    if len == 0. || !len.is_finite() {
        return None;
    }
    let mut unit = dir.map(|v| (f64::from(v) / len) as f32);
    unit[2] = unit[2].abs().max(1e-5);
    Some(unit)
}

/// Score patches on the original faces. A small sun can fall between every
/// texel center in the lower-resolution equirectangular probe.
fn sky_light(faces: &[Option<&RgbaImage>; 6]) -> Option<([f32; 3], [f32; 3], f32)> {
    let mut brightest = 0.;
    let mut darkest = f32::INFINITY;
    let mut light = None;
    for (face, image) in faces[..5].iter().enumerate() {
        let Some(img) = *image else { continue };
        let w = img.width() as usize;
        let h = img.height() as usize;
        let pixels = img.as_raw().as_chunks::<4>().0;
        let dx = w.div_ceil(64).min(4);
        let dy = h.div_ceil(64).min(4);
        let rows = if face == 4 { h } else { h.div_ceil(2) };
        let half_texel = 1. / h as f32;
        for y in (0..rows).step_by(dy) {
            let y_end = (y + dy).min(rows);
            for x in (0..w).step_by(dx) {
                let x_end = (x + dx).min(w);
                let mut patch = SkyBand::default();
                let mut st = [0.; 2];
                for py in y..y_end {
                    let t = 1. - (2. * py as f32 + 1.) / h as f32;
                    let row = &pixels[py * w + x..py * w + x_end];
                    for (i, &[r, g, b, _]) in row.iter().enumerate() {
                        let s = (2. * (x + i) as f32 + 1.) / w as f32 - 1.;
                        // Clip the texel's vertical footprint to z > 0.15. Even a
                        // 1x1 side face covers part of the upper hemisphere.
                        let sample_t = if face == 4 {
                            t
                        } else {
                            let cutoff_sq = (0.15 * 0.15 / (1. - 0.15 * 0.15)) * (1. + s * s);
                            let hi = t + half_texel;
                            let lo = t - half_texel;
                            if hi <= 0. || hi * hi <= cutoff_sq {
                                continue;
                            }
                            if lo > 0. && lo * lo >= cutoff_sq {
                                t
                            } else {
                                (hi + cutoff_sq.sqrt()) * 0.5
                            }
                        };
                        patch.add([r, g, b]);
                        st[0] += s;
                        st[1] += sample_t;
                    }
                }
                if patch.count == 0 {
                    continue;
                }
                let color = patch.color([0.; 3]);
                let luma = luminance(color);
                darkest = darkest.min(luma);
                if luma > brightest {
                    brightest = luma;
                    let [s, t] = st.map(|v| v / patch.count as f32);
                    let axis = match face {
                        0 => [1., -s, t],
                        1 => [-1., s, t],
                        2 => [s, 1., t],
                        3 => [-s, -1., t],
                        _ => [-t, -s, 1.],
                    };
                    if let Some(dir) = toward_sun(axis) {
                        light = Some((dir, color));
                    }
                }
            }
        }
    }
    // A flat sky supplies ambient color but has no preferred light direction.
    light
        .filter(|_| brightest - darkest > 1. / 255.)
        .map(|(dir, color)| (dir, color, brightest - darkest))
}

#[derive(Default)]
struct SkyBand {
    sum: [u32; 3],
    count: u32,
}

impl SkyBand {
    fn add(&mut self, rgb: [u8; 3]) {
        for (sum, byte) in self.sum.iter_mut().zip(rgb) {
            *sum += u32::from(byte);
        }
        self.count += 1;
    }

    fn color(&self, fallback: [f32; 3]) -> [f32; 3] {
        if self.count == 0 {
            fallback
        } else {
            self.sum.map(|s| s as f32 / (255 * self.count) as f32)
        }
    }
}

pub fn build_sky_environment(
    map_sun: Option<([f32; 3], [f32; 3])>,
    faces: &[Option<&RgbaImage>; 6],
    fog_color: [f32; 3],
) -> SkyEnvironment {
    let faces = faces.map(|img| img.filter(|im| im.width() > 0 && im.height() > 0));
    let has_sky_tex = faces.iter().any(Option::is_some);
    let mut rgba = vec![0; (SKY_PROBE_W * SKY_PROBE_H * 4) as usize];
    let mut top = SkyBand::default();
    let mut rim = SkyBand::default();
    if has_sky_tex {
        for (dir, dst) in probe_rays().zip(rgba.as_chunks_mut::<4>().0) {
            if let Some([r, g, b]) = sample_face(&faces, dir) {
                dst.copy_from_slice(&[r, g, b, 255]);
                if dir[2] > 0.9 {
                    top.add([r, g, b]);
                } else if dir[2].abs() < 0.1 {
                    rim.add([r, g, b]);
                }
            }
        }
    }
    let fog = if fog_color.iter().all(|v| v.is_finite()) && fog_color.iter().any(|&v| v > 0.) {
        fog_color.map(|v| v.clamp(0., 1.))
    } else {
        [0.52, 0.58, 0.65]
    };
    let horizon = rim.color(fog);
    let zenith = top.color(array::from_fn(|i| horizon[i] * [0.42, 0.56, 0.78][i]));

    let map_light = map_sun.and_then(|(dir, color)| {
        if !color.into_iter().all(f32::is_finite) {
            return None;
        }
        let mut dir = toward_sun(dir)?;
        if dir[2] > 0.96 {
            dir = toward_sun([0.40, 0.33, 0.85])?;
        }
        let peak = color.into_iter().fold(0., f32::max);
        if peak == 0. {
            return Some((dir, [0.; 3], 0.));
        }
        Some((
            dir,
            color.map(|c| 1.16 * (c.max(0.) / peak.max(1e-4))),
            (peak / 65.).clamp(0.45, 1.),
        ))
    });
    let measured = sky_light(&faces);
    let sun_disk = measured.map_or(0., |(_, color, contrast)| {
        ((contrast / luminance(color).max(0.01) - 0.55) / 0.4).clamp(0., 1.)
    });
    let (sun_dir, sun_color, sun_strength) = map_light
        .or_else(|| {
            measured.map(|(dir, color, _)| {
                (
                    dir,
                    color.map(|c| c.clamp(0.15, 1.4)),
                    0.08 + 0.92 * luminance(color).clamp(0., 1.),
                )
            })
        })
        .unwrap_or((
            toward_sun([0.45, 0.32, 0.83]).unwrap_or([0.0, 0.0, 1.0]),
            [0.82, 0.84, 0.88],
            0.22,
        ));
    if faces.iter().any(Option::is_none) {
        for (dir, dst) in probe_rays().zip(rgba.as_chunks_mut::<4>().0) {
            if dst[3] != 0 {
                continue;
            }
            let z = dir[2];
            let blend = z.abs().sqrt();
            let alignment =
                (dir[0] * sun_dir[0] + dir[1] * sun_dir[1] + z * sun_dir[2]).clamp(0., 1.);
            let glow =
                sun_disk * sun_strength * (0.35 * alignment.powi(24) + 0.65 * alignment.powi(512));
            for i in 0..3 {
                let pole = if z >= 0. {
                    zenith[i]
                } else {
                    horizon[i] * 0.24
                };
                let color = horizon[i] + (pole - horizon[i]) * blend + sun_color[i] * glow;
                dst[i] = (255. * color.clamp(0., 1.)).round() as u8;
            }
            dst[3] = 255;
        }
    }
    SkyEnvironment {
        sun_dir,
        sun_strength,
        sun_disk,
        sun_color,
        zenith,
        horizon,
        has_sky_tex,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    use std::mem::offset_of;

    #[test]
    fn gpu_layouts() {
        assert_eq!(size_of::<BvhNode>(), 32);
        assert_eq!(
            [
                offset_of!(BvhNode, bmin),
                offset_of!(BvhNode, first_or_right),
                offset_of!(BvhNode, bmax),
                offset_of!(BvhNode, count)
            ],
            [0, 12, 16, 28]
        );
        assert_eq!(size_of::<BvhTri>(), 64);
        assert_eq!(
            [
                offset_of!(BvhTri, v0),
                offset_of!(BvhTri, flags),
                offset_of!(BvhTri, e1),
                offset_of!(BvhTri, _pad0),
                offset_of!(BvhTri, e2),
                offset_of!(BvhTri, _pad1),
                offset_of!(BvhTri, color),
                offset_of!(BvhTri, _pad2)
            ],
            [0, 12, 16, 28, 32, 44, 48, 60]
        );
        assert_eq!(size_of::<RtUniform>(), 512);
        assert_eq!(
            [
                offset_of!(RtUniform, camera_pos),
                offset_of!(RtUniform, sun_dir),
                offset_of!(RtUniform, sun_color),
                offset_of!(RtUniform, sky_zenith),
                offset_of!(RtUniform, sky_horizon),
                offset_of!(RtUniform, params),
                offset_of!(RtUniform, counts),
                offset_of!(RtUniform, effects),
                offset_of!(RtUniform, points),
                offset_of!(RtUniform, cones)
            ],
            [0, 16, 32, 48, 64, 80, 96, 112, 128, 384]
        );
    }

    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a.into_iter().zip(b).map(|(x, y)| x * y).sum()
    }
    fn cross([a, b, c]: [f32; 3], [d, e, f]: [f32; 3]) -> [f32; 3] {
        [b * f - c * e, c * d - a * f, a * e - b * d]
    }

    #[derive(Clone, Copy)]
    struct Ray {
        org: [f32; 3],
        dir: [f32; 3],
    }

    impl Ray {
        fn hit_tri(self, tri: &BvhTri) -> Option<f32> {
            let p = cross(self.dir, tri.e2);
            let det = dot(tri.e1, p);
            if det.abs() < 1e-8 {
                return None;
            }
            let tvec = array::from_fn(|i| self.org[i] - tri.v0[i]);
            let u = dot(tvec, p) / det;
            let q = cross(tvec, tri.e1);
            let v = dot(self.dir, q) / det;
            let t = dot(tri.e2, q) / det;
            (u >= 0. && v >= 0. && u + v <= 1. && t > 1e-5).then_some(t)
        }

        fn hit_box(self, node: &BvhNode, mut far: f32) -> bool {
            let mut near = 0f32;
            for k in 0..3 {
                if self.dir[k] == 0. {
                    if !(node.bmin[k]..=node.bmax[k]).contains(&self.org[k]) {
                        return false;
                    }
                    continue;
                }
                let a = (node.bmin[k] - self.org[k]) / self.dir[k];
                let b = (node.bmax[k] - self.org[k]) / self.dir[k];
                near = near.max(a.min(b));
                far = far.min(a.max(b));
            }
            near <= far
        }
    }

    fn traverse(bvh: &Bvh, ray: Ray, any: bool) -> Option<f32> {
        if bvh.is_empty() {
            return None;
        }
        let mut stack = [0usize; 20];
        let mut n = 1;
        let mut best = f32::INFINITY;
        while n > 0 {
            n -= 1;
            let i = stack[n];
            let node = bvh.nodes[i];
            if !ray.hit_box(&node, best) {
                continue;
            }
            let first = node.first_or_right as usize;
            if node.count == 0 {
                stack[n..n + 2].copy_from_slice(&[first, i + 1]);
                n += 2;
            } else {
                for tri in &bvh.tris[first..first + node.count as usize] {
                    if let Some(t) = ray.hit_tri(tri) {
                        if any {
                            return Some(t);
                        }
                        best = best.min(t);
                    }
                }
            }
        }
        best.is_finite().then_some(best)
    }

    fn trace_any(bvh: &Bvh, ray: Ray) -> bool {
        traverse(bvh, ray, true).is_some()
    }
    fn trace_closest(bvh: &Bvh, ray: Ray) -> Option<f32> {
        traverse(bvh, ray, false)
    }

    // Validate preorder, contiguous triangle coverage and inclusion of child/leaf bounds.
    fn validate(bvh: &Bvh) -> u32 {
        fn visit(bvh: &Bvh, i: usize, first: &mut usize) -> (usize, u32) {
            let n = &bvh.nodes[i];
            let contains = |p: [f32; 3]| (0..3).all(|k| n.bmin[k] <= p[k] && p[k] <= n.bmax[k]);
            if n.count > 0 {
                assert!(n.count <= MAX_LEAF_SIZE as u32);
                assert_eq!(n.first_or_right as usize, *first);
                let end = *first + n.count as usize;
                for tri in &bvh.tris[*first..end] {
                    assert!(points(tri).unwrap().into_iter().all(contains));
                }
                *first = end;
                return (i + 1, 0);
            }
            let (right, ld) = visit(bvh, i + 1, first);
            assert_eq!(right, n.first_or_right as usize);
            for child in [&bvh.nodes[i + 1], &bvh.nodes[right]] {
                assert!(contains(child.bmin) && contains(child.bmax));
            }
            let (end, rd) = visit(bvh, right, first);
            (end, 1 + ld.max(rd))
        }
        let mut count = 0;
        let (end, depth) = visit(bvh, 0, &mut count);
        assert_eq!(end, bvh.nodes.len());
        assert_eq!(count, bvh.real_tris as usize);
        assert!(depth <= MAX_DEPTH, "tree depth {depth}");
        depth
    }

    fn tri(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> BvhTri {
        triangle(a, b, c, [0.25, 0.5, 0.8], 7).unwrap()
    }

    #[test]
    fn empty_and_invalid_geometry() {
        let good = tri([0.; 3], [1., 0., 0.], [0., 1., 0.]);
        assert!(triangle([0.; 3], [1., 0., 0.], [0., 1e-4, 0.], [1.; 3], 0).is_none());
        assert!(triangle([f32::NAN; 3], [1.; 3], [0.; 3], [1.; 3], 0).is_none());
        assert!(triangle([0.; 3], [1., 0., 0.], [0., 1., 0.], [f32::INFINITY; 3], 0).is_none());
        let invalid = vec![
            BvhTri::default(),
            BvhTri {
                e1: [f32::NAN; 3],
                ..good
            },
            BvhTri {
                color: [f32::NAN; 3],
                ..good
            },
            BvhTri {
                v0: [f32::MAX; 3],
                e1: [f32::MAX; 3],
                ..good
            },
        ];
        for tris in [vec![], invalid] {
            let bvh = Bvh::build(tris);
            assert!(bvh.is_empty());
            assert_eq!(bvh.real_tris, 0);
            assert_eq!(bvh.nodes, [BvhNode::default()]);
            assert_eq!(bvh.tris, [BvhTri::default()]);
            let ray = Ray {
                org: [1.; 3],
                dir: [-1.; 3],
            };
            assert!(!trace_any(&bvh, ray));
            assert_eq!(trace_closest(&bvh, ray), None);
        }
        let bvh = Bvh::build(vec![good]);
        assert_eq!(bvh.nodes[0].bmin, [-0.001; 3]);
        assert_eq!(bvh.nodes[0].bmax, [1.001, 1.001, 0.001]);
        assert_eq!(bvh.tris, [good]);
    }

    #[test]
    fn reference_traversal_matches_brute_force_for_500_rays() {
        let mut scene = vec![
            tri([-50., -50., 0.], [50., -50., 0.], [50., 50., 0.]),
            tri([-50., -50., 0.], [50., 50., 0.], [-50., 50., 0.]),
        ];
        for i in 0..36 {
            let base = [(i % 6) as f32 * 3. - 10., (i / 6) as f32 * 3. - 10., 0.];
            let size = [4.5, 3.5, 1. + (i % 5) as f32];
            let corners: [[f32; 3]; 8] = array::from_fn(|bits| {
                array::from_fn(|k| base[k] + size[k] * ((bits >> k) & 1) as f32)
            });
            for [a, b, c, d] in [
                [0, 1, 3, 2],
                [4, 6, 7, 5],
                [0, 4, 5, 1],
                [2, 3, 7, 6],
                [0, 2, 6, 4],
                [1, 5, 7, 3],
            ] {
                scene.push(tri(corners[a], corners[b], corners[c]));
                scene.push(tri(corners[a], corners[c], corners[d]));
            }
        }
        scene.extend([BvhTri::default(); 11]);
        let bvh = Bvh::build(scene.clone());
        assert_eq!(bvh.real_tris, 434);
        validate(&bvh);

        let mut seed = 0x4b1d_19f3u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 16777216.
        };
        let mut hits = 0;
        for i in 0..500 {
            let org = [
                random() * 48. - 24.,
                random() * 48. - 24.,
                random() * 20. - 4.,
            ];
            let mut dir = array::from_fn(|_| 2. * random() - 1.);
            if i % 4 == 0 {
                dir = [0., 0., -1.];
            }
            let ray = Ray { org, dir };
            let expected = scene
                .iter()
                .filter_map(|t| ray.hit_tri(t))
                .min_by(f32::total_cmp);
            assert_eq!(trace_any(&bvh, ray), expected.is_some(), "ray {i}");
            assert_eq!(trace_closest(&bvh, ray), expected, "ray {i}");
            hits += usize::from(expected.is_some());
        }
        assert!(hits > 100 && hits < 450, "{hits} hits");
    }

    #[test]
    fn coincident_and_skewed_centroids_fit_fixed_stack() {
        let at_x = |x| tri([x, 0., 0.], [x, 1., 0.], [x, 0., 1.]);
        let ray = Ray {
            org: [-1., 0.25, 0.25],
            dir: [1., 0., 0.],
        };
        let bvh = Bvh::build(vec![at_x(0.); 200]);
        assert_eq!(validate(&bvh), 6);
        assert!(trace_any(&bvh, ray));
        assert_eq!(trace_closest(&bvh, ray), Some(1.));
        let scene = (-16..120)
            .flat_map(|exp| [at_x(2f32.powi(exp)); 5])
            .collect();
        let bvh = Bvh::build(scene);
        assert_eq!(validate(&bvh), MAX_DEPTH);
        assert!(trace_any(&bvh, ray));
        assert_eq!(trace_closest(&bvh, ray), Some(1. + 2f32.powi(-16)));
    }

    #[test]
    fn static_prop_area_uses_world_space_square_units() {
        let face = |width| tri([0.; 3], [width, 0., 0.], [0., 0., 4.]);
        assert!(!prop_casts(&face(3.99)));
        assert!(prop_casts(&face(4.)));
        assert_eq!(Bvh::build(vec![face(1.)]).real_tris, 1); // BSP geometry keeps small triangles.
    }

    #[test]
    fn materials_and_shadow_masks() {
        let water = [1.0, 0.095, 1., 1.];
        let glass = [0.85, 0.10, 0., 1.];
        let wet = [0.85, 0.10, 0., 1.];
        let metal = [0.24, 0.08, 2., 1.];
        let foliage = [0., 0.04, 0., 0.35];
        let matte = [0., 0.04, 0., 1.];
        let effect = [0., 0.04, 0., 0.];
        for (name, surf, contents, opaque, vm, result, shadow) in [
            ("test", 0, CONTENTS_WATER, false, false, water, false),
            ("Canal", 0, 0, true, false, water, false),
            ("test", SURF_GLASS, 0, false, false, glass, false),
            ("WINDOW_03", 0, 0, true, false, glass, false),
            ("ice_wall", 0, 0, true, false, glass, false),
            ("test", SURF_PUDDLE, 0, true, false, wet, true),
            ("marble", 0, 0, true, false, wet, true),
            ("flak88_top_s", 0, 0, true, false, metal, true),
            ("static_higgins", 0, 0, true, false, metal, true),
            ("test", SURF_METAL, 0, true, false, metal, true),
            ("test", SURF_GRILL, 0, true, false, metal, true),
            ("models/tank", 0, 0, true, false, metal, true),
            ("test", SURF_FOLIAGE, 0, true, false, foliage, true),
            ("pine_tree", 0, 0, true, false, foliage, true),
            ("test", 0, 0, true, true, [0.30, 0.12, 2., 0.5], true),
            ("textures/office/street", 0, 0, true, false, matte, true),
            ("smoke", 0, 0, false, false, effect, false),
            ("water_wake", 0, 0, false, false, effect, false),
            ("watersplash", 0, 0, false, false, effect, false),
            ("water_splash2", 0, 0, false, false, effect, false),
            ("weapon/flash", 0, 0, false, true, effect, false),
        ] {
            assert_eq!(
                classify_material(name, surf, contents, opaque, vm),
                result,
                "{name}"
            );
            assert_eq!(casts_shadow(name, surf, contents, opaque), shadow, "{name}");
        }
        for (name, surf) in [
            ("wall", 4),
            ("wall", 0x80),
            ("wall", 0x4000_0000),
            ("textures/skies/day", 0),
            ("sky", 0),
            ("common/nodraw", 0),
            ("common/hint", 0),
        ] {
            assert!(!casts_shadow(name, surf, 0, true));
        }
    }

    #[test]
    fn averages_and_lightmaps() {
        let img =
            RgbaImage::from_raw(3, 1, vec![255, 0, 0, 255, 0, 255, 0, 85, 0, 0, 255, 0]).unwrap();
        assert_eq!(average_rgb(&img), [0.75, 0.25, 0.]);
        assert_eq!(analyze_rgba(img.as_raw()), ([0.75, 0.25, 0.], true));
        let opaque = RgbaImage::from_raw(2, 1, vec![100, 50, 0, 255, 200, 150, 255, 255]).unwrap();
        let (avg, trans) = analyze_rgba(opaque.as_raw());
        assert!(!trans);
        assert_eq!(avg, average_rgb(&opaque));
        assert_eq!(average_rgb(&RgbaImage::new(0, 0)), [0.; 3]);
        assert_eq!(analyze_rgba(&[]), ([0.; 3], false));
        assert_eq!(average_rgb(&RgbaImage::new(4, 4)), [0.; 3]);
        let stride = 128 * 128 * 3;
        let mut maps = vec![0; 2 * stride];
        let offset = stride + 3 * 127;
        maps[offset..offset + 3].copy_from_slice(&[255, 128, 64]);
        assert_eq!(
            sample_lightmap_rgb(&maps, 1, [2., -1.]),
            [1., 128. / 255., 64. / 255.]
        );
        assert_eq!(sample_lightmap_rgb(&maps, 0, [1., 0.]), [0.; 3]);
        assert_eq!(
            sample_lightmap_rgb(&maps[..stride + 3], 1, [0., 0.]),
            [1.; 3]
        );
        assert_eq!(sample_lightmap_rgb(&maps, usize::MAX, [0., 0.]), [1.; 3]);
    }

    fn probe_pixel(env: &SkyEnvironment, [x, y, z]: [f32; 3]) -> [u8; 4] {
        let norm = (x * x + y * y + z * z).sqrt();
        let u = y.atan2(x) / TAU + 0.5;
        let v = (z / norm).clamp(-1., 1.).acos() / PI;
        let px = (u * SKY_PROBE_W as f32) as u32 % SKY_PROBE_W;
        let py = ((v * SKY_PROBE_H as f32) as u32).min(SKY_PROBE_H - 1);
        let offset = ((py * SKY_PROBE_W + px) * 4) as usize;
        env.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn equirectangular_probe_matches_all_skybox_quadrants() {
        let images: [_; 6] = array::from_fn(|face| {
            let size = if face == 5 { 6 } else { 12 };
            RgbaImage::from_fn(size, size, |x, y| {
                Rgba([
                    20 + face as u8,
                    u8::from(x >= size / 2) * 200,
                    u8::from(y >= size / 2) * 220,
                    255,
                ])
            })
        });
        let env = build_sky_environment(None, &images.each_ref().map(Some), [0.; 3]);
        assert_eq!(env.rgba.len(), 128 * 64 * 4);
        assert!(env.has_sky_tex);
        for face in 0..6 {
            for s in [-0.5, 0.5] {
                for t in [-0.5, 0.5] {
                    // Forward MakeSkyVec projection used to draw rt, lf, bk, ft, up, dn.
                    let rays = [
                        [1., -s, t],
                        [-1., s, t],
                        [s, 1., t],
                        [-s, -1., t],
                        [-t, -s, 1.],
                        [t, -s, -1.],
                    ];
                    let expected = [
                        20 + face as u8,
                        u8::from(s > 0.) * 200,
                        u8::from(t < 0.) * 220,
                        255,
                    ];
                    assert_eq!(
                        probe_pixel(&env, rays[face]),
                        expected,
                        "face {face} s {s} t {t}"
                    );
                }
            }
        }
    }

    #[test]
    fn sun_patch_across_longitude_seam_and_map_override() {
        let images: [_; 6] = array::from_fn(|face| {
            RgbaImage::from_fn(64, 64, |x, y| {
                let sun = face == 1 && (x as i32 - 32).pow(2) + (y as i32 - 16).pow(2) <= 64;
                Rgba(if sun {
                    [245, 195, 135, 255]
                } else if face == 5 {
                    [255; 4]
                } else {
                    [20, 30, 50, 255]
                })
            })
        });
        let faces = images.each_ref().map(Some);
        let env = build_sky_environment(None, &faces, [0.; 3]);
        assert!(dot(env.sun_dir, toward_sun([-1., 0., 0.5]).unwrap()) > 0.98);
        assert!(env.sun_color[0] > env.sun_color[1] && env.sun_color[1] > env.sun_color[2]);
        let bright =
            build_sky_environment(Some(([0., 3., -4.], [400., 200., 0.])), &faces, [0.; 3]);
        assert_eq!(bright.sun_dir, [0., 0.6, 0.8]);
        assert_eq!(bright.sun_color, [1.16, 0.58, 0.]);
        let moon = build_sky_environment(Some(([0., 0., 8.], [20., 25., 60.])), &faces, [0.; 3]);
        assert!((moon.sun_strength - 60. / 65.).abs() < 1e-5 && bright.sun_strength == 1.);
        assert!(moon.sun_color[2] > moon.sun_color[0]);
    }

    #[test]
    fn retail_worldspawn_preserves_hue_and_points_toward_the_sun() {
        for (angles, color, rgb, elevation, strength) in [
            ("330 70 0", "70 65 60", [70., 65., 60.], 0.5, 1.),
            (
                "-35 100 0",
                "21 21 25",
                [21., 21., 25.],
                35f32.to_radians().sin(),
                0.45,
            ),
            (
                "270 360 0",
                "85 88 89",
                [85., 88., 89.],
                toward_sun([0.4, 0.33, 0.85]).unwrap()[2],
                1.,
            ),
        ] {
            let entities = format!(r#"{{ "sundirection" "{angles}" "suncolor" "{color}" }}"#);
            let map = crate::lighting::MapLights::parse(entities.as_bytes(), &[]);
            let env = build_sky_environment(map.sun(), &[None; 6], [0.; 3]);
            assert!((env.sun_dir[2] - elevation).abs() < 1e-5);
            assert_eq!(env.sun_strength, strength);
            let peak = rgb.into_iter().fold(0., f32::max);
            assert_eq!(env.sun_color, rgb.map(|v| 1.16 * (v / peak)));
        }
    }

    #[test]
    fn one_texel_side_face_lights_the_upper_hemisphere() {
        let dark = RgbaImage::from_pixel(1, 1, Rgba([10, 10, 10, 255]));
        let hot = RgbaImage::from_pixel(1, 1, Rgba([255, 200, 100, 255]));
        let mut faces = [Some(&dark); 6];
        faces[2] = Some(&hot);
        let sky = build_sky_environment(None, &faces, [0.; 3]);
        assert!(sky.sun_dir[1] > 0.8 && sky.sun_dir[2] > 0.15);
        assert_eq!(sky.sun_color, [1., 200. / 255., 100. / 255.]);
    }

    #[test]
    fn small_sun_between_probe_texels_is_detected_on_the_original_face() {
        let up = RgbaImage::from_fn(512, 512, |x, y| {
            let disk = (254..258).contains(&x) && (254..258).contains(&y);
            Rgba(if disk {
                [250, 200, 120, 255]
            } else {
                [10, 10, 10, 255]
            })
        });
        let env = build_sky_environment(None, &[None, None, None, None, Some(&up), None], [0.; 3]);
        assert_eq!(probe_pixel(&env, [0., 0., 1.]), [10, 10, 10, 255]);
        assert!(env.sun_disk > 0.);
        assert!(env.sun_dir[2] > 0.999);
        assert!(env.sun_color[0] > env.sun_color[2]);
    }

    #[test]
    fn fallback_and_partial_probe_are_fully_populated() {
        let fallback = build_sky_environment(None, &[None; 6], [0.5, 0.55, 0.6]);
        assert_eq!(fallback.rgba.len(), 128 * 64 * 4);
        assert!(!fallback.has_sky_tex);
        assert_eq!(fallback.sun_disk, 0.);
        assert!(fallback.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert_eq!(fallback.sun_dir, toward_sun([0.45, 0.32, 0.83]).unwrap());
        let rim = probe_pixel(&fallback, [-1., 0., 0.]);
        let top = probe_pixel(&fallback, [0., 0., 1.]);
        let ground = probe_pixel(&fallback, [0., 0., -1.]);
        assert!(rim[0] > top[0] && top[0] > ground[0]);
        let empty = RgbaImage::new(0, 0);
        let down = RgbaImage::from_pixel(1, 1, Rgba([255, 0, 0, 0]));
        let faces = [Some(&empty), None, None, None, None, Some(&down)];
        let partial = build_sky_environment(Some(([0.; 3], [100.; 3])), &faces, [0.5, 0.55, 0.6]);
        assert!(partial.has_sky_tex);
        assert_eq!(partial.sun_dir, fallback.sun_dir);
        assert_eq!(probe_pixel(&partial, [0., 0., -1.]), [255, 0, 0, 255]);
        assert_eq!(probe_pixel(&partial, [-1., 0., 0.]), rim);
        assert!(partial.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn dynamic_box_and_obb_proxies_cast_rays_and_rebuild_cleanly() {
        let floor = vec![
            tri([-50., -50., 0.], [50., -50., 0.], [50., 50., 0.]),
            tri([-50., -50., 0.], [50., 50., 0.], [-50., 50., 0.]),
        ];
        let mut dyn_tris = Vec::new();
        assert_eq!(
            append_box_proxy(
                &mut dyn_tris,
                [-2., -2., 10.],
                [2., 2., 14.],
                [0.6, 0.4, 0.2]
            ),
            12
        );
        assert!(dyn_tris.iter().all(|t| t.flags == TRI_FLAG_DYNAMIC));
        // Invalid/inverted/non-finite bounds append nothing.
        assert_eq!(
            append_box_proxy(&mut dyn_tris, [5., 0., 0.], [2., 1., 1.], [1.; 3]),
            0
        );
        assert_eq!(
            append_box_proxy(&mut dyn_tris, [f32::NAN, 0., 0.], [1., 1., 1.], [1.; 3]),
            0
        );

        let mut bvh = Bvh::build_with_dynamic(&floor, &dyn_tris);
        assert_eq!(bvh.real_tris, 14);
        validate(&bvh);

        let ray_up = Ray {
            org: [0., 0., 1.],
            dir: [0., 0., 1.],
        };
        assert_eq!(trace_closest(&bvh, ray_up), Some(9.0));

        // Rebuild in place with a rotated OBB moved away from the origin.
        dyn_tris.clear();
        let angle = std::f32::consts::FRAC_PI_4;
        let (s, c) = angle.sin_cos();
        let axis = [[c, s, 0.], [-s, c, 0.], [0., 0., 1.]];
        assert_eq!(
            append_obb_proxy(
                &mut dyn_tris,
                [20., 0., 10.],
                axis,
                [-2., -2., -2.],
                [2., 2., 2.],
                [0.2, 0.5, 0.8]
            ),
            12
        );
        bvh.rebuild_with_dynamic(&floor, &dyn_tris);
        assert_eq!(bvh.real_tris, 14);
        validate(&bvh);
        assert!(!trace_any(&bvh, ray_up));
        let hit_obb = trace_closest(
            &bvh,
            Ray {
                org: [20., 0., 1.],
                dir: [0., 0., 1.],
            },
        );
        assert!((hit_obb.unwrap() - 7.0).abs() < 1e-4);
    }
}
