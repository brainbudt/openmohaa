//! Exact OpenMoHAA LOD terrain collision (`cm_terrain.c`).

use crate::facets::sub;
use crate::patch::plane_from_points;
use crate::{Capsule, SURFACE_CLIP_EPSILON, TraceResult, Vec3, dot};
use std::sync::OnceLock;

const TERPATCH_FLIP: u8 = 0x40;
const TERPATCH_NEIGHBOR: u8 = 0x80;
const MODE_TABLE: [u8; 8] = [2, 2, 5, 6, 4, 3, 0, 0];

#[derive(Clone, Copy, Default)]
struct VarnodeIndex {
    tree_and_mask: u16,
    node: u16,
}

type VniTable = [[[[VarnodeIndex; 2]; 8]; 8]; 2];

static VNI: OnceLock<VniTable> = OnceLock::new();

#[derive(Clone, Copy, Default)]
struct WorkNode {
    i0: i32,
    j0: i32,
    i1: i32,
    j1: i32,
    i2: i32,
    j2: i32,
}

fn calculate_terrain_indices(
    vni_table: &mut VniTable,
    worknode: &mut [WorkNode; 64],
    diagonal: usize,
    tree: u16,
) {
    for i in 0..=30 {
        let i2 = worknode[i + 1].i0 + worknode[i + 1].i1;
        let j2 = worknode[i + 1].j0 + worknode[i + 1].j1;
        worknode[i * 2 + 2] = WorkNode {
            i0: worknode[i + 1].i1,
            j0: worknode[i + 1].j1,
            i1: worknode[i + 1].i2,
            j1: worknode[i + 1].j2,
            i2: i2 >> 1,
            j2: j2 >> 1,
        };
        worknode[i * 2 + 3] = WorkNode {
            i0: worknode[i + 1].i2,
            j0: worknode[i + 1].j2,
            i1: worknode[i + 1].i0,
            j1: worknode[i + 1].j0,
            i2: i2 >> 1,
            j2: j2 >> 1,
        };
    }

    for (i, wn) in worknode.iter().enumerate().skip(32) {
        let i2 = ((wn.i0 + wn.i1) >> 1) as usize;
        let j2 = ((wn.j0 + wn.j1) >> 1) as usize;
        let node = (i - 1) as u16;
        if wn.i0 == wn.i1 {
            if wn.j0 <= wn.j1 {
                vni_table[diagonal][i2][j2][1] = VarnodeIndex {
                    node,
                    tree_and_mask: tree | 0x2000,
                };
                vni_table[diagonal][i2][j2 - 1][0] = VarnodeIndex {
                    node,
                    tree_and_mask: tree | 0x1000,
                };
            } else {
                vni_table[diagonal][i2 - 1][j2][1] = VarnodeIndex {
                    node,
                    tree_and_mask: tree | 0x1000,
                };
                vni_table[diagonal][i2 - 1][j2 - 1][0] = VarnodeIndex {
                    node,
                    tree_and_mask: tree | 0x2000,
                };
            }
        } else if wn.i0 <= wn.i1 {
            vni_table[diagonal][i2][j2 - 1][0] = VarnodeIndex {
                node,
                tree_and_mask: tree | 0x2000,
            };
            vni_table[diagonal][i2 - 1][j2 - 1][0] = VarnodeIndex {
                node,
                tree_and_mask: tree | 0x1000,
            };
        } else {
            vni_table[diagonal][i2][j2][1] = VarnodeIndex {
                node,
                tree_and_mask: tree | 0x1000,
            };
            vni_table[diagonal][i2 - 1][j2][1] = VarnodeIndex {
                node,
                tree_and_mask: tree | 0x2000,
            };
        }
    }
}

