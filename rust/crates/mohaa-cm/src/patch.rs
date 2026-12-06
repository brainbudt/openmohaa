//! Exact Quake III / OpenMoHAA quadratic Bezier patch collision (`cm_patch.c`).

use crate::facets::{cross, sub};
use crate::{SURFACE_CLIP_EPSILON, TraceResult, Vec3, dot};
use std::{cell::RefCell, ops::Range};

struct PatchTraceScratch {
    front: Vec<bool>,
    inter: Vec<f32>,
    cross: Vec<u8>,
}

thread_local! {
    static PATCH_TRACE_SCRATCH: RefCell<PatchTraceScratch> = const {
        RefCell::new(PatchTraceScratch {
            front: Vec::new(),
            inter: Vec::new(),
            cross: Vec::new(),
        })
    };
}

const MAX_GRID_SIZE: usize = 129;
const MAX_FACETS: usize = 1024;
const MAX_PATCH_PLANES: usize = 6144;
const MAX_POINTS_ON_WINDING: usize = 64;
const MAP_SIZE: f32 = 16384.0;
const PLANE_TRI_EPSILON: f64 = 0.1;
const WRAP_POINT_EPSILON: f64 = 0.1;
const POINT_EPSILON: f64 = 0.1;
const NORMAL_EPSILON: f64 = 0.0001;
const DIST_EPSILON: f64 = 0.02;

const SIDE_FRONT: u8 = 0;
const SIDE_BACK: u8 = 1;
const SIDE_ON: u8 = 2;

const PLANE_HASH_BUCKETS: usize = 1024;
const PLANE_HASH_MASK: usize = PLANE_HASH_BUCKETS - 1;
const EMPTY_LINK: u16 = u16::MAX;

