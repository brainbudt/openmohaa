//! Convex facets for quadratic patch grids and the two halves of a terrain square.
use crate::{Capsule, Plane, SURFACE_CLIP_EPSILON, TraceResult, Vec3, dot};

pub(crate) fn sub(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}
fn mid(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| (a[i] + b[i]) * 0.5)
}
pub(crate) fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(crate) fn unit(v: Vec3) -> Option<Vec3> {
    let len = dot(v, v).sqrt();
    (len.is_finite() && len > 0.000001).then(|| v.map(|x| x / len))
}

#[derive(Debug)]
struct Facet {
    vertices: [Vec3; 3],
    normal: Vec3,
    dist: f32,
    // Edge and axial bevel planes bound a swept box at the triangle edges.
    borders: Vec<(Vec3, f32)>,
}

impl Facet {
    fn triangle(vertices: [Vec3; 3]) -> Option<Self> {
        let [a, b, c] = vertices;
        let normal = unit(cross(sub(b, a), sub(c, a)))?;
        let mut borders = Vec::new();
        let mut add = |n: Vec3| {
            let d = vertices
                .iter()
                .map(|&p| dot(p, n))
                .fold(f32::NEG_INFINITY, f32::max);
            if dot(n, normal).abs() < 0.999999
                && !borders.iter().any(|&(p, _)| dot(n, p) > 0.999999)
            {
                borders.push((n, d));
            }
        };
        let axes = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        for axis in axes {
            add(axis);
            add(axis.map(|x| -x));
        }
        for (v, w) in [(a, b), (b, c), (c, a)] {
            let edge = sub(w, v);
            if let Some(n) = unit(cross(edge, normal)) {
                add(n);
            }
            for axis in axes {
                if let Some(n) = unit(cross(edge, axis)) {
                    for candidate in [n, n.map(|x| -x)] {
                        if vertices.iter().all(|&p| dot(sub(p, v), candidate) <= 0.01) {
                            add(candidate);
                        }
                    }
                }
            }
        }
        Some(Self {
            vertices,
            normal,
            dist: dot(normal, a),
            borders,
        })
    }

    fn clip_terrain(&self, start: Vec3, end: Vec3, half: Vec3, result: &mut TraceResult) {
        let [a, b, c] = self.vertices;
        let contains_xy = |p: Vec3| {
            [(a, b), (b, c), (c, a)].iter().all(|&(u, v)| {
                let area = (v[0] - u[0]) * (p[1] - u[1]) - (v[1] - u[1]) * (p[0] - u[0]);
                area * self.normal[2] >= 0.
            })
        };
        // The terrain heightfield samples the four lower corners for floors
        // and the four upper corners for inverted (ceiling) patches.
        let z = if self.normal[2] >= 0. {
            -half[2]
        } else {
            half[2]
        };
        let count = if half[0] == 0. && half[1] == 0. { 1 } else { 4 };
        for corner in 0..count {
            let offset = [
                if corner & 1 == 0 { -half[0] } else { half[0] },
                if corner & 2 == 0 { -half[1] } else { half[1] },
                z,
            ];
            let from = std::array::from_fn(|i| start[i] + offset[i]);
            let to = std::array::from_fn(|i| end[i] + offset[i]);
            let d1 = dot(from, self.normal) - self.dist;
            let d2 = dot(to, self.normal) - self.dist;
            if (-32.0..=0.).contains(&d1) && contains_xy(from) {
                result.startsolid = true;
                result.allsolid = true;
                result.fraction = 0.;
                return;
            }
            if start == end
                || d1 == d2
                || (d1 > 0. && (d2 >= SURFACE_CLIP_EPSILON as f32 || d2 >= d1))
            {
                continue;
            }
            let fraction = if d1 <= 0. && d2 <= 0. {
                if d1 < -32. && d2 < -32. {
                    continue;
                }
                0.
            } else {
                let epsilon = if d1 > d2 {
                    -SURFACE_CLIP_EPSILON
                } else {
                    SURFACE_CLIP_EPSILON
                };
                ((f64::from(d1) + epsilon) / f64::from(d1 - d2)).clamp(0., 1.) as f32
            };
            let p = std::array::from_fn(|i| from[i] + fraction * (to[i] - from[i]));
            if fraction < result.fraction && contains_xy(p) {
                result.fraction = fraction;
                result.plane = Plane {
                    normal: self.normal,
                    dist: self.dist,
                    ..Plane::default()
                };
            }
        }
    }