fn vni_table() -> &'static VniTable {
    VNI.get_or_init(|| {
        let mut table = [[[[VarnodeIndex::default(); 2]; 8]; 8]; 2];
        let mut wn = [WorkNode::default(); 64];

        wn[1] = WorkNode {
            i0: 8,
            j0: 8,
            i1: 0,
            j1: 0,
            i2: 0,
            j2: 8,
        };
        calculate_terrain_indices(&mut table, &mut wn, 0, 0);

        wn[1] = WorkNode {
            i0: 0,
            j0: 0,
            i1: 8,
            j1: 8,
            i2: 8,
            j2: 0,
        };
        calculate_terrain_indices(&mut table, &mut wn, 0, 1);

        wn[1] = WorkNode {
            i0: 8,
            j0: 0,
            i1: 0,
            j1: 8,
            i2: 8,
            j2: 8,
        };
        calculate_terrain_indices(&mut table, &mut wn, 1, 0);

        wn[1] = WorkNode {
            i0: 0,
            j0: 8,
            i1: 8,
            j1: 0,
            i2: 0,
            j2: 0,
        };
        calculate_terrain_indices(&mut table, &mut wn, 1, 1);

        table
    })
}

#[derive(Clone, Copy, Default)]
struct TerrainSquare {
    plane: [[f32; 4]; 2],
    mode: u8,
}

struct TerrainCollide {
    bounds: [Vec3; 2],
    squares: [[TerrainSquare; 8]; 8],
}

pub(crate) struct Terrain {
    pub shader: usize,
    flags: u8,
    origin: Vec3,
    max_z: f32,
    var_tree: [[u16; 63]; 2],
    heights: [u8; 81],
    collide: OnceLock<TerrainCollide>,
}

impl Terrain {
    pub fn decode(row: &[u8], shader: usize) -> Self {
        let flags = row[0];
        let x0 = f32::from(row[36] as i8) * 64.0;
        let y0 = f32::from(row[37] as i8) * 64.0;
        let z0 = f32::from(i16::from_le_bytes([row[38], row[39]]));
        let mut var_tree = [[0_u16; 63]; 2];
        for (tree, dst) in var_tree.iter_mut().enumerate() {
            for (node, slot) in dst.iter_mut().enumerate() {
                let off = 52 + tree * 126 + node * 2;
                *slot = u16::from_le_bytes([row[off], row[off + 1]]);
            }
        }
        let heights: [u8; 81] = row[304..385].try_into().unwrap();
        let max_z = z0 + 2.0 * f32::from(heights.iter().copied().max().unwrap_or(0));
        Self {
            shader,
            flags,
            origin: [x0, y0, z0],
            max_z,
            var_tree,
            heights,
            collide: OnceLock::new(),
        }
    }

    #[inline]
    fn bounds_reject(&self, sweep_bounds: [Vec3; 2]) -> bool {
        sweep_bounds[0][0] >= self.origin[0] + 512.0
            || sweep_bounds[1][0] <= self.origin[0]
            || sweep_bounds[0][1] >= self.origin[1] + 512.0
            || sweep_bounds[1][1] <= self.origin[1]
            || sweep_bounds[0][2] >= self.max_z
            || sweep_bounds[1][2] <= self.origin[2]
    }

    pub(crate) fn prewarm(&self) {
        let _ = self.collide();
    }

    fn collide(&self) -> &TerrainCollide {
        self.collide.get_or_init(|| self.generate())
    }

