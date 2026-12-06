use crate::{BrushBounds, CollisionMap, Plane, Vec3, dot};
use std::{cell::RefCell, mem::MaybeUninit, ops::Range};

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

/// Inline stack with heap fallback only if traversal depth exceeds `N`.
/// Leaves inline slots uninitialized until pushed (zero per-trace memset).
struct SmallStack<T: Copy, const N: usize> {
    inline: [MaybeUninit<T>; N],
    len: usize,
    overflow: Vec<T>,
}

impl<T: Copy, const N: usize> SmallStack<T, N> {
    #[inline(always)]
    fn new() -> Self {
        Self {
            inline: [const { MaybeUninit::uninit() }; N],
            len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline(always)]
    fn push(&mut self, value: T) {
        if self.len < N {
            self.inline[self.len].write(value);
            self.len += 1;
        } else {
            self.overflow.push(value);
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<T> {
        if let Some(value) = self.overflow.pop() {
            return Some(value);
        }
        if self.len > 0 {
            self.len -= 1;
            // SAFETY: slots `0..self.len` were written via `push`.
            return Some(unsafe { self.inline[self.len].assume_init() });
        }
        None
    }
}

/// Generation-stamped visited tables reused per thread for world (`model == 0`)
/// traces, eliminating the 1,536-byte stack memset while keeping `CollisionMap`
/// strictly read-only and safe for concurrent queries.
struct VisitedScratch {
    brushes: Vec<u32>,
    patches: Vec<u32>,
    terrain: Vec<u32>,
    generation: u32,
}

impl VisitedScratch {
    const fn new() -> Self {
        Self {
            brushes: Vec::new(),
            patches: Vec::new(),
            terrain: Vec::new(),
            generation: 0,
        }
    }

    #[inline]
    fn begin(&mut self, brushes: usize, patches: usize, terrain: usize) -> u32 {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.brushes.fill(0);
            self.patches.fill(0);
            self.terrain.fill(0);
            self.generation = 1;
        }
        if self.brushes.len() < brushes {
            self.brushes.resize(brushes, 0);
        }
        if self.patches.len() < patches {
            self.patches.resize(patches, 0);
        }
        if self.terrain.len() < terrain {
            self.terrain.resize(terrain, 0);
        }
        self.generation
    }
}

thread_local! {
    static VISITED: RefCell<VisitedScratch> = const { RefCell::new(VisitedScratch::new()) };
}

#[inline(always)]
fn mark_visited(table: &mut [u32], index: usize, generation: u32) -> bool {
    let slot = &mut table[index];
    if *slot == generation {
        return false;
    }
    *slot = generation;
    true
}

struct Sweep {
    start: Vec3,
    end: Vec3,
    size: [Vec3; 2],
    outer_extent: Vec3,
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
        let mut size: [Vec3; 2] = [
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
        let is_point = if let Some(shape) = oriented {
            size[1] = shape.offset.map(|n| n.abs() + shape.radius);
            size[0] = size[1].map(|n| -n);
            size[1] == [0.0; 3]
        } else {
            size[0] == [0.0; 3]
        };
        let bounds = Self::compute_bounds(start, end, size, capsule_shape);
        let outer_extent = capsule_shape.map_or(size[1], |c| {
            std::array::from_fn(|i| size[1][i].max(c.radius + c.offset[i].abs()))
        });
        Self {
            start,
            end,
            size,
            outer_extent,
            offsets,
            bounds,
            capsule: capsule_shape,
            is_point,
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

    #[inline(always)]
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
    #[inline]
    fn split<const ACCELERATED: bool>(
        self,
        sweep: &Sweep,
        map: &CollisionMap,
    ) -> (Self, Option<Self>) {
        let node = &map.nodes[self.node as usize];
        let children = node.children;
        let axis = node.plane_type as usize;
        let (t1, t2) = if axis < 3 {
            (self.start[axis] - node.dist, self.end[axis] - node.dist)
        } else {
            (
                dot(node.normal, self.start) - node.dist,
                dot(node.normal, self.end) - node.dist,
            )
        };
        let offset = if axis < 3 {
            sweep.outer_extent[axis]
        } else if sweep.is_point {
            0.0
        } else if ACCELERATED {
            node.traversal_offset_with_outer(sweep.outer_extent, sweep.start, sweep.end)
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

#[inline(always)]
fn lerp(start: Vec3, end: Vec3, fraction: f32) -> Vec3 {
    std::array::from_fn(|i| start[i] + fraction * (end[i] - start[i]))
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

    #[inline(always)]
    fn overlaps(&self, bounds: &BrushBounds, index: usize) -> bool {
        for axis in 0..3 {
            // These are the axial plane distances at the nearer endpoint of each
            // slab. At epsilon or farther outside, scalar clipping rejects too.
            let lower =
                (-bounds.min[axis][index] + self.lower_expansion[axis]) + self.capsule_radius;
            let upper =
                (bounds.max[axis][index] + self.upper_expansion[axis]) + self.capsule_radius;
            if -self.max_center[axis] - lower >= SURFACE_CLIP_EPSILON as f32
                || self.min_center[axis] - upper >= SURFACE_CLIP_EPSILON as f32
            {
                return false;
            }
        }
        true
    }
}

#[cfg(target_arch = "aarch64")]
struct BroadPhase4 {
    eps: std::arch::aarch64::float32x4_t,
    rad: std::arch::aarch64::float32x4_t,
    lo_exp: [std::arch::aarch64::float32x4_t; 3],
    hi_exp: [std::arch::aarch64::float32x4_t; 3],
    neg_max_c: [std::arch::aarch64::float32x4_t; 3],
    min_c: [std::arch::aarch64::float32x4_t; 3],
    mask: std::arch::aarch64::uint32x4_t,
    lane_bits: std::arch::aarch64::uint32x4_t,
}

#[cfg(target_arch = "aarch64")]
impl BroadPhase4 {
    #[inline]
    fn new(bounds: &SweepBounds, brushmask: i32) -> Self {
        use std::arch::aarch64::*;
        const LANE_BITS: [u32; 4] = [1, 2, 4, 8];
        // SAFETY: NEON is mandatory on AArch64.
        unsafe {
            Self {
                eps: vdupq_n_f32(SURFACE_CLIP_EPSILON as f32),
                rad: vdupq_n_f32(bounds.capsule_radius),
                lo_exp: [
                    vdupq_n_f32(bounds.lower_expansion[0]),
                    vdupq_n_f32(bounds.lower_expansion[1]),
                    vdupq_n_f32(bounds.lower_expansion[2]),
                ],
                hi_exp: [
                    vdupq_n_f32(bounds.upper_expansion[0]),
                    vdupq_n_f32(bounds.upper_expansion[1]),
                    vdupq_n_f32(bounds.upper_expansion[2]),
                ],
                neg_max_c: [
                    vdupq_n_f32(-bounds.max_center[0]),
                    vdupq_n_f32(-bounds.max_center[1]),
                    vdupq_n_f32(-bounds.max_center[2]),
                ],
                min_c: [
                    vdupq_n_f32(bounds.min_center[0]),
                    vdupq_n_f32(bounds.min_center[1]),
                    vdupq_n_f32(bounds.min_center[2]),
                ],
                mask: vdupq_n_u32(brushmask as u32),
                lane_bits: vld1q_u32(LANE_BITS.as_ptr()),
            }
        }
    }

    /// 4-wide contents mask + AABB broad-phase filter returning a 4-bit mask of
    /// surviving lanes in ascending lane order (bit 0..3). Uses exact IEEE-754
    /// operations matching `SweepBounds::overlaps`.
    ///
    /// # Safety
    /// Caller guarantees `offset + 4 <= contents.len()` and `offset + 4 <= bounds.{min,max}[a].len()`.
    #[inline(always)]
    unsafe fn filter_4(&self, contents: &[i32], bounds: &BrushBounds, offset: usize) -> u32 {
        use std::arch::aarch64::*;
        unsafe {
            let c = vreinterpretq_u32_s32(vld1q_s32(contents.as_ptr().add(offset)));
            let mut keep = vtstq_u32(c, self.mask);
            if vmaxvq_u32(keep) == 0 {
                return 0;
            }
            for axis in 0..3 {
                let bmin = vld1q_f32(bounds.min[axis].as_ptr().add(offset));
                let bmax = vld1q_f32(bounds.max[axis].as_ptr().add(offset));
                let lower = vaddq_f32(vaddq_f32(vnegq_f32(bmin), self.lo_exp[axis]), self.rad);
                let upper = vaddq_f32(vaddq_f32(bmax, self.hi_exp[axis]), self.rad);
                let rej_lo = vcgeq_f32(vsubq_f32(self.neg_max_c[axis], lower), self.eps);
                let rej_hi = vcgeq_f32(vsubq_f32(self.min_c[axis], upper), self.eps);
                keep = vbicq_u32(keep, vorrq_u32(rej_lo, rej_hi));
            }
            vaddvq_u32(vandq_u32(keep, self.lane_bits))
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn clip_plane_dists(
    index: usize,
    d1: f32,
    d2: f32,
    fence: bool,
    enter: &mut f32,
    leave: &mut f32,
    enter_side: &mut usize,
    leave_side: &mut usize,
    back_fraction: &mut f32,
    startout: &mut bool,
    getout: &mut bool,
) -> bool {
    if d1 <= 0.0 && d2 <= 0.0 {
        return true;
    }
    if d1 > 0.0 {
        *startout = true;
        if d2 >= SURFACE_CLIP_EPSILON as f32 || d2 >= d1 {
            return false;
        }
    }
    *getout |= d2 > 0.0;
    let delta = f64::from(d1 - d2);
    if d1 > d2 {
        let fraction = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / delta) as f32;
        let fraction = fraction.max(0.0);
        if fraction > *enter {
            *enter = fraction;
            *enter_side = index;
        }
    } else {
        let fraction = ((f64::from(d1) + SURFACE_CLIP_EPSILON) / delta) as f32;
        if fraction < *leave {
            *leave = fraction;
            if fence {
                *leave_side = index;
                *back_fraction = ((f64::from(d1) - SURFACE_CLIP_EPSILON) / delta) as f32;
            }
        }
    }
    true
}

impl CollisionMap {
    pub fn point_leafnum(&self, point: Vec3) -> i32 {
        let mut node = 0;
        while node >= 0 {
            let current = &self.nodes[node as usize];
            let axis = current.plane_type as usize;
            let distance = if axis < 3 {
                point[axis] - current.dist
            } else {
                dot(current.normal, point) - current.dist
            };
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
            let brush = self.brush_meta[index];
            if self.brush_sides[brush.side_range()].iter().all(|side| {
                let plane = self.planes[side.plane as usize];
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
        let sweep = Sweep::new(start, end, mins, maxs, capsule, oriented);
        let mut query = TraceQuery {
            map: self,
            sweep,
            brushmask,
            result,
        };
        if model != 0 {
            // Submodel brush and surface ranges are contiguous and duplicate-free:
            // skip visited tracking completely.
            if start == end {
                query.position_model::<ACCELERATED>(model);
            } else {
                query.sweep_model::<ACCELERATED, SIGHT>(model);
            }
        } else {
            VISITED.with_borrow_mut(|scratch| {
                let generation = scratch.begin(
                    self.brush_meta.len(),
                    self.patches.len(),
                    self.terrain.len(),
                );
                if start == end {
                    query.position_world::<ACCELERATED>(scratch, generation);
                } else {
                    query.sweep_world::<ACCELERATED, SIGHT>(scratch, generation);
                }
            });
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
    result: TraceResult,
}

impl TraceQuery<'_> {
    fn sweep_model<const ACCELERATED: bool, const SIGHT: bool>(&mut self, model: usize) {
        let bounds = SweepBounds::new(&self.sweep);
        #[cfg(target_arch = "aarch64")]
        let broad = BroadPhase4::new(&bounds, self.brushmask);
        let brush_range = self.map.models[model].brushes.clone();
        let hit = self.sweep_model_brushes::<ACCELERATED, SIGHT>(
            brush_range,
            &bounds,
            #[cfg(target_arch = "aarch64")]
            &broad,
        );
        if !hit {
            self.sweep_patches_no_dedup::<SIGHT>(self.map.models[model].surfaces.clone());
        }
    }

    fn sweep_world<const ACCELERATED: bool, const SIGHT: bool>(
        &mut self,
        visited: &mut VisitedScratch,
        generation: u32,
    ) {
        let bounds = SweepBounds::new(&self.sweep);
        #[cfg(target_arch = "aarch64")]
        let broad = BroadPhase4::new(&bounds, self.brushmask);
        let mut pending = SmallStack::<Segment, 64>::new();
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
                if self.sweep_leaf_brushes::<ACCELERATED, SIGHT>(
                    leaf.leaf_brushes.clone(),
                    &bounds,
                    #[cfg(target_arch = "aarch64")]
                    &broad,
                    visited,
                    generation,
                ) || self.sweep_leaf_geometry::<SIGHT>(leaf, visited, generation)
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

    fn sweep_model_brushes<const ACCELERATED: bool, const SIGHT: bool>(
        &mut self,
        range: Range<usize>,
        bounds: &SweepBounds,
        #[cfg(target_arch = "aarch64")] broad: &BroadPhase4,
    ) -> bool {
        let mut pos = range.start;
        let end = range.end;
        #[cfg(target_arch = "aarch64")]
        if ACCELERATED {
            while pos + 4 <= end {
                // SAFETY: `pos + 4 <= end <= brush_contents.len() == bounds.{min,max}[a].len()`.
                let mut active = unsafe {
                    broad.filter_4(&self.map.brush_contents, &self.map.bounds, pos)
                };
                while active != 0 {
                    let lane = active.trailing_zeros() as usize;
                    active &= active - 1;
                    self.clip_brush::<true, SIGHT>(pos + lane, bounds);
                    if self.result.fraction == 0.0 || (SIGHT && self.result.startsolid) {
                        return true;
                    }
                }
                pos += 4;
            }
        }
        while pos < end {
            if self.map.brush_contents[pos] & self.brushmask != 0
                && (!ACCELERATED || bounds.overlaps(&self.map.bounds, pos))
            {
                self.clip_brush::<ACCELERATED, SIGHT>(pos, bounds);
                if self.result.fraction == 0.0 || (SIGHT && self.result.startsolid) {
                    return true;
                }
            }
            pos += 1;
        }
        false
    }

    fn sweep_leaf_brushes<const ACCELERATED: bool, const SIGHT: bool>(
        &mut self,
        range: Range<usize>,
        bounds: &SweepBounds,
        #[cfg(target_arch = "aarch64")] broad: &BroadPhase4,
        visited: &mut VisitedScratch,
        generation: u32,
    ) -> bool {
        let table = &self.map.leaf_brush_table;
        let mut pos = range.start;
        let end = range.end;
        #[cfg(target_arch = "aarch64")]
        if ACCELERATED {
            while pos + 4 <= end {
                // SAFETY: `pos + 4 <= end <= table.contents.len() == table.bounds.{min,max}[a].len()`.
                let mut active =
                    unsafe { broad.filter_4(&table.contents, &table.bounds, pos) };
                while active != 0 {
                    let lane = active.trailing_zeros() as usize;
                    active &= active - 1;
                    let brush_idx = table.ids[pos + lane] as usize;
                    if !mark_visited(&mut visited.brushes, brush_idx, generation) {
                        continue;
                    }
                    self.clip_brush::<true, SIGHT>(brush_idx, bounds);
                    if self.result.fraction == 0.0 || (SIGHT && self.result.startsolid) {
                        return true;
                    }
                }
                pos += 4;
            }
        }
        while pos < end {
            if table.contents[pos] & self.brushmask != 0
                && (!ACCELERATED || bounds.overlaps(&table.bounds, pos))
            {
                let brush_idx = table.ids[pos] as usize;
                if mark_visited(&mut visited.brushes, brush_idx, generation) {
                    self.clip_brush::<ACCELERATED, SIGHT>(brush_idx, bounds);
                    if self.result.fraction == 0.0 || (SIGHT && self.result.startsolid) {
                        return true;
                    }
                }
            }
            pos += 1;
        }
        false
    }

    fn sweep_patch<const SIGHT: bool>(&mut self, index: usize) -> bool {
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
                if self.result.allsolid || self.result.startsolid || self.result.fraction < 1.0 {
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
        false
    }

    fn sweep_patches_no_dedup<const SIGHT: bool>(&mut self, indices: Range<usize>) -> bool {
        for index in indices {
            if self.sweep_patch::<SIGHT>(index) {
                return true;
            }
        }
        false
    }

    fn sweep_leaf_geometry<const SIGHT: bool>(
        &mut self,
        leaf: &crate::Leaf,
        visited: &mut VisitedScratch,
        generation: u32,
    ) -> bool {
        for &index in &self.map.leaf_surfaces[leaf.surfaces.clone()] {
            if !mark_visited(&mut visited.patches, index, generation) {
                continue;
            }
            if self.sweep_patch::<SIGHT>(index) {
                return true;
            }
        }
        for &index in &self.map.leaf_terrain[leaf.terrain.clone()] {
            if !mark_visited(&mut visited.terrain, index, generation) {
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

    fn position_patch(&mut self, index: usize) -> bool {
        if let Some((shader, patch)) = &self.map.patches[index]
            && self.map.shaders[*shader].contents & self.brushmask != 0
            && patch.position_test(self.sweep.start, &self.sweep.offsets, self.sweep.bounds)
        {
            self.result.fraction = 0.0;
            self.result.startsolid = true;
            self.result.allsolid = true;
            return true;
        }
        false
    }

    fn position_leaf_geometry(
        &mut self,
        leaf: &crate::Leaf,
        visited: &mut VisitedScratch,
        generation: u32,
    ) -> bool {
        for &index in &self.map.leaf_surfaces[leaf.surfaces.clone()] {
            if !mark_visited(&mut visited.patches, index, generation) {
                continue;
            }
            if self.position_patch(index) {
                return true;
            }
        }
        for &index in &self.map.leaf_terrain[leaf.terrain.clone()] {
            if !mark_visited(&mut visited.terrain, index, generation) {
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

    fn opaque_at(&self, side: &crate::BrushSide, fraction: f32) -> bool {
        if side.fence_transparent() {
            return false;
        }
        let Some(mask) = &self.map.shaders[side.shader as usize].mask else {
            return true;
        };
        let equation = side.equation();
        if equation == 0 {
            return true;
        }
        let normal = self.map.planes[side.plane as usize].normal;
        let hit = lerp(self.sweep.start, self.sweep.end, fraction);
        let position = std::array::from_fn(|i| {
            (f64::from(hit[i]) - SURFACE_CLIP_EPSILON * f64::from(normal[i])) as f32
        });
        mask.opaque(position, &self.map.equations[equation as usize])
    }

    fn clip_brush<const ACCELERATED: bool, const SIGHT: bool>(
        &mut self,
        brush_idx: usize,
        bounds: &SweepBounds,
    ) {
        let brush = self.map.brush_meta[brush_idx];
        let sides = &self.map.brush_sides[brush.side_range()];
        if sides.is_empty() {
            return;
        }
        let fence = self.sweep.is_point && brush.contents & CONTENTS_FENCE != 0;
        if fence && !SIGHT && self.brushmask & CONTENTS_FENCE == 0 {
            return;
        }
        let mut enter = -1.0_f32;
        let mut leave = 1.0_f32;
        let mut enter_side = 0_usize;
        let mut leave_side = 0_usize;
        let mut back_fraction = 1.0_f32;
        let mut startout = false;
        let mut getout = false;

        let first_side = if ACCELERATED && brush.axial_prefix() {
            // Fast path for the 6 leading axial sides [-X, +X, -Y, +Y, -Z, +Z],
            // avoiding brush_side and plane fetches while preserving exact f64 0.125 math.
            let has_capsule = self.sweep.capsule.is_some();
            for axis in 0..3 {
                let plane_dist_lo = -self.map.bounds.min[axis][brush_idx];
                let dist_lo = if has_capsule {
                    (bounds.lower_expansion[axis] + plane_dist_lo) + bounds.capsule_radius
                } else {
                    plane_dist_lo + self.sweep.size[1][axis]
                };
                let d1_lo = -self.sweep.start[axis] - dist_lo;
                let d2_lo = -self.sweep.end[axis] - dist_lo;
                if !clip_plane_dists(
                    axis * 2,
                    d1_lo,
                    d2_lo,
                    fence,
                    &mut enter,
                    &mut leave,
                    &mut enter_side,
                    &mut leave_side,
                    &mut back_fraction,
                    &mut startout,
                    &mut getout,
                ) {
                    return;
                }

                let plane_dist_hi = self.map.bounds.max[axis][brush_idx];
                let dist_hi = if has_capsule {
                    (bounds.upper_expansion[axis] + plane_dist_hi) + bounds.capsule_radius
                } else {
                    plane_dist_hi - self.sweep.size[0][axis]
                };
                let d1_hi = self.sweep.start[axis] - dist_hi;
                let d2_hi = self.sweep.end[axis] - dist_hi;
                if !clip_plane_dists(
                    axis * 2 + 1,
                    d1_hi,
                    d2_hi,
                    fence,
                    &mut enter,
                    &mut leave,
                    &mut enter_side,
                    &mut leave_side,
                    &mut back_fraction,
                    &mut startout,
                    &mut getout,
                ) {
                    return;
                }
            }
            6
        } else {
            0
        };

        for (offset, side) in sides[first_side..].iter().enumerate() {
            let index = first_side + offset;
            let plane = self.map.planes[side.plane as usize];
            let dist = self.sweep.adjusted_distance(plane);
            let d1 = dot(self.sweep.start, plane.normal) - dist;
            let d2 = dot(self.sweep.end, plane.normal) - dist;
            if !clip_plane_dists(
                index,
                d1,
                d2,
                fence,
                &mut enter,
                &mut leave,
                &mut enter_side,
                &mut leave_side,
                &mut back_fraction,
                &mut startout,
                &mut getout,
            ) {
                return;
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
                self.result.plane = self.map.planes[side.plane as usize];
                self.result.surface_flags = side.surface_flags;
                self.result.shader_num = side.shader as i32;
                self.result.contents = brush.contents;
            }
        }
    }

    fn position_model<const ACCELERATED: bool>(&mut self, model: usize) {
        let min = std::array::from_fn(|i| self.sweep.start[i] + self.sweep.size[0][i]);
        let max = std::array::from_fn(|i| self.sweep.start[i] + self.sweep.size[1][i]);
        for index in self.map.models[model].brushes.clone() {
            if self.position_brush::<ACCELERATED>(index, min, max) {
                return;
            }
        }
        for index in self.map.models[model].surfaces.clone() {
            if self.position_patch(index) {
                return;
            }
        }
    }

    fn position_world<const ACCELERATED: bool>(
        &mut self,
        visited: &mut VisitedScratch,
        generation: u32,
    ) {
        let min = std::array::from_fn(|i| self.sweep.start[i] + self.sweep.size[0][i]);
        let max = std::array::from_fn(|i| self.sweep.start[i] + self.sweep.size[1][i]);
        let leaf_min = std::array::from_fn(|i| {
            min[i].min(self.sweep.start[i] - self.sweep.outer_extent[i]) - 1.0
        });
        let leaf_max = std::array::from_fn(|i| {
            max[i].max(self.sweep.start[i] + self.sweep.outer_extent[i]) + 1.0
        });
        let mut pending = SmallStack::<i32, 64>::new();
        let mut current = 0;
        let mut leaf_count = 0;
        loop {
            if current >= 0 {
                let node = &self.map.nodes[current as usize];
                let [front, back] = node.children;
                current = match box_on_plane_side(node.plane(), leaf_min, leaf_max) {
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
            let ids = &self.map.leaf_brush_table.ids[leaf.leaf_brushes.clone()];
            for &brush_u32 in ids {
                let index = brush_u32 as usize;
                if !mark_visited(&mut visited.brushes, index, generation) {
                    continue;
                }
                if self.position_brush::<ACCELERATED>(index, min, max) {
                    return;
                }
            }
            if self.position_leaf_geometry(leaf, visited, generation) {
                return;
            }
            leaf_count += 1;
            let Some(next) = pending.pop().filter(|_| leaf_count < POSITION_LEAF_LIMIT) else {
                return;
            };
            current = next;
        }
    }

    #[inline]
    fn position_brush<const ACCELERATED: bool>(
        &mut self,
        index: usize,
        min: Vec3,
        max: Vec3,
    ) -> bool {
        let brush = self.map.brush_meta[index];
        let side_range = brush.side_range();
        if brush.contents & self.brushmask == 0 || side_range.is_empty() {
            return false;
        }
        let sides = &self.map.brush_sides[side_range];
        let axial = brush.axial_prefix();
        let axial_overlap = if ACCELERATED && axial {
            (0..3).all(|axis| {
                min[axis] <= self.map.bounds.max[axis][index]
                    && max[axis] >= self.map.bounds.min[axis][index]
            })
        } else if axial {
            (0..3).all(|axis| {
                let low = self.map.planes[sides[axis * 2].plane as usize].dist;
                let high = self.map.planes[sides[axis * 2 + 1].plane as usize].dist;
                min[axis] <= high && max[axis] >= -low
            })
        } else {
            true
        };
        let first = if axial { 6 } else { 0 };
        if axial_overlap
            && sides[first..].iter().all(|side| {
                let plane = self.map.planes[side.plane as usize];
                dot(self.sweep.start, plane.normal) <= self.sweep.adjusted_distance(plane)
            })
        {
            self.result.startsolid = true;
            self.result.allsolid = true;
            self.result.fraction = 0.0;
            self.result.contents = brush.contents;
            return true;
        }
        false
    }
}

#[inline(always)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_stack_preserves_lifo_across_inline_and_overflow_boundary() {
        let mut stack = SmallStack::<i32, 4>::new();
        for v in 0..10 {
            stack.push(v);
        }
        assert_eq!(stack.pop(), Some(9));
        assert_eq!(stack.pop(), Some(8));
        stack.push(99);
        let mut popped = Vec::new();
        while let Some(v) = stack.pop() {
            popped.push(v);
        }
        assert_eq!(popped, vec![99, 7, 6, 5, 4, 3, 2, 1, 0]);
        // Re-push after draining completely.
        stack.push(42);
        assert_eq!(stack.pop(), Some(42));
        assert_eq!(stack.pop(), None);
    }

    #[test]
    fn visited_scratch_handles_generation_wraparound() {
        let mut scratch = VisitedScratch::new();
        scratch.generation = u32::MAX - 1;
        let g1 = scratch.begin(8, 4, 2);
        assert_eq!(g1, u32::MAX);
        assert!(mark_visited(&mut scratch.brushes, 3, g1));
        assert!(!mark_visited(&mut scratch.brushes, 3, g1));

        // Next begin wraps through 0 and resets all tables.
        let g2 = scratch.begin(8, 4, 2);
        assert_eq!(g2, 1);
        assert!(mark_visited(&mut scratch.brushes, 3, g2));
        assert!(!mark_visited(&mut scratch.brushes, 3, g2));
    }
}
