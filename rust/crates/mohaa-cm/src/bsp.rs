use crate::{
    Brush, BrushBounds, BrushMeta, BrushSide, CollisionMap, Leaf, LeafBrushTable, Model, Node,
    Plane, Shader, Vec3, Visibility,
};
use std::{
    fmt,
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
};

const HEADER_BYTES: usize = 12 + 28 * 8;
const MAX_MAP_AREAS: i32 = 0x100;
const MAX_MAP_LEAVES: i32 = 0x20000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BspError {
    Header,
    Version(i32),
    Lump(&'static str),
    Record(&'static str, usize),
    NodeCycle(usize),
}

impl fmt::Display for BspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Header => write!(f, "invalid MOHAA BSP header"),
            Self::Version(version) => write!(f, "unsupported MOHAA BSP version {version}"),
            Self::Lump(lump) => write!(f, "invalid BSP {lump} lump"),
            Self::Record(lump, index) => write!(f, "invalid record {index} in BSP {lump} lump"),
            Self::NodeCycle(index) => write!(f, "BSP node {index} is part of a cycle"),
        }
    }
}

impl std::error::Error for BspError {}

struct Bsp<'a> {
    bytes: &'a [u8],
    version: i32,
}

impl<'a> Bsp<'a> {
    fn lump(&self, number: usize, name: &'static str) -> Result<&'a [u8], BspError> {
        let slot = number + usize::from(self.version <= 18 && number > 12);
        let offset = 12 + slot * 8;
        let start = integer(self.bytes, offset);
        let len = integer(self.bytes, offset + 4);
        if len == 0 {
            return Ok(&[]);
        }
        if start < HEADER_BYTES as i32 || len < 0 {
            return Err(BspError::Lump(name));
        }
        self.bytes
            .get(start as usize..start as usize + len as usize)
            .ok_or(BspError::Lump(name))
    }

    fn records(
        &self,
        number: usize,
        name: &'static str,
        stride: usize,
        required: bool,
    ) -> Result<impl ExactSizeIterator<Item = &'a [u8]>, BspError> {
        let bytes = self.lump(number, name)?;
        if !bytes.len().is_multiple_of(stride) || (required && bytes.is_empty()) {
            return Err(BspError::Lump(name));
        }
        Ok(bytes.chunks_exact(stride))
    }
}

