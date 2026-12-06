//! OpenMoHAA BSP disk layouts from qfiles.h. Offsets are little endian and
//! indices on disk are local to each surface.
use crate::abi::refdef_t;
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;
use std::{array, ops::Range};
pub type V3 = [f32; 3];
pub type Matrix = [[f32; 4]; 4];
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default, PartialEq)]
pub struct Vertex {
    pub xyz: V3,
    pub uv: [f32; 2],
    pub lm: [f32; 2],
    pub color: [u8; 4],
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds(pub V3, pub V3);
impl Bounds {
    pub fn of(v: &[Vertex]) -> Self {
        let mut b = Self([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for p in v {
            for i in 0..3 {
                b.0[i] = b.0[i].min(p.xyz[i]);
                b.1[i] = b.1[i].max(p.xyz[i]);
            }
        }
        b
    }
}
pub struct Camera {
    pub matrix: Matrix,
    planes: [[f32; 4]; 6],
    abs_planes: [[f32; 3]; 6],
}
impl Camera {
    pub fn new(rd: &refdef_t, near: f32) -> Option<Self> {
        if rd.width <= 0 || rd.height <= 0 || !(0.0..180.).contains(&rd.fov_x) || rd.fov_x == 0. {
            return None;
        }
        let tx = (rd.fov_x.to_radians() * 0.5).tan();
        let ty = if rd.fov_y > 0. && rd.fov_y < 180. {
            (rd.fov_y.to_radians() * 0.5).tan()
        } else {
            tx * rd.height as f32 / rd.width as f32
        };
        let [forward, left, up] = rd.viewaxis;
        let far = if rd.rdflags & 1 != 0 { 2048. } else { 131072. };
        let k = far / (far - near);
        let row = |axis: V3, scale: f32, offset: f32| {
            [
                axis[0] * scale,
                axis[1] * scale,
                axis[2] * scale,
                offset - dot(axis, rd.vieworg) * scale,
            ]
        };
        let rows = [
            row(left, -1. / tx, 0.),
            row(up, 1. / ty, 0.),
            row(forward, k, -near * k),
            row(forward, 1., 0.),
        ];
        if !rows.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let plane = |r: usize, sign: f32| array::from_fn(|i| rows[3][i] + sign * rows[r][i]);
        let planes = [
            plane(0, 1.),
            plane(0, -1.),
            plane(1, 1.),
            plane(1, -1.),
            rows[2],
            if rd.farplane_cull != 0 && rd.farplane_distance > near {
                [
                    -forward[0],
                    -forward[1],
                    -forward[2],
                    dot(forward, rd.vieworg) + rd.farplane_distance,
                ]
            } else {
                plane(2, -1.)
            },
        ];
        let abs_planes = planes.map(|p| [p[0].abs(), p[1].abs(), p[2].abs()]);
        Some(Self {
            matrix: array::from_fn(|i| array::from_fn(|j| rows[j][i])),
            planes,
            abs_planes,
        })
    }
    #[inline]
    pub fn sees_center_extent(&self, c: V3, e: V3) -> bool {
        for i in 0..6 {
            let p = self.planes[i];
            let a = self.abs_planes[i];
            let d = p[0] * c[0] + p[1] * c[1] + p[2] * c[2] + p[3];
            let r = a[0] * e[0] + a[1] * e[1] + a[2] * e[2];
            let sum = d + r;
            if sum.is_nan() || sum < 0.0 {
                return false;
            }
        }
        true
    }
    #[inline]
    pub fn sees(&self, b: Bounds) -> bool {
        let c = [
            (b.0[0] + b.1[0]) * 0.5,
            (b.0[1] + b.1[1]) * 0.5,
            (b.0[2] + b.1[2]) * 0.5,
        ];
        let e = [
            (b.1[0] - b.0[0]) * 0.5,
            (b.1[1] - b.0[1]) * 0.5,
            (b.1[2] - b.0[2]) * 0.5,
        ];
        self.sees_center_extent(c, e)
    }
    /// Tests 4 axis-aligned bounding boxes (center-extent SoA layout) against all 6 frustum
    /// planes simultaneously. Bit `k` (`0..4`) of the returned mask is set iff box `k` is visible.
    #[allow(dead_code)]
    #[inline]
    pub fn sees_4(
        &self,
        cx: [f32; 4],
        cy: [f32; 4],
        cz: [f32; 4],
        ex: [f32; 4],
        ey: [f32; 4],
        ez: [f32; 4],
    ) -> u8 {
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: NEON is mandatory on all AArch64 targets.
            unsafe { self.sees_4_neon(cx, cy, cz, ex, ey, ez) }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            self.sees_4_scalar(cx, cy, cz, ex, ey, ez)
        }
    }
    #[cfg(target_arch = "aarch64")]
    #[inline]
    unsafe fn sees_4_neon(
        &self,
        cx: [f32; 4],
        cy: [f32; 4],
        cz: [f32; 4],
        ex: [f32; 4],
        ey: [f32; 4],
        ez: [f32; 4],
    ) -> u8 {
        use std::arch::aarch64::*;
        unsafe {
            let vcx = vld1q_f32(cx.as_ptr());
            let vcy = vld1q_f32(cy.as_ptr());
            let vcz = vld1q_f32(cz.as_ptr());
            let vex = vld1q_f32(ex.as_ptr());
            let vey = vld1q_f32(ey.as_ptr());
            let vez = vld1q_f32(ez.as_ptr());
            let vzero = vdupq_n_f32(0.0);
            let mut vis = vdupq_n_u32(u32::MAX);
            for i in 0..6 {
                let p = self.planes[i];
                let a = self.abs_planes[i];
                let mut d = vdupq_n_f32(p[3]);
                d = vfmaq_f32(d, vcx, vdupq_n_f32(p[0]));
                d = vfmaq_f32(d, vcy, vdupq_n_f32(p[1]));
                d = vfmaq_f32(d, vcz, vdupq_n_f32(p[2]));
                d = vfmaq_f32(d, vex, vdupq_n_f32(a[0]));
                d = vfmaq_f32(d, vey, vdupq_n_f32(a[1]));
                d = vfmaq_f32(d, vez, vdupq_n_f32(a[2]));
                vis = vandq_u32(vis, vcgeq_f32(d, vzero));
            }
            let bit_table = [1u32, 2, 4, 8];
            let bits = vld1q_u32(bit_table.as_ptr());
            vaddvq_u32(vandq_u32(vis, bits)) as u8
        }
    }
    #[cfg(any(not(target_arch = "aarch64"), test))]
    #[inline]
    fn sees_4_scalar(
        &self,
        cx: [f32; 4],
        cy: [f32; 4],
        cz: [f32; 4],
        ex: [f32; 4],
        ey: [f32; 4],
        ez: [f32; 4],
    ) -> u8 {
        let mut mask = 0u8;
        for lane in 0..4 {
            if self.sees_center_extent(
                [cx[lane], cy[lane], cz[lane]],
                [ex[lane], ey[lane], ez[lane]],
            ) {
                mask |= 1u8 << lane;
            }
        }
        mask
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub indices: Range<u32>,
    pub shader: usize,
    pub lightmap: Option<usize>,
    pub bounds: Bounds,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    pub(crate) plane: usize,
    pub(crate) children: [i32; 2],
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Leaf {
    pub(crate) cluster: i32,
    pub(crate) area: usize,
    pub bounds: Bounds,
    pub(crate) marks: Range<usize>,
}
pub struct World {
    pub version: i32,
    pub shaders: Vec<String>,
    pub shader_flags: Vec<u32>,
    pub shader_contents: Vec<u32>,
    pub terrain: Vec<Face>,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub faces: Vec<Face>,
    pub maps: Vec<u8>,
    pub models: Vec<Range<usize>>,
    pub model_bounds: Vec<Bounds>,
    pub(crate) planes: Vec<[f32; 4]>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) leaves: Vec<Leaf>,
    pub(crate) marks: Vec<usize>,
    pub vis: Vec<u8>,
    pub(crate) row_bytes: usize,
    pub lighting: crate::lighting::MapLights,
    pub(crate) grid: Option<LightGrid>,
}
fn int(b: &[u8], i: usize) -> i32 {
    i32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn float(b: &[u8], i: usize) -> f32 {
    f32::from_bits(int(b, i) as u32)
}
fn span(b: &[u8], i: usize, limit: usize) -> Result<Range<usize>, &'static str> {
    let n = usize::try_from(int(b, i + 4)).map_err(|_| "negative count")?;
    if n == 0 {
        return Ok(0..0);
    }
    let start = usize::try_from(int(b, i)).map_err(|_| "negative offset")?;
    let end = start
        .checked_add(n)
        .filter(|&v| v <= limit)
        .ok_or("range outside lump")?;
    Ok(start..end)
}
const MAX_DENSE_LIGHTGRID_BYTES: usize = 4 * 1024 * 1024;

/// Unpacked 1-byte-per-voxel dense lightgrid for O(1) lookups when `dx * dy * dz <= 4 MiB`.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DenseLightGrid {
    first: V3,
    inv_step: V3,
    dimensions: [usize; 3],
    palette: Vec<u8>,
    voxels: Vec<u8>,
}

#[allow(dead_code)]
impl DenseLightGrid {
    pub fn sample(&self, point: V3) -> Option<[u8; 3]> {
        let [dx, dy, dz] = self.dimensions;
        let coords: V3 = [
            (point[0] * self.inv_step[0] - self.first[0]).clamp(0., (dx - 1) as f32),
            (point[1] * self.inv_step[1] - self.first[1]).clamp(0., (dy - 1) as f32),
            (point[2] * self.inv_step[2] - self.first[2]).clamp(0., (dz - 1) as f32),
        ];
        let bx = (coords[0] as usize).min(dx - 2);
        let by = (coords[1] as usize).min(dy - 2);
        let bz = (coords[2] as usize).min(dz - 2);
        let fx = coords[0] - bx as f32;
        let fy = coords[1] - by as f32;
        let fz = coords[2] - bz as f32;
        let wx = [1. - fx, fx];
        let wy = [1. - fy, fy];
        let wz = [1. - fz, fz];

        let mut rgb = [0.0f32; 3];
        let mut total = 0.0f32;
        for (ox, &wxv) in wx.iter().enumerate() {
            if wxv == 0. {
                continue;
            }
            let x_off = (bx + ox) * dy;
            for (oy, &wyv) in wy.iter().enumerate() {
                let wxy = wxv * wyv;
                if wxy == 0. {
                    continue;
                }
                let idx = (x_off + by + oy) * dz + bz;
                if wz[0] > 0. {
                    let c0 = usize::from(self.voxels[idx]);
                    if c0 != 0 {
                        let w = wxy * wz[0];
                        let p = &self.palette[c0 * 3..c0 * 3 + 3];
                        rgb[0] += f32::from(p[0]) * w;
                        rgb[1] += f32::from(p[1]) * w;
                        rgb[2] += f32::from(p[2]) * w;
                        total += w;
                    }
                }
                if wz[1] > 0. {
                    let c1 = usize::from(self.voxels[idx + 1]);
                    if c1 != 0 {
                        let w = wxy * wz[1];
                        let p = &self.palette[c1 * 3..c1 * 3 + 3];
                        rgb[0] += f32::from(p[0]) * w;
                        rgb[1] += f32::from(p[1]) * w;
                        rgb[2] += f32::from(p[2]) * w;
                        total += w;
                    }
                }
            }
        }
        (total > 0.).then(|| rgb.map(|v| (v / total).round() as u8))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LightGrid {
    pub(crate) first: V3,
    pub(crate) step: V3,
    pub(crate) dimensions: [usize; 3],
    pub(crate) palette: Vec<u8>,
    pub(crate) offsets: Vec<u16>,
    pub(crate) data: Vec<u8>,
}
impl LightGrid {
    fn new(
        bounds: Bounds,
        version: i32,
        palette: &[u8],
        offsets: &[u8],
        data: &[u8],
    ) -> Option<Self> {
        let step = match version {
            21 => [80.; 3],
            20 => [48., 48., 64.],
            _ => [32.; 3],
        };
        let first = array::from_fn(|i| (bounds.0[i] / step[i]).ceil());
        let dimensions =
            array::from_fn(|i| ((bounds.1[i] / step[i]).floor() - first[i] + 1.) as usize);
        if palette.len() != 768
            || dimensions.iter().any(|&n| !(2..=65536).contains(&n))
            || dimensions[0].checked_mul(dimensions[1] + 1)? != offsets.len() / 2
        {
            return None;
        }
        Some(Self {
            first,
            step,
            dimensions,
            palette: palette.to_vec(),
            offsets: offsets
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect(),
            data: data.to_vec(),
        })
    }

    /// Unpacks the RLE lightgrid into a dense 1-byte/voxel volume when `dx * dy * dz <= 4 MiB`.
    #[allow(dead_code)]
    pub fn unpack_dense(&self) -> Option<DenseLightGrid> {
        let [dx, dy, dz] = self.dimensions;
        if self.palette.len() != 768 || self.dimensions.iter().any(|&n| n < 2) {
            return None;
        }
        let needed_offsets = dx.checked_mul(dy.checked_add(1)?)?;
        if self.offsets.len() < needed_offsets {
            return None;
        }
        let total = dx.checked_mul(dy)?.checked_mul(dz)?;
        if total > MAX_DENSE_LIGHTGRID_BYTES {
            return None;
        }
        let mut voxels = vec![0u8; total];
        for x in 0..dx {
            let base_off = usize::from(self.offsets[x]) * 256;
            let row_off = dx + x * dy;
            for y in 0..dy {
                let start = base_off + usize::from(self.offsets[row_off + y]);
                let Some(mut data) = self.data.get(start..) else {
                    continue;
                };
                let col_base = (x * dy + y) * dz;
                let mut z = 0usize;
                while z < dz {
                    let Some((&tag, rest)) = data.split_first() else {
                        break;
                    };
                    let run = tag as i8;
                    if run < 0 {
                        let n = usize::from(run.unsigned_abs());
                        let avail = rest.len().min(n);
                        let write = avail.min(dz - z);
                        voxels[col_base + z..col_base + z + write].copy_from_slice(&rest[..write]);
                        z += n;
                        let Some(next) = rest.get(n..) else {
                            break;
                        };
                        data = next;
                    } else {
                        let n = usize::from(tag) + 2;
                        let Some(&val) = rest.first() else {
                            break;
                        };
                        let write = n.min(dz - z);
                        if val != 0 {
                            voxels[col_base + z..col_base + z + write].fill(val);
                        }
                        z += n;
                        let Some(next) = rest.get(1..) else {
                            break;
                        };
                        data = next;
                    }
                }
            }
        }
        Some(DenseLightGrid {
            first: self.first,
            inv_step: [1. / self.step[0], 1. / self.step[1], 1. / self.step[2]],
            dimensions: self.dimensions,
            palette: self.palette.clone(),
            voxels,
        })
    }

    #[cfg(test)]
    fn color(&self, x: usize, y: usize, mut z: usize) -> Option<&[u8]> {
        let index = self.dimensions[0] + x * self.dimensions[1] + y;
        let start = usize::from(self.offsets[x]) * 256 + usize::from(self.offsets[index]);
        let mut data = self.data.get(start..)?;
        loop {
            let (&tag, rest) = data.split_first()?;
            let run = tag as i8;
            let (n, literal) = if run < 0 {
                (usize::from(run.unsigned_abs()), true)
            } else {
                (usize::from(tag) + 2, false)
            };
            if z < n {
                let color = usize::from(*rest.get(if literal { z } else { 0 })?);
                return (color != 0).then(|| &self.palette[color * 3..color * 3 + 3]);
            }
            z -= n;
            data = rest.get(if literal { n } else { 1 }..)?;
        }
    }

    /// Reads both `(x, y, z0)` and `(x, y, z0 + 1)` in a single RLE column walk (4 walks per
    /// trilinear sample instead of 8).
    fn color_pair(&self, x: usize, y: usize, mut z: usize) -> (Option<&[u8]>, Option<&[u8]>) {
        let index = self.dimensions[0] + x * self.dimensions[1] + y;
        let Some(&off_x) = self.offsets.get(x) else {
            return (None, None);
        };
        let Some(&off_xy) = self.offsets.get(index) else {
            return (None, None);
        };
        let start = usize::from(off_x) * 256 + usize::from(off_xy);
        let Some(mut data) = self.data.get(start..) else {
            return (None, None);
        };
        loop {
            let Some((&tag, rest)) = data.split_first() else {
                return (None, None);
            };
            let run = tag as i8;
            let (n, literal) = if run < 0 {
                (usize::from(run.unsigned_abs()), true)
            } else {
                (usize::from(tag) + 2, false)
            };
            if z < n {
                let idx0 = match rest.get(if literal { z } else { 0 }) {
                    Some(&v) => usize::from(v),
                    None => return (None, None),
                };
                let c0 = (idx0 != 0).then(|| &self.palette[idx0 * 3..idx0 * 3 + 3]);
                if z + 1 < n {
                    let idx1 = if literal {
                        match rest.get(z + 1) {
                            Some(&v) => usize::from(v),
                            None => return (c0, None),
                        }
                    } else {
                        idx0
                    };
                    let c1 = (idx1 != 0).then(|| &self.palette[idx1 * 3..idx1 * 3 + 3]);
                    return (c0, c1);
                }
                let Some(next_data) = rest.get(if literal { n } else { 1 }..) else {
                    return (c0, None);
                };
                let Some((&_tag1, rest1)) = next_data.split_first() else {
                    return (c0, None);
                };
                let idx1 = match rest1.first() {
                    Some(&v) => usize::from(v),
                    None => return (c0, None),
                };
                let c1 = (idx1 != 0).then(|| &self.palette[idx1 * 3..idx1 * 3 + 3]);
                return (c0, c1);
            }
            z -= n;
            let Some(next) = rest.get(if literal { n } else { 1 }..) else {
                return (None, None);
            };
            data = next;
        }
    }

    fn sample(&self, point: V3) -> Option<[u8; 3]> {
        let coords: V3 = array::from_fn(|i| {
            (point[i] / self.step[i] - self.first[i]).clamp(0., (self.dimensions[i] - 1) as f32)
        });
        let base: [usize; 3] = array::from_fn(|i| (coords[i] as usize).min(self.dimensions[i] - 2));
        let fx = coords[0] - base[0] as f32;
        let fy = coords[1] - base[1] as f32;
        let fz = coords[2] - base[2] as f32;
        let wx = [1. - fx, fx];
        let wy = [1. - fy, fy];
        let wz = [1. - fz, fz];
        let mut rgb = [0.; 3];
        let mut total = 0.;
        for (ox, &wxv) in wx.iter().enumerate() {
            if wxv == 0. {
                continue;
            }
            for (oy, &wyv) in wy.iter().enumerate() {
                let wxy = wxv * wyv;
                if wxy == 0. {
                    continue;
                }
                let (c0, c1) = self.color_pair(base[0] + ox, base[1] + oy, base[2]);
                if wz[0] > 0.
                    && let Some(color) = c0
                {
                    let w = wxy * wz[0];
                    for i in 0..3 {
                        rgb[i] += f32::from(color[i]) * w;
                    }
                    total += w;
                }
                if wz[1] > 0.
                    && let Some(color) = c1
                {
                    let w = wxy * wz[1];
                    for i in 0..3 {
                        rgb[i] += f32::from(color[i]) * w;
                    }
                    total += w;
                }
            }
        }
        (total > 0.).then(|| rgb.map(|v| (v / total).round() as u8))
    }
}
pub const MAP_BYTES: usize = 128 * 128 * 3;
impl World {
    pub fn parse(b: &[u8]) -> Result<Self, &'static str> {
        const HEADER: usize = 12 + 28 * 8;
        if b.len() < HEADER || !matches!(&b[..4], b"2015" | b"EALA") {
            return Err("invalid BSP header");
        }
        let version = int(b, 4);
        if !(17..=21).contains(&version) {
            return Err("unsupported BSP version");
        }
        let lump = |slot: usize, stride: usize| {
            let i = slot + usize::from(version <= 18 && slot > 12);
            let r = span(b, 12 + 8 * i, b.len())?;
            if (!r.is_empty() && r.start < HEADER) || !r.len().is_multiple_of(stride) {
                return Err("invalid lump layout");
            }
            Ok(&b[r])
        };
        let shader_data = lump(0, 140)?;
        let shaders: Vec<_> = shader_data
            .as_chunks::<140>()
            .0
            .iter()
            .map(|r| {
                String::from_utf8_lossy(r[..64].split(|b| *b == 0).next().unwrap()).into_owned()
            })
            .collect();
        let planes: Vec<_> = lump(1, 16)?
            .as_chunks::<16>()
            .0
            .iter()
            .map(|r| array::from_fn(|i| float(r, 4 * i)))
            .collect();
        let maps = lump(2, MAP_BYTES)?;
        let vert_lump = lump(4, 44)?;
        let parse_vert = |r: &[u8]| -> Result<Vertex, &'static str> {
            let v = Vertex {
                xyz: array::from_fn(|i| float(r, i * 4)),
                uv: [float(r, 12), float(r, 16)],
                // Retail maps leave these coordinates uninitialized on unlit patches.
                lm: [float(r, 20), float(r, 24)].map(|v| if v.is_finite() { v } else { 0. }),
                color: r[40..44].try_into().unwrap(),
            };
            if !v
                .xyz
                .iter()
                .chain(&v.uv)
                .chain(&v.lm)
                .all(|x| x.is_finite())
            {
                return Err("nonfinite BSP vertex");
            }
            Ok(v)
        };
        let mut vertices: Vec<Vertex> = if vert_lump.len() >= 2048 * 44 {
            vert_lump
                .par_chunks_exact(44)
                .map(parse_vert)
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vert_lump
                .as_chunks::<44>()
                .0
                .iter()
                .map(|raw| parse_vert(raw))
                .collect::<Result<Vec<_>, _>>()?
        };
        let disk_verts = vertices.len();
        let draw = lump(5, 4)?;
        let face_lump = lump(3, 108)?;
        let face_records = face_lump.as_chunks::<108>().0;

        enum FaceWork {
            Planar {
                vr_start: usize,
                vr_len: usize,
                ir: Range<usize>,
                idx_start: usize,
            },
            Patch {
                idx_start: usize,
            },
        }
        let mut work = Vec::new();
        let mut patch_jobs: Vec<(Range<usize>, usize, usize, u32)> = Vec::new();
        let mut faces = Vec::with_capacity(face_records.len());
        let mut total_verts = disk_verts;
        let mut total_indices = 0usize;

        for r in face_records {
            let shader = int(r, 0) as usize;
            if shader >= shaders.len() {
                return Err("invalid surface shader");
            }
            let vr = span(r, 12, disk_verts)?;
            let bounds = Bounds::of(&vertices[vr.clone()]);
            let start = total_indices as u32;
            let kind = int(r, 8);
            let lightmap = usize::try_from(int(r, 28))
                .ok()
                .filter(|_| kind != 3 && !maps.is_empty());
            if lightmap.is_some_and(|i| i >= maps.len() / MAP_BYTES) {
                return Err("invalid surface lightmap");
            }
            if int(shader_data, shader * 140 + 64) & 0x80 == 0 {
                match kind {
                    1 | 3 => {
                        let ir = span(r, 20, draw.len() / 4)?;
                        if ir.len() % 3 != 0 || total_indices + ir.len() > 32 * 1024 * 1024 {
                            return Err("invalid surface index count");
                        }
                        work.push(FaceWork::Planar {
                            vr_start: vr.start,
                            vr_len: vr.len(),
                            ir: ir.clone(),
                            idx_start: total_indices,
                        });
                        total_indices += ir.len();
                    }
                    2 => {
                        let width = int(r, 96);
                        let height = int(r, 100);
                        let (cols, rows) = validate_patch_dims(width, height, vr.len())?;
                        let nv = cols * rows;
                        let ni = 6 * (cols - 1) * (rows - 1);
                        if total_verts + nv > 8 * 1024 * 1024
                            || total_indices + ni > 32 * 1024 * 1024
                        {
                            return Err("patch geometry exceeds limit");
                        }
                        let vert_start = total_verts as u32;
                        let idx_start = total_indices;
                        patch_jobs.push((vr, width as usize, height as usize, vert_start));
                        work.push(FaceWork::Patch { idx_start });
                        total_verts += nv;
                        total_indices += ni;
                    }
                    4 => {}
                    _ => return Err("unknown surface type"),
                }
            }
            faces.push(Face {
                indices: start..total_indices as u32,
                shader,
                lightmap,
                bounds,
            });
        }

        // Tessellate all Bezier patches in parallel reading only immutable disk vertices.
        let disk_slice = &vertices[..disk_verts];
        let patch_outputs: Vec<(Vec<Vertex>, Vec<u32>)> = if patch_jobs.len() >= 4 {
            patch_jobs
                .par_iter()
                .map(|(vr, w, h, vert_start)| {
                    tessellate_patch(&disk_slice[vr.clone()], *w, *h, *vert_start)
                })
                .collect()
        } else {
            patch_jobs
                .iter()
                .map(|(vr, w, h, vert_start)| {
                    tessellate_patch(&disk_slice[vr.clone()], *w, *h, *vert_start)
                })
                .collect()
        };

        vertices.reserve(total_verts - disk_verts);
        let mut indices = vec![0u32; total_indices];
        let mut patch_iter = patch_outputs.into_iter();
        for item in work {
            match item {
                FaceWork::Planar {
                    vr_start,
                    vr_len,
                    ir,
                    idx_start,
                } => {
                    let dst = &mut indices[idx_start..idx_start + ir.len()];
                    for (slot, j) in dst.iter_mut().zip(ir) {
                        let k = int(draw, j * 4) as usize;
                        if k >= vr_len {
                            return Err("invalid surface vertex index");
                        }
                        *slot = (vr_start + k) as u32;
                    }
                }
                FaceWork::Patch { idx_start } => {
                    let (p_verts, p_indices) = patch_iter.next().unwrap();
                    vertices.extend_from_slice(&p_verts);
                    indices[idx_start..idx_start + p_indices.len()].copy_from_slice(&p_indices);
                }
            }
        }
        let marks: Vec<_> = lump(7, 4)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|r| int(r, 0) as usize)
            .collect();
        if marks.iter().any(|&i| i >= faces.len()) {
            return Err("invalid leaf surface");
        }
        let stride = if version == 17 { 56 } else { 64 };
        let mut leaves = Vec::new();
        for r in lump(8, stride)?.chunks_exact(stride) {
            let area = int(r, 4);
            if !(0..256).contains(&area) && int(r, 0) >= 0 {
                return Err("invalid leaf area");
            }
            leaves.push(Leaf {
                cluster: int(r, 0),
                area: area as usize,
                bounds: Bounds(
                    array::from_fn(|i| int(r, 8 + 4 * i) as f32),
                    array::from_fn(|i| int(r, 20 + 4 * i) as f32),
                ),
                marks: span(r, 32, marks.len())?,
            });
        }
        let data = lump(9, 36)?;
        let mut nodes = Vec::new();
        for r in data.as_chunks::<36>().0 {
            let plane = int(r, 0) as usize;
            let children = [int(r, 4), int(r, 8)];
            if plane >= planes.len()
                || children.iter().any(|&c| {
                    if c < 0 {
                        (!c) as usize >= leaves.len()
                    } else {
                        c as usize >= data.len() / 36
                    }
                })
            {
                return Err("invalid BSP node");
            }
            nodes.push(Node { plane, children });
        }
        // A BSP is a tree. Reject repeated interior nodes before traversing it.
        if !nodes.is_empty() {
            let mut visited = vec![false; nodes.len()];
            let mut stack = vec![0usize];
            while let Some(i) = stack.pop() {
                if std::mem::replace(&mut visited[i], true) {
                    return Err("repeated BSP node");
                }
                stack.extend(
                    nodes[i]
                        .children
                        .iter()
                        .filter_map(|&c| usize::try_from(c).ok()),
                );
            }
        }
        let mut models = Vec::new();
        let mut model_bounds = Vec::new();
        for r in lump(13, 40)?.as_chunks::<40>().0 {
            models.push(span(r, 24, faces.len())?);
            model_bounds.push(Bounds(
                array::from_fn(|i| float(r, i * 4)),
                array::from_fn(|i| float(r, 12 + i * 4)),
            ));
        }
        let pvs = lump(15, 1)?;
        let (vis, row_bytes) = if pvs.is_empty() {
            (Vec::new(), 0)
        } else {
            if pvs.len() < 8 {
                return Err("short PVS");
            }
            let count = int(pvs, 0) as usize;
            let row = int(pvs, 4) as usize;
            if row < count.div_ceil(8)
                || count.checked_mul(row) != Some(pvs.len() - 8)
                || leaves
                    .iter()
                    .any(|l| l.cluster >= 0 && l.cluster as usize >= count)
            {
                return Err("invalid PVS dimensions");
            }
            (pvs[8..].to_vec(), row)
        };
        let terrain =
            crate::terrain::parse_terrain(b, version, shaders.len(), maps.len() / MAP_BYTES)?;
        let base = vertices.len() as u32;
        let start = indices.len() as u32;
        vertices.extend(terrain.vertices);
        indices.extend(terrain.indices.into_iter().map(|i| i + base));
        let mut terrain = terrain.draws;
        for f in &mut terrain {
            f.indices = start + f.indices.start..start + f.indices.end;
        }
        Ok(Self {
            lighting: crate::lighting::MapLights::parse(lump(14, 1)?, lump(19, 56)?),
            grid: model_bounds.first().and_then(|bounds| {
                LightGrid::new(
                    *bounds,
                    version,
                    lump(16, 1).ok()?,
                    lump(17, 2).ok()?,
                    lump(18, 1).ok()?,
                )
            }),
            terrain,
            shader_flags: shader_data
                .as_chunks::<140>()
                .0
                .iter()
                .map(|s| int(s, 64) as u32)
                .collect(),
            shader_contents: shader_data
                .as_chunks::<140>()
                .0
                .iter()
                .map(|s| int(s, 68) as u32)
                .collect(),
            version,
            shaders,
            vertices,
            indices,
            faces,
            maps: maps.to_vec(),
            models,
            model_bounds,
            planes,
            nodes,
            leaves,
            marks,
            vis,
            row_bytes,
        })
    }
    pub fn light_at(&self, point: V3) -> [u8; 3] {
        self.grid
            .as_ref()
            .and_then(|g| g.sample(point))
            .unwrap_or([128; 3])
    }
    #[allow(dead_code)]
    pub fn unpack_light_grid(&self) -> Option<DenseLightGrid> {
        self.grid.as_ref().and_then(LightGrid::unpack_dense)
    }
    pub fn cluster(&self, point: V3) -> i32 {
        let mut cursor = 0;
        for _ in 0..=self.nodes.len() {
            if cursor < 0 {
                return self.leaves[(!cursor) as usize].cluster;
            }
            let Some(node) = self.nodes.get(cursor as usize) else {
                break;
            };
            let [x, y, z, d] = self.planes[node.plane];
            cursor = node.children[usize::from(dot([x, y, z], point) < d)];
        }
        -1
    }
    pub fn pvs(&self, from: i32, to: i32) -> bool {
        if from < 0 || self.vis.is_empty() {
            return true;
        }
        if to < 0 {
            return false;
        }
        let to = to as usize;
        self.vis
            .get(from as usize * self.row_bytes + to / 8)
            .is_some_and(|b| b & (1 << (to % 8)) != 0)
    }
    #[allow(dead_code)]
    pub fn visible_leaves(&self, rd: &refdef_t, cam: &Camera) -> Vec<bool> {
        let from = self.cluster(rd.vieworg);
        self.leaves
            .iter()
            .map(|l| {
                l.cluster >= 0
                    && self.pvs(from, l.cluster)
                    && rd
                        .areamask
                        .get(l.area / 8)
                        .is_some_and(|b| b & (1 << (l.area % 8)) == 0)
                    && cam.sees(l.bounds)
            })
            .collect()
    }
    // Bounds of neighboring BSP leaves can overlap even for objects wholly
    // behind a closed portal. Test the splitting planes for submitted geometry.
    #[allow(dead_code)]
    pub fn intersects_visible_leaf(
        &self,
        b: Bounds,
        visible: &[bool],
        stack: &mut Vec<i32>,
    ) -> bool {
        if self.nodes.is_empty() {
            return visible.first().copied().unwrap_or(false);
        }
        stack.clear();
        stack.push(0);
        while let Some(index) = stack.pop() {
            if index < 0 {
                if visible[(!index) as usize] {
                    return true;
                }
                continue;
            }
            let n = &self.nodes[index as usize];
            let [x, y, z, dist] = self.planes[n.plane];
            let normal = [x, y, z];
            let min = dot(
                normal,
                array::from_fn(|i| if normal[i] < 0. { b.1[i] } else { b.0[i] }),
            );
            let max = dot(
                normal,
                array::from_fn(|i| if normal[i] < 0. { b.0[i] } else { b.1[i] }),
            );
            if min <= dist {
                stack.push(n.children[1]);
            }
            if max > dist {
                stack.push(n.children[0]);
            }
        }
        false
    }
    #[allow(dead_code)]
    pub fn visible_faces(&self, leaves: &[bool], cam: &Camera) -> Vec<usize> {
        let mut seen = vec![false; self.faces.len()];
        for (l, visible) in self.leaves.iter().zip(leaves) {
            if !visible {
                continue;
            }
            for &i in &self.marks[l.marks.clone()] {
                seen[i] = true;
            }
        }
        self.models
            .first()
            .cloned()
            .unwrap_or(0..self.faces.len())
            .filter(|&i| {
                seen[i] && !self.faces[i].indices.is_empty() && cam.sees(self.faces[i].bounds)
            })
            .collect()
    }
}

/// Structure-of-Arrays center-extent storage padded to a multiple of 4 for 4-wide NEON culling.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct CenterExtentSoa {
    pub cx: Vec<f32>,
    pub cy: Vec<f32>,
    pub cz: Vec<f32>,
    pub ex: Vec<f32>,
    pub ey: Vec<f32>,
    pub ez: Vec<f32>,
    pub len: usize,
}