    fn generate(&self) -> TerrainCollide {
        let vni_all = vni_table();
        let diag = usize::from(self.flags & TERPATCH_NEIGHBOR != 0);
        let flip = self.flags & TERPATCH_FLIP != 0;
        let [x0, y0, z0] = self.origin;

        let heightmap: [[f32; 9]; 9] = std::array::from_fn(|i| {
            std::array::from_fn(|j| z0 + 2.0 * f32::from(self.heights[j * 9 + i]))
        });

        let mut max_height = z0;
        let mut squares = [[TerrainSquare::default(); 8]; 8];
        for j in 0..8 {
            for i in 0..8 {
                let x = (i as f32) * 64.0 + x0;
                let y = (j as f32) * 64.0 + y0;
                let v1 = [x, y, heightmap[i][j]];
                let v2 = [x + 64.0, y, heightmap[i + 1][j]];
                let v3 = [x + 64.0, y + 64.0, heightmap[i + 1][j + 1]];
                let v4 = [x, y + 64.0, heightmap[i][j + 1]];

                max_height = max_height.max(v1[2]).max(v2[2]).max(v3[2]).max(v4[2]);

                let sq = &mut squares[i][j];
                let v_test = if (i + j) & 1 != 0 {
                    if flip {
                        sq.plane[0] = plane_from_points(v4, v2, v3).unwrap_or_default();
                        sq.plane[1] = plane_from_points(v2, v4, v1).unwrap_or_default();
                    } else {
                        sq.plane[0] = plane_from_points(v2, v4, v3).unwrap_or_default();
                        sq.plane[1] = plane_from_points(v4, v2, v1).unwrap_or_default();
                    }
                    v1
                } else {
                    if flip {
                        sq.plane[0] = plane_from_points(v1, v3, v4).unwrap_or_default();
                        sq.plane[1] = plane_from_points(v3, v1, v2).unwrap_or_default();
                    } else {
                        sq.plane[0] = plane_from_points(v3, v1, v4).unwrap_or_default();
                        sq.plane[1] = plane_from_points(v1, v3, v2).unwrap_or_default();
                    }
                    v2
                };

                let vni = &vni_all[diag][i][j];
                let flags0 = if (vni[0].tree_and_mask
                    & self.var_tree[(vni[0].tree_and_mask & 1) as usize][vni[0].node as usize]
                    & 0xFFFE)
                    != 0
                {
                    2
                } else {
                    0
                };
                let flags1 = if (vni[1].tree_and_mask
                    & self.var_tree[(vni[1].tree_and_mask & 1) as usize][vni[1].node as usize]
                    & 0xFFFE)
                    != 0
                {
                    4
                } else {
                    0
                };
                sq.mode = MODE_TABLE[((i + j) & 1) | flags0 | flags1];
                if sq.mode == 2 {
                    let n = [sq.plane[0][0], sq.plane[0][1], sq.plane[0][2]];
                    if dot(v_test, n) < sq.plane[0][3] {
                        sq.mode = 1;
                    }
                } else if sq.mode == 5 || sq.mode == 6 {
                    sq.plane[0] = sq.plane[1];
                }
            }
        }

        TerrainCollide {
            bounds: [[x0, y0, z0], [x0 + 512.0, y0 + 512.0, max_height]],
            squares,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        offsets: &[Vec3; 8],
        sweep_bounds: [Vec3; 2],
        is_point: bool,
        capsule: Option<Capsule>,
        result: &mut TraceResult,
    ) {
        if self.bounds_reject(sweep_bounds) {
            return;
        }
        let tc = self.collide();
        if let Some(sphere) = capsule {
            let v_start = sub(start, sphere.offset);
            let v_end = sub(end, sphere.offset);
            trace_cylinder_through_terrain(tc, v_start, v_end, sweep_bounds, sphere.radius, result);
        } else if is_point {
            trace_point_through_terrain(tc, start, end, result);
        } else {
            let range = if tc.squares[0][0].plane[0][2] >= 0.0 {
                0..4
            } else {
                4..8
            };
            for offset in &offsets[range] {
                let v_start = std::array::from_fn(|a| start[a] + offset[a]);
                let v_end = std::array::from_fn(|a| end[a] + offset[a]);
                trace_point_through_terrain(tc, v_start, v_end, result);
                if result.allsolid {
                    return;
                }
            }
        }
    }

    pub fn position_test(
        &self,
        start: Vec3,
        offsets: &[Vec3; 8],
        sweep_bounds: [Vec3; 2],
        is_point: bool,
        capsule: Option<Capsule>,
        result: &mut TraceResult,
    ) -> bool {
        if self.bounds_reject(sweep_bounds) {
            return false;
        }
        let tc = self.collide();
        if let Some(sphere) = capsule {
            let v_start = sub(start, sphere.offset);
            trace_cylinder_through_terrain(
                tc,
                v_start,
                v_start,
                sweep_bounds,
                sphere.radius,
                result,
            );
            result.startsolid
        } else if is_point {
            position_test_point_in_terrain(tc, start)
        } else {
            let range = if tc.squares[0][0].plane[0][2] >= 0.0 {
                0..4
            } else {
                4..8
            };
            for offset in &offsets[range] {
                let v_start = std::array::from_fn(|a| start[a] + offset[a]);
                if position_test_point_in_terrain(tc, v_start) {
                    return true;
                }
            }
            false
        }
    }
}

fn check_terrain_plane(v_start: Vec3, v_end: Vec3, plane: [f32; 4]) -> f32 {
    let n = [plane[0], plane[1], plane[2]];
    let d1 = dot(v_start, n) - plane[3];
    let d2 = dot(v_end, n) - plane[3];

    if d1 > 0.0 && (f64::from(d2) >= SURFACE_CLIP_EPSILON || d2 >= d1) {
        return 1.0;
    }
    if d1 <= 0.0 && d2 <= 0.0 {
        if d1 >= -32.0 || d2 >= -32.0 {
            return 0.0;
        }
        return 1.0;
    }
    if d1 > d2 {
        let f = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / f64::from(d1 - d2)) as f32;
        f.max(0.0)
    } else {
        let f = ((f64::from(d1) + SURFACE_CLIP_EPSILON) / f64::from(d1 - d2)) as f32;
        f.min(1.0)
    }
}

