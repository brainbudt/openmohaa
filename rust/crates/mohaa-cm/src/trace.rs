use crate::{Brush, BrushBounds, CollisionMap, Plane, Vec3, dot};

pub const SURFACE_CLIP_EPSILON: f64 = 0.125;
const CONTENTS_FENCE: i32 = 0x2000;
const SURF_BACKSIDE: i32 = 0x10000000;
const POSITION_LEAF_LIMIT: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceResult {
    pub fraction: f32,
    pub endpos: Vec3,
    pub plane: Plane,
    pub surface_flags: i32,
    pub shader_num: i32,
    pub contents: i32,
    pub startsolid: bool,
    pub allsolid: bool,
}

impl Default for TraceResult {
    fn default() -> Self {
        Self {
            fraction: 1.0,
            endpos: [0.0; 3],
            plane: Plane::default(),
            surface_flags: 0,
            shader_num: 0,
            contents: 0,
            startsolid: false,
            allsolid: false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Capsule {
    pub radius: f32,
    /// Model-local vector from the center to either endcap center.
    pub offset: Vec3,
}

struct Sweep {
    start: Vec3,
    end: Vec3,
    size: [Vec3; 2],
    offsets: [Vec3; 8],
    bounds: [Vec3; 2],
    capsule: Option<Capsule>,
    is_point: bool,
}

impl Sweep {
    fn new(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        capsule: bool,
        oriented: Option<Capsule>,
    ) -> Self {
        let center: Vec3 = std::array::from_fn(|i| (mins[i] + maxs[i]) * 0.5);
        let size: [Vec3; 2] = [
            std::array::from_fn(|i| mins[i] - center[i]),
            std::array::from_fn(|i| maxs[i] - center[i]),
        ];
        let offsets = std::array::from_fn(|bits| std::array::from_fn(|i| size[(bits >> i) & 1][i]));
        let start = std::array::from_fn(|i| start[i] + center[i]);
        let end = std::array::from_fn(|i| end[i] + center[i]);
        let capsule_shape = oriented.or_else(|| {
            capsule.then(|| {
                let radius = size[1][0].min(size[1][2]);
                Capsule {
                    radius,
                    offset: [0.0, 0.0, size[1][2] - radius],
                }
            })
        });
        let bounds = Self::compute_bounds(start, end, size, capsule_shape);
        Self {
            start,
            end,
            size,
            offsets,
            bounds,
            capsule: capsule_shape,
            is_point: size[0] == [0.0; 3],
        }
    }

    fn compute_bounds(
        start: Vec3,
        end: Vec3,
        size: [Vec3; 2],
        capsule: Option<Capsule>,
    ) -> [Vec3; 2] {
        let mut lo = size[0];
        let mut hi = size[1];
        if let Some(c) = capsule
            && (c.offset[0] != 0.0 || c.offset[1] != 0.0)
        {
            for i in 0..3 {
                let r = c.offset[i].abs() + c.radius;
                lo[i] = lo[i].min(-r);
                hi[i] = hi[i].max(r);
            }
        }
        [
            std::array::from_fn(|i| start[i].min(end[i]) + lo[i]),
            std::array::from_fn(|i| start[i].max(end[i]) + hi[i]),
        ]
    }

    fn outer_extent(&self, axis: usize) -> f32 {
        self.capsule.map_or(self.size[1][axis], |c| {
            self.size[1][axis].max(c.radius + c.offset[axis].abs())
        })
    }

    fn adjusted_distance(&self, plane: Plane) -> f32 {
        if let Some(capsule) = self.capsule {
            dot(plane.normal, capsule.offset).abs() + plane.dist + capsule.radius
        } else {
            plane.dist - dot(self.offsets[plane.signbits as usize], plane.normal)
        }
    }
}

#[derive(Clone, Copy)]
struct Segment {
    start: Vec3,
    end: Vec3,
    start_fraction: f32,
    end_fraction: f32,
    node: i32,
}

impl Segment {
    fn split<const ACCELERATED: bool>(
        self,
        sweep: &Sweep,
        map: &CollisionMap,
    ) -> (Self, Option<Self>) {
        let node = &map.nodes[self.node as usize];
        let plane = map.planes[node.plane];
        let children = node.children;
        let t1 = plane_distance(plane, self.start);
        let t2 = plane_distance(plane, self.end);
        let axis = plane.plane_type as usize;
        let offset = if axis < 3 {
            sweep.outer_extent(axis)
        } else if sweep.is_point {
            0.0
        } else if ACCELERATED {
            map.traversal_offset(
                self.node as usize,
                sweep.size[1],
                sweep.capsule.map(|c| (c.radius, c.offset)),
                sweep.start,
                sweep.end,
            )
        } else {
            // Keep the original traversal as the independent scalar oracle.
            2048.0
        };
        if t1 >= offset + 1.0 && t2 >= offset + 1.0 {
            return (
                Self {
                    node: children[0],
                    ..self
                },
                None,
            );
        }
        if t1 < -offset - 1.0 && t2 < -offset - 1.0 {
            return (
                Self {
                    node: children[1],
                    ..self
                },
                None,
            );
        }

        // The epsilon literal in cm_local.h is a C double.
        let (side, near, far) = if t1 < t2 {
            let inverse = 1.0 / (t1 - t2);
            (
                1,
                ((f64::from(t1 - offset) + SURFACE_CLIP_EPSILON) * f64::from(inverse)) as f32,
                ((f64::from(t1 + offset) + SURFACE_CLIP_EPSILON) * f64::from(inverse)) as f32,
            )
        } else if t1 > t2 {
            let inverse = 1.0 / (t1 - t2);
            (
                0,
                ((f64::from(t1 + offset) + SURFACE_CLIP_EPSILON) * f64::from(inverse)) as f32,
                ((f64::from(t1 - offset) - SURFACE_CLIP_EPSILON) * f64::from(inverse)) as f32,
            )
        } else {
            (0, 1.0, 0.0)
        };

        let (near, far) = (near.clamp(0.0, 1.0), far.clamp(0.0, 1.0));
        let span = self.end_fraction - self.start_fraction;
        (
            Self {
                end: lerp(self.start, self.end, near),
                end_fraction: self.start_fraction + span * near,
                node: children[side],
                ..self
            },
            Some(Self {
                start: lerp(self.start, self.end, far),
                start_fraction: self.start_fraction + span * far,
                node: children[side ^ 1],
                ..self
            }),
        )
    }
}

fn lerp(start: Vec3, end: Vec3, fraction: f32) -> Vec3 {
    std::array::from_fn(|i| start[i] + fraction * (end[i] - start[i]))
}

fn plane_distance(plane: Plane, point: Vec3) -> f32 {
    let axis = plane.plane_type as usize;
    if axis < 3 {
        point[axis] - plane.dist
    } else {
        dot(plane.normal, point) - plane.dist
    }
}

struct SweepBounds {
    min_center: Vec3,
    max_center: Vec3,
    lower_expansion: Vec3,
    upper_expansion: Vec3,
    capsule_radius: f32,
}

impl SweepBounds {
    fn new(sweep: &Sweep) -> Self {
        let (lower_expansion, upper_expansion, capsule_radius) =
            if let Some(capsule) = sweep.capsule {
                let expansion = capsule.offset.map(f32::abs);
                (expansion, expansion, capsule.radius)
            } else {
                (sweep.size[1], sweep.size[0].map(|value| -value), 0.0)
            };
        Self {
            min_center: std::array::from_fn(|i| sweep.start[i].min(sweep.end[i])),
            max_center: std::array::from_fn(|i| sweep.start[i].max(sweep.end[i])),
            lower_expansion,
            upper_expansion,
            capsule_radius,
        }
    }

    #[inline]
    fn overlaps(&self, bounds: &BrushBounds, brush: usize) -> bool {
        for axis in 0..3 {
            // These are the axial plane distances at the nearer endpoint of each
            // slab. At epsilon or farther outside, scalar clipping rejects too.
            let lower =
                (-bounds.min[axis][brush] + self.lower_expansion[axis]) + self.capsule_radius;
            let upper =
                (bounds.max[axis][brush] + self.upper_expansion[axis]) + self.capsule_radius;
            if -self.max_center[axis] - lower >= SURFACE_CLIP_EPSILON as f32
                || self.min_center[axis] - upper >= SURFACE_CLIP_EPSILON as f32
            {
                return false;
            }
        }
        true
    }
}

// A collision overwrites an entry and may cause a repeat test, which is
// idempotent. This keeps common traces allocation-free for deduplication.
struct RecentIds<const N: usize>([u32; N]);

impl<const N: usize> RecentIds<N> {
    fn new() -> Self {
        Self([u32::MAX; N])
    }

    fn insert(&mut self, id: usize) -> bool {
        let slot = &mut self.0[id & (N - 1)];
        let previous = *slot;
        *slot = id as u32;
        previous != *slot
    }
}

impl CollisionMap {
    pub fn point_leafnum(&self, point: Vec3) -> i32 {
        let mut node = 0;
        while node >= 0 {
            let current = &self.nodes[node as usize];
            let distance = plane_distance(self.planes[current.plane], point);
            node = current.children[usize::from(distance < 0.0)];
        }
        !node
    }

    pub fn point_contents(&self, point: Vec3, model: usize) -> i32 {
        self.point_contents_impl::<true>(point, model)
    }

    /// Reference query with the brush bounds check disabled.
    #[doc(hidden)]
    pub fn point_contents_scalar(&self, point: Vec3, model: usize) -> i32 {
        self.point_contents_impl::<false>(point, model)
    }

    fn point_contents_impl<const ACCELERATED: bool>(&self, point: Vec3, model: usize) -> i32 {
        let brush_ids = if model == 0 {
            let leaf = &self.leaves[self.point_leafnum(point) as usize];
            &self.leaf_brushes[leaf.leaf_brushes.clone()]
        } else {
            let Some(model) = self.models.get(model) else {
                return 0;
            };
            return self.point_contents_in::<ACCELERATED>(point, model.brushes.clone());
        };
        self.point_contents_in::<ACCELERATED>(point, brush_ids.iter().copied())
    }

    fn point_contents_in<const ACCELERATED: bool>(
        &self,
        point: Vec3,
        brush_ids: impl Iterator<Item = usize>,
    ) -> i32 {
        let mut contents = 0;
        for index in brush_ids {
            if ACCELERATED
                && (0..3).any(|axis| {
                    f64::from(self.bounds.max[axis][index])
                        < f64::from(point[axis]) - SURFACE_CLIP_EPSILON
                        || f64::from(self.bounds.min[axis][index])
                            > f64::from(point[axis]) + SURFACE_CLIP_EPSILON
                })
            {
                continue;
            }
            let brush = &self.brushes[index];
            if self.brush_sides[brush.sides.clone()].iter().all(|side| {
                let plane = self.planes[side.plane];
                dot(point, plane.normal) <= plane.dist
            }) {
                contents |= brush.contents;
            }
        }
        contents
    }

    /// Trace a ray, box, or vertical capsule using coordinates local to the model.
    /// Use finite BSP coordinates and ordered mins/maxs. Model 0 selects the
    /// world BSP. Unknown model indices are empty.
    #[allow(clippy::too_many_arguments)]
    pub fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
        capsule: bool,
    ) -> TraceResult {
        self.trace::<true, false>(start, end, mins, maxs, model, brushmask, capsule, None)
    }

    /// Trace a capsule whose endcap vector has already been rotated into model space.
    #[allow(clippy::too_many_arguments)]
    pub fn oriented_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
        capsule: Capsule,
    ) -> TraceResult {
        self.trace::<true, false>(
            start,
            end,
            mins,
            maxs,
            model,
            brushmask,
            true,
            Some(capsule),
        )
    }

    /// Sight uses the same rotated shape and also blocks when starting inside a brush.
    #[allow(clippy::too_many_arguments)]
    pub fn oriented_capsule_sight_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
        capsule: Capsule,
    ) -> bool {
        let hit = self.trace::<true, true>(
            start,
            end,
            mins,
            maxs,
            model,
            brushmask,
            true,
            Some(capsule),
        );
        !hit.startsolid && hit.fraction == 1.
    }