#[allow(dead_code)]
impl CenterExtentSoa {
    pub fn from_bounds(bounds: impl ExactSizeIterator<Item = Bounds>) -> Self {
        let len = bounds.len();
        let padded = len.next_multiple_of(4);
        let mut cx = Vec::with_capacity(padded);
        let mut cy = Vec::with_capacity(padded);
        let mut cz = Vec::with_capacity(padded);
        let mut ex = Vec::with_capacity(padded);
        let mut ey = Vec::with_capacity(padded);
        let mut ez = Vec::with_capacity(padded);
        for b in bounds {
            cx.push((b.0[0] + b.1[0]) * 0.5);
            cy.push((b.0[1] + b.1[1]) * 0.5);
            cz.push((b.0[2] + b.1[2]) * 0.5);
            ex.push((b.1[0] - b.0[0]) * 0.5);
            ey.push((b.1[1] - b.0[1]) * 0.5);
            ez.push((b.1[2] - b.0[2]) * 0.5);
        }
        cx.resize(padded, f32::NAN);
        cy.resize(padded, f32::NAN);
        cz.resize(padded, f32::NAN);
        ex.resize(padded, f32::NAN);
        ey.resize(padded, f32::NAN);
        ez.resize(padded, f32::NAN);
        Self {
            cx,
            cy,
            cz,
            ex,
            ey,
            ez,
            len,
        }
    }