impl CollisionMap {
    /// Decode each collision lump directly from the provided byte slice.
    pub fn from_bsp_bytes(bytes: &[u8]) -> Result<Self, BspError> {
        if bytes.len() < HEADER_BYTES || !matches!(&bytes[..4], b"2015" | b"EALA") {
            return Err(BspError::Header);
        }
        let version = integer(bytes, 4);
        if !(17..=21).contains(&version) {
            return Err(BspError::Version(version));
        }
        let bsp = Bsp { bytes, version };

        let shaders: Vec<_> = bsp
            .records(0, "shaders", 140, true)?
            .map(|row| Shader {
                name: row[..64].try_into().unwrap(),
                surface_flags: integer(row, 64),
                contents: integer(row, 68),
                subdivisions: integer(row, 72),
                fence_mask: row[76..140].try_into().unwrap(),
                mask: None,
            })
            .collect();

        let plane_rows = bsp.records(1, "planes", 16, true)?;
        let mut planes = Vec::with_capacity(plane_rows.len());
        for (index, row) in plane_rows.enumerate() {
            let normal = vector(row, 0);
            let dist = float(row, 12);
            if !dist.is_finite() || normal.iter().any(|component| !component.is_finite()) {
                return Err(BspError::Record("planes", index));
            }
            let plane_type = normal
                .iter()
                .position(|&n| n == 1.0)
                .map_or(if normal == [0.0; 3] { 4 } else { 3 }, |axis| axis as u8);
            let signbits = u8::from(normal[0] < 0.0)
                | (u8::from(normal[1] < 0.0) << 1)
                | (u8::from(normal[2] < 0.0) << 2);
            planes.push(Plane {
                normal,
                dist,
                plane_type,
                signbits,
            });
        }

        let equations: Vec<[[f32; 4]; 2]> = bsp
            .records(10, "side equations", 32, false)?
            .map(|row| {
                std::array::from_fn(|uv| std::array::from_fn(|i| float(row, uv * 16 + i * 4)))
            })
            .collect();

        let side_rows = bsp.records(11, "brush sides", 12, false)?;
        let mut brush_sides = Vec::with_capacity(side_rows.len());
        for (index, row) in side_rows.enumerate() {
            let plane = integer(row, 0) as usize;
            let shader = integer(row, 4) as usize;
            let Some(material) = shaders.get(shader).filter(|_| plane < planes.len()) else {
                return Err(BspError::Record("brush sides", index));
            };
            let equation = integer(row, 8);
            if equation != 0 && equation as usize >= equations.len() {
                return Err(BspError::Record("side equation", index));
            }
            let (Ok(plane_u32), Ok(shader_u32), Ok(eq_u32)) = (
                u32::try_from(plane),
                u32::try_from(shader),
                u32::try_from(equation),
            ) else {
                return Err(BspError::Record("brush sides", index));
            };
            if eq_u32 >= (1 << 31) {
                return Err(BspError::Record("side equation", index));
            }
            brush_sides.push(BrushSide::new(
                plane_u32,
                shader_u32,
                material.surface_flags,
                eq_u32,
                material.fence_mask.starts_with(b"ignore\0"),
            ));
        }

        let brush_rows = bsp.records(12, "brushes", 12, false)?;
        let mut brushes = Vec::with_capacity(brush_rows.len());
        let mut brush_meta = Vec::with_capacity(brush_rows.len());
        let mut brush_contents = Vec::with_capacity(brush_rows.len());
        let mut bounds = BrushBounds {
            min: std::array::from_fn(|_| Vec::with_capacity(brush_rows.len())),
            max: std::array::from_fn(|_| Vec::with_capacity(brush_rows.len())),
        };
        for (index, row) in brush_rows.enumerate() {
            let error = || BspError::Record("brushes", index);
            let sides = range(row, 0, brush_sides.len()).ok_or_else(error)?;
            let shader = integer(row, 8) as usize;
            let contents = shaders.get(shader).ok_or_else(error)?.contents;
            let (Ok(side_start), Ok(side_count)) =
                (u32::try_from(sides.start), u32::try_from(sides.len()))
            else {
                return Err(error());
            };
            if side_count >= (1 << 31) {
                return Err(error());
            }
            let sides_data = &brush_sides[sides.clone()];
            let axial_prefix = sides_data.len() >= 6
                && sides_data[..6]
                    .iter()
                    .enumerate()
                    .all(|(i, side)| axial_side(planes[side.plane as usize].normal) == Some(i));
            let mut min = [f32::NEG_INFINITY; 3];
            let mut max = [f32::INFINITY; 3];
            if axial_prefix {
                for axis in 0..3 {
                    min[axis] = -planes[sides_data[axis * 2].plane as usize].dist;
                    max[axis] = planes[sides_data[axis * 2 + 1].plane as usize].dist;
                }
            } else {
                for side in sides_data {
                    let plane = planes[side.plane as usize];
                    if let Some(face) = axial_side(plane.normal) {
                        let axis = face / 2;
                        if face % 2 == 0 {
                            min[axis] = min[axis].max(-plane.dist);
                        } else {
                            max[axis] = max[axis].min(plane.dist);
                        }
                    }
                }
            }
            for axis in 0..3 {
                bounds.min[axis].push(min[axis]);
                bounds.max[axis].push(max[axis]);
            }
            brush_contents.push(contents);
            brush_meta.push(BrushMeta::new(contents, side_start, side_count, axial_prefix));
            brushes.push(Brush {
                sides,
                shader,
                contents,
            });
        }

        let leaf_brush_rows = bsp.records(6, "leaf brushes", 4, false)?;
        let lb_len = leaf_brush_rows.len();
        let mut leaf_brushes = Vec::with_capacity(lb_len);
        let mut lb_ids = Vec::with_capacity(lb_len);
        let mut lb_contents = Vec::with_capacity(lb_len);
        let mut lb_bounds = BrushBounds {
            min: std::array::from_fn(|_| Vec::with_capacity(lb_len)),
            max: std::array::from_fn(|_| Vec::with_capacity(lb_len)),
        };
        for (index, row) in leaf_brush_rows.enumerate() {
            let brush = integer(row, 0) as usize;
            if brush >= brushes.len() {
                return Err(BspError::Record("leaf brushes", index));
            }
            let Ok(brush_u32) = u32::try_from(brush) else {
                return Err(BspError::Record("leaf brushes", index));
            };
            leaf_brushes.push(brush);
            lb_ids.push(brush_u32);
            lb_contents.push(brush_contents[brush]);
            for axis in 0..3 {
                lb_bounds.min[axis].push(bounds.min[axis][brush]);
                lb_bounds.max[axis].push(bounds.max[axis][brush]);
            }
        }
        let leaf_brush_table = LeafBrushTable {
            ids: lb_ids,
            contents: lb_contents,
            bounds: lb_bounds,
        };

        let leaf_stride = if version == 17 { 56 } else { 64 };
        let leaf_rows = bsp.records(8, "leaves", leaf_stride, true)?;
        let vertices = bsp.lump(4, "draw vertices")?;
        if vertices.len() % 44 != 0 {
            return Err(BspError::Lump("draw vertices"));
        }
        let surface_rows = bsp.records(3, "surfaces", 108, false)?;
        let surface_count = surface_rows.len();
        struct PatchJob {
            surface_index: usize,
            shader: usize,
            width: usize,
            height: usize,
            subdivisions: f32,
            verts: Range<usize>,
        }
        let mut jobs = Vec::new();
        for (i, row) in surface_rows.enumerate() {
            let shader = integer(row, 0) as usize;
            if integer(row, 8) != 2 {
                continue;
            }
            let material = shaders
                .get(shader)
                .ok_or(BspError::Record("patch shader", i))?;
            if material.contents & 0xf0001 == 0 {
                continue;
            }
            let verts = range(row, 12, vertices.len() / 44)
                .filter(|r| r.len() <= 1024)
                .ok_or(BspError::Record("patch vertices", i))?;
            jobs.push(PatchJob {
                surface_index: i,
                shader,
                width: integer(row, 96) as usize,
                height: integer(row, 100) as usize,
                subdivisions: material.subdivisions.max(16) as f32,
                verts,
            });
        }

        let mut patches: Vec<Option<(usize, crate::patch::PatchCollide)>> =
            (0..surface_count).map(|_| None).collect();

        let run_job = |job: &PatchJob,
                       points_buf: &mut [Vec3; 1024],
                       ws: &mut crate::patch::PatchWorkspace|
         -> Result<crate::patch::PatchCollide, BspError> {
            let count = job.verts.len();
            for (dst, v) in points_buf[..count].iter_mut().zip(job.verts.clone()) {
                *dst = vector(vertices, v * 44);
            }
            crate::patch::PatchCollide::generate_with_workspace(
                job.width,
                job.height,
                &points_buf[..count],
                job.subdivisions,
                ws,
            )
            .ok_or(BspError::Record("patch grid", job.surface_index))
        };

        let worker_count = if jobs.len() >= 16 {
            std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(jobs.len() / 4)
                .max(1)
        } else {
            1
        };

        if worker_count <= 1 {
            if !jobs.is_empty() {
                let mut points_buf = [[0.0_f32; 3]; 1024];
                let mut ws = crate::patch::PatchWorkspace::new();
                for job in &jobs {
                    let mesh = run_job(job, &mut points_buf, &mut ws)?;
                    patches[job.surface_index] = Some((job.shader, mesh));
                }
            }
        } else {
            let next_job = AtomicUsize::new(0);
            let run_worker = || {
                let mut points_buf = [[0.0_f32; 3]; 1024];
                let mut ws = crate::patch::PatchWorkspace::new();
                let mut local = Vec::new();
                loop {
                    let idx = next_job.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(idx) else {
                        break;
                    };
                    let res = run_job(job, &mut points_buf, &mut ws);
                    local.push((job.surface_index, job.shader, res));
                }
                local
            };

            let all_outputs = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(worker_count - 1);
                for _ in 0..worker_count - 1 {
                    handles.push(scope.spawn(run_worker));
                }
                let mut outputs = Vec::with_capacity(worker_count);
                outputs.push(run_worker());
                for handle in handles {
                    outputs.push(handle.join().unwrap());
                }
                outputs
            });