fn validate_terrain_point_square(
    tc: &TerrainCollide,
    v_start: Vec3,
    v_end: Vec3,
    i: usize,
    j: usize,
    frac: f32,
) -> bool {
    let fx = v_start[0] + frac * (v_end[0] - v_start[0]) - ((i as f32) * 64.0 + tc.bounds[0][0]);
    if (0.0..=64.0).contains(&fx) {
        let fy =
            v_start[1] + frac * (v_end[1] - v_start[1]) - ((j as f32) * 64.0 + tc.bounds[0][1]);
        if (0.0..=64.0).contains(&fy) {
            return true;
        }
    }
    false
}

fn validate_terrain_point_tri(
    tc: &TerrainCollide,
    v_start: Vec3,
    v_end: Vec3,
    i: usize,
    j: usize,
    mode: u8,
    frac: f32,
) -> bool {
    let x0 = (i as f32) * 64.0 + tc.bounds[0][0];
    let dx = v_start[0] + (v_end[0] - v_start[0]) * frac;
    if x0 > dx || x0 + 64.0 < dx {
        return false;
    }
    let y0 = (j as f32) * 64.0 + tc.bounds[0][1];
    let dy = v_start[1] + (v_end[1] - v_start[1]) * frac;
    if y0 > dy || y0 + 64.0 < dy {
        return false;
    }
    match mode {
        3 => (dx - x0) >= (64.0 - (dy - y0)),
        4 => (dx - x0) <= (dy - y0),
        5 => (dx - x0) >= (dy - y0),
        6 => (dx - x0) <= (64.0 - (dy - y0)),
        _ => true,
    }
}

fn test_terrain_collide_square(
    tc: &TerrainCollide,
    v_start: Vec3,
    v_end: Vec3,
    i: usize,
    j: usize,
    result: &mut TraceResult,
) -> bool {
    let sq = &tc.squares[i][j];
    let mode = sq.mode;
    if mode == 0 {
        return false;
    }
    if mode <= 2 {
        let mut enter_frac = check_terrain_plane(v_start, v_end, sq.plane[0]);
        let plane = sq.plane[1];
        let frac0 = check_terrain_plane(v_start, v_end, plane);
        if mode == 2 {
            if enter_frac > frac0 {
                enter_frac = frac0;
            }
        } else if enter_frac < frac0 {
            enter_frac = frac0;
        }
        if enter_frac < result.fraction
            && validate_terrain_point_square(tc, v_start, v_end, i, j, enter_frac)
        {
            result.fraction = enter_frac;
            result.plane.normal = [plane[0], plane[1], plane[2]];
            result.plane.dist = plane[3];
            return true;
        }
    } else {
        let plane = sq.plane[0];
        let enter_frac = check_terrain_plane(v_start, v_end, plane);
        if enter_frac < result.fraction
            && validate_terrain_point_tri(tc, v_start, v_end, i, j, mode, enter_frac)
        {
            result.fraction = enter_frac;
            result.plane.normal = [plane[0], plane[1], plane[2]];
            result.plane.dist = plane[3];
            return true;
        }
    }
    false
}