    fn clip_patch(&self, start: Vec3, end: Vec3, half: Vec3, result: &mut TraceResult) {
        let extent = |n: Vec3| dot(n.map(f32::abs), half);
        let point = half == [0.; 3];
        let front = dot(start, self.normal) - self.dist;
        let within = |p: Vec3| {
            self.borders
                .iter()
                .all(|&(n, d)| dot(p, n) <= d + extent(n))
        };
        if start == end {
            if front.abs() <= extent(self.normal) && within(start) {
                result.fraction = 0.;
                result.startsolid = true;
                result.allsolid = true;
            }
            return;
        }
        if point {
            let back = dot(end, self.normal) - self.dist;
            if front <= 0. || back > 0. {
                return;
            }
            let t = front / (front - back);
            let hit = std::array::from_fn(|i| start[i] + t * (end[i] - start[i]));
            if !within(hit) {
                return;
            }
            let t = ((f64::from(front) - SURFACE_CLIP_EPSILON) / f64::from(front - back)).max(0.)
                as f32;
            if t < result.fraction {
                result.fraction = t;
                result.plane = Plane {
                    normal: self.normal,
                    dist: self.dist,
                    ..Plane::default()
                };
            }
            return;
        }
        let mut enter = -1.;
        let mut leave = 1.;
        let mut best = None;
        let back = (self.normal.map(|x| -x), -self.dist);
        for (n, d) in std::iter::once((self.normal, self.dist))
            .chain(self.borders.iter().copied())
            .chain([back])
        {
            let d = d + extent(n);
            let d1 = dot(start, n) - d;
            let d2 = dot(end, n) - d;
            if d1 > 0. && (d2 >= SURFACE_CLIP_EPSILON as f32 || d2 >= d1) {
                return;
            }
            if d1 <= 0. && d2 <= 0. {
                continue;
            }
            let delta = f64::from(d1 - d2);
            if d1 > d2 {
                let t = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / delta).max(0.) as f32;
                if t > enter {
                    enter = t;
                    best = Some((n, d));
                }
            } else {
                let t = ((f64::from(d1) + SURFACE_CLIP_EPSILON) / delta) as f32;
                leave = f32::min(leave, t);
            }
        }
        if let Some((normal, dist)) = best
            && normal != back.0
            && enter <= leave
            && enter < result.fraction
        {
            result.fraction = enter;
            result.plane = Plane {
                normal,
                dist,
                ..Plane::default()
            };
        }
    }
}

/// One-sided collision surface. Patch vertices are row-major, terrain corners
/// go counterclockwise starting at the lower-left corner of the square.
#[derive(Debug)]
pub struct FacetMesh {
    facets: Vec<Facet>,
    terrain: bool,
    bounds: [Vec3; 2],
}