#[derive(Clone, Copy, Debug, PartialEq)]
struct PatchPlane {
    plane: [f32; 4],
    signbits: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PatchFacet {
    surface_plane: u16,
    borders: Range<u32>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct PatchCollide {
    bounds: [Vec3; 2],
    planes: Vec<PatchPlane>,
    facets: Vec<PatchFacet>,
    borders: Vec<(u16, bool)>,
}

struct PlaneHash {
    bucket_head: [u16; PLANE_HASH_BUCKETS],
    bucket_epoch: [u16; PLANE_HASH_BUCKETS],
    next: Vec<u16>,
    epoch: u16,
    has_overflow_plane: bool,
}

impl PlaneHash {
    fn new() -> Self {
        Self {
            bucket_head: [EMPTY_LINK; PLANE_HASH_BUCKETS],
            bucket_epoch: [0; PLANE_HASH_BUCKETS],
            next: Vec::with_capacity(256),
            epoch: 1,
            has_overflow_plane: false,
        }
    }

    fn reset(&mut self) {
        self.next.clear();
        self.has_overflow_plane = false;
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.bucket_epoch.fill(0);
            self.epoch = 1;
        }
    }

    #[inline]
    fn insert(&mut self, idx: u16, plane: [f32; 4]) {
        if !plane[0].is_finite()
            || !plane[1].is_finite()
            || !plane[2].is_finite()
            || !plane[3].is_finite()
            || plane[3].abs() > 1e12
        {
            self.has_overflow_plane = true;
            self.next.push(EMPTY_LINK);
            return;
        }
        let bx = ((f64::from(plane[0].abs()) + 0.125) * 4.0).floor() as i32;
        let by = ((f64::from(plane[1].abs()) + 0.125) * 4.0).floor() as i32;
        let bz = ((f64::from(plane[2].abs()) + 0.125) * 4.0).floor() as i32;
        let bd = ((f64::from(plane[3].abs()) + 0.25) * 2.0).floor() as i64;
        let bucket = plane_bucket(bx, by, bz, bd);
        let prev = if self.bucket_epoch[bucket] == self.epoch {
            self.bucket_head[bucket]
        } else {
            self.bucket_epoch[bucket] = self.epoch;
            EMPTY_LINK
        };
        self.next.push(prev);
        self.bucket_head[bucket] = idx;
    }
}

#[inline]
fn quantize_normal(v: f32) -> ([i32; 2], usize) {
    let s = (f64::from(v.abs()) + 0.125) * 4.0;
    let c = s.floor() as i32;
    let frac = s - f64::from(c);
    if frac < 0.001 {
        ([c, c - 1], 2)
    } else if frac > 0.999 {
        ([c, c + 1], 2)
    } else {
        ([c, c], 1)
    }
}

#[inline]
fn quantize_dist(d: f32) -> ([i64; 2], usize) {
    let s = (f64::from(d.abs()) + 0.25) * 2.0;
    let c = s.floor() as i64;
    let frac = s - c as f64;
    if frac < 0.05 {
        ([c, c - 1], 2)
    } else if frac > 0.95 {
        ([c, c + 1], 2)
    } else {
        ([c, c], 1)
    }
}

#[inline]
fn plane_bucket(bx: i32, by: i32, bz: i32, bd: i64) -> usize {
    let mut h = (bx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= (by as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= (bz as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= (bd as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    ((h ^ (h >> 32)) as usize) & PLANE_HASH_MASK
}

/// Reusable per-thread scratch workspace for `PatchCollide::generate_with_workspace`.
pub(crate) struct PatchWorkspace {
    grid_points: Vec<Vec3>,
    grid_planes: Vec<[i32; 2]>,
    facet_borders: Vec<(i32, bool)>,
    plane_hash: PlaneHash,
    plane_nx: Vec<f32>,
    plane_ny: Vec<f32>,
    plane_nz: Vec<f32>,
    plane_d: Vec<f32>,
}

impl PatchWorkspace {
    pub(crate) fn new() -> Self {
        Self {
            grid_points: vec![[0.0; 3]; MAX_GRID_SIZE * MAX_GRID_SIZE],
            grid_planes: Vec::with_capacity(256),
            facet_borders: Vec::with_capacity(32),
            plane_hash: PlaneHash::new(),
            plane_nx: Vec::with_capacity(256),
            plane_ny: Vec::with_capacity(256),
            plane_nz: Vec::with_capacity(256),
            plane_d: Vec::with_capacity(256),
        }
    }
}

struct Grid<'a> {
    width: usize,
    height: usize,
    wrap_width: bool,
    wrap_height: bool,
    points: &'a mut [Vec3],
}

impl<'a> Grid<'a> {
    fn init(storage: &'a mut [Vec3], width: usize, height: usize, points: &[Vec3]) -> Self {
        for i in 0..width {
            for j in 0..height {
                storage[i * MAX_GRID_SIZE + j] = points[j * width + i];
            }
        }
        Self {
            width,
            height,
            wrap_width: false,
            wrap_height: false,
            points: storage,
        }
    }

    #[inline]
    fn get(&self, i: usize, j: usize) -> Vec3 {
        self.points[i * MAX_GRID_SIZE + j]
    }

    #[inline]
    fn set(&mut self, i: usize, j: usize, v: Vec3) {
        self.points[i * MAX_GRID_SIZE + j] = v;
    }

    fn set_wrap_width(&mut self) {
        for i in 0..self.height {
            let a = self.get(0, i);
            let b = self.get(self.width - 1, i);
            for axis in 0..3 {
                let d = f64::from(a[axis] - b[axis]);
                if !(-WRAP_POINT_EPSILON..=WRAP_POINT_EPSILON).contains(&d) {
                    self.wrap_width = false;
                    return;
                }
            }
        }
        self.wrap_width = true;
    }

    fn subdivide_columns(&mut self, subdivisions: f32) -> Option<()> {
        let mut i = 0;
        while i + 2 < self.width {
            let mut needs_split = false;
            for j in 0..self.height {
                if needs_subdivision(
                    self.get(i, j),
                    self.get(i + 1, j),
                    self.get(i + 2, j),
                    subdivisions,
                ) {
                    needs_split = true;
                    break;
                }
            }
            if !needs_split {
                for j in 0..self.height {
                    for k in i + 2..self.width {
                        let p = self.get(k, j);
                        self.set(k - 1, j, p);
                    }
                }
                self.width -= 1;
                i += 1;
                continue;
            }
            if self.width > MAX_GRID_SIZE - 2 {
                return None;
            }
            for j in 0..self.height {
                let prev = self.get(i, j);
                let mid = self.get(i + 1, j);
                let next = self.get(i + 2, j);
                for k in (i + 2..self.width).rev() {
                    let p = self.get(k, j);
                    self.set(k + 2, j, p);
                }
                let [o1, o2, o3] = subdivide_triple(prev, mid, next);
                self.set(i + 1, j, o1);
                self.set(i + 2, j, o2);
                self.set(i + 3, j, o3);
            }
            self.width += 2;
        }
        Some(())
    }

    fn remove_degenerate_columns(&mut self) {
        let mut i = 0usize;
        while i + 1 < self.width {
            let mut degenerate = true;
            for j in 0..self.height {
                if !compare_points(self.get(i, j), self.get(i + 1, j)) {
                    degenerate = false;
                    break;
                }
            }
            if !degenerate {
                i += 1;
                continue;
            }
            for j in 0..self.height {
                for k in i + 2..self.width {
                    let p = self.get(k, j);
                    self.set(k - 1, j, p);
                }
            }
            self.width -= 1;
        }
    }

    fn transpose(&mut self) {
        if self.width > self.height {
            for i in 0..self.height {
                for j in i + 1..self.width {
                    if j < self.height {
                        let tmp = self.get(i, j);
                        let other = self.get(j, i);
                        self.set(i, j, other);
                        self.set(j, i, tmp);
                    } else {
                        let other = self.get(j, i);
                        self.set(i, j, other);
                    }
                }
            }
        } else {
            for i in 0..self.width {
                for j in i + 1..self.height {
                    if j < self.width {
                        let tmp = self.get(j, i);
                        let other = self.get(i, j);
                        self.set(j, i, other);
                        self.set(i, j, tmp);
                    } else {
                        let other = self.get(i, j);
                        self.set(j, i, other);
                    }
                }
            }
        }
        std::mem::swap(&mut self.width, &mut self.height);
        std::mem::swap(&mut self.wrap_width, &mut self.wrap_height);
    }
}

pub(crate) fn vector_normalize(v: &mut Vec3) -> f32 {
    let mut length = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if length > f32::EPSILON {
        length = f64::from(length).sqrt() as f32;
        let ilength = 1.0_f32 / length;
        v[0] *= ilength;
        v[1] *= ilength;
        v[2] *= ilength;
    }
    length
}

pub(crate) fn plane_from_points(a: Vec3, b: Vec3, c: Vec3) -> Option<[f32; 4]> {
    let d1 = sub(b, a);
    let d2 = sub(c, a);
    let mut normal = cross(d2, d1);
    if vector_normalize(&mut normal) == 0.0 {
        return None;
    }
    let dist = dot(a, normal);
    Some([normal[0], normal[1], normal[2], dist])
}

fn signbits_for_normal(normal: Vec3) -> u8 {
    u8::from(normal[0] < 0.0) | (u8::from(normal[1] < 0.0) << 1) | (u8::from(normal[2] < 0.0) << 2)
}

fn needs_subdivision(a: Vec3, b: Vec3, c: Vec3, subdivisions: f32) -> bool {
    let lmid: Vec3 = std::array::from_fn(|i| (0.5 * f64::from(a[i] + c[i])) as f32);
    let cmid: Vec3 = std::array::from_fn(|i| {
        (0.5 * (0.5 * f64::from(a[i] + b[i]) + 0.5 * f64::from(b[i] + c[i]))) as f32
    });
    let delta = sub(cmid, lmid);
    let dist = f64::from(dot(delta, delta)).sqrt() as f32;
    dist >= subdivisions
}

fn subdivide_triple(a: Vec3, b: Vec3, c: Vec3) -> [Vec3; 3] {
    let o1: Vec3 = std::array::from_fn(|i| (0.5 * f64::from(a[i] + b[i])) as f32);
    let o3: Vec3 = std::array::from_fn(|i| (0.5 * f64::from(b[i] + c[i])) as f32);
    let o2: Vec3 = std::array::from_fn(|i| (0.5 * f64::from(o1[i] + o3[i])) as f32);
    [o1, o2, o3]
}

fn compare_points(a: Vec3, b: Vec3) -> bool {
    (0..3).all(|i| {
        let d = f64::from(a[i] - b[i]);
        (-POINT_EPSILON..=POINT_EPSILON).contains(&d)
    })
}

fn plane_equal(p: &PatchPlane, plane: [f32; 4]) -> Option<bool> {
    if f64::from((p.plane[0] - plane[0]).abs()) < NORMAL_EPSILON
        && f64::from((p.plane[1] - plane[1]).abs()) < NORMAL_EPSILON
        && f64::from((p.plane[2] - plane[2]).abs()) < NORMAL_EPSILON
        && f64::from((p.plane[3] - plane[3]).abs()) < DIST_EPSILON
    {
        return Some(false);
    }
    if f64::from((p.plane[0] + plane[0]).abs()) < NORMAL_EPSILON
        && f64::from((p.plane[1] + plane[1]).abs()) < NORMAL_EPSILON
        && f64::from((p.plane[2] + plane[2]).abs()) < NORMAL_EPSILON
        && f64::from((p.plane[3] + plane[3]).abs()) < DIST_EPSILON
    {
        return Some(true);
    }
    None
}

fn snap_vector(normal: &mut Vec3) {
    for i in 0..3 {
        if f64::from((normal[i] - 1.0).abs()) < NORMAL_EPSILON {
            *normal = [0.0; 3];
            normal[i] = 1.0;
            return;
        }
        if f64::from((normal[i] + 1.0).abs()) < NORMAL_EPSILON {
            *normal = [0.0; 3];
            normal[i] = -1.0;
            return;
        }
    }
}

#[derive(Clone, Copy)]
struct Winding {
    points: [Vec3; MAX_POINTS_ON_WINDING],
    len: usize,
}

impl Winding {
    #[inline]
    fn as_slice(&self) -> &[Vec3] {
        &self.points[..self.len]
    }
}

fn base_winding_for_plane(normal: Vec3, dist: f32) -> Option<Winding> {
    let mut max = -MAP_SIZE;
    let mut major = None;
    for (i, &c) in normal.iter().enumerate() {
        let v = c.abs();
        if v > max {
            major = Some(i);
            max = v;
        }
    }
    let major = major?;
    let mut vup = [0.0_f32; 3];
    match major {
        0 | 1 => vup[2] = 1.0,
        _ => vup[0] = 1.0,
    }
    let v = dot(vup, normal);
    for i in 0..3 {
        vup[i] -= v * normal[i];
    }
    vector_normalize(&mut vup);

    let org = normal.map(|c| c * dist);
    let mut vright = cross(vup, normal);
    for i in 0..3 {
        vup[i] *= MAP_SIZE;
        vright[i] *= MAP_SIZE;
    }

    let p0 = std::array::from_fn(|i| org[i] - vright[i] + vup[i]);
    let p1 = std::array::from_fn(|i| org[i] + vright[i] + vup[i]);
    let p2 = std::array::from_fn(|i| org[i] + vright[i] - vup[i]);
    let p3 = std::array::from_fn(|i| org[i] - vright[i] - vup[i]);
    let mut points = [[0.0_f32; 3]; MAX_POINTS_ON_WINDING];
    points[0] = p0;
    points[1] = p1;
    points[2] = p2;
    points[3] = p3;
    Some(Winding { points, len: 4 })
}

fn chop_winding_in_place(winding: &mut Option<Winding>, normal: Vec3, dist: f32, epsilon: f32) {
    let Some(w) = winding.as_ref() else {
        return;
    };
    let points = w.as_slice();
    let n = points.len();
    let mut dists = [0.0_f32; MAX_POINTS_ON_WINDING + 4];
    let mut sides = [0_u8; MAX_POINTS_ON_WINDING + 4];
    let mut counts = [0_usize; 3];

    for (i, &p) in points.iter().enumerate() {
        let d = dot(p, normal) - dist;
        dists[i] = d;
        let side = if f64::from(d) + 0.0005 > f64::from(epsilon) {
            SIDE_FRONT
        } else if f64::from(d) - 0.0005 < -f64::from(epsilon) {
            SIDE_BACK
        } else {
            SIDE_ON
        };
        sides[i] = side;
        counts[side as usize] += 1;
    }
    sides[n] = sides[0];
    dists[n] = dists[0];

    if counts[SIDE_FRONT as usize] == 0 {
        *winding = None;
        return;
    }
    if counts[SIDE_BACK as usize] == 0 {
        return;
    }

    let mut out = [[0.0_f32; 3]; MAX_POINTS_ON_WINDING];
    let mut out_len = 0usize;
    for i in 0..n {
        let p1 = points[i];
        if sides[i] == SIDE_ON {
            if out_len == MAX_POINTS_ON_WINDING {
                *winding = None;
                return;
            }
            out[out_len] = p1;
            out_len += 1;
            continue;
        }
        if sides[i] == SIDE_FRONT {
            if out_len == MAX_POINTS_ON_WINDING {
                *winding = None;
                return;
            }
            out[out_len] = p1;
            out_len += 1;
        }
        if sides[i + 1] == SIDE_ON || sides[i + 1] == sides[i] {
            continue;
        }
        let p2 = points[(i + 1) % n];
        let t = dists[i] / (dists[i] - dists[i + 1]);
        let mid = std::array::from_fn(|j| {
            if normal[j] == 1.0 {
                dist
            } else if normal[j] == -1.0 {
                -dist
            } else {
                p1[j] + t * (p2[j] - p1[j])
            }
        });
        if out_len == MAX_POINTS_ON_WINDING {
            *winding = None;
            return;
        }
        out[out_len] = mid;
        out_len += 1;
    }
    let dst = winding.as_mut().unwrap();
    dst.points[..out_len].copy_from_slice(&out[..out_len]);
    dst.len = out_len;
}

fn winding_bounds(points: &[Vec3]) -> [Vec3; 2] {
    let mut mins = [99999.0_f32; 3];
    let mut maxs = [-99999.0_f32; 3];
    for &p in points {
        for j in 0..3 {
            if p[j] < mins[j] {
                mins[j] = p[j];
            }
            if p[j] > maxs[j] {
                maxs[j] = p[j];
            }
        }
    }
    [mins, maxs]
}

struct PatchBuilder<'a> {
    planes: Vec<PatchPlane>,
    plane_hash: &'a mut PlaneHash,
    plane_nx: &'a mut Vec<f32>,
    plane_ny: &'a mut Vec<f32>,
    plane_nz: &'a mut Vec<f32>,
    plane_d: &'a mut Vec<f32>,
}

impl<'a> PatchBuilder<'a> {
    fn new(
        plane_hash: &'a mut PlaneHash,
        plane_nx: &'a mut Vec<f32>,
        plane_ny: &'a mut Vec<f32>,
        plane_nz: &'a mut Vec<f32>,
        plane_d: &'a mut Vec<f32>,
    ) -> Self {
        plane_hash.reset();
        plane_nx.clear();
        plane_ny.clear();
        plane_nz.clear();
        plane_d.clear();
        Self {
            planes: Vec::new(),
            plane_hash,
            plane_nx,
            plane_ny,
            plane_nz,
            plane_d,
        }
    }

    #[inline]
    fn push_plane(&mut self, plane: [f32; 4]) -> Option<i32> {
        if self.planes.len() >= MAX_PATCH_PLANES {
            return None;
        }
        let idx = self.planes.len();
        self.planes.push(PatchPlane {
            plane,
            signbits: signbits_for_normal([plane[0], plane[1], plane[2]]),
        });
        self.plane_nx.push(plane[0]);
        self.plane_ny.push(plane[1]);
        self.plane_nz.push(plane[2]);
        self.plane_d.push(plane[3]);
        self.plane_hash.insert(idx as u16, plane);
        Some(idx as i32)
    }

    fn find_plane(&mut self, p1: Vec3, p2: Vec3, p3: Vec3) -> Option<i32> {
        let Some(plane) = plane_from_points(p1, p2, p3) else {
            return Some(-1);
        };
        let pn = [plane[0], plane[1], plane[2]];
        let len = self.planes.len();
        let nx = &self.plane_nx[..len];
        let ny = &self.plane_ny[..len];
        let nz = &self.plane_nz[..len];
        let pd = &self.plane_d[..len];

        const FILTER_EPS: f32 = 0.100001;
        let chunks = len / 4;
        let mut base = 0;
        for _ in 0..chunks {
            let mut mask = 0u8;
            for lane in 0..4 {
                let i = base + lane;
                let dp = pn[0] * nx[i] + pn[1] * ny[i] + pn[2] * nz[i];
                let d1 = p1[0] * nx[i] + p1[1] * ny[i] + p1[2] * nz[i] - pd[i];
                if dp >= 0.0 && d1.abs() <= FILTER_EPS {
                    mask |= 1u8 << lane;
                }
            }
            if mask != 0 {
                for lane in 0..4 {
                    if mask & (1u8 << lane) != 0 {
                        let i = base + lane;
                        let en = [nx[i], ny[i], nz[i]];
                        let d = pd[i];
                        let d1 = f64::from(dot(p1, en) - d);
                        if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d1) {
                            continue;
                        }
                        let d2 = f64::from(dot(p2, en) - d);
                        if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d2) {
                            continue;
                        }
                        let d3 = f64::from(dot(p3, en) - d);
                        if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d3) {
                            continue;
                        }
                        return Some(i as i32);
                    }
                }
            }
            base += 4;
        }
        for i in base..len {
            let en = [nx[i], ny[i], nz[i]];
            if dot(pn, en) < 0.0 {
                continue;
            }
            let d = pd[i];
            let d1 = f64::from(dot(p1, en) - d);
            if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d1) {
                continue;
            }
            let d2 = f64::from(dot(p2, en) - d);
            if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d2) {
                continue;
            }
            let d3 = f64::from(dot(p3, en) - d);
            if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d3) {
                continue;
            }
            return Some(i as i32);
        }
        self.push_plane(plane)
    }

    fn find_plane2(&mut self, plane: [f32; 4]) -> Option<(i32, bool)> {
        if self.planes.len() < 16
            || self.plane_hash.has_overflow_plane
            || !plane[0].is_finite()
            || !plane[1].is_finite()
            || !plane[2].is_finite()
            || !plane[3].is_finite()
            || plane[3].abs() > 1e12
        {
            for (i, existing) in self.planes.iter().enumerate() {
                if let Some(flipped) = plane_equal(existing, plane) {
                    return Some((i as i32, flipped));
                }
            }
            let idx = self.push_plane(plane)?;
            return Some((idx, false));
        }

        let (xs, x_len) = quantize_normal(plane[0]);
        let (ys, y_len) = quantize_normal(plane[1]);
        let (zs, z_len) = quantize_normal(plane[2]);
        let (ds, d_len) = quantize_dist(plane[3]);

        let mut best: Option<(usize, bool)> = None;
        let epoch = self.plane_hash.epoch;
        for &bx in &xs[..x_len] {
            for &by in &ys[..y_len] {
                for &bz in &zs[..z_len] {
                    for &bd in &ds[..d_len] {
                        let bucket = plane_bucket(bx, by, bz, bd);
                        if self.plane_hash.bucket_epoch[bucket] != epoch {
                            continue;
                        }
                        let mut cur = self.plane_hash.bucket_head[bucket];
                        while cur != EMPTY_LINK {
                            let idx = cur as usize;
                            if best.is_none_or(|(b, _)| idx < b)
                                && let Some(flipped) = plane_equal(&self.planes[idx], plane)
                            {
                                best = Some((idx, flipped));
                            }
                            cur = self.plane_hash.next[idx];
                        }
                    }
                }
            }
        }
        if let Some((idx, flipped)) = best {
            return Some((idx as i32, flipped));
        }
        let idx = self.push_plane(plane)?;
        Some((idx, false))
    }

    fn point_on_plane_side(&self, p: Vec3, plane_num: i32) -> u8 {
        if plane_num < 0 {
            return SIDE_ON;
        }
        let plane = self.planes[plane_num as usize].plane;
        let d = f64::from(dot(p, [plane[0], plane[1], plane[2]]) - plane[3]);
        if d > PLANE_TRI_EPSILON {
            SIDE_FRONT
        } else if d < -PLANE_TRI_EPSILON {
            SIDE_BACK
        } else {
            SIDE_ON
        }
    }

    fn edge_plane_num(
        &mut self,
        grid: &Grid<'_>,
        grid_planes: &[[i32; 2]],
        stride: usize,
        i: usize,
        j: usize,
        k: usize,
    ) -> Option<i32> {
        let gp = |tri: usize| {
            let cell = grid_planes[i * stride + j];
            if cell[tri] != -1 {
                cell[tri]
            } else {
                cell[1 - tri]
            }
        };
        let (p1, p2, tri, swap) = match k {
            0 => (grid.get(i, j), grid.get(i + 1, j), 0, false),
            2 => (grid.get(i, j + 1), grid.get(i + 1, j + 1), 1, true),
            3 => (grid.get(i, j), grid.get(i, j + 1), 1, true),
            1 => (grid.get(i + 1, j), grid.get(i + 1, j + 1), 0, false),
            4 => (grid.get(i + 1, j + 1), grid.get(i, j), 0, false),
            _ => (grid.get(i, j), grid.get(i + 1, j + 1), 1, false),
        };
        let p = gp(tri);
        if p == -1 {
            return Some(-1);
        }
        let n = self.planes[p as usize].plane;
        let up = std::array::from_fn(|a| p1[a] + 4.0 * n[a]);
        if swap {
            self.find_plane(p2, p1, up)
        } else {
            self.find_plane(p1, p2, up)
        }
    }

    fn set_border_inward(
        &self,
        borders: &mut [(i32, bool)],
        grid: &Grid<'_>,
        i: usize,
        j: usize,
        which: i32,
    ) {
        let pts: &[Vec3] = match which {
            -1 => &[
                grid.get(i, j),
                grid.get(i + 1, j),
                grid.get(i + 1, j + 1),
                grid.get(i, j + 1),
            ],
            0 => &[grid.get(i, j), grid.get(i + 1, j), grid.get(i + 1, j + 1)],
            _ => &[grid.get(i + 1, j + 1), grid.get(i, j + 1), grid.get(i, j)],
        };
        for (bp, inward) in borders {
            let mut front = 0;
            let mut back = 0;
            for &p in pts {
                match self.point_on_plane_side(p, *bp) {
                    SIDE_FRONT => front += 1,
                    SIDE_BACK => back += 1,
                    _ => {}
                }
            }
            if front > 0 && back == 0 {
                *inward = true;
            } else if back > 0 && front == 0 {
                *inward = false;
            } else if front == 0 && back == 0 {
                *bp = -1;
            } else {
                *inward = false;
            }
        }
    }

    fn validate_facet(
        &self,
        surface_plane: i32,
        borders: &[(i32, bool)],
    ) -> Option<(Winding, [Vec3; 2])> {
        if surface_plane < 0 {
            return None;
        }
        let sp = self.planes[surface_plane as usize].plane;
        let mut w = base_winding_for_plane([sp[0], sp[1], sp[2]], sp[3]);
        for &(bp, inward) in borders {
            if w.is_none() {
                break;
            }
            if bp < 0 {
                return None;
            }
            let p = self.planes[bp as usize].plane;
            let (n, d) = if inward {
                ([p[0], p[1], p[2]], p[3])
            } else {
                ([-p[0], -p[1], -p[2]], -p[3])
            };
            chop_winding_in_place(&mut w, n, d, 0.1);
        }
        let w = w?;
        let bounds = winding_bounds(w.as_slice());
        if (0..3).all(|j| bounds[1][j] - bounds[0][j] <= MAP_SIZE) {
            Some((w, bounds))
        } else {
            None
        }
    }

    fn add_facet_bevels(
        &mut self,
        surface_plane: i32,
        borders: &mut Vec<(i32, bool)>,
        precomputed: Option<(Winding, [Vec3; 2])>,
    ) -> Option<()> {
        let (w, [mins, maxs]) = if let Some(pair) = precomputed {
            pair
        } else {
            let sp = self.planes[surface_plane as usize].plane;
            let mut w = base_winding_for_plane([sp[0], sp[1], sp[2]], sp[3]);
            for &(bp, inward) in borders.iter() {
                if w.is_none() {
                    break;
                }
                if bp == surface_plane {
                    continue;
                }
                let p = self.planes[bp as usize].plane;
                let (n, d) = if inward {
                    ([p[0], p[1], p[2]], p[3])
                } else {
                    ([-p[0], -p[1], -p[2]], -p[3])
                };
                chop_winding_in_place(&mut w, n, d, 0.1);
            }
            let Some(w) = w else {
                return Some(());
            };
            let bounds = winding_bounds(w.as_slice());
            (w, bounds)
        };
        let w_pts = w.as_slice();

        // Axial planes.
        for axis in 0..3 {
            for dir in [-1.0_f32, 1.0] {
                let mut plane = [0.0_f32; 4];
                plane[axis] = dir;
                plane[3] = if dir == 1.0 { maxs[axis] } else { -mins[axis] };
                if plane_equal(&self.planes[surface_plane as usize], plane).is_some() {
                    continue;
                }
                if borders
                    .iter()
                    .any(|&(bp, _)| plane_equal(&self.planes[bp as usize], plane).is_some())
                {
                    continue;
                }
                let (bp, flipped) = self.find_plane2(plane)?;
                borders.push((bp, flipped));
            }
        }

        // Edge bevels for non-axial edges.
        for j in 0..w_pts.len() {
            let k = (j + 1) % w_pts.len();
            let mut vec = sub(w_pts[j], w_pts[k]);
            if vector_normalize(&mut vec) < 0.5 {
                continue;
            }
            snap_vector(&mut vec);
            if vec.iter().any(|&c| c == -1.0 || c == 1.0) {
                continue;
            }
            for axis in 0..3 {
                for dir in [-1.0_f32, 1.0] {
                    let mut vec2 = [0.0_f32; 3];
                    vec2[axis] = dir;
                    let mut n = cross(vec, vec2);
                    if vector_normalize(&mut n) < 0.5 {
                        continue;
                    }
                    let d = dot(w_pts[j], n);
                    let plane = [n[0], n[1], n[2], d];
                    if w_pts.iter().any(|&p| f64::from(dot(p, n) - d) > 0.1) {
                        continue;
                    }
                    if plane_equal(&self.planes[surface_plane as usize], plane).is_some() {
                        continue;
                    }
                    if borders
                        .iter()
                        .any(|&(bp, _)| plane_equal(&self.planes[bp as usize], plane).is_some())
                    {
                        continue;
                    }
                    let (bp, flipped) = self.find_plane2(plane)?;
                    let mut w2 = Some(w);
                    let p = self.planes[bp as usize].plane;
                    let (cn, cd) = if flipped {
                        ([p[0], p[1], p[2]], p[3])
                    } else {
                        ([-p[0], -p[1], -p[2]], -p[3])
                    };
                    chop_winding_in_place(&mut w2, cn, cd, 0.1);
                    if w2.is_none() {
                        continue;
                    }
                    borders.push((bp, flipped));
                }
            }
        }

        // Add opposite surface plane (always last border; trace ignores hits on it).
        borders.push((surface_plane, true));
        Some(())
    }
}