fn check_start_inside_terrain(
    tc: &TerrainCollide,
    v_start: Vec3,
    i: i64,
    j: i64,
    fx: f32,
    fy: f32,
) -> bool {
    if !(0..=7).contains(&i) || !(0..=7).contains(&j) {
        return false;
    }
    let (ui, uj) = (i as usize, j as usize);
    let sq = &tc.squares[ui][uj];
    if sq.mode == 0 {
        return false;
    }
    let plane = if (ui + uj) & 1 != 0 {
        if fx + fy >= 1.0 {
            if sq.mode == 6 {
                return false;
            }
            sq.plane[0]
        } else {
            if sq.mode == 3 {
                return false;
            }
            sq.plane[1]
        }
    } else if fy >= fx {
        if sq.mode == 5 {
            return false;
        }
        sq.plane[0]
    } else {
        if sq.mode == 4 {
            return false;
        }
        sq.plane[1]
    };
    let f_dot = dot(v_start, [plane[0], plane[1], plane[2]]);
    f_dot <= plane[3] && f_dot + 32.0 >= plane[3]
}

fn position_test_point_in_terrain(tc: &TerrainCollide, v_start: Vec3) -> bool {
    let fx = (f64::from(v_start[0] - tc.bounds[0][0]) * (SURFACE_CLIP_EPSILON / 8.0)) as f32;
    let fy = (f64::from(v_start[1] - tc.bounds[0][1]) * (SURFACE_CLIP_EPSILON / 8.0)) as f32;
    let i0 = f64::from(fx).floor() as i64;
    let j0 = f64::from(fy).floor() as i64;
    check_start_inside_terrain(tc, v_start, i0, j0, fx - i0 as f32, fy - j0 as f32)
}

fn trace_point_through_terrain(
    tc: &TerrainCollide,
    v_start: Vec3,
    v_end: Vec3,
    result: &mut TraceResult,
) {
    let scale = SURFACE_CLIP_EPSILON / 8.0;
    let fx = (f64::from(v_start[0] - tc.bounds[0][0]) * scale) as f32;
    let fy = (f64::from(v_start[1] - tc.bounds[0][1]) * scale) as f32;
    let mut i0 = f64::from(fx).floor() as i64;
    let mut j0 = f64::from(fy).floor() as i64;
    let mut i1 = (f64::from(v_end[0] - tc.bounds[0][0]) * scale).floor() as i64;
    let mut j1 = (f64::from(v_end[1] - tc.bounds[0][1]) * scale).floor() as i64;

    let dfx = fx - i0 as f32;
    let dfy = fy - j0 as f32;

    if check_start_inside_terrain(tc, v_start, i0, j0, dfx, dfy) {
        result.startsolid = true;
        result.allsolid = true;
        result.fraction = 0.0;
        return;
    }

    if i0 == i1 {
        if !(0..=7).contains(&i0) {
            return;
        }
        let ui = i0 as usize;
        if j0 == j1 {
            if (0..=7).contains(&j0) {
                test_terrain_collide_square(tc, v_start, v_end, ui, j0 as usize, result);
            }
        } else if j0 >= j1 {
            j0 = j0.min(7);
            j1 = j1.max(0);
            let mut j = j0;
            while j >= j1 {
                if test_terrain_collide_square(tc, v_start, v_end, ui, j as usize, result) {
                    return;
                }
                j -= 1;
            }
        } else {
            j0 = j0.max(0);
            j1 = j1.min(7);
            let mut j = j0;
            while j <= j1 {
                if test_terrain_collide_square(tc, v_start, v_end, ui, j as usize, result) {
                    return;
                }
                j += 1;
            }
        }
    } else if j0 == j1 {
        if !(0..=7).contains(&j0) {
            return;
        }
        let uj = j0 as usize;
        if i0 >= i1 {
            i0 = i0.min(7);
            i1 = i1.max(0);
            let mut i = i0;
            while i >= i1 {
                if test_terrain_collide_square(tc, v_start, v_end, i as usize, uj, result) {
                    return;
                }
                i -= 1;
            }
        } else {
            i0 = i0.max(0);
            i1 = i1.min(7);
            let mut i = i0;
            while i <= i1 {
                if test_terrain_collide_square(tc, v_start, v_end, i as usize, uj, result) {
                    return;
                }
                i += 1;
            }
        }
    } else {
        let mut dx = v_end[0] - v_start[0];
        let mut dy = v_end[1] - v_start[1];

        let (d1, di, mut dx2) = if i1 > i0 {
            (1_i64, i1 - i0, (i0 as f32 + 1.0 - fx) * dy)
        } else {
            dx = -dx;
            (-1_i64, i0 - i1, dfx * dy)
        };
        let (d2, mut dj, mut dy2) = if j1 > j0 {
            (1_i64, di + j1 - j0 + 1, (j0 as f32 + 1.0 - fy) * dx)
        } else {
            dy = -dy;
            dx2 = -dx2;
            (-1_i64, di + j0 - j1 + 1, dfy * dx)
        };

        let mut ci = i0;
        let mut cj = j0;
        // Guard against pathological extreme coordinates outside the 8x8 patch grid.
        if dj > 1_000_000 {
            for uj in 0..8 {
                for ui in 0..8 {
                    test_terrain_collide_square(tc, v_start, v_end, ui, uj, result);
                }
            }
            return;
        }
        loop {
            if (0..=7).contains(&ci)
                && (0..=7).contains(&cj)
                && test_terrain_collide_square(tc, v_start, v_end, ci as usize, cj as usize, result)
            {
                return;
            }
            dj -= 1;
            if dj <= 0 {
                break;
            }
            if dx2 < dy2 {
                dy2 -= dx2;
                dx2 = dy;
                ci += d1;
            } else {
                dx2 -= dy2;
                dy2 = dx;
                cj += d2;
            }
        }
    }
}

