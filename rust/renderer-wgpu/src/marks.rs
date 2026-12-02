//! Decal projection, Sutherland-Hodgman polygon clipping against BSP / inline bmodel /
//! terrain geometry (matching GL1 `tr_marks.c`), and per-frame terrain mark storage
//! (`RE_AddTerrainMarkToScene`).

#![allow(dead_code)]

use crate::{
    abi::polyVert_t,
    world::{Bounds, Face, V3, Vertex, World, dot},
};
use std::{array, ops::Range};

const MAX_VERTS_ON_POLY: usize = 64;
const MARKER_OFFSET: f32 = 0.25;
const ON_EPSILON: f32 = 0.01;

const SURF_SKY: u32 = 0x4;
const SURF_NOIMPACT: u32 = 0x10;
const SURF_NOMARKS: u32 = 0x20;
const SURF_NODRAW: u32 = 0x80;
const CONTENTS_FOG: u32 = 0x40;

pub const MAX_TERRAIN_MARKS: usize = 4096;
pub const MAX_TERRAIN_MARK_VERTS: usize = 65536;

/// Matches `markFragment_t` from `q_shared.h`: a clipped polygon slice inside the
/// returned point buffer, with `index == 0` for world/bmodel BSP surfaces and
/// `index > 0` for terrain patches (1-based).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkFragment {
    pub first_point: i32,
    pub num_points: i32,
    pub index: i32,
}

/// A terrain mark polygon submitted via `AddTerrainMarkToScene`.
#[derive(Clone, Debug)]
pub struct TerrainMark {
    pub terrain_index: i32,
    pub shader: i32,
    pub vertices: Vec<Vertex>,
}

/// Per-scene storage for terrain decals submitted through `AddTerrainMarkToScene`.
#[derive(Default, Clone, Debug)]
pub struct TerrainMarks {
    marks: Vec<TerrainMark>,
    vertex_count: usize,
}

impl TerrainMarks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, terrain_index: i32, shader: i32, vertices: Vec<Vertex>) -> bool {
        if !(3..=MAX_TERRAIN_MARK_VERTS).contains(&vertices.len())
            || self.marks.len() >= MAX_TERRAIN_MARKS
            || self.vertex_count + vertices.len() > MAX_TERRAIN_MARK_VERTS
        {
            return false;
        }
        self.vertex_count += vertices.len();
        self.marks.push(TerrainMark {
            terrain_index,
            shader,
            vertices,
        });
        true
    }

    pub fn push_poly_verts(
        &mut self,
        terrain_index: i32,
        shader: i32,
        verts: &[polyVert_t],
    ) -> bool {
        if !(3..=MAX_TERRAIN_MARK_VERTS).contains(&verts.len())
            || self.marks.len() >= MAX_TERRAIN_MARKS
            || self.vertex_count + verts.len() > MAX_TERRAIN_MARK_VERTS
        {
            return false;
        }
        let vertices = verts
            .iter()
            .map(|v| Vertex {
                xyz: v.xyz,
                uv: v.st,
                lm: [0.; 2],
                color: v.modulate,
            })
            .collect();
        self.push(terrain_index, shader, vertices)
    }

    pub fn as_slice(&self) -> &[TerrainMark] {
        &self.marks
    }

    pub fn iter(&self) -> std::slice::Iter<'_, TerrainMark> {
        self.marks.iter()
    }

    pub fn drain(&mut self) -> std::vec::Drain<'_, TerrainMark> {
        self.vertex_count = 0;
        self.marks.drain(..)
    }

    pub fn into_marks(self) -> Vec<TerrainMark> {
        self.marks
    }

    pub fn len(&self) -> usize {
        self.marks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    pub fn vertex_count(&self) -> usize {
        self.vertex_count
    }

    pub fn clear(&mut self) {
        self.marks.clear();
        self.vertex_count = 0;
    }
}