    #[inline]
    pub fn get(&self, i: usize) -> (V3, V3) {
        (
            [self.cx[i], self.cy[i], self.cz[i]],
            [self.ex[i], self.ey[i], self.ez[i]],
        )
    }

    #[inline]
    pub fn sees_4(&self, cam: &Camera, base: usize) -> u8 {
        cam.sees_4(
            [
                self.cx[base],
                self.cx[base + 1],
                self.cx[base + 2],
                self.cx[base + 3],
            ],
            [
                self.cy[base],
                self.cy[base + 1],
                self.cy[base + 2],
                self.cy[base + 3],
            ],
            [
                self.cz[base],
                self.cz[base + 1],
                self.cz[base + 2],
                self.cz[base + 3],
            ],
            [
                self.ex[base],
                self.ex[base + 1],
                self.ex[base + 2],
                self.ex[base + 3],
            ],
            [
                self.ey[base],
                self.ey[base + 1],
                self.ey[base + 2],
                self.ey[base + 3],
            ],
            [
                self.ez[base],
                self.ez[base + 1],
                self.ez[base + 2],
                self.ez[base + 3],
            ],
        )
    }

    #[inline]
    pub fn sees_4_indexed(&self, cam: &Camera, idx: [usize; 4]) -> u8 {
        cam.sees_4(
            [
                self.cx[idx[0]],
                self.cx[idx[1]],
                self.cx[idx[2]],
                self.cx[idx[3]],
            ],
            [
                self.cy[idx[0]],
                self.cy[idx[1]],
                self.cy[idx[2]],
                self.cy[idx[3]],
            ],
            [
                self.cz[idx[0]],
                self.cz[idx[1]],
                self.cz[idx[2]],
                self.cz[idx[3]],
            ],
            [
                self.ex[idx[0]],
                self.ex[idx[1]],
                self.ex[idx[2]],
                self.ex[idx[3]],
            ],
            [
                self.ey[idx[0]],
                self.ey[idx[1]],
                self.ey[idx[2]],
                self.ey[idx[3]],
            ],
            [
                self.ez[idx[0]],
                self.ez[idx[1]],
                self.ez[idx[2]],
                self.ez[idx[3]],
            ],
        )
    }
}