fn check_terrain_tri_sphere_point(
    v_start: Vec3,
    v_end: Vec3,
    radius: f32,
    clip_eps: f32,
    v: Vec3,
    result: &mut TraceResult,
) -> f32 {
    let dir = sub(v_start, v);
    let rad_sq = radius * radius;
    let len_sq = dot(dir, dir);
    if len_sq <= rad_sq {
        result.startsolid = true;
        result.allsolid = true;
        return 0.0;
    }
    let delta = sub(v_end, v_start);
    let a = dot(delta, delta);
    let b = dot(delta, dir);
    let discr = b * b - (len_sq - rad_sq) * a;
    if discr <= 0.0 {
        return result.fraction;
    }
    let sq = f64::from(discr).sqrt() as f32;
    let frac = (-b - sq) / a;
    if !(0.0..=1.0).contains(&frac) {
        return result.fraction;
    }
    let f = frac - clip_eps;
    if f < 0.0 { 0.0 } else { f }
}

#[allow(clippy::too_many_arguments)]
fn check_terrain_tri_sphere_corner(
    v_start: Vec3,
    v_end: Vec3,
    radius: f32,
    clip_eps: f32,
    plane: [f32; 4],
    x0: f32,
    y0: f32,
    i: i32,
    j: i32,
    result: &mut TraceResult,
) -> f32 {
    if plane[2] == 0.0 {
        return result.fraction;
    }
    let vx = (i << 6) as f32 + x0;
    let vy = (j << 6) as f32 + y0;
    let vz = (plane[3] - (vy * plane[1] + vx * plane[0])) / plane[2];
    check_terrain_tri_sphere_point(v_start, v_end, radius, clip_eps, [vx, vy, vz], result)
}