/// Converts OpenMoHAA Euler angles `[pitch, yaw, roll]` (degrees) into the
/// `[forward, left, up]` orthonormal basis matching `AngleVectorsLeft`.
pub fn angle_vectors_left(angles: V3) -> [V3; 3] {
    let (sp, cp) = angles[0].to_radians().sin_cos();
    let (sy, cy) = angles[1].to_radians().sin_cos();
    let (sr, cr) = angles[2].to_radians().sin_cos();
    [
        [cp * cy, cp * sy, -sp],
        [sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, sr * cp],
        [cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp],
    ]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn add_scaled(a: V3, b: V3, s: f32) -> V3 {
    [a[0] + b[0] * s, a[1] + b[1] * s, a[2] + b[2] * s]
}

fn neg(a: V3) -> V3 {
    [-a[0], -a[1], -a[2]]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: V3) -> Option<V3> {
    let len_sq = dot(v, v);
    if len_sq.is_finite() && len_sq > 1e-12 {
        let inv = 1. / len_sq.sqrt();
        Some([v[0] * inv, v[1] * inv, v[2] * inv])
    } else {
        None
    }
}

fn bounds_overlap(a: Bounds, b: Bounds) -> bool {
    a.0[0] <= b.1[0]
        && a.1[0] >= b.0[0]
        && a.0[1] <= b.1[1]
        && a.1[1] >= b.0[1]
        && a.0[2] <= b.1[2]
        && a.1[2] >= b.0[2]
}

fn add_point_to_bounds(b: &mut Bounds, p: V3) {
    for (i, x) in p.into_iter().enumerate() {
        b.0[i] = b.0[i].min(x);
        b.1[i] = b.1[i].max(x);
    }
}

fn expand_bounds(b: Bounds, margin: f32) -> Bounds {
    Bounds(b.0.map(|v| v - margin), b.1.map(|v| v + margin))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Front,
    Back,
    On,
}

/// Sutherland-Hodgman clip against a single half-space `dot(p, normal) >= dist`,
/// matching `R_ChopPolyBehindPlane` in `tr_marks.c`.
fn chop_poly_behind_plane(
    in_points: &[V3],
    out_points: &mut Vec<V3>,
    normal: V3,
    dist: f32,
    epsilon: f32,
) {
    out_points.clear();
    let n = in_points.len();
    if !(3..MAX_VERTS_ON_POLY - 2).contains(&n) {
        return;
    }

    let mut dists = [0.0f32; MAX_VERTS_ON_POLY + 1];
    let mut sides = [Side::On; MAX_VERTS_ON_POLY + 1];
    let mut front_count = 0usize;
    let mut back_count = 0usize;

    for (i, &p) in in_points.iter().enumerate() {
        let d = dot(p, normal) - dist;
        dists[i] = d;
        sides[i] = if d > epsilon {
            front_count += 1;
            Side::Front
        } else if d < -epsilon {
            back_count += 1;
            Side::Back
        } else {
            Side::On
        };
    }
    dists[n] = dists[0];
    sides[n] = sides[0];

    if front_count == 0 {
        return;
    }
    if back_count == 0 {
        out_points.extend_from_slice(in_points);
        return;
    }

    for i in 0..n {
        let p1 = in_points[i];
        if sides[i] == Side::On {
            out_points.push(p1);
            continue;
        }
        if sides[i] == Side::Front {
            out_points.push(p1);
        }
        if sides[i + 1] == Side::On || sides[i + 1] == sides[i] {
            continue;
        }
        let p2 = in_points[(i + 1) % n];
        let denom = dists[i] - dists[i + 1];
        let frac = if denom == 0. { 0. } else { dists[i] / denom };
        out_points.push(array::from_fn(|k| p1[k] + frac * (p2[k] - p1[k])));
    }
}

struct ClipContext<'a> {
    world: &'a World,
    proj_dir: V3,
    planes: &'a [(V3, f32)],
    query_bounds: Bounds,
    min_facing_dot: f32,
    max_points: usize,
    max_fragments: usize,
    out_points: &'a mut Vec<V3>,
    out_fragments: &'a mut Vec<MarkFragment>,
    buf_a: &'a mut Vec<V3>,
    buf_b: &'a mut Vec<V3>,
}

fn clip_face(ctx: &mut ClipContext<'_>, face: &Face, frag_index: i32) {
    if ctx.out_fragments.len() >= ctx.max_fragments
        || face.indices.is_empty()
        || !bounds_overlap(face.bounds, ctx.query_bounds)
    {
        return;
    }
    let sflags = ctx
        .world
        .shader_flags
        .get(face.shader)
        .copied()
        .unwrap_or(0);
    let cflags = ctx
        .world
        .shader_contents
        .get(face.shader)
        .copied()
        .unwrap_or(0);
    if sflags & (SURF_NOIMPACT | SURF_NOMARKS | SURF_SKY | SURF_NODRAW) != 0
        || cflags & CONTENTS_FOG != 0
    {
        return;
    }
    let Some(tri_indices) = ctx
        .world
        .indices
        .get(face.indices.start as usize..face.indices.end as usize)
    else {
        return;
    };

    for &[i0, i1, i2] in tri_indices.as_chunks::<3>().0 {
        let (Some(v0), Some(v1), Some(v2)) = (
            ctx.world.vertices.get(i0 as usize),
            ctx.world.vertices.get(i1 as usize),
            ctx.world.vertices.get(i2 as usize),
        ) else {
            continue;
        };
        let (p0, p1, p2) = (v0.xyz, v1.xyz, v2.xyz);
        let tri_bounds = Bounds(
            array::from_fn(|k| p0[k].min(p1[k]).min(p2[k])),
            array::from_fn(|k| p0[k].max(p1[k]).max(p2[k])),
        );
        if !bounds_overlap(tri_bounds, ctx.query_bounds) {
            continue;
        }
        // Quake 3 / OpenMoHAA BSP triangles use clockwise front-face winding, so
        // cross(v0 - v1, v2 - v1) points along the outward surface normal (matching tr_marks.c).
        let Some(normal) = normalize(cross(sub(p0, p1), sub(p2, p1))) else {
            continue;
        };
        // Projection points into the surface (opposite outward normal).
        if dot(normal, ctx.proj_dir) > -ctx.min_facing_dot {
            continue;
        }

        ctx.buf_a.clear();
        ctx.buf_a.push(add_scaled(p0, normal, MARKER_OFFSET));
        ctx.buf_a.push(add_scaled(p1, normal, MARKER_OFFSET));
        ctx.buf_a.push(add_scaled(p2, normal, MARKER_OFFSET));

        for &(plane_n, plane_d) in ctx.planes {
            chop_poly_behind_plane(ctx.buf_a, ctx.buf_b, plane_n, plane_d, ON_EPSILON);
            std::mem::swap(ctx.buf_a, ctx.buf_b);
            if ctx.buf_a.len() < 3 {
                break;
            }
        }
        if ctx.buf_a.len() < 3 {
            continue;
        }
        if ctx.out_points.len() + ctx.buf_a.len() > ctx.max_points {
            continue;
        }
        let first_point = ctx.out_points.len() as i32;
        let num_points = ctx.buf_a.len() as i32;
        ctx.out_points.extend_from_slice(ctx.buf_a);
        ctx.out_fragments.push(MarkFragment {
            first_point,
            num_points,
            index: frag_index,
        });
        if ctx.out_fragments.len() >= ctx.max_fragments {
            return;
        }
    }
}