/// Inline BSP splitting-plane node for cache-friendly branchless traversal.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct AccelNode {
    pub plane: [f32; 4],
    pub abs_normal: [f32; 3],
    pub children: [i32; 2],
}

/// Cached `(cluster, areamask) -> pvs_leaves` entry.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct PvsSlot {
    pub valid: bool,
    pub cluster: i32,
    pub areamask: [u8; 32],
    pub pvs_leaves: Vec<u32>,
}

impl Default for PvsSlot {
    fn default() -> Self {
        Self {
            valid: false,
            cluster: i32::MIN,
            areamask: [0; 32],
            pvs_leaves: Vec::new(),
        }
    }
}

/// 2-slot PVS cache: slot 0 = main view, slot 1 = sky portal view.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct PvsCache {
    pub slots: [PvsSlot; 2],
}

#[allow(dead_code)]
impl PvsCache {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn invalidate(&mut self) {
        for slot in &mut self.slots {
            slot.valid = false;
            slot.pvs_leaves.clear();
        }
    }
}

/// Reusable generation-stamped visibility scratch buffers (zero per-frame heap allocations).
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct VisScratch {
    pub visible_leaves: Vec<u64>,
    pub visible_leaf_list: Vec<u32>,
    pub node_vis_stamp: Vec<u32>,
    pub face_vis_stamp: Vec<u32>,
    pub prop_vis_stamp: Vec<u32>,
    pub deformed_prop_vis_stamp: Vec<u32>,
    pub stack: Vec<i32>,
    pub frame_stamp: u32,
}