#[allow(clippy::too_many_arguments)]
fn check_terrain_tri_sphere_edge(
    v_start: Vec3,
    v_end: Vec3,
    radius: f32,
    clip_eps: f32,
    plane: [f32; 4],
    x0: f32,
    y0: f32,
    i0: i32,
    j0: i32,
    i1: i32,
    j1: i32,
    result: &mut TraceResult,
) -> f32 {
    if plane[2] == 0.0 {
        return result.fraction;
    }
    let scale = (1.0_f64 / f64::from(plane[2])) as f32;
    let v0x = (i0 << 6) as f32 + x0;
    let v0y = (j0 << 6) as f32 + y0;
    let v0 = [
        v0x,
        v0y,
        (plane[3] - (v0x * plane[0] + v0y * plane[1])) * scale,
    ];

    let v1x = (i1 << 6) as f32 + x0;
    let v1y = (j1 << 6) as f32 + y0;
    let v1 = [
        v1x,
        v1y,
        (plane[3] - (v1x * plane[0] + v1y * plane[1])) * scale,
    ];

    let dir_trace = sub(v_start, v0);
    let dir_edge = sub(v1, v0);
    let delta_start = sub(v_end, v_start);

    let edge_scale = (1.0_f64 / f64::from(dot(dir_edge, dir_edge))) as f32;
    let s = dot(dir_trace, dir_edge) * edge_scale;
    let t = dot(delta_start, dir_edge) * edge_scale;

    let r_const: Vec3 = std::array::from_fn(|a| dir_trace[a] - s * dir_edge[a]);
    let r_scale: Vec3 = std::array::from_fn(|a| delta_start[a] - t * dir_edge[a]);

    let rad_sq = radius * radius;
    let len_sq = dot(r_const, r_const);
    if len_sq <= rad_sq {
        if !(0.0..=1.0).contains(&s) {
            return check_terrain_tri_sphere_point(
                v_start,
                v_end,
                radius,
                clip_eps,
                if s < 0.0 { v0 } else { v1 },
                result,
            );
        }
        result.startsolid = true;
        result.allsolid = true;
        return 0.0;
    }

    let f_dot = dot(r_scale, r_const);
    let s_scale = dot(r_scale, r_scale);
    let s_const = f_dot * f_dot - (len_sq - rad_sq) * s_scale;
    if s_const <= 0.0 {
        return result.fraction;
    }
    let root = f64::from(s_const).sqrt() as f32;
    let frac = if s_scale > 0.0 {
        (-f_dot - root) / s_scale
    } else {
        (-f_dot + root) / s_scale
    };
    if frac <= 0.0 {
        return result.fraction;
    }
    let mut frac_clip = frac - clip_eps;
    if frac_clip >= result.fraction {
        return result.fraction;
    }
    let along = frac * t + s;
    if along < 0.0 {
        return check_terrain_tri_sphere_point(v_start, v_end, radius, clip_eps, v0, result);
    }
    if along > 1.0 {
        return check_terrain_tri_sphere_point(v_start, v_end, radius, clip_eps, v1, result);
    }
    if frac_clip < 0.0 {
        frac_clip = 0.0;
    }
    frac_clip
}