/// Projects and clips a decal polygon against either the world BSP + terrain
/// (`bmodel_faces == None`) or an inline brush submodel (`bmodel_faces == Some(range)`).
///
/// For inline brush submodels, `points` and `projection` are provided in world space,
/// inverse-transformed into the submodel's local frame using `model_origin` and optional
/// orthonormal `model_axis` (`[forward, left, up]`), and the returned clipped vertices are
/// in bmodel local space (matching GL1 `R_MarkFragmentsForInlineModel` so `cg_marks.c`
/// can re-transform them as doors/vehicles move).
#[allow(clippy::too_many_arguments)]
pub fn mark_fragments(
    world: &World,
    bmodel_faces: Option<Range<usize>>,
    model_origin: V3,
    model_axis: Option<[V3; 3]>,
    points: &[V3],
    projection: V3,
    max_points: usize,
    max_fragments: usize,
    radius_sq: f32,
) -> (Vec<V3>, Vec<MarkFragment>) {
    if points.len() < 3
        || max_points < 3
        || max_fragments == 0
        || !projection.iter().all(|v| v.is_finite())
        || !model_origin.iter().all(|v| v.is_finite())
        || model_axis.is_some_and(|a| !a.iter().flatten().all(|v| v.is_finite()))
    {
        return (Vec::new(), Vec::new());
    }

    let num_points = points.len().min(MAX_VERTS_ON_POLY);
    if !points[..num_points].iter().flatten().all(|v| v.is_finite()) {
        return (Vec::new(), Vec::new());
    }

    let (local_points, local_proj): (Vec<V3>, V3) = if bmodel_faces.is_some() {
        let pts = points[..num_points]
            .iter()
            .map(|&p| {
                let d = sub(p, model_origin);
                match model_axis {
                    Some(axis) => [dot(d, axis[0]), dot(d, axis[1]), dot(d, axis[2])],
                    None => d,
                }
            })
            .collect();
        let proj = match model_axis {
            Some(axis) => [
                dot(projection, axis[0]),
                dot(projection, axis[1]),
                dot(projection, axis[2]),
            ],
            None => projection,
        };
        (pts, proj)
    } else {
        (points[..num_points].to_vec(), projection)
    };

    let proj_len_sq = dot(local_proj, local_proj);
    if !proj_len_sq.is_finite() || proj_len_sq <= 1e-12 {
        return (Vec::new(), Vec::new());
    }
    let proj_len = proj_len_sq.sqrt();
    let proj_dir = [
        local_proj[0] / proj_len,
        local_proj[1] / proj_len,
        local_proj[2] / proj_len,
    ];

    let mut bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for &p in &local_points {
        add_point_to_bounds(&mut bounds, p);
        add_point_to_bounds(&mut bounds, add(p, local_proj));
        add_point_to_bounds(&mut bounds, add_scaled(p, proj_dir, -20.));
    }

    let span = sub(bounds.1, bounds.0);
    let proj_comp = -dot(span, proj_dir);
    let box_perp = add_scaled(span, proj_dir, proj_comp);
    let radius = dot(box_perp, box_perp).sqrt();

    let (front_push, back_push) = if bmodel_faces.is_some() {
        (32.0f32, proj_len.clamp(20., 32.))
    } else {
        (
            radius.clamp(1., 32.),
            radius.max(proj_len.min(32.)).max(20.),
        )
    };

    // Ensure query bounds cover the entire projection depth slab.
    let mut query_bounds = bounds;
    for &p in &local_points {
        add_point_to_bounds(&mut query_bounds, add_scaled(p, proj_dir, -front_push));
        add_point_to_bounds(&mut query_bounds, add_scaled(p, proj_dir, back_push));
    }
    query_bounds = expand_bounds(query_bounds, 1.);

    let inv_n = 1. / num_points as f32;
    let centroid = array::from_fn(|k| local_points.iter().map(|p| p[k]).sum::<f32>() * inv_n);

    let mut planes = Vec::with_capacity(num_points + 2);
    let neg_proj = neg(local_proj);
    for i in 0..num_points {
        let p0 = local_points[i];
        let p1 = local_points[(i + 1) % num_points];
        let Some(mut normal) = normalize(cross(sub(p1, p0), neg_proj)) else {
            continue;
        };
        if dot(sub(centroid, p0), normal) < 0. {
            normal = neg(normal);
        }
        planes.push((normal, dot(normal, p0)));
    }
    if planes.len() < 3 {
        return (Vec::new(), Vec::new());
    }

    // Near (front) and far (back) clipping planes along projection axis.
    let near_idx = planes.len();
    planes.push((proj_dir, dot(proj_dir, local_points[0]) - front_push));
    let far_idx = planes.len();
    let neg_proj_dir = neg(proj_dir);
    planes.push((neg_proj_dir, dot(neg_proj_dir, local_points[0]) - back_push));

    let mut out_points = Vec::new();
    let mut out_fragments = Vec::new();
    let mut buf_a = Vec::with_capacity(MAX_VERTS_ON_POLY);
    let mut buf_b = Vec::with_capacity(MAX_VERTS_ON_POLY);

    if let Some(face_range) = bmodel_faces {
        let start = face_range.start.min(world.faces.len());
        let end = face_range.end.min(world.faces.len());
        if start < end {
            let mut ctx = ClipContext {
                world,
                proj_dir,
                planes: &planes,
                query_bounds,
                min_facing_dot: 0.5,
                max_points,
                max_fragments,
                out_points: &mut out_points,
                out_fragments: &mut out_fragments,
                buf_a: &mut buf_a,
                buf_b: &mut buf_b,
            };
            for face in &world.faces[start..end] {
                clip_face(&mut ctx, face, 0);
                if ctx.out_fragments.len() >= max_fragments {
                    break;
                }
            }
        }
        return (out_points, out_fragments);
    }

    let world_range = world
        .models
        .first()
        .cloned()
        .unwrap_or(0..world.faces.len());
    let start = world_range.start.min(world.faces.len());
    let end = world_range.end.min(world.faces.len());
    if start < end {
        let mut ctx = ClipContext {
            world,
            proj_dir,
            planes: &planes,
            query_bounds,
            min_facing_dot: 0.5,
            max_points,
            max_fragments,
            out_points: &mut out_points,
            out_fragments: &mut out_fragments,
            buf_a: &mut buf_a,
            buf_b: &mut buf_b,
        };
        for face in &world.faces[start..end] {
            clip_face(&mut ctx, face, 0);
            if ctx.out_fragments.len() >= max_fragments {
                break;
            }
        }
    }

    if radius_sq >= 0. && out_fragments.len() < max_fragments && !world.terrain.is_empty() {
        // Match tr_marks.c R_AddMarkFragmentsToTerrain extra projection slack on sloped terrain.
        planes[near_idx].1 -= 96.;
        planes[far_idx].1 -= 108.;
        let terrain_bounds = expand_bounds(query_bounds, 108.);
        let mut ctx = ClipContext {
            world,
            proj_dir,
            planes: &planes,
            query_bounds: terrain_bounds,
            min_facing_dot: 0.1,
            max_points,
            max_fragments,
            out_points: &mut out_points,
            out_fragments: &mut out_fragments,
            buf_a: &mut buf_a,
            buf_b: &mut buf_b,
        };
        for (ti, face) in world.terrain.iter().enumerate() {
            clip_face(&mut ctx, face, (ti + 1) as i32);
            if ctx.out_fragments.len() >= max_fragments {
                break;
            }
        }
    }

    (out_points, out_fragments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_i32(b: &mut [u8], offset: usize, v: i32) {
        b[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_f32(b: &mut [u8], offset: usize, v: f32) {
        b[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }

    struct BspBuilder {
        shaders: Vec<(String, u32, u32)>,
        vertices: Vec<V3>,
        draw_indices: Vec<i32>,
        /// (shader_idx, first_vert, num_verts, first_idx, num_idx)
        faces: Vec<(usize, usize, usize, usize, usize)>,
        models: Vec<Range<usize>>,
        terrain_patches: Vec<Vec<u8>>,
    }

    impl BspBuilder {
        fn new() -> Self {
            Self {
                shaders: Vec::new(),
                vertices: Vec::new(),
                draw_indices: Vec::new(),
                faces: Vec::new(),
                models: Vec::new(),
                terrain_patches: Vec::new(),
            }
        }

        fn add_shader(&mut self, name: &str, flags: u32, contents: u32) -> usize {
            let idx = self.shaders.len();
            self.shaders.push((name.to_string(), flags, contents));
            idx
        }

        fn add_face(&mut self, shader: usize, verts: &[V3], tris: &[[i32; 3]]) -> usize {
            let first_v = self.vertices.len();
            self.vertices.extend_from_slice(verts);
            let first_i = self.draw_indices.len();
            for tri in tris {
                self.draw_indices.extend_from_slice(tri);
            }
            let face_idx = self.faces.len();
            self.faces
                .push((shader, first_v, verts.len(), first_i, tris.len() * 3));
            face_idx
        }

        fn add_flat_terrain_patch(&mut self, shader: u16, x0: i8, y0: i8, z0: i16) {
            let mut p = vec![0u8; 388];
            p[1] = 2;
            p[36..38].copy_from_slice(&[x0 as u8, y0 as u8]);
            p[38..40].copy_from_slice(&z0.to_le_bytes());
            p[40..42].copy_from_slice(&shader.to_le_bytes());
            self.terrain_patches.push(p);
        }

        fn build(self) -> World {
            let mut b = vec![0u8; 236];
            b[..4].copy_from_slice(b"2015");
            put_i32(&mut b, 4, 19);
            let mut lump = |slot: usize, data: &[u8]| {
                let at = 12 + 8 * slot;
                let ofs = b.len() as i32;
                put_i32(&mut b, at, ofs);
                put_i32(&mut b, at + 4, data.len() as i32);
                b.extend_from_slice(data);
            };

            let mut shader_lump = vec![0u8; self.shaders.len() * 140];
            for (i, (name, flags, contents)) in self.shaders.iter().enumerate() {
                let rec = &mut shader_lump[i * 140..(i + 1) * 140];
                let bytes = name.as_bytes();
                rec[..bytes.len().min(63)].copy_from_slice(&bytes[..bytes.len().min(63)]);
                put_i32(rec, 64, *flags as i32);
                put_i32(rec, 68, *contents as i32);
            }
            lump(0, &shader_lump);

            let mut face_lump = vec![0u8; self.faces.len() * 108];
            for (i, &(shader, first_v, num_v, first_i, num_i)) in self.faces.iter().enumerate() {
                let rec = &mut face_lump[i * 108..(i + 1) * 108];
                put_i32(rec, 0, shader as i32);
                put_i32(rec, 8, 1); // SF_FACE
                put_i32(rec, 12, first_v as i32);
                put_i32(rec, 16, num_v as i32);
                put_i32(rec, 20, first_i as i32);
                put_i32(rec, 24, num_i as i32);
                put_i32(rec, 28, -1); // no lightmap
            }
            lump(3, &face_lump);

            let mut vert_lump = vec![0u8; self.vertices.len() * 44];
            for (i, &xyz) in self.vertices.iter().enumerate() {
                let rec = &mut vert_lump[i * 44..(i + 1) * 44];
                put_f32(rec, 0, xyz[0]);
                put_f32(rec, 4, xyz[1]);
                put_f32(rec, 8, xyz[2]);
                rec[40..44].fill(255);
            }
            lump(4, &vert_lump);

            let mut idx_lump = vec![0u8; self.draw_indices.len() * 4];
            for (i, &idx) in self.draw_indices.iter().enumerate() {
                put_i32(&mut idx_lump, i * 4, idx);
            }
            lump(5, &idx_lump);

            let mut model_lump = vec![0u8; self.models.len() * 40];
            for (i, range) in self.models.iter().enumerate() {
                let rec = &mut model_lump[i * 40..(i + 1) * 40];
                put_i32(rec, 24, range.start as i32);
                put_i32(rec, 28, (range.end - range.start) as i32);
            }
            lump(13, &model_lump);

            if !self.terrain_patches.is_empty() {
                let mut ter = Vec::new();
                for p in self.terrain_patches {
                    ter.extend_from_slice(&p);
                }
                lump(22, &ter);
            }

            World::parse(&b).expect("valid synthetic BSP")
        }
    }

    /// Wall at x = 10 facing -X (outward normal = (-1, 0, 0) via cross(v0-v1, v2-v1)).
    fn wall_quad_at_x10(
        y_min: f32,
        y_max: f32,
        z_min: f32,
        z_max: f32,
    ) -> ([V3; 4], [[i32; 3]; 2]) {
        // v0=(10,y_min,z_min), v1=(10,y_max,z_min), v2=(10,y_max,z_max), v3=(10,y_min,z_max)
        // Tri 0: [0, 1, 3] => v0-v1 = (0, -(y_max-y_min), 0), v3-v1 = (0, -(y_max-y_min), z_max-z_min)
        // cross = (-(y_max-y_min)*(z_max-z_min), 0, 0) => (-1, 0, 0)!
        // Tri 1: [1, 2, 3] => v1-v2 = (0, 0, -(z_max-z_min)), v3-v2 = (0, -(y_max-y_min), 0)
        // cross = (-(z_max-z_min)*(y_max-y_min), 0, 0) => (-1, 0, 0)!
        (
            [
                [10., y_min, z_min],
                [10., y_max, z_min],
                [10., y_max, z_max],
                [10., y_min, z_max],
            ],
            [[0, 1, 3], [1, 2, 3]],
        )
    }

    #[test]
    fn clips_quad_onto_wall_triangle_with_normal_offset() {
        let mut bsp = BspBuilder::new();
        let wall = bsp.add_shader("textures/wall", 0, 0);
        let (verts, tris) = wall_quad_at_x10(-50., 50., -50., 50.);
        bsp.add_face(wall, &verts, &tris);
        bsp.models.push(0..1);
        let world = bsp.build();

        // Decal quad on x=10 spanning y in [-10, 10], z in [-10, 10], projected into +X.
        let quad = [
            [10., -10., -10.],
            [10., 10., -10.],
            [10., 10., 10.],
            [10., -10., 10.],
        ];
        let (pts, frags) = mark_fragments(
            &world,
            None,
            [0.; 3],
            None,
            &quad,
            [32., 0., 0.],
            256,
            64,
            200.,
        );
        // The wall consists of two right triangles meeting along the diagonal; both get clipped.
        assert_eq!(frags.len(), 2);
        assert!(pts.len() >= 6);
        for f in &frags {
            assert_eq!(f.index, 0);
            assert!(f.num_points >= 3);
            let slice = &pts[f.first_point as usize..(f.first_point + f.num_points) as usize];
            for p in slice {
                // Normal is (-1, 0, 0) so +0.25 offset places vertices at x = 9.75.
                assert!((p[0] - 9.75).abs() < 1e-4, "expected x=9.75, got {}", p[0]);
                assert!(p[1] >= -10.05 && p[1] <= 10.05);
                assert!(p[2] >= -10.05 && p[2] <= 10.05);
            }
        }
    }

    #[test]
    fn rejects_backfaces_steep_angles_and_nomarks_shaders() {
        let mut bsp = BspBuilder::new();
        let solid = bsp.add_shader("textures/wall", 0, 0);
        let nomarks = bsp.add_shader("textures/glass", SURF_NOMARKS, 0);
        let noimpact = bsp.add_shader("textures/noimpact", SURF_NOIMPACT, 0);
        let sky = bsp.add_shader("textures/sky", SURF_SKY, 0);
        let fog = bsp.add_shader("textures/fog", 0, CONTENTS_FOG);

        let (verts, tris) = wall_quad_at_x10(-50., 50., -50., 50.);
        bsp.add_face(solid, &verts, &tris);
        bsp.models.push(0..1);
        let world = bsp.build();

        let quad = [
            [10., -10., -10.],
            [10., 10., -10.],
            [10., 10., 10.],
            [10., -10., 10.],
        ];
        // Backface: projecting along -X (same direction as outward normal (-1,0,0)).
        let (pts, frags) = mark_fragments(
            &world,
            None,
            [0.; 3],
            None,
            &quad,
            [-32., 0., 0.],
            256,
            64,
            200.,
        );
        assert!(pts.is_empty() && frags.is_empty());

        // Steep grazing angle (dot(normal, proj_dir) = -0.2 > -0.5).
        let (pts, frags) = mark_fragments(
            &world,
            None,
            [0.; 3],
            None,
            &quad,
            [6.4, 31.35, 0.],
            256,
            64,
            200.,
        );
        assert!(pts.is_empty() && frags.is_empty());

        // Shader flag filtering: SURF_NOMARKS, SURF_NOIMPACT, SURF_SKY, CONTENTS_FOG all skipped.
        let mut bsp2 = BspBuilder::new();
        let s_nomarks = bsp2.add_shader("nomarks", SURF_NOMARKS, 0);
        let s_noimpact = bsp2.add_shader("noimpact", SURF_NOIMPACT, 0);
        let s_sky = bsp2.add_shader("sky", SURF_SKY, 0);
        let s_fog = bsp2.add_shader("fog", 0, CONTENTS_FOG);
        let _ = (nomarks, noimpact, sky, fog);
        for s in [s_nomarks, s_noimpact, s_sky, s_fog] {
            bsp2.add_face(s, &verts, &tris);
        }
        bsp2.models.push(0..4);
        let flagged = bsp2.build();
        let (pts, frags) = mark_fragments(
            &flagged,
            None,
            [0.; 3],
            None,
            &quad,
            [32., 0., 0.],
            256,
            64,
            200.,
        );
        assert!(pts.is_empty() && frags.is_empty());
    }

    #[test]
    fn clips_onto_rotated_and_translated_inline_bmodel() {
        let mut bsp = BspBuilder::new();
        let door = bsp.add_shader("textures/door", 0, 0);
        let (verts, tris) = wall_quad_at_x10(-30., 30., -30., 30.);
        // Model 0 (world) has 0 faces; Model 1 (inline door) has face 0.
        bsp.add_face(door, &verts, &tris);
        bsp.models.push(0..0);
        bsp.models.push(0..1);
        let world = bsp.build();

        // Door is placed at (100, 50, 0) and rotated +90 deg yaw:
        // local +X -> world +Y, local +Y -> world -X, local +Z -> world +Z.
        // Local wall at x=10 (normal -X) sits at world y=60 (normal -Y), centered at (100, 60, 0).
        let origin = [100., 50., 0.];
        let axis = angle_vectors_left([0., 90., 0.]);
        let world_quad = [
            [95., 60., -5.],
            [105., 60., -5.],
            [105., 60., 5.],
            [95., 60., 5.],
        ];
        // Projection into the door in world space is +Y.
        let (pts, frags) = mark_fragments(
            &world,
            Some(world.models[1].clone()),
            origin,
            Some(axis),
            &world_quad,
            [0., 32., 0.],
            256,
            64,
            100.,
        );
        assert!(!frags.is_empty());
        for &local_p in &pts {
            // In bmodel local space, offset wall is at local x = 9.75.
            assert!(
                (local_p[0] - 9.75).abs() < 1e-3,
                "expected local x=9.75, got {:?}",
                local_p
            );
            assert!(local_p[1] >= -5.05 && local_p[1] <= 5.05);
            assert!(local_p[2] >= -5.05 && local_p[2] <= 5.05);

            // Re-transforming local point to world space sits at y = 59.75 (0.25 in front of y=60).
            let world_p: V3 = array::from_fn(|i| {
                origin[i]
                    + local_p[0] * axis[0][i]
                    + local_p[1] * axis[1][i]
                    + local_p[2] * axis[2][i]
            });
            assert!((world_p[1] - 59.75).abs() < 1e-3);
            assert!(world_p[0] >= 94.95 && world_p[0] <= 105.05);
            assert!(world_p[2] >= -5.05 && world_p[2] <= 5.05);
        }
    }

    #[test]
    fn clips_onto_terrain_faces_and_tags_terrain_index() {
        let mut bsp = BspBuilder::new();
        let ground = bsp.add_shader("textures/grass", 0, 0);
        bsp.models.push(0..0);
        // Flat terrain patch covering x in [0, 512], y in [0, 512], z = 0.
        bsp.add_flat_terrain_patch(ground as u16, 0, 0, 0);
        let world = bsp.build();
        assert!(!world.terrain.is_empty());

        let quad = [
            [120., 120., 0.],
            [136., 120., 0.],
            [136., 136., 0.],
            [120., 136., 0.],
        ];
        let (pts, frags) = mark_fragments(
            &world,
            None,
            [0.; 3],
            None,
            &quad,
            [0., 0., -32.],
            256,
            64,
            128.,
        );
        assert!(!frags.is_empty());
        assert!(frags.iter().all(|f| f.index == 1));
        for p in &pts {
            assert!((p[2] - 0.25).abs() < 1e-3, "expected z=0.25, got {}", p[2]);
            assert!(p[0] >= 119.95 && p[0] <= 136.05);
            assert!(p[1] >= 119.95 && p[1] <= 136.05);
        }
    }

    #[test]
    fn enforces_max_points_max_fragments_and_handles_degenerate_input() {
        let mut bsp = BspBuilder::new();
        let wall = bsp.add_shader("textures/wall", 0, 0);
        let (verts, tris) = wall_quad_at_x10(-50., 50., -50., 50.);
        bsp.add_face(wall, &verts, &tris);
        bsp.models.push(0..1);
        let world = bsp.build();

        let quad = [
            [10., -10., -10.],
            [10., 10., -10.],
            [10., 10., 10.],
            [10., -10., 10.],
        ];
        // Cap to 1 fragment even though 2 triangles match.
        let (pts1, frags1) = mark_fragments(
            &world,
            None,
            [0.; 3],
            None,
            &quad,
            [32., 0., 0.],
            256,
            1,
            200.,
        );
        assert_eq!(frags1.len(), 1);
        assert_eq!(pts1.len(), frags1[0].num_points as usize);

        // Cap max_points to 4 -> at most one 3-point triangle fits.
        let (pts2, frags2) = mark_fragments(
            &world,
            None,
            [0.; 3],
            None,
            &quad,
            [32., 0., 0.],
            4,
            64,
            200.,
        );
        assert!(pts2.len() <= 4);
        assert!(frags2.len() <= 1);

        // Empty / <3 points / zero projection / collinear / NaN / zero capacities.
        assert!(
            mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &[],
                [32., 0., 0.],
                64,
                16,
                100.
            )
            .1
            .is_empty()
        );
        assert!(
            mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &quad[..2],
                [32., 0., 0.],
                64,
                16,
                100.
            )
            .1
            .is_empty()
        );
        assert!(
            mark_fragments(&world, None, [0.; 3], None, &quad, [0.; 3], 64, 16, 100.)
                .1
                .is_empty()
        );
        assert!(
            mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &quad,
                [32., 0., 0.],
                0,
                16,
                100.
            )
            .1
            .is_empty()
        );
        assert!(
            mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &quad,
                [32., 0., 0.],
                64,
                0,
                100.
            )
            .1
            .is_empty()
        );
        let collinear = [[10., 0., 0.], [10., 5., 0.], [10., 10., 0.]];
        assert!(
            mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &collinear,
                [32., 0., 0.],
                64,
                16,
                100.
            )
            .1
            .is_empty()
        );
        let nan_quad = [[f32::NAN, 0., 0.], [10., 10., 0.], [10., 10., 10.]];
        assert!(
            mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &nan_quad,
                [32., 0., 0.],
                64,
                16,
                100.
            )
            .1
            .is_empty()
        );
        assert!(
            mark_fragments(
                &world,
                Some(99..105),
                [0.; 3],
                None,
                &quad,
                [32., 0., 0.],
                64,
                16,
                100.
            )
            .1
            .is_empty()
        );
    }

    #[test]
    fn terrain_marks_stores_poly_verts_and_enforces_limits() {
        let mut store = TerrainMarks::new();
        assert!(store.is_empty());

        let tri = [
            polyVert_t {
                xyz: [0., 0., 0.],
                st: [0., 0.],
                modulate: [255, 255, 255, 255],
            },
            polyVert_t {
                xyz: [10., 0., 0.],
                st: [1., 0.],
                modulate: [200, 180, 160, 255],
            },
            polyVert_t {
                xyz: [0., 10., 0.],
                st: [0., 1.],
                modulate: [128, 128, 128, 128],
            },
        ];
        // Reject < 3 verts.
        assert!(!store.push_poly_verts(1, 7, &tri[..2]));
        assert!(store.is_empty());

        assert!(store.push_poly_verts(1, 7, &tri));
        assert_eq!(store.len(), 1);
        assert_eq!(store.vertex_count(), 3);
        assert_eq!(store.as_slice()[0].terrain_index, 1);
        assert_eq!(store.as_slice()[0].shader, 7);
        assert_eq!(store.as_slice()[0].vertices[1].color, [200, 180, 160, 255]);

        let drained: Vec<_> = store.drain().collect();
        assert_eq!(drained.len(), 1);
        assert!(store.is_empty());
        assert_eq!(store.vertex_count(), 0);
    }

    #[test]
    fn clips_partial_overlap_rejects_far_wall_and_accepts_either_winding() {
        let mut bsp = BspBuilder::new();
        let wall = bsp.add_shader("textures/wall", 0, 0);
        // Near wall at x=10 covering only y in [0, 50], z in [0, 50].
        let (near_v, tris) = wall_quad_at_x10(0., 50., 0., 50.);
        bsp.add_face(wall, &near_v, &tris);
        // Far wall at x=100 (well behind back_push = 32) covering y in [-50, 50], z in [-50, 50].
        let far_v = [
            [100., -50., -50.],
            [100., 50., -50.],
            [100., 50., 50.],
            [100., -50., 50.],
        ];
        bsp.add_face(wall, &far_v, &tris);
        bsp.models.push(0..2);
        let world = bsp.build();

        // Quad centered at the corner (10, 0, 0) spanning [-10, 10] in Y and Z.
        let cw_quad = [
            [10., -10., -10.],
            [10., 10., -10.],
            [10., 10., 10.],
            [10., -10., 10.],
        ];
        let ccw_quad = [cw_quad[0], cw_quad[3], cw_quad[2], cw_quad[1]];

        for quad in [cw_quad, ccw_quad] {
            let (pts, frags) = mark_fragments(
                &world,
                None,
                [0.; 3],
                None,
                &quad,
                [32., 0., 0.],
                256,
                64,
                200.,
            );
            assert!(!frags.is_empty());
            // Compute total projected area in the Y-Z plane: must equal the 10x10 overlap (= 100).
            let mut area = 0.0f32;
            for f in &frags {
                let s = &pts[f.first_point as usize..(f.first_point + f.num_points) as usize];
                for p in s {
                    // Only the near wall at x=10 (offset to 9.75) may be hit, never the far wall at x=100.
                    assert!((p[0] - 9.75).abs() < 1e-3);
                    assert!(p[1] >= -0.05 && p[1] <= 10.05);
                    assert!(p[2] >= -0.05 && p[2] <= 10.05);
                }
                let p0 = s[0];
                for tri in s[1..].windows(2) {
                    let dy1 = tri[0][1] - p0[1];
                    let dz1 = tri[0][2] - p0[2];
                    let dy2 = tri[1][1] - p0[1];
                    let dz2 = tri[1][2] - p0[2];
                    area += 0.5 * (dy1 * dz2 - dz1 * dy2).abs();
                }
            }
            assert!(
                (area - 100.0).abs() < 0.25,
                "expected clipped area 100, got {area}"
            );
        }
    }
}
