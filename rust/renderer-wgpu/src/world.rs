//! OpenMoHAA BSP disk layouts from qfiles.h. Offsets are little endian and
//! indices on disk are local to each surface.
use crate::abi::refdef_t;
use bytemuck::{Pod, Zeroable};
use std::{array, ops::Range};
pub type V3 = [f32; 3];
pub type Matrix = [[f32; 4]; 4];
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default)]
pub struct Vertex {
    pub xyz: V3,
    pub uv: [f32; 2],
    pub lm: [f32; 2],
    pub color: [u8; 4],
}
#[derive(Clone, Copy, Debug)]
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
        Some(Self {
            matrix: array::from_fn(|i| array::from_fn(|j| rows[j][i])),
            planes: [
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
            ],
        })
    }
    pub fn sees(&self, b: Bounds) -> bool {
        self.planes.iter().all(|p| {
            p[3] + (0..3)
                .map(|i| p[i] * if p[i] >= 0. { b.1[i] } else { b.0[i] })
                .sum::<f32>()
                >= 0.
        })
    }
}
pub struct Face {
    pub indices: Range<u32>,
    pub shader: usize,
    pub lightmap: Option<usize>,
    pub bounds: Bounds,
}
struct Node {
    plane: usize,
    children: [i32; 2],
}
struct Leaf {
    cluster: i32,
    area: usize,
    pub bounds: Bounds,
    marks: Range<usize>,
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
    planes: Vec<[f32; 4]>,
    nodes: Vec<Node>,
    leaves: Vec<Leaf>,
    marks: Vec<usize>,
    pub vis: Vec<u8>,
    row_bytes: usize,
    pub lighting: crate::lighting::MapLights,
    grid: Option<LightGrid>,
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
struct LightGrid {
    first: V3,
    step: V3,
    dimensions: [usize; 3],
    palette: Vec<u8>,
    offsets: Vec<u16>,
    data: Vec<u8>,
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
    fn sample(&self, point: V3) -> Option<[u8; 3]> {
        let coords: V3 = array::from_fn(|i| {
            (point[i] / self.step[i] - self.first[i]).clamp(0., (self.dimensions[i] - 1) as f32)
        });
        let base: [usize; 3] = array::from_fn(|i| (coords[i] as usize).min(self.dimensions[i] - 2));
        let mut rgb = [0.; 3];
        let mut total = 0.;
        for corner in 0..8 {
            let mut weight = 1.;
            let [x, y, z] = array::from_fn(|i| {
                let f = coords[i] - base[i] as f32;
                if corner & (1 << i) != 0 {
                    weight *= f;
                    base[i] + 1
                } else {
                    weight *= 1. - f;
                    base[i]
                }
            });
            if let Some(color) = self.color(x, y, z) {
                for i in 0..3 {
                    rgb[i] += f32::from(color[i]) * weight
                }
                total += weight;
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
        let mut vertices = Vec::new();
        for r in lump(4, 44)?.as_chunks::<44>().0 {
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
            vertices.push(v);
        }
        let disk_verts = vertices.len();
        let draw = lump(5, 4)?;
        let mut indices = Vec::new();
        let mut faces = Vec::new();
        for r in lump(3, 108)?.as_chunks::<108>().0 {
            let shader = int(r, 0) as usize;
            if shader >= shaders.len() {
                return Err("invalid surface shader");
            }
            let vr = span(r, 12, disk_verts)?;
            let bounds = Bounds::of(&vertices[vr.clone()]);
            let start = indices.len() as u32;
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
                        if ir.len() % 3 != 0 || indices.len() + ir.len() > 32 * 1024 * 1024 {
                            return Err("invalid surface index count");
                        }
                        for j in ir {
                            let k = int(draw, j * 4) as usize;
                            if k >= vr.len() {
                                return Err("invalid surface vertex index");
                            }
                            indices.push((vr.start + k) as u32);
                        }
                    }
                    2 => patch(&mut vertices, &mut indices, vr, int(r, 96), int(r, 100))?,
                    4 => {}
                    _ => return Err("unknown surface type"),
                }
            }
            faces.push(Face {
                indices: start..indices.len() as u32,
                shader,
                lightmap,
                bounds,
            });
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
// Sample each quadratic Bezier span on a shared grid within the patch.
fn patch(
    vertices: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    controls: Range<usize>,
    width: i32,
    height: i32,
) -> Result<(), &'static str> {
    if !(3..=129).contains(&width)
        || !(3..=129).contains(&height)
        || width % 2 == 0
        || height % 2 == 0
        || (width * height) as usize != controls.len()
    {
        return Err("invalid patch dimensions");
    }
    const STEPS: usize = 4;
    let w = width as usize;
    let h = height as usize;
    let cols = (w / 2) * STEPS + 1;
    let rows = (h / 2) * STEPS + 1;
    if vertices.len() + cols * rows > 8 * 1024 * 1024
        || indices.len() + 6 * (cols - 1) * (rows - 1) > 32 * 1024 * 1024
    {
        return Err("patch geometry exceeds limit");
    }
    let start = vertices.len() as u32;
    let basis = |k: usize, dim: usize| {
        let span = (k / STEPS).min(dim / 2 - 1);
        let t = (k - span * STEPS) as f32 / STEPS as f32;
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
                    let c = vertices[controls.start + (cy + j) * w + cx + i];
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
}