#[allow(dead_code)]
impl VisScratch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_frame(&mut self, accel: &WorldAccel) {
        let leaf_words = accel.num_leaves.div_ceil(64);
        self.visible_leaves.resize(leaf_words, 0);
        self.visible_leaves.fill(0);
        self.visible_leaf_list.clear();
        self.node_vis_stamp.resize(accel.num_nodes, 0);
        self.face_vis_stamp.resize(accel.num_faces, 0);
        self.prop_vis_stamp.resize(accel.num_props, 0);
        self.deformed_prop_vis_stamp
            .resize(accel.num_deformed_props, 0);
        self.frame_stamp = self.frame_stamp.wrapping_add(1);
        if self.frame_stamp == 0 {
            self.node_vis_stamp.fill(0);
            self.face_vis_stamp.fill(0);
            self.prop_vis_stamp.fill(0);
            self.deformed_prop_vis_stamp.fill(0);
            self.frame_stamp = 1;
        }
    }
}

/// Precomputed BSP visibility, inverted prop-leaf CSR, SoA culling, unpacked lightgrid,
/// and spatial light-grid acceleration structure built once per loaded map.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct WorldAccel {
    pub num_nodes: usize,
    pub num_leaves: usize,
    pub num_faces: usize,
    pub num_props: usize,
    pub num_deformed_props: usize,
    pub num_clusters: usize,
    pub nodes: Vec<AccelNode>,
    pub node_bounds: Vec<Bounds>,
    pub node_parents: Vec<i32>,
    pub leaf_parents: Vec<i32>,
    pub cluster_leaf_offsets: Vec<u32>,
    pub cluster_leaves: Vec<u32>,
    pub valid_leaves: Vec<u32>,
    pub leaf_ce: CenterExtentSoa,
    pub face_ce: CenterExtentSoa,
    pub prop_ce: CenterExtentSoa,
    pub deformed_prop_ce: CenterExtentSoa,
    pub leaf_world_face_offsets: Vec<u32>,
    pub leaf_world_faces: Vec<u32>,
    pub leaf_sky_shader: Vec<Option<usize>>,
    pub leaf_prop_offsets: Vec<u32>,
    pub leaf_props: Vec<u32>,
    pub leaf_deformed_prop_offsets: Vec<u32>,
    pub leaf_deformed_props: Vec<u32>,
    pub light_grid: Option<DenseLightGrid>,
    pub light_accel: crate::lighting::MapLightsAccel,
}

#[allow(dead_code)]
impl WorldAccel {
    pub fn build(world: &World, prop_bounds: &[Bounds], deformed_bounds: &[Bounds]) -> Self {
        Self::build_with_kinds(world, None, prop_bounds, deformed_bounds)
    }