            let mut first_err: Option<(usize, BspError)> = None;
            for local in all_outputs {
                for (surface_index, shader, res) in local {
                    match res {
                        Ok(mesh) => {
                            if first_err.is_none() {
                                patches[surface_index] = Some((shader, mesh));
                            }
                        }
                        Err(err) => {
                            if first_err
                                .as_ref()
                                .is_none_or(|(prev_idx, _)| surface_index < *prev_idx)
                            {
                                first_err = Some((surface_index, err));
                            }
                        }
                    }
                }
            }
            if let Some((_, err)) = first_err {
                return Err(err);
            }
        }
        let mut leaf_surfaces = Vec::new();
        let mut patch_counts = vec![0usize];
        for (i, row) in bsp.records(7, "leaf surfaces", 4, false)?.enumerate() {
            let index = integer(row, 0) as usize;
            let patch = patches
                .get(index)
                .ok_or(BspError::Record("leaf surface", i))?;
            leaf_surfaces.push(index);
            patch_counts.push(patch_counts.last().unwrap() + usize::from(patch.is_some()));
        }
        let mut terrain = Vec::new();
        for (i, row) in bsp.records(22, "terrain", 388, false)?.enumerate() {
            let shader = usize::from(u16::from_le_bytes([row[40], row[41]]));
            if shader >= shaders.len() {
                return Err(BspError::Record("terrain shader", i));
            }
            terrain.push(crate::terrain::Terrain::decode(row, shader));
        }
        // Pre-warm TerrainCollide OnceLocks at map load so mid-frame traces never stall.
        if let Some((first, rest)) = terrain.split_first() {
            first.prewarm();
            let workers = if rest.len() >= 64 {
                std::thread::available_parallelism()
                    .map_or(1, usize::from)
                    .min(rest.len() / 32)
                    .max(1)
            } else {
                1
            };
            if workers <= 1 {
                for patch in rest {
                    patch.prewarm();
                }
            } else {
                let chunk_size = rest.len().div_ceil(workers);
                std::thread::scope(|scope| {
                    let mut chunks = rest.chunks(chunk_size);
                    let local = chunks.next().unwrap_or(&[]);
                    for chunk in chunks {
                        scope.spawn(move || {
                            for patch in chunk {
                                patch.prewarm();
                            }
                        });
                    }
                    for patch in local {
                        patch.prewarm();
                    }
                });
            }
        }
        let mut leaf_terrain = Vec::new();
        for (i, row) in bsp.records(23, "terrain indices", 2, false)?.enumerate() {
            let t = u16::from_le_bytes(row.try_into().unwrap()) as usize;
            if t >= terrain.len() {
                return Err(BspError::Record("terrain index", i));
            }
            leaf_terrain.push(t);
        }
        let mut brush_budget = leaf_brushes.len();
        let mut leaves = Vec::with_capacity(leaf_rows.len());
        let mut leaf_bounds = Vec::with_capacity(leaf_rows.len());
        let mut num_areas = 0;
        let mut num_clusters = 0;
        for (index, row) in leaf_rows.enumerate() {
            let error = || BspError::Record("leaves", index);
            let cluster = integer(row, 0);
            let area = integer(row, 4);
            if !(-1..MAX_MAP_LEAVES).contains(&cluster) || !(-1..MAX_MAP_AREAS).contains(&area) {
                return Err(error());
            }
            let indices = range(row, 40, leaf_brushes.len()).ok_or_else(error)?;
            let surfaces = range(row, 32, leaf_surfaces.len()).ok_or_else(error)?;
            let terrain = if version >= 18 {
                range(row, 48, leaf_terrain.len()).ok_or_else(error)?
            } else {
                0..0
            };
            let has_patch = patch_counts[surfaces.start] != patch_counts[surfaces.end];
            let mut envelope = EMPTY;
            if has_patch || !terrain.is_empty() || indices.len() > brush_budget {
                envelope = [[f32::NEG_INFINITY; 3], [f32::INFINITY; 3]];
            } else {
                brush_budget -= indices.len();
                for &brush in &leaf_brushes[indices.clone()] {
                    envelope = union(
                        envelope,
                        [
                            bounds.min.each_ref().map(|axis| axis[brush]),
                            bounds.max.each_ref().map(|axis| axis[brush]),
                        ],
                    );
                }
            }
            leaf_bounds.push(envelope);
            let leaf_brushes = indices;
            num_clusters = num_clusters.max((cluster + 1) as usize);
            num_areas = num_areas.max((area + 1) as usize);
            leaves.push(Leaf {
                cluster,
                area,
                leaf_brushes,
                surfaces,
                terrain,
            });
        }

        let node_rows = bsp.records(9, "nodes", 36, true)?;
        let node_count = node_rows.len();
        let mut nodes = Vec::with_capacity(node_count);
        for (index, row) in node_rows.enumerate() {
            let plane_idx = integer(row, 0) as usize;
            let children = [integer(row, 4), integer(row, 8)];
            if plane_idx >= planes.len()
                || children.iter().any(|&child| {
                    if child < 0 {
                        (!child) as usize >= leaves.len()
                    } else {
                        child as usize >= node_count
                    }
                })
            {
                return Err(BspError::Record("nodes", index));
            }
            let plane = planes[plane_idx];
            nodes.push(Node {
                normal: plane.normal,
                dist: plane.dist,
                children,
                clearance: [f32::INFINITY; 2],
                plane_type: plane.plane_type,
                signbits: plane.signbits,
            });
        }
        prepare_nodes(&mut nodes, &leaf_bounds)?;

        let model_rows = bsp.records(13, "models", 40, true)?;
        let mut models = Vec::with_capacity(model_rows.len());
        for (index, row) in model_rows.enumerate() {
            let error = || BspError::Record("models", index);
            let mins = vector(row, 0).map(|x| x - 1.0);
            let maxs = vector(row, 12).map(|x| x + 1.0);
            if mins.iter().chain(&maxs).any(|value| !value.is_finite()) {
                return Err(error());
            }
            let surfaces = range(row, 24, patches.len()).ok_or_else(error)?;
            let brushes = range(row, 32, brushes.len()).ok_or_else(error)?;
            models.push(Model {
                mins,
                maxs,
                brushes,
                surfaces,
            });
        }

        let vis = bsp.lump(15, "visibility")?;
        let visibility = if vis.is_empty() {
            let row_bytes = (num_clusters + 31) & !31;
            Visibility {
                data: vec![255; row_bytes],
                clusters: num_clusters,
                row_bytes,
                present: false,
            }
        } else {
            if vis.len() < 8 {
                return Err(BspError::Lump("visibility"));
            }
            let clusters = integer(vis, 0) as usize;
            let row_bytes = integer(vis, 4) as usize;
            if clusters < num_clusters
                || row_bytes < clusters.div_ceil(8)
                || clusters.checked_mul(row_bytes) != Some(vis.len() - 8)
                || (clusters == 0 && row_bytes != 0)
            {
                return Err(BspError::Lump("visibility"));
            }
            Visibility {
                data: vis[8..].to_vec(),
                clusters,
                row_bytes,
                present: true,
            }
        };

        let entity_bytes = bsp.lump(14, "entities")?;
        let entities = entity_bytes
            .split(|&b| b == 0)
            .next()
            .unwrap_or_default()
            .to_vec();

        Ok(Self {
            version,
            shaders,
            planes,
            nodes,
            leaves,
            leaf_brushes,
            leaf_brush_table,
            brushes,
            brush_meta,
            brush_contents,
            brush_sides,
            equations,
            bounds,
            patches,
            leaf_surfaces,
            terrain,
            leaf_terrain,
            models,
            visibility,
            entities,
            num_areas,
        })
    }
}