impl PatchCollide {
    #[allow(dead_code)]
    pub(crate) fn generate(
        width: usize,
        height: usize,
        points: &[Vec3],
        subdivisions: f32,
    ) -> Option<Self> {
        let mut ws = PatchWorkspace::new();
        Self::generate_with_workspace(width, height, points, subdivisions, &mut ws)
    }

    pub(crate) fn generate_with_workspace(
        width: usize,
        height: usize,
        points: &[Vec3],
        subdivisions: f32,
        ws: &mut PatchWorkspace,
    ) -> Option<Self> {
        if !(3..=MAX_GRID_SIZE).contains(&width)
            || !(3..=MAX_GRID_SIZE).contains(&height)
            || width.is_multiple_of(2)
            || height.is_multiple_of(2)
            || width * height != points.len()
            || points.len() > 1024
            || !subdivisions.is_finite()
            || subdivisions <= 0.0
            || points.iter().flatten().any(|x| !x.is_finite())
        {
            return None;
        }

        let mut grid = Grid::init(&mut ws.grid_points, width, height, points);
        grid.set_wrap_width();
        grid.subdivide_columns(subdivisions)?;
        grid.remove_degenerate_columns();

        grid.transpose();

        grid.set_wrap_width();
        grid.subdivide_columns(subdivisions)?;
        grid.remove_degenerate_columns();

        let mut bounds = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
        for i in 0..grid.width {
            for j in 0..grid.height {
                let p = grid.get(i, j);
                for a in 0..3 {
                    if p[a] < bounds[0][a] {
                        bounds[0][a] = p[a];
                    }
                    if p[a] > bounds[1][a] {
                        bounds[1][a] = p[a];
                    }
                }
            }
        }
        bounds[0] = bounds[0].map(|v| v - 1.0);
        bounds[1] = bounds[1].map(|v| v + 1.0);

        let mut builder = PatchBuilder::new(
            &mut ws.plane_hash,
            &mut ws.plane_nx,
            &mut ws.plane_ny,
            &mut ws.plane_nz,
            &mut ws.plane_d,
        );
        let stride = grid.height;
        ws.grid_planes.clear();
        ws.grid_planes.resize(grid.width * stride, [-1_i32; 2]);
        let grid_planes = &mut ws.grid_planes;
        for i in 0..grid.width.saturating_sub(1) {
            for j in 0..grid.height.saturating_sub(1) {
                grid_planes[i * stride + j][0] = builder.find_plane(
                    grid.get(i, j),
                    grid.get(i + 1, j),
                    grid.get(i + 1, j + 1),
                )?;
                grid_planes[i * stride + j][1] = builder.find_plane(
                    grid.get(i + 1, j + 1),
                    grid.get(i, j + 1),
                    grid.get(i, j),
                )?;
            }
        }

        let mut facets = Vec::new();
        let mut flat_borders = Vec::new();
        let facet_borders = &mut ws.facet_borders;
        for i in 0..grid.width.saturating_sub(1) {
            for j in 0..grid.height.saturating_sub(1) {
                let cell = grid_planes[i * stride + j];

                let mut top = if j > 0 {
                    grid_planes[i * stride + (j - 1)][1]
                } else if grid.wrap_height && grid.height >= 2 {
                    grid_planes[i * stride + (grid.height - 2)][1]
                } else {
                    -1
                };
                if top == -1 || top == cell[0] {
                    top = builder.edge_plane_num(&grid, grid_planes, stride, i, j, 0)?;
                }

                let mut bottom = if j + 2 < grid.height {
                    grid_planes[i * stride + (j + 1)][0]
                } else if grid.wrap_height {
                    grid_planes[i * stride][0]
                } else {
                    -1
                };
                if bottom == -1 || bottom == cell[1] {
                    bottom = builder.edge_plane_num(&grid, grid_planes, stride, i, j, 2)?;
                }

                let mut left = if i > 0 {
                    grid_planes[(i - 1) * stride + j][0]
                } else if grid.wrap_width && grid.width >= 2 {
                    grid_planes[(grid.width - 2) * stride + j][0]
                } else {
                    -1
                };
                if left == -1 || left == cell[1] {
                    left = builder.edge_plane_num(&grid, grid_planes, stride, i, j, 3)?;
                }

                let mut right = if i + 2 < grid.width {
                    grid_planes[(i + 1) * stride + j][1]
                } else if grid.wrap_width {
                    grid_planes[j][1]
                } else {
                    -1
                };
                if right == -1 || right == cell[0] {
                    right = builder.edge_plane_num(&grid, grid_planes, stride, i, j, 1)?;
                }

                let mut emit = |builder: &mut PatchBuilder<'_>,
                                surface_plane: i32,
                                initial_borders: &[(i32, bool)],
                                which: i32|
                 -> Option<()> {
                    if facets.len() >= MAX_FACETS {
                        return None;
                    }
                    facet_borders.clear();
                    facet_borders.extend_from_slice(initial_borders);
                    builder.set_border_inward(facet_borders, &grid, i, j, which);
                    if let Some((w, wbounds)) = builder.validate_facet(surface_plane, facet_borders)
                    {
                        let has_surface_border =
                            facet_borders.iter().any(|&(bp, _)| bp == surface_plane);
                        builder.add_facet_bevels(
                            surface_plane,
                            facet_borders,
                            (!has_surface_border).then_some((w, wbounds)),
                        )?;
                        let start = flat_borders.len() as u32;
                        for &(bp, inward) in facet_borders.iter() {
                            flat_borders.push((bp as u16, inward));
                        }
                        let end = flat_borders.len() as u32;
                        facets.push(PatchFacet {
                            surface_plane: surface_plane as u16,
                            borders: start..end,
                        });
                    }
                    Some(())
                };

                if cell[0] == cell[1] {
                    if cell[0] == -1 {
                        continue;
                    }
                    emit(
                        &mut builder,
                        cell[0],
                        &[(top, false), (right, false), (bottom, false), (left, false)],
                        -1,
                    )?;
                } else {
                    let mut diag0 = cell[1];
                    if diag0 == -1 {
                        diag0 = bottom;
                        if diag0 == -1 {
                            diag0 = builder.edge_plane_num(&grid, grid_planes, stride, i, j, 4)?;
                        }
                    }
                    emit(
                        &mut builder,
                        cell[0],
                        &[(top, false), (right, false), (diag0, false)],
                        0,
                    )?;

                    let mut diag1 = cell[0];
                    if diag1 == -1 {
                        diag1 = top;
                        if diag1 == -1 {
                            diag1 = builder.edge_plane_num(&grid, grid_planes, stride, i, j, 5)?;
                        }
                    }
                    emit(
                        &mut builder,
                        cell[1],
                        &[(bottom, false), (left, false), (diag1, false)],
                        1,
                    )?;
                }
            }
        }

        Some(Self {
            bounds,
            planes: builder.planes,
            facets,
            borders: flat_borders,
        })
    }