    pub fn build_with_kinds(
        world: &World,
        kinds: Option<&[crate::sky::SurfaceKind]>,
        prop_bounds: &[Bounds],
        deformed_bounds: &[Bounds],
    ) -> Self {
        let num_nodes = world.nodes.len();
        let num_leaves = world.leaves.len();
        let num_faces = world.faces.len();

        let nodes: Vec<AccelNode> = world
            .nodes
            .iter()
            .map(|n| {
                let p = world.planes[n.plane];
                AccelNode {
                    plane: p,
                    abs_normal: [p[0].abs(), p[1].abs(), p[2].abs()],
                    children: n.children,
                }
            })
            .collect();

        // Build parent pointers.
        let mut node_parents = vec![-1i32; num_nodes];
        let mut leaf_parents = vec![-1i32; num_leaves];
        for (ni, n) in world.nodes.iter().enumerate() {
            for &c in &n.children {
                if c < 0 {
                    let li = (!c) as usize;
                    if li < num_leaves {
                        leaf_parents[li] = ni as i32;
                    }
                } else {
                    let ci = c as usize;
                    if ci < num_nodes {
                        node_parents[ci] = ni as i32;
                    }
                }
            }
        }

        // Bottom-up node bounds over visible-candidate (cluster >= 0) leaves.
        let mut node_bounds = vec![Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]); num_nodes];
        if num_nodes > 0 {
            let mut order = Vec::with_capacity(num_nodes);
            let mut visited = vec![false; num_nodes];
            let mut stack = vec![0usize];
            while let Some(ni) = stack.pop() {
                if visited[ni] {
                    continue;
                }
                visited[ni] = true;
                order.push(ni);
                for &c in &world.nodes[ni].children {
                    if c >= 0 {
                        let ci = c as usize;
                        if ci < num_nodes {
                            stack.push(ci);
                        }
                    }
                }
            }
            let union_bounds = |a: Bounds, b: Bounds| Bounds(
                [a.0[0].min(b.0[0]), a.0[1].min(b.0[1]), a.0[2].min(b.0[2])],
                [a.1[0].max(b.1[0]), a.1[1].max(b.1[1]), a.1[2].max(b.1[2])],
            );
            for &ni in order.iter().rev() {
                let mut b = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                for &c in &world.nodes[ni].children {
                    if c < 0 {
                        let li = (!c) as usize;
                        if let Some(leaf) = world.leaves.get(li)
                            && leaf.cluster >= 0
                        {
                            b = union_bounds(b, leaf.bounds);
                        }
                    } else {
                        let ci = c as usize;
                        if let Some(&cb) = node_bounds.get(ci) {
                            b = union_bounds(b, cb);
                        }
                    }
                }
                node_bounds[ni] = b;
            }
        }

        // CSR cluster_leaves and valid_leaves.
        let mut max_cluster = -1i32;
        let mut valid_leaves = Vec::new();
        for (li, leaf) in world.leaves.iter().enumerate() {
            if leaf.cluster >= 0 {
                max_cluster = max_cluster.max(leaf.cluster);
                valid_leaves.push(li as u32);
            }
        }
        let num_clusters = if max_cluster >= 0 {
            (max_cluster as usize) + 1
        } else {
            0
        };
        let mut cluster_counts = vec![0u32; num_clusters];
        for &li in &valid_leaves {
            cluster_counts[world.leaves[li as usize].cluster as usize] += 1;
        }
        let mut cluster_leaf_offsets = Vec::with_capacity(num_clusters + 1);
        let mut running = 0u32;
        cluster_leaf_offsets.push(0);
        for &c in &cluster_counts {
            running += c;
            cluster_leaf_offsets.push(running);
        }
        let mut cluster_leaves = vec![0u32; running as usize];
        let mut cursors = cluster_leaf_offsets[..num_clusters].to_vec();
        for &li in &valid_leaves {
            let c = world.leaves[li as usize].cluster as usize;
            let dst = cursors[c] as usize;
            cluster_leaves[dst] = li;
            cursors[c] += 1;
        }

        // Pre-filtered leaf_world_faces (world model 0, non-empty, non-Hidden) & leaf_sky_shader.
        let world_face_range = world
            .models
            .first()
            .cloned()
            .unwrap_or(0..world.faces.len());
        let is_hidden = |shader: usize| -> bool {
            if let Some(k) = kinds.and_then(|ks| ks.get(shader)) {
                *k == crate::sky::SurfaceKind::Hidden
            } else {
                let flags = world.shader_flags.get(shader).copied().unwrap_or(0);
                flags & (crate::sky::SURF_NODRAW | crate::sky::SURF_HINT) != 0
            }
        };
        let is_sky = |shader: usize| -> bool {
            if let Some(k) = kinds.and_then(|ks| ks.get(shader)) {
                *k == crate::sky::SurfaceKind::Sky
            } else {
                let flags = world.shader_flags.get(shader).copied().unwrap_or(0);
                flags & crate::sky::SURF_SKY != 0
            }
        };

        let mut leaf_world_face_offsets = Vec::with_capacity(num_leaves + 1);
        let mut leaf_world_faces = Vec::new();
        let mut leaf_sky_shader = Vec::with_capacity(num_leaves);
        let mut face_seen = vec![0u32; num_faces];
        let mut seen_stamp = 0u32;

        leaf_world_face_offsets.push(0);
        for leaf in &world.leaves {
            seen_stamp = seen_stamp.wrapping_add(1);
            if seen_stamp == 0 {
                face_seen.fill(0);
                seen_stamp = 1;
            }
            let mut sky_sh = None;
            if let Some(mark_slice) = world.marks.get(leaf.marks.clone()) {
                for &fi in mark_slice {
                    if !world_face_range.contains(&fi) || face_seen[fi] == seen_stamp {
                        continue;
                    }
                    face_seen[fi] = seen_stamp;
                    let face = &world.faces[fi];
                    if face.indices.is_empty() || is_hidden(face.shader) {
                        continue;
                    }
                    if sky_sh.is_none() && is_sky(face.shader) {
                        sky_sh = Some(face.shader);
                    }
                    leaf_world_faces.push(fi as u32);
                }
            }
            leaf_world_face_offsets.push(leaf_world_faces.len() as u32);
            leaf_sky_shader.push(sky_sh);
        }

        // Inverted CSR leaf_props & leaf_deformed_props via exact BSP splitting-plane traversal.
        let (leaf_prop_offsets, leaf_props) = build_inverted_leaf_csr(world, prop_bounds);
        let (leaf_deformed_prop_offsets, leaf_deformed_props) =
            build_inverted_leaf_csr(world, deformed_bounds);

        // SoA CenterExtent arrays.
        let leaf_ce = CenterExtentSoa::from_bounds(world.leaves.iter().map(|l| l.bounds));
        let face_ce = CenterExtentSoa::from_bounds(world.faces.iter().map(|f| f.bounds));
        let prop_ce = CenterExtentSoa::from_bounds(prop_bounds.iter().copied());
        let deformed_prop_ce = CenterExtentSoa::from_bounds(deformed_bounds.iter().copied());

        let light_grid = world.unpack_light_grid();
        let light_accel = world.lighting.build_accel();

        Self {
            num_nodes,
            num_leaves,
            num_faces,
            num_props: prop_bounds.len(),
            num_deformed_props: deformed_bounds.len(),
            num_clusters,
            nodes,
            node_bounds,
            node_parents,
            leaf_parents,
            cluster_leaf_offsets,
            cluster_leaves,
            valid_leaves,
            leaf_ce,
            face_ce,
            prop_ce,
            deformed_prop_ce,
            leaf_world_face_offsets,
            leaf_world_faces,
            leaf_sky_shader,
            leaf_prop_offsets,
            leaf_props,
            leaf_deformed_prop_offsets,
            leaf_deformed_props,
            light_grid,
            light_accel,
        }
    }

    /// Computes frustum+PVS+areamask visible leaves using the 2-slot `PvsCache` (slot 0 = main
    /// view, slot 1 = sky portal), 4-wide NEON leaf frustum culling, and bottom-up ancestor node
    /// stamping into `scratch`.
    pub fn compute_visible_leaves(
        &self,
        world: &World,
        rd: &refdef_t,
        cam: &Camera,
        slot: usize,
        pvs_cache: &mut PvsCache,
        scratch: &mut VisScratch,
    ) {
        scratch.begin_frame(self);
        let cluster = world.cluster(rd.vieworg);
        let pvs_slot = &mut pvs_cache.slots[slot.min(1)];
        if !pvs_slot.valid || pvs_slot.cluster != cluster || pvs_slot.areamask != rd.areamask {
            pvs_slot.pvs_leaves.clear();
            if cluster < 0 || world.vis.is_empty() {
                for &leaf_idx in &self.valid_leaves {
                    let area = world.leaves[leaf_idx as usize].area;
                    if rd
                        .areamask
                        .get(area / 8)
                        .is_some_and(|b| b & (1 << (area % 8)) == 0)
                    {
                        pvs_slot.pvs_leaves.push(leaf_idx);
                    }
                }
            } else {
                let row_start = cluster as usize * world.row_bytes;
                let row_end = (row_start + world.row_bytes).min(world.vis.len());
                if let Some(row) = world.vis.get(row_start..row_end) {
                    for (byte_idx, &bits) in row.iter().enumerate() {
                        let mut b = bits;
                        while b != 0 {
                            let tz = b.trailing_zeros() as usize;
                            b &= b - 1;
                            let c = byte_idx * 8 + tz;
                            if c < self.num_clusters {
                                let start = self.cluster_leaf_offsets[c] as usize;
                                let end = self.cluster_leaf_offsets[c + 1] as usize;
                                for &leaf_idx in &self.cluster_leaves[start..end] {
                                    let area = world.leaves[leaf_idx as usize].area;
                                    if rd
                                        .areamask
                                        .get(area / 8)
                                        .is_some_and(|m| m & (1 << (area % 8)) == 0)
                                    {
                                        pvs_slot.pvs_leaves.push(leaf_idx);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            pvs_slot.cluster = cluster;
            pvs_slot.areamask = rd.areamask;
            pvs_slot.valid = true;
        }

        let stamp = scratch.frame_stamp;
        let mark_leaf = |li: usize, scratch: &mut VisScratch| {
            scratch.visible_leaves[li >> 6] |= 1u64 << (li & 63);
            scratch.visible_leaf_list.push(li as u32);
            let mut p = self.leaf_parents[li];
            while p >= 0 {
                let pi = p as usize;
                if scratch.node_vis_stamp[pi] == stamp {
                    break;
                }
                scratch.node_vis_stamp[pi] = stamp;
                p = self.node_parents[pi];
            }
        };

        let candidates = pvs_slot.pvs_leaves.as_slice();
        let (chunks, rem) = candidates.as_chunks::<4>();
        for &[l0, l1, l2, l3] in chunks {
            let idx = [l0 as usize, l1 as usize, l2 as usize, l3 as usize];
            let mask = self.leaf_ce.sees_4_indexed(cam, idx);
            if mask != 0 {
                for (lane, &li) in idx.iter().enumerate() {
                    if mask & (1u8 << lane) != 0 {
                        mark_leaf(li, scratch);
                    }
                }
            }
        }
        for &l in rem {
            let li = l as usize;
            let (c, e) = self.leaf_ce.get(li);
            if cam.sees_center_extent(c, e) {
                mark_leaf(li, scratch);
            }
        }
    }

    /// Fast branchless center-extent BSP traversal with immediate subtree pruning whenever
    /// `node_vis_stamp[node] != frame_stamp`.
    pub fn intersects_visible_leaf_stamped(
        &self,
        bounds: Bounds,
        vis_leaves: &[u64],
        node_vis_stamp: &[u32],
        frame_stamp: u32,
        stack: &mut Vec<i32>,
    ) -> bool {
        if self.nodes.is_empty() {
            return vis_leaves.first().is_some_and(|&w| (w & 1) != 0);
        }
        if node_vis_stamp.first().copied() != Some(frame_stamp) {
            return false;
        }
        let c = [
            (bounds.0[0] + bounds.1[0]) * 0.5,
            (bounds.0[1] + bounds.1[1]) * 0.5,
            (bounds.0[2] + bounds.1[2]) * 0.5,
        ];
        let e = [
            (bounds.1[0] - bounds.0[0]) * 0.5,
            (bounds.1[1] - bounds.0[1]) * 0.5,
            (bounds.1[2] - bounds.0[2]) * 0.5,
        ];
        stack.clear();
        stack.push(0);
        while let Some(index) = stack.pop() {
            if index < 0 {
                let li = (!index) as usize;
                if vis_leaves
                    .get(li >> 6)
                    .is_some_and(|&w| (w & (1u64 << (li & 63))) != 0)
                {
                    return true;
                }
                continue;
            }
            let ni = index as usize;
            if node_vis_stamp[ni] != frame_stamp {
                continue;
            }
            let n = &self.nodes[ni];
            let p = n.plane;
            let a = n.abs_normal;
            let d = p[0] * c[0] + p[1] * c[1] + p[2] * c[2];
            let r = a[0] * e[0] + a[1] * e[1] + a[2] * e[2];
            let dist = p[3];
            if d - r <= dist {
                let child = n.children[1];
                if child < 0 {
                    let li = (!child) as usize;
                    if vis_leaves
                        .get(li >> 6)
                        .is_some_and(|&w| (w & (1u64 << (li & 63))) != 0)
                    {
                        return true;
                    }
                } else if node_vis_stamp[child as usize] == frame_stamp {
                    stack.push(child);
                }
            }
            if d + r > dist {
                let child = n.children[0];
                if child < 0 {
                    let li = (!child) as usize;
                    if vis_leaves
                        .get(li >> 6)
                        .is_some_and(|&w| (w & (1u64 << (li & 63))) != 0)
                    {
                        return true;
                    }
                } else if node_vis_stamp[child as usize] == frame_stamp {
                    stack.push(child);
                }
            }
        }
        false
    }

    /// Collects deduplicated, 4-wide NEON frustum-culled world faces across all visible leaves.
    pub fn collect_visible_faces(
        &self,
        cam: &Camera,
        scratch: &mut VisScratch,
        out_faces: &mut Vec<usize>,
    ) {
        out_faces.clear();
        let stamp = scratch.frame_stamp;
        let mut batch = [0usize; 4];
        let mut batch_len = 0usize;
        for &leaf_idx in &scratch.visible_leaf_list {
            let li = leaf_idx as usize;
            let start = self.leaf_world_face_offsets[li] as usize;
            let end = self.leaf_world_face_offsets[li + 1] as usize;
            for &face_idx in &self.leaf_world_faces[start..end] {
                let fi = face_idx as usize;
                if scratch.face_vis_stamp[fi] == stamp {
                    continue;
                }
                scratch.face_vis_stamp[fi] = stamp;
                batch[batch_len] = fi;
                batch_len += 1;
                if batch_len == 4 {
                    let mask = self.face_ce.sees_4_indexed(cam, batch);
                    if mask != 0 {
                        for (lane, &fi) in batch.iter().enumerate() {
                            if mask & (1u8 << lane) != 0 {
                                out_faces.push(fi);
                            }
                        }
                    }
                    batch_len = 0;
                }
            }
        }
        for &fi in &batch[..batch_len] {
            let (c, e) = self.face_ce.get(fi);
            if cam.sees_center_extent(c, e) {
                out_faces.push(fi);
            }
        }
    }

    /// Collects deduplicated, 4-wide NEON frustum-culled static props from inverted `leaf_props`.
    pub fn collect_visible_props(
        &self,
        cam: &Camera,
        scratch: &mut VisScratch,
        out_props: &mut Vec<usize>,
    ) {
        out_props.clear();
        let stamp = scratch.frame_stamp;
        let mut batch = [0usize; 4];
        let mut batch_len = 0usize;
        for &leaf_idx in &scratch.visible_leaf_list {
            let li = leaf_idx as usize;
            let start = self.leaf_prop_offsets[li] as usize;
            let end = self.leaf_prop_offsets[li + 1] as usize;
            for &prop_idx in &self.leaf_props[start..end] {
                let pi = prop_idx as usize;
                if scratch.prop_vis_stamp[pi] == stamp {
                    continue;
                }
                scratch.prop_vis_stamp[pi] = stamp;
                batch[batch_len] = pi;
                batch_len += 1;
                if batch_len == 4 {
                    let mask = self.prop_ce.sees_4_indexed(cam, batch);
                    if mask != 0 {
                        for (lane, &pi) in batch.iter().enumerate() {
                            if mask & (1u8 << lane) != 0 {
                                out_props.push(pi);
                            }
                        }
                    }
                    batch_len = 0;
                }
            }
        }
        for &pi in &batch[..batch_len] {
            let (c, e) = self.prop_ce.get(pi);
            if cam.sees_center_extent(c, e) {
                out_props.push(pi);
            }
        }
    }

    /// Collects deduplicated, 4-wide NEON frustum-culled deformed props from `leaf_deformed_props`.
    pub fn collect_visible_deformed_props(
        &self,
        cam: &Camera,
        scratch: &mut VisScratch,
        out_props: &mut Vec<usize>,
    ) {
        out_props.clear();
        let stamp = scratch.frame_stamp;
        let mut batch = [0usize; 4];
        let mut batch_len = 0usize;
        for &leaf_idx in &scratch.visible_leaf_list {
            let li = leaf_idx as usize;
            let start = self.leaf_deformed_prop_offsets[li] as usize;
            let end = self.leaf_deformed_prop_offsets[li + 1] as usize;
            for &prop_idx in &self.leaf_deformed_props[start..end] {
                let pi = prop_idx as usize;
                if scratch.deformed_prop_vis_stamp[pi] == stamp {
                    continue;
                }
                scratch.deformed_prop_vis_stamp[pi] = stamp;
                batch[batch_len] = pi;
                batch_len += 1;
                if batch_len == 4 {
                    let mask = self.deformed_prop_ce.sees_4_indexed(cam, batch);
                    if mask != 0 {
                        for (lane, &pi) in batch.iter().enumerate() {
                            if mask & (1u8 << lane) != 0 {
                                out_props.push(pi);
                            }
                        }
                    }
                    batch_len = 0;
                }
            }
        }
        for &pi in &batch[..batch_len] {
            let (c, e) = self.deformed_prop_ce.get(pi);
            if cam.sees_center_extent(c, e) {
                out_props.push(pi);
            }
        }
    }

    /// O(1) dense lightgrid lookup when unpacked (`<= 4 MiB`), falling back to 4-walk RLE.
    #[inline]
    pub fn light_at(&self, world: &World, point: V3) -> [u8; 3] {
        if let Some(dense) = &self.light_grid {
            dense.sample(point).unwrap_or([128; 3])
        } else {
            world.light_at(point)
        }
    }
}

fn build_inverted_leaf_csr(world: &World, bounds_list: &[Bounds]) -> (Vec<u32>, Vec<u32>) {
    let num_leaves = world.leaves.len();
    let mut counts = vec![0u32; num_leaves];
    let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(bounds_list.len() * 2);
    let mut leaf_seen = vec![0u32; num_leaves];
    let mut stamp = 0u32;
    let mut stack = Vec::with_capacity(64);

    for (item_idx, &b) in bounds_list.iter().enumerate() {
        if world.nodes.is_empty() {
            if world.leaves.first().is_some_and(|l| l.cluster >= 0) {
                counts[0] += 1;
                pairs.push((0, item_idx as u32));
            }
            continue;
        }
        stamp = stamp.wrapping_add(1);
        if stamp == 0 {
            leaf_seen.fill(0);
            stamp = 1;
        }
        stack.clear();
        stack.push(0);
        while let Some(index) = stack.pop() {
            if index < 0 {
                let li = (!index) as usize;
                if li < num_leaves && world.leaves[li].cluster >= 0 && leaf_seen[li] != stamp {
                    leaf_seen[li] = stamp;
                    counts[li] += 1;
                    pairs.push((li as u32, item_idx as u32));
                }
                continue;
            }
            let n = &world.nodes[index as usize];
            let [x, y, z, dist] = world.planes[n.plane];
            let normal = [x, y, z];
            let min = dot(
                normal,
                array::from_fn(|i| if normal[i] < 0. { b.1[i] } else { b.0[i] }),
            );
            let max = dot(
                normal,
                array::from_fn(|i| if normal[i] < 0. { b.0[i] } else { b.1[i] }),
            );
            if min <= dist {
                stack.push(n.children[1]);
            }
            if max > dist {
                stack.push(n.children[0]);
            }
        }
    }

    let mut offsets = Vec::with_capacity(num_leaves + 1);
    let mut running = 0u32;
    offsets.push(0);
    for &c in &counts {
        running += c;
        offsets.push(running);
    }
    let mut items = vec![0u32; running as usize];
    let mut cursors = offsets[..num_leaves].to_vec();
    for (li, item_idx) in pairs {
        let dst = cursors[li as usize] as usize;
        items[dst] = item_idx;
        cursors[li as usize] += 1;
    }
    (offsets, items)
}
const PATCH_STEPS: usize = 4;

fn validate_patch_dims(
    width: i32,
    height: i32,
    control_len: usize,
) -> Result<(usize, usize), &'static str> {
    if !(3..=129).contains(&width)
        || !(3..=129).contains(&height)
        || width % 2 == 0
        || height % 2 == 0
        || (width * height) as usize != control_len
    {
        return Err("invalid patch dimensions");
    }
    let cols = (width as usize / 2) * PATCH_STEPS + 1;
    let rows = (height as usize / 2) * PATCH_STEPS + 1;
    Ok((cols, rows))
}

// Sample each quadratic Bezier span on a shared grid within the patch.
fn tessellate_patch(
    controls: &[Vertex],
    w: usize,
    h: usize,
    start: u32,
) -> (Vec<Vertex>, Vec<u32>) {
    let cols = (w / 2) * PATCH_STEPS + 1;
    let rows = (h / 2) * PATCH_STEPS + 1;
    let mut vertices = Vec::with_capacity(cols * rows);
    let mut indices = Vec::with_capacity(6 * (cols - 1) * (rows - 1));
    let basis = |k: usize, dim: usize| {
        let span = (k / PATCH_STEPS).min(dim / 2 - 1);
        let t = (k - span * PATCH_STEPS) as f32 / PATCH_STEPS as f32;
        (span * 2, [(1. - t) * (1. - t), 2. * t * (1. - t), t * t])
    };
    for y in 0..rows {
        let (cy, wy) = basis(y, h);
        for x in 0..cols {
            let (cx, wx) = basis(x, w);
            let mut v = Vertex::default();
            let mut rgba = [0.; 4];
            for (j, &a) in wy.iter().enumerate() {
                for (i, &b) in wx.iter().enumerate() {
                    let c = controls[(cy + j) * w + cx + i];
                    let t = a * b;
                    for k in 0..3 {
                        v.xyz[k] += t * c.xyz[k];
                    }
                    for k in 0..2 {
                        v.uv[k] += t * c.uv[k];
                        v.lm[k] += t * c.lm[k];
                    }
                    for (k, out) in rgba.iter_mut().enumerate() {
                        *out += t * f32::from(c.color[k]);
                    }
                }
            }
            v.color = rgba.map(|v| v.round() as u8);
            vertices.push(v);
            if x + 1 < cols && y + 1 < rows {
                let a = start + (y * cols + x) as u32;
                let b = a + cols as u32;
                indices.extend([a, b, a + 1, a + 1, b, b + 1]);
            }
        }
    }
    (vertices, indices)
}

#[cfg(test)]
fn patch(
    vertices: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    controls: Range<usize>,
    width: i32,
    height: i32,
) -> Result<(), &'static str> {
    let (cols, rows) = validate_patch_dims(width, height, controls.len())?;
    if vertices.len() + cols * rows > 8 * 1024 * 1024
        || indices.len() + 6 * (cols - 1) * (rows - 1) > 32 * 1024 * 1024
    {
        return Err("patch geometry exceeds limit");
    }
    let start = vertices.len() as u32;
    let (p_verts, p_indices) =
        tessellate_patch(&vertices[controls], width as usize, height as usize, start);
    vertices.extend_from_slice(&p_verts);
    indices.extend_from_slice(&p_indices);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(b: &mut [u8], offset: usize, v: i32) {
        b[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn fixture(version: i32) -> Vec<u8> {
        let mut b = vec![0; 236];
        b[..4].copy_from_slice(if version == 21 { b"EALA" } else { b"2015" });
        put(&mut b, 4, version);
        let mut lump = |slot: usize, data: &[u8]| {
            let i = 12 + 8 * (slot + usize::from(version <= 18 && slot > 12));
            let ofs = b.len() as i32;
            put(&mut b, i, ofs);
            put(&mut b, i + 4, data.len() as i32);
            b.extend(data);
        };
        let mut shader = [0; 140];
        shader[..4].copy_from_slice(b"wall");
        lump(0, &shader);
        let mut plane = [0; 16];
        put(&mut plane, 4, 1f32.to_bits() as i32);
        lump(1, &plane);
        lump(2, &vec![192; MAP_BYTES]);
        let mut face = [0; 108];
        put(&mut face, 8, 1);
        put(&mut face, 12, 1);
        put(&mut face, 16, 3);
        put(&mut face, 24, 3);
        lump(3, &face);
        let mut vs = [0; 44 * 4];
        for (i, p) in [[0., 0., 0.], [10., 1., 0.], [10., 2., 0.], [10., 1., 1.]]
            .iter()
            .enumerate()
        {
            for (j, &x) in p.iter().enumerate() {
                put(&mut vs, 44 * i + 4 * j, f32::to_bits(x) as i32);
            }
            vs[44 * i + 40..44 * i + 44].fill(255);
        }
        lump(4, &vs);
        lump(5, bytemuck::cast_slice(&[0i32, 1, 2]));
        lump(7, &[0; 8]);
        let stride = if version == 17 { 56 } else { 64 };
        let mut leaves = vec![0; stride * 2];
        for (i, l) in leaves.chunks_exact_mut(stride).enumerate() {
            put(l, 0, i as i32);
            put(l, 4, i as i32);
            for j in 0..3 {
                put(l, 8 + 4 * j, -50);
                put(l, 20 + 4 * j, 50);
            }
            put(l, 32, i as i32);
            put(l, 36, 1);
        }
        lump(8, &leaves);
        let mut node = [0; 36];
        put(&mut node, 4, -1);
        put(&mut node, 8, -2);
        lump(9, &node);
        let mut model = [0; 40];
        put(&mut model, 28, 1);
        lump(13, &model);
        lump(15, &[2, 0, 0, 0, 1, 0, 0, 0, 1, 3]);
        b
    }
    fn view() -> refdef_t {
        let mut rd: refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 640;
        rd.height = 320;
        rd.fov_x = 90.;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        rd.vieworg = [0., 1., 0.];
        rd
    }
    #[test]
    fn bsp_versions_decode_geometry_leaf_layout_and_shifted_visibility() {
        for version in [17, 18, 19, 21] {
            let w = World::parse(&fixture(version)).unwrap();
            assert_eq!(w.version, version);
            assert_eq!(w.shaders, ["wall"]);
            assert_eq!(w.indices, [1, 2, 3]);
            assert_eq!(w.faces[0].lightmap, Some(0));
            assert_eq!(w.maps.len(), MAP_BYTES);
            assert_eq!(w.cluster([0., 1., 0.]), 0);
            assert_eq!(w.cluster([0., -1., 0.]), 1);
            let mut rd = view();
            let cam = Camera::new(&rd, 1.).unwrap();
            let mask = w.visible_leaves(&rd, &cam);
            assert_eq!(mask, [true, false]);
            let mut stack = Vec::new();
            assert!(!w.intersects_visible_leaf(
                Bounds([10., -2., 0.], [11., -1., 1.]),
                &mask,
                &mut stack
            ));
            assert!(w.intersects_visible_leaf(
                Bounds([10., -2., 0.], [11., 1., 1.]),
                &mask,
                &mut stack
            ));
            rd.areamask[0] = 1;
            assert_eq!(w.visible_leaves(&rd, &cam), [false, false]);
            rd.vieworg[1] = -1.;
            rd.areamask = [0; 32];
            let ls = w.visible_leaves(&rd, &cam);
            assert_eq!(ls, [true, true]);
            assert_eq!(w.visible_faces(&ls, &cam), [0]);
        }
    }
    #[test]
    fn invalid_offsets_indices_and_vis_rows_are_rejected() {
        for (slot, field, value) in [(5, 0, 3), (15, 4, 0), (9, 8, -3), (9, 8, 0)] {
            let mut b = fixture(18);
            let slot = slot + usize::from(slot > 12);
            let pos = int(&b, 12 + 8 * slot) as usize;
            put(&mut b, pos + field, value);
            assert!(World::parse(&b).is_err());
        }
        let mut b = fixture(21);
        put(&mut b, 12, i32::MAX);
        assert!(World::parse(&b).is_err());
    }
    #[test]
    fn unused_nonfinite_lightmap_coordinates_are_neutralized() {
        let mut b = fixture(21);
        let offset = int(&b, 12 + 4 * 8) as usize + 44;
        put(&mut b, offset + 20, f32::NAN.to_bits() as i32);
        assert_eq!(World::parse(&b).unwrap().vertices[1].lm[0], 0.);
        put(&mut b, offset, f32::NAN.to_bits() as i32);
        assert!(World::parse(&b).is_err());
    }
    #[test]
    fn camera_matches_forward_left_up_and_webgpu_depth() {
        let rd = view();
        let cam = Camera::new(&rd, 1.).unwrap();
        let ndc = |p: V3| {
            let v = [p[0], p[1], p[2], 1.];
            let clip: [f32; 4] = array::from_fn(|j| (0..4).map(|i| v[i] * cam.matrix[i][j]).sum());
            [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]]
        };
        assert_eq!(ndc([1., 1., 0.]), [0.; 3]);
        let p = ndc([10., 11., 5.]);
        assert!(
            (p[0] + 1.).abs() < 0.0001 && (p[1] - 1.).abs() < 0.0001 && (0.0..1.).contains(&p[2])
        );
        assert!(cam.sees(Bounds([2., 0., 0.], [3., 1., 1.])));
        assert!(!cam.sees(Bounds([-3., 0., 0.], [-2., 1., 1.])));
        assert!(!cam.sees(Bounds([2., 10., 0.], [3., 11., 1.])));
    }
    #[test]
    fn patch_interpolates_quadratic_center_and_keeps_edges() {
        let mut vs = vec![Vertex::default(); 9];
        vs[4].xyz[2] = 4.;
        let mut idx = vec![];
        patch(&mut vs, &mut idx, 0..9, 3, 3).unwrap();
        assert_eq!(idx.len(), 4 * 4 * 6);
        assert_eq!(vs[9].xyz[2], 0.);
        assert_eq!(vs[9 + 12].xyz[2], 1.);
    }

    #[test]
    fn camera_sees_4_matches_scalar_and_world_accel_matches_reference() {
        let mut rd = view();
        let cam = Camera::new(&rd, 1.).unwrap();
        let boxes = [
            Bounds([2., 0., 0.], [3., 1., 1.]),
            Bounds([-3., 0., 0.], [-2., 1., 1.]),
            Bounds([2., 10., 0.], [3., 11., 1.]),
            Bounds([5., -1., -1.], [6., 2., 2.]),
        ];
        let soa = CenterExtentSoa::from_bounds(boxes.into_iter());
        let mask = soa.sees_4(&cam, 0);
        let scalar = cam.sees_4_scalar(
            [soa.cx[0], soa.cx[1], soa.cx[2], soa.cx[3]],
            [soa.cy[0], soa.cy[1], soa.cy[2], soa.cy[3]],
            [soa.cz[0], soa.cz[1], soa.cz[2], soa.cz[3]],
            [soa.ex[0], soa.ex[1], soa.ex[2], soa.ex[3]],
            [soa.ey[0], soa.ey[1], soa.ey[2], soa.ey[3]],
            [soa.ez[0], soa.ez[1], soa.ez[2], soa.ez[3]],
        );
        assert_eq!(mask, scalar);
        for (i, b) in boxes.iter().enumerate() {
            assert_eq!((mask & (1u8 << i)) != 0, cam.sees(*b));
        }
        assert!(!cam.sees(Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3])));

        let w = World::parse(&fixture(19)).unwrap();
        let props = [
            Bounds([10., -2., 0.], [11., -1., 1.]),
            Bounds([10., -2., 0.], [11., 1., 1.]),
            Bounds([-5., 0., 0.], [-4., 1., 1.]),
        ];
        let accel = WorldAccel::build(&w, &props, &[]);
        let mut pvs_cache = PvsCache::new();
        let mut scratch = VisScratch::new();
        let mut faces_out = Vec::new();
        let mut props_out = Vec::new();
        let mut ref_stack = Vec::new();

        for (org_y, mask0) in [(1.0f32, 0u8), (1.0, 1), (-1.0, 0)] {
            rd.vieworg[1] = org_y;
            rd.areamask = [0; 32];
            rd.areamask[0] = mask0;
            let ref_leaves = w.visible_leaves(&rd, &cam);
            let ref_faces = w.visible_faces(&ref_leaves, &cam);

            accel.compute_visible_leaves(&w, &rd, &cam, 0, &mut pvs_cache, &mut scratch);
            accel.collect_visible_faces(&cam, &mut scratch, &mut faces_out);
            accel.collect_visible_props(&cam, &mut scratch, &mut props_out);
            faces_out.sort_unstable();
            assert_eq!(faces_out, ref_faces);

            let mut expected_props = Vec::new();
            for (pi, &b) in props.iter().enumerate() {
                let ref_vis = cam.sees(b) && w.intersects_visible_leaf(b, &ref_leaves, &mut ref_stack);
                let stamped_vis = cam.sees(b)
                    && accel.intersects_visible_leaf_stamped(
                        b,
                        &scratch.visible_leaves,
                        &scratch.node_vis_stamp,
                        scratch.frame_stamp,
                        &mut scratch.stack,
                    );
                assert_eq!(stamped_vis, ref_vis);
                if ref_vis {
                    expected_props.push(pi);
                }
            }
            props_out.sort_unstable();
            assert_eq!(props_out, expected_props);
        }
    }

    #[test]
    fn dense_and_rle_pair_lightgrid_match_exact_color_lookup() {
        let mut palette = vec![0u8; 768];
        for i in 1..16usize {
            palette[i * 3] = (i * 15) as u8;
            palette[i * 3 + 1] = (i * 10) as u8;
            palette[i * 3 + 2] = (i * 5) as u8;
        }
        // 2x2x4 grid:
        // col (0,0): RLE run of 2 (val 1), literal of 2 (val 2, 3) -> [0, 1, (-2 as u8), 2, 3]
        // col (0,1): literal of 4 (0, 4, 5, 0) -> [(-4 as u8), 0, 4, 5, 0]
        // col (1,0): RLE run of 4 (val 6) -> [2, 6]
        // col (1,1): literal of 1 (val 7), RLE run of 3 (val 8) -> [(-1 as u8), 7, 1, 8]
        let mut data = Vec::new();
        let o00 = data.len() as u16;
        data.extend_from_slice(&[0, 1, (-2i8) as u8, 2, 3]);
        let o01 = data.len() as u16;
        data.extend_from_slice(&[(-4i8) as u8, 0, 4, 5, 0]);
        let o10 = data.len() as u16;
        data.extend_from_slice(&[2, 6]);
        let o11 = data.len() as u16;
        data.extend_from_slice(&[(-1i8) as u8, 7, 1, 8]);

        let grid = LightGrid {
            first: [0., 0., 0.],
            step: [32., 32., 32.],
            dimensions: [2, 2, 4],
            palette,
            offsets: vec![0, 0, o00, o01, o10, o11],
            data,
        };
        for x in 0..2 {
            for y in 0..2 {
                for z in 0..3 {
                    assert_eq!(grid.color_pair(x, y, z), (grid.color(x, y, z), grid.color(x, y, z + 1)));
                }
            }
        }
        let dense = grid.unpack_dense().expect("unpack small grid");
        for ix in 0..5 {
            for iy in 0..5 {
                for iz in 0..9 {
                    let pt = [ix as f32 * 8., iy as f32 * 8., iz as f32 * 12.];
                    assert_eq!(dense.sample(pt), grid.sample(pt));
                }
            }
        }
    }
}