fn integer(row: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(row[offset..offset + 4].try_into().unwrap())
}

fn float(row: &[u8], offset: usize) -> f32 {
    f32::from_bits(integer(row, offset) as u32)
}

fn vector(row: &[u8], offset: usize) -> Vec3 {
    [
        float(row, offset),
        float(row, offset + 4),
        float(row, offset + 8),
    ]
}

fn range(row: &[u8], offset: usize, length: usize) -> Option<Range<usize>> {
    let count = integer(row, offset + 4);
    if count == 0 {
        return Some(0..0);
    }
    let count = usize::try_from(count).ok()?;
    let start = usize::try_from(integer(row, offset)).ok()?;
    let end = start.checked_add(count)?;
    (end <= length).then_some(start..end)
}

fn axial_side(normal: Vec3) -> Option<usize> {
    match normal {
        [-1.0, 0.0, 0.0] => Some(0),
        [1.0, 0.0, 0.0] => Some(1),
        [0.0, -1.0, 0.0] => Some(2),
        [0.0, 1.0, 0.0] => Some(3),
        [0.0, 0.0, -1.0] => Some(4),
        [0.0, 0.0, 1.0] => Some(5),
        _ => None,
    }
}

type Bounds = [Vec3; 2];
const EMPTY: Bounds = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];

