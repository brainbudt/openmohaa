//! BSP collision for Medal of Honor: Allied Assault and its expansions.
//!
//! FCM opacity data is supplied separately from the BSP.

mod bsp;
mod capsule;
mod facets;
pub use facets::FacetMesh;
mod patch;
mod portals;
mod terrain;
mod trace;

pub use bsp::BspError;
pub use portals::AreaPortals;
pub use trace::{Capsule, SURFACE_CLIP_EPSILON, TraceResult};

use std::{borrow::Cow, ops::Range};

pub type Vec3 = [f32; 3];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub dist: f32,
    /// Positive X/Y/Z are 0/1/2, other normals are 3, and zero is 4.
    pub plane_type: u8,
    pub signbits: u8,
}

#[derive(Debug)]
pub struct Shader {
    pub name: [u8; 64],
    pub surface_flags: i32,
    pub contents: i32,
    pub subdivisions: i32,
    pub fence_mask: [u8; 64],
    mask: Option<FenceMask>,
}

/// LSB-first opacity bits in row-major order, as stored in FCM files.
#[derive(Debug)]
pub struct FenceMask {
    width: usize,
    height: usize,
    bits: Vec<u8>,
}

impl FenceMask {
    pub fn new(width: usize, height: usize, bits: Vec<u8>) -> Option<Self> {
        let pixels = width.checked_mul(height)?;
        (pixels != 0 && bits.len() == pixels.div_ceil(8)).then_some(Self {
            width,
            height,
            bits,
        })
    }

    fn opaque(&self, position: Vec3, equations: &[[f32; 4]; 2]) -> bool {
        let texel = |eq: [f32; 4], size| {
            let uv = dot(position, [eq[0], eq[1], eq[2]]) + eq[3];
            (((uv - uv.floor()) * size as f32) as usize).min(size - 1)
        };
        let bit = texel(equations[0], self.width) + self.width * texel(equations[1], self.height);
        self.bits[bit / 8] & (1 << (bit % 8)) != 0
    }
}

#[derive(Debug)]
pub struct Node {
    pub plane: usize,
    /// Negative children encode leaf indices as `-1 - index`.
    pub children: [i32; 2],
    // Clearance needed on each side to exclude every brush in the other child.
    clearance: [f32; 2],
}

#[derive(Debug)]
pub struct Leaf {
    pub cluster: i32,
    pub area: i32,
    pub leaf_brushes: Range<usize>,
    surfaces: Range<usize>,
    terrain: Range<usize>,
}

#[derive(Debug)]
pub struct BrushSide {
    pub plane: usize,
    pub shader: usize,
    pub surface_flags: i32,
    pub equation: i32,
    fence_transparent: bool,
}

#[derive(Debug)]
pub struct Brush {
    pub sides: Range<usize>,
    pub shader: usize,
    pub contents: i32,
    axial_prefix: bool,
}

#[derive(Debug)]
pub struct Model {
    pub mins: Vec3,
    pub maxs: Vec3,
    pub brushes: Range<usize>,
    pub surfaces: Range<usize>,
}

struct BrushBounds {
    // Each coordinate is contiguous for the broad-phase brush tests.
    min: [Vec<f32>; 3],
    max: [Vec<f32>; 3],
}

struct Visibility {
    data: Vec<u8>,
    clusters: usize,
    row_bytes: usize,
    present: bool,
}

pub struct CollisionMap {
    version: i32,
    shaders: Vec<Shader>,
    planes: Vec<Plane>,
    nodes: Vec<Node>,
    leaves: Vec<Leaf>,
    leaf_brushes: Vec<usize>,
    patches: Vec<Option<(usize, patch::PatchCollide)>>,
    leaf_surfaces: Vec<usize>,
    terrain: Vec<terrain::Terrain>,
    leaf_terrain: Vec<usize>,
    brushes: Vec<Brush>,
    brush_sides: Vec<BrushSide>,
    equations: Vec<[[f32; 4]; 2]>,
    bounds: BrushBounds,
    models: Vec<Model>,
    visibility: Visibility,
    entities: Vec<u8>,
    num_areas: usize,
}

impl CollisionMap {
    pub fn version(&self) -> i32 {
        self.version
    }

