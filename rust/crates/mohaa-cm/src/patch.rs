//! Exact Quake III / OpenMoHAA quadratic Bezier patch collision (`cm_patch.c`).

use crate::facets::{cross, sub};
use crate::{SURFACE_CLIP_EPSILON, TraceResult, Vec3, dot};
use std::ops::Range;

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

#[derive(Clone, Copy, Debug)]
struct PatchPlane {
    plane: [f32; 4],
    signbits: u8,
}

#[derive(Clone, Debug)]
struct PatchFacet {
    surface_plane: u16,
    borders: Range<u32>,
}

#[derive(Debug)]
pub(crate) struct PatchCollide {
    bounds: [Vec3; 2],
    planes: Vec<PatchPlane>,
    facets: Vec<PatchFacet>,
    borders: Vec<(u16, bool)>,
}

struct Grid {
    width: usize,
    height: usize,
    wrap_width: bool,
    wrap_height: bool,
    points: Vec<Vec3>, // [i * MAX_GRID_SIZE + j] -> stored densely as [i * stride + j] or Vec<Vec<Vec3>>
}

impl Grid {
    fn new(width: usize, height: usize, points: &[Vec3]) -> Self {
        let mut grid = vec![[0.0; 3]; MAX_GRID_SIZE * MAX_GRID_SIZE];
        for i in 0..width {
            for j in 0..height {
                grid[i * MAX_GRID_SIZE + j] = points[j * width + i];
            }
        }
        Self {
            width,
            height,
            wrap_width: false,
            wrap_height: false,
            points: grid,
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

fn base_winding_for_plane(normal: Vec3, dist: f32) -> Option<Vec<Vec3>> {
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
    Some(vec![p0, p1, p2, p3])
}

fn chop_winding_in_place(winding: &mut Option<Vec<Vec3>>, normal: Vec3, dist: f32, epsilon: f32) {
    let Some(points) = winding.as_ref() else {
        return;
    };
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

    let mut out = Vec::with_capacity(n + 4);
    for i in 0..n {
        let p1 = points[i];
        if sides[i] == SIDE_ON {
            out.push(p1);
            continue;
        }
        if sides[i] == SIDE_FRONT {
            out.push(p1);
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
        out.push(mid);
    }
    if out.len() > MAX_POINTS_ON_WINDING {
        *winding = None;
        return;
    }
    *winding = Some(out);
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

struct BuildFacet {
    surface_plane: i32,
    borders: Vec<(i32, bool)>,
}

struct PatchBuilder {
    planes: Vec<PatchPlane>,
}

impl PatchBuilder {
    fn find_plane(&mut self, p1: Vec3, p2: Vec3, p3: Vec3) -> Option<i32> {
        let Some(plane) = plane_from_points(p1, p2, p3) else {
            return Some(-1);
        };
        let pn = [plane[0], plane[1], plane[2]];
        for (i, existing) in self.planes.iter().enumerate() {
            let en = [existing.plane[0], existing.plane[1], existing.plane[2]];
            if dot(pn, en) < 0.0 {
                continue;
            }
            let d1 = f64::from(dot(p1, en) - existing.plane[3]);
            if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d1) {
                continue;
            }
            let d2 = f64::from(dot(p2, en) - existing.plane[3]);
            if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d2) {
                continue;
            }
            let d3 = f64::from(dot(p3, en) - existing.plane[3]);
            if !(-PLANE_TRI_EPSILON..=PLANE_TRI_EPSILON).contains(&d3) {
                continue;
            }
            return Some(i as i32);
        }
        if self.planes.len() >= MAX_PATCH_PLANES {
            return None;
        }
        let idx = self.planes.len() as i32;
        self.planes.push(PatchPlane {
            plane,
            signbits: signbits_for_normal(pn),
        });
        Some(idx)
    }

    fn find_plane2(&mut self, plane: [f32; 4]) -> Option<(i32, bool)> {
        for (i, existing) in self.planes.iter().enumerate() {
            if let Some(flipped) = plane_equal(existing, plane) {
                return Some((i as i32, flipped));
            }
        }
        if self.planes.len() >= MAX_PATCH_PLANES {
            return None;
        }
        let idx = self.planes.len() as i32;
        self.planes.push(PatchPlane {
            plane,
            signbits: signbits_for_normal([plane[0], plane[1], plane[2]]),
        });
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
        grid: &Grid,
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
        facet: &mut BuildFacet,
        grid: &Grid,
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
        for (bp, inward) in &mut facet.borders {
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

    fn validate_facet(&self, facet: &BuildFacet) -> bool {
        if facet.surface_plane < 0 {
            return false;
        }
        let sp = self.planes[facet.surface_plane as usize].plane;
        let mut w = base_winding_for_plane([sp[0], sp[1], sp[2]], sp[3]);
        for &(bp, inward) in &facet.borders {
            if w.is_none() {
                break;
            }
            if bp < 0 {
                return false;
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
            return false;
        };
        let [mins, maxs] = winding_bounds(&w);
        (0..3).all(|j| maxs[j] - mins[j] <= MAP_SIZE)
    }

    fn add_facet_bevels(&mut self, facet: &mut BuildFacet) -> Option<()> {
        let sp = self.planes[facet.surface_plane as usize].plane;
        let mut w = base_winding_for_plane([sp[0], sp[1], sp[2]], sp[3]);
        for &(bp, inward) in &facet.borders {
            if w.is_none() {
                break;
            }
            if bp == facet.surface_plane {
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
        let [mins, maxs] = winding_bounds(&w);

        // Axial planes.
        for axis in 0..3 {
            for dir in [-1.0_f32, 1.0] {
                let mut plane = [0.0_f32; 4];
                plane[axis] = dir;
                plane[3] = if dir == 1.0 { maxs[axis] } else { -mins[axis] };
                if plane_equal(&self.planes[facet.surface_plane as usize], plane).is_some() {
                    continue;
                }
                if facet
                    .borders
                    .iter()
                    .any(|&(bp, _)| plane_equal(&self.planes[bp as usize], plane).is_some())
                {
                    continue;
                }
                let (bp, flipped) = self.find_plane2(plane)?;
                facet.borders.push((bp, flipped));
            }
        }

        // Edge bevels for non-axial edges.
        for j in 0..w.len() {
            let k = (j + 1) % w.len();
            let mut vec = sub(w[j], w[k]);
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
                    let d = dot(w[j], n);
                    let plane = [n[0], n[1], n[2], d];
                    if w.iter().any(|&p| f64::from(dot(p, n) - d) > 0.1) {
                        continue;
                    }
                    if plane_equal(&self.planes[facet.surface_plane as usize], plane).is_some() {
                        continue;
                    }
                    if facet
                        .borders
                        .iter()
                        .any(|&(bp, _)| plane_equal(&self.planes[bp as usize], plane).is_some())
                    {
                        continue;
                    }
                    let (bp, flipped) = self.find_plane2(plane)?;
                    let mut w2 = Some(w.clone());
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
                    facet.borders.push((bp, flipped));
                }
            }
        }

        // Add opposite surface plane (always last border; trace ignores hits on it).
        facet.borders.push((facet.surface_plane, true));
        Some(())
    }
}

impl PatchCollide {
    pub(crate) fn generate(
        width: usize,
        height: usize,
        points: &[Vec3],
        subdivisions: f32,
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

        let mut grid = Grid::new(width, height, points);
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

        let mut builder = PatchBuilder { planes: Vec::new() };
        let stride = grid.height;
        let mut grid_planes = vec![[-1_i32; 2]; grid.width * stride];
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
                    top = builder.edge_plane_num(&grid, &grid_planes, stride, i, j, 0)?;
                }

                let mut bottom = if j + 2 < grid.height {
                    grid_planes[i * stride + (j + 1)][0]
                } else if grid.wrap_height {
                    grid_planes[i * stride][0]
                } else {
                    -1
                };
                if bottom == -1 || bottom == cell[1] {
                    bottom = builder.edge_plane_num(&grid, &grid_planes, stride, i, j, 2)?;
                }

                let mut left = if i > 0 {
                    grid_planes[(i - 1) * stride + j][0]
                } else if grid.wrap_width && grid.width >= 2 {
                    grid_planes[(grid.width - 2) * stride + j][0]
                } else {
                    -1
                };
                if left == -1 || left == cell[1] {
                    left = builder.edge_plane_num(&grid, &grid_planes, stride, i, j, 3)?;
                }

                let mut right = if i + 2 < grid.width {
                    grid_planes[(i + 1) * stride + j][1]
                } else if grid.wrap_width {
                    grid_planes[j][1]
                } else {
                    -1
                };
                if right == -1 || right == cell[0] {
                    right = builder.edge_plane_num(&grid, &grid_planes, stride, i, j, 1)?;
                }

                let mut emit =
                    |builder: &mut PatchBuilder, mut f: BuildFacet, which: i32| -> Option<()> {
                        if facets.len() >= MAX_FACETS {
                            return None;
                        }
                        builder.set_border_inward(&mut f, &grid, i, j, which);
                        if builder.validate_facet(&f) {
                            builder.add_facet_bevels(&mut f)?;
                            let start = flat_borders.len() as u32;
                            for &(bp, inward) in &f.borders {
                                flat_borders.push((bp as u16, inward));
                            }
                            let end = flat_borders.len() as u32;
                            facets.push(PatchFacet {
                                surface_plane: f.surface_plane as u16,
                                borders: start..end,
                            });
                        }
                        Some(())
                    };

                if cell[0] == cell[1] {
                    if cell[0] == -1 {
                        continue;
                    }
                    let f = BuildFacet {
                        surface_plane: cell[0],
                        borders: vec![(top, false), (right, false), (bottom, false), (left, false)],
                    };
                    emit(&mut builder, f, -1)?;
                } else {
                    let mut diag0 = cell[1];
                    if diag0 == -1 {
                        diag0 = bottom;
                        if diag0 == -1 {
                            diag0 = builder.edge_plane_num(&grid, &grid_planes, stride, i, j, 4)?;
                        }
                    }
                    emit(
                        &mut builder,
                        BuildFacet {
                            surface_plane: cell[0],
                            borders: vec![(top, false), (right, false), (diag0, false)],
                        },
                        0,
                    )?;

                    let mut diag1 = cell[0];
                    if diag1 == -1 {
                        diag1 = top;
                        if diag1 == -1 {
                            diag1 = builder.edge_plane_num(&grid, &grid_planes, stride, i, j, 5)?;
                        }
                    }
                    emit(
                        &mut builder,
                        BuildFacet {
                            surface_plane: cell[1],
                            borders: vec![(bottom, false), (left, false), (diag1, false)],
                        },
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
        let mut stack_front = [false; 256];
        let mut stack_inter = [0.0_f32; 256];
        let mut heap_front = Vec::new();
        let mut heap_inter = Vec::new();
        let (front_facing, intersection): (&mut [bool], &mut [f32]) = if count <= 256 {
            (&mut stack_front[..count], &mut stack_inter[..count])
        } else {
            heap_front.resize(count, false);
            heap_inter.resize(count, 0.0);
            (&mut heap_front[..], &mut heap_inter[..])
        };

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
        let mut stack_cross = [0_u8; 256];
        let mut heap_cross = Vec::new();
        let cross: &mut [u8] = if count <= 256 {
            &mut stack_cross[..count]
        } else {
            heap_cross.resize(count, 0);
            &mut heap_cross[..]
        };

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