fn union(a: Bounds, b: Bounds) -> Bounds {
    [
        std::array::from_fn(|i| a[0][i].min(b[0][i])),
        std::array::from_fn(|i| a[1][i].max(b[1][i])),
    ]
}

// Largest distance any descendant's axial brush bounds extend across the
// partition. Unknown bounds disable pruning; an empty child needs no padding.
fn protrusion(bounds: Bounds, plane: Plane, sign: f32) -> f32 {
    if bounds == EMPTY {
        return 0.0;
    }
    let mut distance = -f64::from(sign * plane.dist);
    for (i, component) in plane.normal.into_iter().enumerate() {
        let n = sign * component;
        if n != 0.0 {
            distance += f64::from(n) * f64::from(bounds[usize::from(n > 0.0)][i]);
        }
    }
    (distance.max(0.0) as f32).next_up()
}

fn prepare_nodes(nodes: &mut [Node], leaves: &[Bounds]) -> Result<(), BspError> {
    let mut envelopes = vec![EMPTY; nodes.len()];
    let mut has_parent = vec![false; nodes.len()];
    for node in nodes.iter() {
        for child in node.children {
            if child >= 0 {
                let idx = child as usize;
                if has_parent[idx] {
                    return Err(BspError::NodeCycle(idx));
                }
                has_parent[idx] = true;
            }
        }
    }
    let mut state = vec![0_u8; nodes.len()];
    let mut pending = Vec::new();
    for root in 0..nodes.len() {
        if state[root] != 0 {
            continue;
        }
        pending.push(root as i32);
        while let Some(index) = pending.pop() {
            if index < 0 {
                let i = (!index) as usize;
                let node = &mut nodes[i];
                let [front, back] = node.children.map(|child| {
                    if child < 0 {
                        leaves[(!child) as usize]
                    } else {
                        envelopes[child as usize]
                    }
                });
                let plane = node.plane();
                if plane.plane_type >= 3 {
                    node.clearance = [protrusion(back, plane, 1.0), protrusion(front, plane, -1.0)];
                }
                envelopes[i] = union(front, back);
                state[i] = 2;
                continue;
            }
            let node = index as usize;
            match state[node] {
                1 => return Err(BspError::NodeCycle(node)),
                2 => continue,
                _ => state[node] = 1,
            }
            pending.push(!index);
            pending.extend(nodes[node].children.into_iter().filter(|&child| child >= 0));
        }
    }
    Ok(())
}