    /// Reference trace which clips every BSP brush candidate against its planes.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn box_trace_scalar(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
        capsule: bool,
    ) -> TraceResult {
        self.trace::<false, false>(start, end, mins, maxs, model, brushmask, capsule, None)
    }

    /// Return true if the swept box can see the endpoint. Starting within a
    /// matching brush blocks sight even when the trace can leave the brush.
    pub fn sight_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
    ) -> bool {
        self.sight_trace_impl::<true>(start, end, mins, maxs, model, brushmask)
    }

    #[doc(hidden)]
    pub fn sight_trace_scalar(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
    ) -> bool {
        self.sight_trace_impl::<false>(start, end, mins, maxs, model, brushmask)
    }

    fn sight_trace_impl<const ACCELERATED: bool>(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
    ) -> bool {
        let result =
            self.trace::<ACCELERATED, true>(start, end, mins, maxs, model, brushmask, false, None);
        !result.startsolid && result.fraction == 1.0
    }

    #[allow(clippy::too_many_arguments)]
    fn trace<const ACCELERATED: bool, const SIGHT: bool>(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model: usize,
        brushmask: i32,
        capsule: bool,
        oriented: Option<Capsule>,
    ) -> TraceResult {
        let mut result = TraceResult {
            endpos: end,
            ..TraceResult::default()
        };
        if model >= self.models.len() || (brushmask == 0 && model != 0) {
            return result;
        }
        let mut sweep = Sweep::new(start, end, mins, maxs, capsule, oriented);
        if let Some(shape) = oriented {
            sweep.size[1] = shape.offset.map(|n| n.abs() + shape.radius);
            sweep.size[0] = sweep.size[1].map(|n| -n);
            sweep.is_point = sweep.size[1] == [0.0; 3];
            sweep.bounds = Sweep::compute_bounds(sweep.start, sweep.end, sweep.size, sweep.capsule);
        }
        let mut query = TraceQuery {
            map: self,
            sweep,
            brushmask,
            visited: RecentIds::new(),
            visited_patches: RecentIds::new(),
            visited_terrain: RecentIds::new(),
            result,
        };
        if start == end {
            query.position::<ACCELERATED>(model);
        } else {
            query.sweep::<ACCELERATED, SIGHT>(model);
        }
        result = query.result;
        if !SIGHT && result.fraction != 1.0 {
            result.endpos = lerp(start, end, result.fraction);
        }
        result
    }
}