    pub(crate) fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        offsets: &[Vec3; 8],
        sweep_bounds: [Vec3; 2],
        is_point: bool,
        result: &mut TraceResult,
    ) {
        if crate::patch_bounds_reject(sweep_bounds, self.bounds) {
            return;
        }
        if is_point {
            self.trace_point(start, end, offsets, result);
            return;
        }
        for facet in &self.facets {
            let mut enter_frac = -1.0_f32;
            let mut leave_frac = 1.0_f32;
            let mut hitnum = -1_i32;
            let mut bestplane = [0.0_f32; 4];

            let sp = self.planes[facet.surface_plane as usize];
            let mut plane = sp.plane;
            plane[3] -= dot(
                offsets[sp.signbits as usize],
                [plane[0], plane[1], plane[2]],
            );

            let mut hit = false;
            if !check_facet_plane(
                plane,
                start,
                end,
                &mut enter_frac,
                &mut leave_frac,
                &mut hit,
            ) {
                continue;
            }
            if hit {
                bestplane = plane;
            }

            let borders = &self.borders[facet.borders.start as usize..facet.borders.end as usize];
            let mut rejected = false;
            for (j, &(bp, inward)) in borders.iter().enumerate() {
                let pp = self.planes[bp as usize];
                let mut plane = if inward {
                    [-pp.plane[0], -pp.plane[1], -pp.plane[2], -pp.plane[3]]
                } else {
                    pp.plane
                };
                let offset = dot(
                    offsets[pp.signbits as usize],
                    [plane[0], plane[1], plane[2]],
                );
                plane[3] += offset.abs();

                if !check_facet_plane(
                    plane,
                    start,
                    end,
                    &mut enter_frac,
                    &mut leave_frac,
                    &mut hit,
                ) {
                    rejected = true;
                    break;
                }
                if hit {
                    hitnum = j as i32;
                    bestplane = plane;
                }
            }
            if rejected {
                continue;
            }
            // Never clip against the back side (always the final border plane).
            if hitnum == borders.len() as i32 - 1 {
                continue;
            }
            if enter_frac <= leave_frac && enter_frac >= 0.0 && enter_frac < result.fraction {
                result.fraction = enter_frac;
                result.plane.normal = [bestplane[0], bestplane[1], bestplane[2]];
                result.plane.dist = bestplane[3];
            }
        }
    }

    fn trace_point(&self, start: Vec3, end: Vec3, offsets: &[Vec3; 8], result: &mut TraceResult) {
        let count = self.planes.len();
        if count == 0 || self.facets.is_empty() {
            return;
        }
        if count <= 256 {
            let mut stack_front = [false; 256];
            let mut stack_inter = [0.0_f32; 256];
            self.trace_point_with_scratch(
                start,
                end,
                offsets,
                result,
                &mut stack_front[..count],
                &mut stack_inter[..count],
            );
        } else {
            PATCH_TRACE_SCRATCH.with_borrow_mut(|scratch| {
                if scratch.front.len() < count {
                    scratch.front.resize(count, false);
                }
                if scratch.inter.len() < count {
                    scratch.inter.resize(count, 0.0);
                }
                self.trace_point_with_scratch(
                    start,
                    end,
                    offsets,
                    result,
                    &mut scratch.front[..count],
                    &mut scratch.inter[..count],
                );
            });
        }
    }

    fn trace_point_with_scratch(
        &self,
        start: Vec3,
        end: Vec3,
        offsets: &[Vec3; 8],
        result: &mut TraceResult,
        front_facing: &mut [bool],
        intersection: &mut [f32],
    ) {
        for (i, pp) in self.planes.iter().enumerate() {
            let n = [pp.plane[0], pp.plane[1], pp.plane[2]];
            let offset = dot(offsets[pp.signbits as usize], n);
            let d1 = dot(start, n) - pp.plane[3] + offset;
            let d2 = dot(end, n) - pp.plane[3] + offset;
            front_facing[i] = d1 > 0.0;
            if d1 == d2 {
                intersection[i] = 99999.0;
            } else {
                let t = d1 / (d1 - d2);
                intersection[i] = if t <= 0.0 { 99999.0 } else { t };
            }
        }

        for facet in &self.facets {
            let sp = facet.surface_plane as usize;
            if !front_facing[sp] {
                continue;
            }
            let intersect = intersection[sp];
            if intersect < 0.0 || intersect > result.fraction {
                continue;
            }
            let borders = &self.borders[facet.borders.start as usize..facet.borders.end as usize];
            let mut inside = true;
            for &(bp, inward) in borders {
                let k = bp as usize;
                if front_facing[k] != inward {
                    if intersection[k] > intersect {
                        inside = false;
                        break;
                    }
                } else if intersection[k] < intersect {
                    inside = false;
                    break;
                }
            }
            if inside {
                let pp = self.planes[sp];
                let n = [pp.plane[0], pp.plane[1], pp.plane[2]];
                let offset = dot(offsets[pp.signbits as usize], n);
                let d1 = dot(start, n) - pp.plane[3] + offset;
                let d2 = dot(end, n) - pp.plane[3] + offset;
                let frac = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / f64::from(d1 - d2)) as f32;
                result.fraction = frac.max(0.0);
                result.plane.normal = n;
                result.plane.dist = pp.plane[3];
            }
        }
    }

    pub(crate) fn position_test(
        &self,
        start: Vec3,
        offsets: &[Vec3; 8],
        sweep_bounds: [Vec3; 2],
    ) -> bool {
        if (0..3).any(|i| {
            sweep_bounds[0][i] > self.bounds[1][i] || sweep_bounds[1][i] < self.bounds[0][i]
        }) {
            return false;
        }
        let count = self.planes.len();
        if count == 0 || self.facets.is_empty() {
            return false;
        }
        if count <= 256 {
            let mut stack_cross = [0_u8; 256];
            self.position_test_with_scratch(start, offsets, &mut stack_cross[..count])
        } else {
            PATCH_TRACE_SCRATCH.with_borrow_mut(|scratch| {
                if scratch.cross.len() < count {
                    scratch.cross.resize(count, 0);
                }
                self.position_test_with_scratch(start, offsets, &mut scratch.cross[..count])
            })
        }
    }

    fn position_test_with_scratch(
        &self,
        start: Vec3,
        offsets: &[Vec3; 8],
        cross: &mut [u8],
    ) -> bool {
        for (i, pp) in self.planes.iter().enumerate() {
            let n = [pp.plane[0], pp.plane[1], pp.plane[2]];
            let offset = dot(offsets[pp.signbits as usize], n).abs();
            let d = dot(start, n) - pp.plane[3];
            cross[i] = if -offset > d {
                0
            } else if offset < d {
                1
            } else {
                2
            };
        }

        for facet in &self.facets {
            if cross[facet.surface_plane as usize] != 2 {
                continue;
            }
            let borders = &self.borders[facet.borders.start as usize..facet.borders.end as usize];
            if borders.iter().all(|&(bp, inward)| {
                cross[bp as usize] == 2 || cross[bp as usize] == u8::from(inward)
            }) {
                return true;
            }
        }
        false
    }
}