impl FacetMesh {
    pub(crate) fn new(terrain: bool) -> Self {
        Self {
            facets: Vec::new(),
            terrain,
            bounds: [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]],
        }
    }
    fn push(&mut self, vertices: [Vec3; 3]) {
        if let Some(facet) = Facet::triangle(vertices) {
            for p in vertices {
                for (i, v) in p.into_iter().enumerate() {
                    self.bounds[0][i] = self.bounds[0][i].min(v);
                    self.bounds[1][i] = self.bounds[1][i].max(v);
                }
            }
            self.facets.push(facet);
        }
    }

    pub fn patch(width: usize, height: usize, points: &[Vec3], tolerance: f32) -> Option<Self> {
        if !(3..=129).contains(&width)
            || !(3..=129).contains(&height)
            || width.is_multiple_of(2)
            || height.is_multiple_of(2)
            || width * height != points.len()
            || points.len() > 1024
            || !tolerance.is_finite()
            || tolerance <= 0.
            || points.iter().flatten().any(|x| !x.is_finite())
        {
            return None;
        }
        let mut rows: Vec<Vec<_>> = points.chunks_exact(width).map(|row| row.to_vec()).collect();
        subdivide(&mut rows, tolerance)?;
        let mut columns: Vec<Vec<_>> = (0..rows[0].len())
            .map(|i| rows.iter().map(|r| r[i]).collect())
            .collect();
        subdivide(&mut columns, tolerance)?;
        let mut mesh = Self::new(false);
        for col in columns.windows(2) {
            for j in 0..col[0].len() - 1 {
                let [a, b, c, d] = [col[0][j], col[1][j], col[1][j + 1], col[0][j + 1]];
                mesh.push([a, c, d]);
                mesh.push([a, b, c]);
                // The engine allows 1024 facets, each potentially a quad.
                if mesh.facets.len() > 2048 {
                    return None;
                }
            }
        }
        Some(mesh)
    }

    /// The enabled bits select the individual terrain triangles (holes clear a bit).
    pub fn terrain_quad(
        corners: [Vec3; 4],
        other_diagonal: bool,
        enabled: [bool; 2],
        flipped: bool,
    ) -> Self {
        let mut mesh = Self::new(true);
        mesh.add_terrain_quad(corners, other_diagonal, enabled, flipped);
        mesh
    }
    pub(crate) fn add_terrain_quad(
        &mut self,
        [a, b, c, d]: [Vec3; 4],
        other_diagonal: bool,
        enabled: [bool; 2],
        flipped: bool,
    ) {
        let triangles = if other_diagonal {
            [[b, c, d], [a, b, d]]
        } else {
            [[a, c, d], [a, b, c]]
        };
        for (mut tri, on) in triangles.into_iter().zip(enabled) {
            if on {
                if flipped {
                    tri.swap(1, 2);
                }
                self.push(tri);
            }
        }
    }

    pub fn trace(&self, start: Vec3, end: Vec3, half: Vec3) -> TraceResult {
        let mut result = TraceResult {
            endpos: end,
            ..Default::default()
        };
        // Terrain's position band is measured normal to its plane. A fixed
        // z-padding cannot enclose that band on a steep slope.
        if !self.terrain
            && (0..3).any(|i| {
                start[i].min(end[i]) - half[i] > self.bounds[1][i] + 0.125
                    || start[i].max(end[i]) + half[i] < self.bounds[0][i] - 0.125
            })
        {
            return result;
        }
        for facet in &self.facets {
            if !self.terrain {
                facet.clip_patch(start, end, half, &mut result);
            } else {
                facet.clip_terrain(start, end, half, &mut result);
            }
            if result.fraction == 0. {
                break;
            }
        }
        if result.fraction < 1. {
            result.endpos =
                std::array::from_fn(|i| start[i] + result.fraction * (end[i] - start[i]));
        }
        result
    }

    pub fn capsule_trace(&self, start: Vec3, end: Vec3, shape: Capsule) -> TraceResult {
        let mut result = TraceResult {
            endpos: end,
            ..Default::default()
        };
        let half = shape.offset.map(|v| v.abs() + shape.radius);
        if (0..3).any(|i| {
            start[i].min(end[i]) - half[i] > self.bounds[1][i]
                || start[i].max(end[i]) + half[i] < self.bounds[0][i]
        }) {
            return result;
        }
        for facet in &self.facets {
            let motion = dot(sub(end, start), facet.normal);
            if !self.terrain && motion > 0. {
                continue;
            }
            if let Some(hit) =
                crate::capsule::sweep(facet.vertices, facet.normal, shape, start, end)
            {
                let fraction = crate::capsule::backed_fraction(hit, start, end);
                if fraction < result.fraction {
                    result.fraction = fraction;
                    let center = std::array::from_fn(|i| start[i] + hit.time * (end[i] - start[i]));
                    result.plane = Plane {
                        normal: hit.normal,
                        dist: dot(center, hit.normal)
                            - shape.radius
                            - dot(shape.offset, hit.normal).abs(),
                        ..Plane::default()
                    };
                    if hit.time == 0. {
                        result.startsolid = true;
                        result.allsolid = start == end
                            || crate::capsule::sweep(facet.vertices, facet.normal, shape, end, end)
                                .is_some();
                    }
                }
            }
        }
        if result.fraction < 1. {
            result.endpos =
                std::array::from_fn(|i| start[i] + result.fraction * (end[i] - start[i]));
        }
        result
    }

    pub fn sight_trace(&self, start: Vec3, end: Vec3, half: Vec3) -> bool {
        let result = self.trace(start, end, half);
        !result.startsolid && result.fraction == 1.
    }
}

// Split a quadratic span for every row together to keep shared edges coincident.
fn subdivide(rows: &mut [Vec<Vec3>], tolerance: f32) -> Option<()> {
    let mut i = 0;
    while i + 2 < rows[0].len() {
        let needs_split = rows.iter().any(|r| {
            let curve = mid(mid(r[i], r[i + 1]), mid(r[i + 1], r[i + 2]));
            let delta = sub(curve, mid(r[i], r[i + 2]));
            dot(delta, delta) >= tolerance * tolerance
        });
        if needs_split && rows[0].len() + 2 > 129 {
            return None;
        }
        for r in rows.iter_mut() {
            if needs_split {
                let left = mid(r[i], r[i + 1]);
                let right = mid(r[i + 1], r[i + 2]);
                r.splice(i + 1..i + 2, [left, mid(left, right), right]);
            } else {
                r.remove(i + 1);
            }
        }
        if !needs_split {
            i += 1;
        }
    }
    Some(())
}