    pub fn shaders(&self) -> &[Shader] {
        &self.shaders
    }

    /// Supply a shader's externally loaded mask before sharing the map for queries.
    pub fn set_fence_mask(&mut self, shader: usize, mask: FenceMask) -> bool {
        let Some(material) = self.shaders.get_mut(shader) else {
            return false;
        };
        material.mask = Some(mask);
        true
    }

    pub fn planes(&self) -> &[Plane] {
        &self.planes
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn leaves(&self) -> &[Leaf] {
        &self.leaves
    }

    pub fn leaf_brushes(&self) -> &[usize] {
        &self.leaf_brushes
    }

    pub fn brushes(&self) -> &[Brush] {
        &self.brushes
    }

    pub fn brush_sides(&self) -> &[BrushSide] {
        &self.brush_sides
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    /// Missing axial sides leave the corresponding bound infinite.
    pub fn brush_bounds(&self, brush: usize) -> Option<[Vec3; 2]> {
        self.brushes.get(brush)?;
        Some([
            self.bounds.min.each_ref().map(|axis| axis[brush]),
            self.bounds.max.each_ref().map(|axis| axis[brush]),
        ])
    }

    pub fn num_clusters(&self) -> usize {
        self.visibility.clusters
    }

    /// An out-of-range cluster uses the first PVS row, as in CM_ClusterPVS.
    /// Maps without a visibility lump use a shared all-visible row.
    pub fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
        let vis = &self.visibility;
        let row = if vis.present && cluster >= 0 && (cluster as usize) < vis.clusters {
            cluster as usize
        } else {
            0
        };
        (vis.row_bytes != 0).then(|| &vis.data[row * vis.row_bytes..(row + 1) * vis.row_bytes])
    }

    /// Raw entity text up to the first NUL, in the original map encoding.
    pub fn entity_bytes(&self) -> &[u8] {
        &self.entities
    }

    pub fn entity_string(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.entities)
    }

    pub fn num_areas(&self) -> usize {
        self.num_areas
    }

    pub fn area_portals(&self) -> AreaPortals {
        AreaPortals::new(self.num_areas)
    }
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Both the box (patches) and the possibly rotated capsule (brushes and
/// terrain) must fit inside the traversal slab. C keeps the separate +/-1
/// traversal margin and SURFACE_CLIP_EPSILON when splitting the segment.
pub fn plane_offset(normal: Vec3, extents: Vec3, capsule: Option<(f32, Vec3)>) -> f32 {
    // Use the capsule's enclosing box here too: the clearance proof uses
    // axial brush slabs, independently expanded for each axis by the clipper.
    let outer = capsule.map_or(extents, |(radius, axis)| {
        std::array::from_fn(|i| extents[i].max(radius + axis[i].abs()))
    });
    dot(normal.map(f32::abs), outer).next_up()
}

/// The patch bounds already include the engine's one-unit bevel expansion.
/// Keep contacts within the clipping epsilon on either side of each slab.
pub fn patch_bounds_reject(sweep: [Vec3; 2], patch: [Vec3; 2]) -> bool {
    (0..3).any(|i| {
        sweep[0][i] > patch[1][i] + SURFACE_CLIP_EPSILON as f32
            || sweep[1][i] < patch[0][i] - SURFACE_CLIP_EPSILON as f32
    })
}

impl CollisionMap {
    /// A BSP leaf can reference a brush crossing the split. Dropping that
    /// leaf can change which equal-time hit supplies shader or contents.
    /// Only tighten when the *whole* sweep clears the other child's brushes.
    /// Otherwise retain the original interpolation and leaf visitation order.
    pub fn traversal_offset(
        &self,
        node: usize,
        extents: Vec3,
        capsule: Option<(f32, Vec3)>,
        start: Vec3,
        end: Vec3,
    ) -> f32 {
        let node = &self.nodes[node];
        let plane = self.planes[node.plane];
        let shape = plane_offset(plane.normal, extents, capsule);
        let a = dot(plane.normal, start) - plane.dist;
        let b = dot(plane.normal, end) - plane.dist;
        if a.min(b) > shape + node.clearance[0] + 1.0 || -a.max(b) > shape + node.clearance[1] + 1.0
        {
            shape
        } else {
            shape.max(2048.0)
        }
    }
}