fn check_facet_plane(
    plane: [f32; 4],
    start: Vec3,
    end: Vec3,
    enter_frac: &mut f32,
    leave_frac: &mut f32,
    hit: &mut bool,
) -> bool {
    *hit = false;
    let n = [plane[0], plane[1], plane[2]];
    let d1 = dot(start, n) - plane[3];
    let d2 = dot(end, n) - plane[3];

    if d1 > 0.0 && (f64::from(d2) >= SURFACE_CLIP_EPSILON || d2 >= d1) {
        return false;
    }
    if d1 <= 0.0 && d2 <= 0.0 {
        return true;
    }
    if d1 > d2 {
        let mut f = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / f64::from(d1 - d2)) as f32;
        if f < 0.0 {
            f = 0.0;
        }
        if f > *enter_frac {
            *enter_frac = f;
            *hit = true;
        }
    } else {
        let mut f = ((f64::from(d1) + SURFACE_CLIP_EPSILON) / f64::from(d1 - d2)) as f32;
        if f > 1.0 {
            f = 1.0;
        }
        if f < *leave_frac {
            *leave_frac = f;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_hash_matches_linear_scan_including_boundaries() {
        let mut ws = PatchWorkspace::new();
        let mut builder = PatchBuilder::new(
            &mut ws.plane_hash,
            &mut ws.plane_nx,
            &mut ws.plane_ny,
            &mut ws.plane_nz,
            &mut ws.plane_d,
        );
        let mut linear: Vec<PatchPlane> = Vec::new();
        fn check_plane2(
            builder: &mut PatchBuilder<'_>,
            linear: &mut Vec<PatchPlane>,
            plane: [f32; 4],
        ) {
            let expected = linear
                .iter()
                .enumerate()
                .find_map(|(i, p)| plane_equal(p, plane).map(|f| (i as i32, f)))
                .unwrap_or_else(|| {
                    let idx = linear.len() as i32;
                    linear.push(PatchPlane {
                        plane,
                        signbits: signbits_for_normal([plane[0], plane[1], plane[2]]),
                    });
                    (idx, false)
                });
            let actual = builder.find_plane2(plane).unwrap();
            assert_eq!(actual, expected, "mismatch for plane {plane:?}");
        }

        // Insert > 16 base planes so the spatial hash path activates, including boundary values.
        for i in 0..64 {
            let angle = (i as f32) * 0.19;
            let mut n = [angle.cos(), angle.sin(), ((i % 7) as f32 - 3.0) * 0.125];
            vector_normalize(&mut n);
            let d = (i as f32) * 0.25 - 4.0;
            check_plane2(&mut builder, &mut linear, [n[0], n[1], n[2], d]);
        }

        // Explicitly straddle normal quantization boundary (0.125) and dist boundary (0.25).
        let boundary_n = {
            let mut n = [0.12497_f32, 0.37502_f32, 0.91855_f32];
            vector_normalize(&mut n);
            n
        };
        check_plane2(
            &mut builder,
            &mut linear,
            [boundary_n[0], boundary_n[1], boundary_n[2], 0.249],
        );
        check_plane2(
            &mut builder,
            &mut linear,
            [
                boundary_n[0] + 0.00004,
                boundary_n[1] - 0.00004,
                boundary_n[2],
                0.255,
            ],
        );
        check_plane2(
            &mut builder,
            &mut linear,
            [
                -(boundary_n[0] + 0.00004),
                -(boundary_n[1] - 0.00004),
                -boundary_n[2],
                -0.255,
            ],
        );

        // Query flipped and slightly perturbed variants of every inserted plane.
        let snapshot: Vec<[f32; 4]> = linear.iter().map(|p| p.plane).collect();
        for p in snapshot {
            check_plane2(&mut builder, &mut linear, [p[0], p[1], p[2], p[3] + 0.015]);
            check_plane2(
                &mut builder,
                &mut linear,
                [-p[0], -p[1], -p[2], -(p[3] - 0.015)],
            );
        }
    }

    #[test]
    fn workspace_reuse_matches_fresh_generation() {
        let mut arch = Vec::new();
        for y in 0..5 {
            for x in 0..5 {
                let xf = x as f32 * 32.0;
                let yf = y as f32 * 32.0;
                let zf = if x == 2 { 48.0 } else { (x % 2) as f32 * 24.0 };
                arch.push([xf, yf, zf]);
            }
        }
        let mut tube = Vec::new();
        for y in 0..3 {
            for x in 0..9 {
                let theta = (x % 8) as f32 * std::f32::consts::FRAC_PI_4;
                tube.push([theta.cos() * 40.0, theta.sin() * 40.0, y as f32 * 32.0]);
            }
        }

        let fresh_arch = PatchCollide::generate(5, 5, &arch, 16.0).unwrap();
        let fresh_tube = PatchCollide::generate(9, 3, &tube, 16.0).unwrap();

        let mut ws = PatchWorkspace::new();
        // Force epoch wraparound right across patch builds.
        ws.plane_hash.epoch = u16::MAX;
        let reused_arch =
            PatchCollide::generate_with_workspace(5, 5, &arch, 16.0, &mut ws).unwrap();
        let reused_tube =
            PatchCollide::generate_with_workspace(9, 3, &tube, 16.0, &mut ws).unwrap();

        assert_eq!(reused_arch, fresh_arch);
        assert_eq!(reused_tube, fresh_tube);
    }
}