struct TraceQuery<'a> {
    map: &'a CollisionMap,
    sweep: Sweep,
    brushmask: i32,
    visited: RecentIds<256>,
    visited_patches: RecentIds<64>,
    visited_terrain: RecentIds<64>,
    result: TraceResult,
}

impl TraceQuery<'_> {
    fn sweep<const ACCELERATED: bool, const SIGHT: bool>(&mut self, model: usize) {
        let bounds = SweepBounds::new(&self.sweep);
        if model != 0 {
            if !self.sweep_brushes::<ACCELERATED, SIGHT>(
                self.map.models[model].brushes.clone(),
                &bounds,
            ) {
                self.sweep_patches::<SIGHT>(self.map.models[model].surfaces.clone());
            }
            return;
        }

        let mut pending = Vec::new();
        let mut segment = Segment {
            start: self.sweep.start,
            end: self.sweep.end,
            start_fraction: 0.0,
            end_fraction: 1.0,
            node: 0,
        };
        loop {
            if SIGHT || self.result.fraction > segment.start_fraction {
                if segment.node >= 0 {
                    let (near, far) = segment.split::<ACCELERATED>(&self.sweep, self.map);
                    if let Some(far) = far {
                        pending.push(far);
                    }
                    segment = near;
                    continue;
                }
                let leaf = &self.map.leaves[(!segment.node) as usize];
                let indices = &self.map.leaf_brushes[leaf.leaf_brushes.clone()];
                if self.sweep_brushes::<ACCELERATED, SIGHT>(indices.iter().copied(), &bounds)
                    || self.sweep_leaf_geometry::<SIGHT>(leaf)
                {
                    return;
                }
            }
            let Some(next) = pending.pop() else {
                return;
            };
            segment = next;
        }
    }

    fn sweep_patches<const SIGHT: bool>(&mut self, indices: impl Iterator<Item = usize>) -> bool {
        for index in indices {
            if !self.visited_patches.insert(index) {
                continue;
            }
            if let Some((shader, patch)) = &self.map.patches[index]
                && self.map.shaders[*shader].contents & self.brushmask != 0
            {
                let old_frac = self.result.fraction;
                patch.trace(
                    self.sweep.start,
                    self.sweep.end,
                    &self.sweep.offsets,
                    self.sweep.bounds,
                    self.sweep.is_point,
                    &mut self.result,
                );
                if SIGHT {
                    if self.result.allsolid || self.result.startsolid || self.result.fraction < 1.0
                    {
                        return true;
                    }
                } else if self.result.fraction < old_frac {
                    let mat = &self.map.shaders[*shader];
                    self.result.surface_flags = mat.surface_flags;
                    self.result.shader_num = *shader as i32;
                    self.result.contents = mat.contents;
                    if self.result.fraction == 0.0 {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn sweep_leaf_geometry<const SIGHT: bool>(&mut self, leaf: &crate::Leaf) -> bool {
        if self.sweep_patches::<SIGHT>(
            self.map.leaf_surfaces[leaf.surfaces.clone()]
                .iter()
                .copied(),
        ) {
            return true;
        }
        for &index in &self.map.leaf_terrain[leaf.terrain.clone()] {
            if !self.visited_terrain.insert(index) {
                continue;
            }
            let terrain = &self.map.terrain[index];
            let old_frac = self.result.fraction;
            terrain.trace(
                self.sweep.start,
                self.sweep.end,
                &self.sweep.offsets,
                self.sweep.bounds,
                self.sweep.is_point,
                self.sweep.capsule,
                &mut self.result,
            );
            if SIGHT {
                if self.result.allsolid || self.result.startsolid || self.result.fraction < 1.0 {
                    return true;
                }
            } else {
                if self.result.fraction < old_frac {
                    let mat = &self.map.shaders[terrain.shader];
                    self.result.surface_flags = mat.surface_flags;
                    self.result.shader_num = terrain.shader as i32;
                    self.result.contents = mat.contents;
                }
                if self.result.fraction == 0.0 {
                    return true;
                }
            }
        }
        false
    }

    fn position_patches(&mut self, indices: impl Iterator<Item = usize>) -> bool {
        for index in indices {
            if !self.visited_patches.insert(index) {
                continue;
            }
            if let Some((shader, patch)) = &self.map.patches[index]
                && self.map.shaders[*shader].contents & self.brushmask != 0
                && patch.position_test(self.sweep.start, &self.sweep.offsets, self.sweep.bounds)
            {
                self.result.fraction = 0.0;
                self.result.startsolid = true;
                self.result.allsolid = true;
                return true;
            }
        }
        false
    }

    fn position_leaf_geometry(&mut self, leaf: &crate::Leaf) -> bool {
        if self.position_patches(
            self.map.leaf_surfaces[leaf.surfaces.clone()]
                .iter()
                .copied(),
        ) {
            return true;
        }
        for &index in &self.map.leaf_terrain[leaf.terrain.clone()] {
            if !self.visited_terrain.insert(index) {
                continue;
            }
            let terrain = &self.map.terrain[index];
            if terrain.position_test(
                self.sweep.start,
                &self.sweep.offsets,
                self.sweep.bounds,
                self.sweep.is_point,
                self.sweep.capsule,
                &mut self.result,
            ) {
                self.result.fraction = 0.0;
                self.result.startsolid = true;
                self.result.allsolid = true;
                return true;
            }
        }
        false
    }

    fn sweep_brushes<const ACCELERATED: bool, const SIGHT: bool>(
        &mut self,
        indices: impl Iterator<Item = usize>,
        bounds: &SweepBounds,
    ) -> bool {
        for index in indices {
            if !self.visited.insert(index) {
                continue;
            }
            let brush = &self.map.brushes[index];
            if brush.contents & self.brushmask == 0
                || (ACCELERATED && !bounds.overlaps(&self.map.bounds, index))
            {
                continue;
            }
            self.clip_brush::<SIGHT>(brush);
            if self.result.fraction == 0.0 || (SIGHT && self.result.startsolid) {
                return true;
            }
        }
        false
    }

    fn opaque_at(&self, side: &crate::BrushSide, fraction: f32) -> bool {
        if side.fence_transparent {
            return false;
        }
        let Some(mask) = &self.map.shaders[side.shader].mask else {
            return true;
        };
        if side.equation == 0 {
            return true;
        }
        let normal = self.map.planes[side.plane].normal;
        let hit = lerp(self.sweep.start, self.sweep.end, fraction);
        let position = std::array::from_fn(|i| {
            (f64::from(hit[i]) - SURFACE_CLIP_EPSILON * f64::from(normal[i])) as f32
        });
        mask.opaque(position, &self.map.equations[side.equation as usize])
    }

    fn clip_brush<const SIGHT: bool>(&mut self, brush: &Brush) {
        let sides = &self.map.brush_sides[brush.sides.clone()];
        if sides.is_empty() {
            return;
        }
        let fence = self.sweep.is_point && brush.contents & CONTENTS_FENCE != 0;
        if fence && !SIGHT && self.brushmask & CONTENTS_FENCE == 0 {
            return;
        }
        let mut enter = -1.0;
        let mut leave = 1.0;
        let mut enter_side = 0;
        let mut leave_side = 0;
        let mut back_fraction = 1.0;
        let mut startout = false;
        let mut getout = false;
        for (index, side) in sides.iter().enumerate() {
            let plane = self.map.planes[side.plane];
            let dist = self.sweep.adjusted_distance(plane);
            let d1 = dot(self.sweep.start, plane.normal) - dist;
            let d2 = dot(self.sweep.end, plane.normal) - dist;
            if d1 <= 0.0 && d2 <= 0.0 {
                continue;
            }
            if d1 > 0.0 {
                startout = true;
                if d2 >= SURFACE_CLIP_EPSILON as f32 || d2 >= d1 {
                    return;
                }
            }
            getout |= d2 > 0.0;
            let delta = f64::from(d1 - d2);
            if d1 > d2 {
                let fraction = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / delta) as f32;
                let fraction = fraction.max(0.0);
                if fraction > enter {
                    enter = fraction;
                    enter_side = index;
                }
            } else {
                let fraction = ((f64::from(d1) + SURFACE_CLIP_EPSILON) / delta) as f32;
                if fraction < leave {
                    leave = fraction;
                    if fence {
                        leave_side = index;
                        back_fraction = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / delta) as f32;
                    }
                }
            }
        }

        if !fence && !startout {
            self.result.startsolid = true;
            if !getout {
                self.result.fraction = 0.0;
                self.result.allsolid = true;
            }
            return;
        }
        if enter > leave {
            return;
        }

        let side = &sides[enter_side];
        let hit = if enter > -1.0
            && ((SIGHT && !fence) || enter < self.result.fraction)
            && (!fence || self.opaque_at(side, enter))
        {
            Some((enter, side))
        } else if fence && back_fraction < self.result.fraction {
            let side = &sides[leave_side];
            (side.surface_flags & SURF_BACKSIDE != 0 && self.opaque_at(side, leave))
                .then_some((back_fraction, side))
        } else {
            None
        };
        if let Some((fraction, side)) = hit {
            if SIGHT {
                self.result.fraction = 0.0;
            } else {
                self.result.fraction = fraction;
                self.result.plane = self.map.planes[side.plane];
                self.result.surface_flags = side.surface_flags;
                self.result.shader_num = side.shader as i32;
                self.result.contents = brush.contents;
            }
        }
    }

    fn position<const ACCELERATED: bool>(&mut self, model: usize) {
        let min = std::array::from_fn(|i| self.sweep.start[i] + self.sweep.size[0][i]);
        let max = std::array::from_fn(|i| self.sweep.start[i] + self.sweep.size[1][i]);
        if model != 0 {
            if !self.position_brushes::<ACCELERATED>(
                self.map.models[model].brushes.clone(),
                min,
                max,
            ) {
                self.position_patches(self.map.models[model].surfaces.clone());
            }
            return;
        }

        let leaf_min = std::array::from_fn(|i| {
            min[i].min(self.sweep.start[i] - self.sweep.outer_extent(i)) - 1.0
        });
        let leaf_max = std::array::from_fn(|i| {
            max[i].max(self.sweep.start[i] + self.sweep.outer_extent(i)) + 1.0
        });
        let mut pending = Vec::new();
        let mut current = 0;
        let mut leaf_count = 0;
        loop {
            if current >= 0 {
                let node = &self.map.nodes[current as usize];
                let [front, back] = node.children;
                current = match box_on_plane_side(self.map.planes[node.plane], leaf_min, leaf_max) {
                    1 => front,
                    2 => back,
                    _ => {
                        pending.push(back);
                        front
                    }
                };
                continue;
            }

            let leaf = &self.map.leaves[(!current) as usize];
            let indices = &self.map.leaf_brushes[leaf.leaf_brushes.clone()];
            if self.position_brushes::<ACCELERATED>(indices.iter().copied(), min, max)
                || self.position_leaf_geometry(leaf)
            {
                return;
            }
            leaf_count += 1;
            let Some(next) = pending.pop().filter(|_| leaf_count < POSITION_LEAF_LIMIT) else {
                return;
            };
            current = next;
        }
    }

    fn position_brushes<const ACCELERATED: bool>(
        &mut self,
        indices: impl Iterator<Item = usize>,
        min: Vec3,
        max: Vec3,
    ) -> bool {
        for index in indices {
            let brush = &self.map.brushes[index];
            if !self.visited.insert(index)
                || brush.contents & self.brushmask == 0
                || brush.sides.is_empty()
            {
                continue;
            }

            let sides = &self.map.brush_sides[brush.sides.clone()];
            let axial_overlap = if ACCELERATED && brush.axial_prefix {
                (0..3).all(|axis| {
                    min[axis] <= self.map.bounds.max[axis][index]
                        && max[axis] >= self.map.bounds.min[axis][index]
                })
            } else if brush.axial_prefix {
                (0..3).all(|axis| {
                    let low = self.map.planes[sides[axis * 2].plane].dist;
                    let high = self.map.planes[sides[axis * 2 + 1].plane].dist;
                    min[axis] <= high && max[axis] >= -low
                })
            } else {
                true
            };
            let first = if brush.axial_prefix { 6 } else { 0 };
            if axial_overlap
                && sides[first..].iter().all(|side| {
                    let plane = self.map.planes[side.plane];
                    dot(self.sweep.start, plane.normal) <= self.sweep.adjusted_distance(plane)
                })
            {
                self.result.startsolid = true;
                self.result.allsolid = true;
                self.result.fraction = 0.0;
                self.result.contents = brush.contents;
                return true;
            }
        }
        false
    }
}

fn box_on_plane_side(plane: Plane, min: Vec3, max: Vec3) -> u8 {
    let axis = plane.plane_type as usize;
    if axis < 3 {
        if plane.dist <= min[axis] {
            return 1;
        }
        if plane.dist >= max[axis] {
            return 2;
        }
        return 3;
    }
    let negative = |i| plane.signbits & (1_u8 << i) != 0;
    let far = std::array::from_fn(|i| if negative(i) { min[i] } else { max[i] });
    let near = std::array::from_fn(|i| if negative(i) { max[i] } else { min[i] });
    u8::from(dot(plane.normal, far) >= plane.dist)
        | (u8::from(dot(plane.normal, near) < plane.dist) << 1)
}