#[allow(clippy::too_many_arguments)]
fn check_terrain_tri_sphere(
    tc: &TerrainCollide,
    v_start: Vec3,
    v_end: Vec3,
    radius: f32,
    i: usize,
    j: usize,
    x0: f32,
    y0: f32,
    i_plane: usize,
    result: &mut TraceResult,
) -> f32 {
    let sq = &tc.squares[i][j];
    let plane = sq.plane[i_plane];
    let n = [plane[0], plane[1], plane[2]];
    let d1 = dot(v_start, n) - plane[3];
    let d2 = dot(v_end, n) - plane[3];

    if d1 > radius && (f64::from(d2) >= f64::from(radius) + SURFACE_CLIP_EPSILON || d2 >= d1) {
        return result.fraction;
    }
    if d1 <= -radius && d2 <= -radius {
        return result.fraction;
    }

    let travel = sub(v_end, v_start);
    let length = f64::from(dot(travel, travel)).sqrt() as f32;
    let clip_eps = if length > 0.0 {
        (SURFACE_CLIP_EPSILON / f64::from(length)) as f32
    } else {
        0.0
    };

    let (contact_dist, contact_time, sphere_plane) = if d1.abs() <= radius {
        (d1, 0.0_f32, 0.0_f32)
    } else {
        let cd = if d1 > 0.0 { radius } else { -radius };
        if d1 == d2 {
            return result.fraction;
        }
        let ct = (d1 - cd) / (d1 - d2);
        if !(0.0..=1.0).contains(&ct) {
            return result.fraction;
        }
        let max_frac = (SURFACE_CLIP_EPSILON / f64::from((d1 - d2).abs())) as f32;
        (cd, ct, (ct - max_frac).max(0.0))
    };

    if sphere_plane >= result.fraction {
        return result.fraction;
    }

    let px = v_start[0] + travel[0] * contact_time - contact_dist * plane[0] - x0;
    let py = v_start[1] + travel[1] * contact_time - contact_dist * plane[1] - y0;

    let mut mode = sq.mode;
    if mode == 1 || mode == 2 {
        mode = if (i + j) & 1 != 0 {
            if i_plane != 0 { 6 } else { 3 }
        } else if i_plane != 0 {
            5
        } else {
            4
        };
    }

    let (fits_x, fits_y, fits_diag, ix, iy) = match mode {
        3 => (
            px <= 64.0,
            py <= 64.0,
            px >= 64.0 - py,
            [1_i32, 0, 1],
            [1_i32, 1, 0],
        ),
        4 => (px >= 0.0, py <= 64.0, px <= py, [0, 1, 0], [1, 1, 0]),
        5 => (px <= 64.0, py >= 0.0, px >= py, [1, 0, 1], [0, 0, 1]),
        6 => (px >= 0.0, py >= 0.0, px <= 64.0 - py, [0, 1, 0], [0, 0, 1]),
        _ => return 0.0,
    };

    if fits_x && fits_y {
        if fits_diag {
            if (dot(v_start, n) - plane[3]).abs() <= radius {
                result.startsolid = true;
                result.allsolid = v_start == v_end;
            }
            return sphere_plane;
        }
        return check_terrain_tri_sphere_edge(
            v_start, v_end, radius, clip_eps, plane, x0, y0, ix[1], iy[1], ix[2], iy[2], result,
        );
    }
    if fits_x && !fits_y {
        if fits_diag {
            return check_terrain_tri_sphere_edge(
                v_start, v_end, radius, clip_eps, plane, x0, y0, ix[0], iy[0], ix[1], iy[1], result,
            );
        }
        return check_terrain_tri_sphere_corner(
            v_start, v_end, radius, clip_eps, plane, x0, y0, ix[1], iy[1], result,
        );
    }
    if !fits_x && fits_y {
        if fits_diag {
            return check_terrain_tri_sphere_edge(
                v_start, v_end, radius, clip_eps, plane, x0, y0, ix[0], iy[0], ix[2], iy[2], result,
            );
        }
        return check_terrain_tri_sphere_corner(
            v_start, v_end, radius, clip_eps, plane, x0, y0, ix[2], iy[2], result,
        );
    }
    if fits_diag {
        return check_terrain_tri_sphere_corner(
            v_start, v_end, radius, clip_eps, plane, x0, y0, ix[0], iy[0], result,
        );
    }
    result.fraction
}

fn trace_cylinder_through_terrain(
    tc: &TerrainCollide,
    v_start: Vec3,
    v_end: Vec3,
    sweep_bounds: [Vec3; 2],
    radius: f32,
    result: &mut TraceResult,
) {
    let scale = SURFACE_CLIP_EPSILON / 8.0;
    let i0 = ((f64::from(sweep_bounds[0][0] - tc.bounds[0][0]).floor() * scale) as i32).max(0);
    let i1 = ((f64::from(sweep_bounds[1][0] - tc.bounds[0][0]).floor() * scale) as i32).min(7);
    let j0 = ((f64::from(sweep_bounds[0][1] - tc.bounds[0][1]).floor() * scale) as i32).max(0);
    let j1 = ((f64::from(sweep_bounds[1][1] - tc.bounds[0][1]).floor() * scale) as i32).min(7);
    if i0 > i1 || j0 > j1 {
        return;
    }

    let mut y0 = (j0 << 6) as f32 + tc.bounds[0][1];
    for j in j0 as usize..=j1 as usize {
        let mut x0 = (i0 << 6) as f32 + tc.bounds[0][0];
        for i in i0 as usize..=i1 as usize {
            let mut test_plane = |p_idx: usize| {
                let enter = check_terrain_tri_sphere(
                    tc, v_start, v_end, radius, i, j, x0, y0, p_idx, result,
                )
                .max(0.0);
                if enter < result.fraction {
                    let plane = tc.squares[i][j].plane[p_idx];
                    result.fraction = enter;
                    result.plane.normal = [plane[0], plane[1], plane[2]];
                    result.plane.dist = plane[3];
                }
            };
            match tc.squares[i][j].mode {
                1 | 2 => {
                    test_plane(0);
                    test_plane(1);
                }
                3 | 4 => test_plane(0),
                5 | 6 => test_plane(1),
                _ => {}
            }
            x0 += 64.0;
        }
        y0 += 64.0;
    }
}
