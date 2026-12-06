use crate::{
    assets::{AlphaTest, Blend, CullMode, TcGen},
    tiki::{
        BakedColorTable, GpuBone, GpuEntityLighting, GpuExtraWeight, GpuMorphDelta, SkinnedVertex,
    },
    world::{Matrix, Vertex},
};
use bytemuck::{Pod, Zeroable};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use wgpu::{self as w, util::DeviceExt};

pub fn picture_layout(device: &w::Device) -> w::BindGroupLayout {
    device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
        label: Some("picture"),
        entries: &[
            w::BindGroupLayoutEntry {
                binding: 0,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Texture {
                    sample_type: w::TextureSampleType::Float { filterable: true },
                    view_dimension: w::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            w::BindGroupLayoutEntry {
                binding: 1,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Sampler(w::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}
#[derive(Clone)]
pub struct Mesh {
    vb: w::Buffer,
    ib: w::Buffer,
}
impl Mesh {
    pub fn new(d: &w::Device, vs: &[Vertex], indices: &[u32]) -> Option<Self> {
        if vs.is_empty() || indices.is_empty() {
            return None;
        }
        let buffer = |data: &[u8], usage| {
            (data.len() as u64 <= d.limits().max_buffer_size).then(|| {
                d.create_buffer_init(&w::util::BufferInitDescriptor {
                    label: Some("scene geometry"),
                    contents: data,
                    usage: usage | w::BufferUsages::COPY_DST,
                })
            })
        };
        Some(Self {
            vb: buffer(bytemuck::cast_slice(vs), w::BufferUsages::VERTEX)?,
            ib: buffer(bytemuck::cast_slice(indices), w::BufferUsages::INDEX)?,
        })
    }
}

/// Immutable per-TIKI GPU mesh for `vs_skinned` draws.
#[derive(Clone)]
pub struct SkinnedMeshGpu {
    vb: w::Buffer,
    ib: w::Buffer,
}
impl SkinnedMeshGpu {
    pub fn new(d: &w::Device, vs: &[SkinnedVertex], indices: &[u32]) -> Option<Self> {
        if vs.is_empty() || indices.is_empty() {
            return None;
        }
        let buffer = |data: &[u8], usage| {
            (data.len() as u64 <= d.limits().max_buffer_size).then(|| {
                d.create_buffer_init(&w::util::BufferInitDescriptor {
                    label: Some("skinned TIKI geometry"),
                    contents: data,
                    usage,
                })
            })
        };
        Some(Self {
            vb: buffer(bytemuck::cast_slice(vs), w::BufferUsages::VERTEX)?,
            ib: buffer(bytemuck::cast_slice(indices), w::BufferUsages::INDEX)?,
        })
    }
}

/// Immutable GPU storage buffers of per-vertex morph target deltas and overflow (>4) bone weights.
#[derive(Clone)]
pub struct SkinnedAuxGpu {
    pub(crate) morph_deltas: w::Buffer,
    pub(crate) extra_weights: w::Buffer,
}
impl SkinnedAuxGpu {
    pub fn new(
        d: &w::Device,
        morph_deltas: &[GpuMorphDelta],
        extra_weights: &[GpuExtraWeight],
    ) -> Option<Self> {
        let limits = d.limits();
        let max_size = limits
            .max_buffer_size
            .min(u64::from(limits.max_storage_buffer_binding_size));
        let dummy_morph = [GpuMorphDelta::default()];
        let dummy_extra = [GpuExtraWeight::default()];
        let morph_bytes: &[u8] = bytemuck::cast_slice(if morph_deltas.is_empty() {
            &dummy_morph
        } else {
            morph_deltas
        });
        let extra_bytes: &[u8] = bytemuck::cast_slice(if extra_weights.is_empty() {
            &dummy_extra
        } else {
            extra_weights
        });
        if morph_bytes.len() as u64 > max_size || extra_bytes.len() as u64 > max_size {
            return None;
        }
        Some(Self {
            morph_deltas: d.create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some("skinned TIKI morph deltas"),
                contents: morph_bytes,
                usage: w::BufferUsages::STORAGE,
            }),
            extra_weights: d.create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some("skinned TIKI extra weights"),
                contents: extra_bytes,
                usage: w::BufferUsages::STORAGE,
            }),
        })
    }
}

/// Immutable map-wide GPU storage buffer of packed RGBA8 baked vertex colors for static props.
#[derive(Clone)]
pub struct PropColors {
    buf: w::Buffer,
}
impl PropColors {
    pub fn new(d: &w::Device, colors: &[u32]) -> Option<Self> {
        if colors.is_empty() {
            return None;
        }
        let bytes: &[u8] = bytemuck::cast_slice(colors);
        let limits = d.limits();
        let max_size = limits
            .max_buffer_size
            .min(u64::from(limits.max_storage_buffer_binding_size));
        if bytes.len() as u64 > max_size {
            return None;
        }
        Some(Self {
            buf: d.create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some("static prop baked colors"),
                contents: bytes,
                usage: w::BufferUsages::STORAGE,
            }),
        })
    }
}

#[repr(C)]
#[derive(Pod, Zeroable, Default, Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub position_radius: [f32; 4],
    pub color: [f32; 4],
}
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
pub struct Uniform {
    pub matrix: Matrix,
    pub lights: [Light; 32],
    pub counts: [u32; 4],
    pub fog_color: [f32; 4],
    pub fog: [f32; 2],
    pub foliage: [f32; 2],
}
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
struct GpuUniform {
    matrix: Matrix,
    lights: [Light; 32],
    counts: [u32; 4],
    fog_color: [f32; 4],
    fog: [f32; 2],
    foliage: [f32; 2],
    camera_pos: [f32; 4],
    fog_params: [f32; 4],
}
impl GpuUniform {
    fn from_uniform(u: &Uniform, camera_pos: [f32; 3]) -> Self {
        let fog_params = if u.fog[1] > u.fog[0] {
            let inv_span = 1.0 / (f64::from(u.fog[1]) - f64::from(u.fog[0]));
            let bias = -f64::from(u.fog[0]) * inv_span;
            [inv_span as f32, bias as f32, 1.0, 0.0]
        } else {
            [0.0; 4]
        };
        Self {
            matrix: u.matrix,
            lights: u.lights,
            counts: u.counts,
            fog_color: u.fog_color,
            fog: u.fog,
            foliage: u.foliage,
            camera_pos: [camera_pos[0], camera_pos[1], camera_pos[2], 0.],
            fog_params,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    Sky,
    World,
    Viewmodel,
    ShadowFinish,
}
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy, Debug, PartialEq)]
pub struct DrawInstance {
    pub model_row0: [f32; 4],
    pub model_row1: [f32; 4],
    pub model_row2: [f32; 4],
    /// `[m00, m01, m02, turb_amp]`
    pub uv_row0: [f32; 4],
    /// `[m10, m11, m12, turb_phase]`
    pub uv_row1: [f32; 4],
    /// Static: `[tc_gen, color_offset, vertex_base, unused]`
    /// Skinned: `[tc_gen, morph_offset, bone_offset, light_offset]`
    pub extra: [u32; 4],
}
const _: () = {
    assert!(size_of::<GpuUniform>() == 1168);
    assert!(size_of::<DrawInstance>() == 96);
    assert!(size_of::<GpuMorphDelta>() == 16);
    assert!(size_of::<GpuExtraWeight>() == 32);
    assert!(size_of::<SkinnedVertex>() == 108);
    assert!(std::mem::offset_of!(SkinnedVertex, morph_span) == 100);
    assert!(std::mem::offset_of!(SkinnedVertex, extra_weight_span) == 104);
};

impl DrawInstance {
    pub const IDENTITY_MODEL: [[f32; 4]; 3] =
        [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]];
    pub const IDENTITY_UV_ROW0: [f32; 4] = [1., 0., 0., 0.];
    pub const IDENTITY_UV_ROW1: [f32; 4] = [0., 1., 0., 0.];

    pub fn tc_gen_code(tc_gen: TcGen) -> u32 {
        match tc_gen {
            TcGen::Base => 0,
            TcGen::Lightmap => 1,
            TcGen::Environment => 2,
        }
    }
    /// Extracts the top 3 affine rows from a column-major 4x4 matrix.
    pub fn model_rows(m: Matrix) -> [[f32; 4]; 3] {
        [
            [m[0][0], m[1][0], m[2][0], m[3][0]],
            [m[0][1], m[1][1], m[2][1], m[3][1]],
            [m[0][2], m[1][2], m[2][2], m[3][2]],
        ]
    }
    /// Packs `Stage::uv_matrix` and `Stage::turb` into `(uv_row0, uv_row1)`.
    pub fn uv_rows(uv_matrix: [[f32; 3]; 2], turb: Option<[f32; 4]>) -> ([f32; 4], [f32; 4]) {
        let (amp, phase) = turb.map_or((0., 0.), |t| (t[0], t[1]));
        (
            [uv_matrix[0][0], uv_matrix[0][1], uv_matrix[0][2], amp],
            [uv_matrix[1][0], uv_matrix[1][1], uv_matrix[1][2], phase],
        )
    }
    pub fn world(uv_row0: [f32; 4], uv_row1: [f32; 4], tc_gen: TcGen) -> Self {
        let [model_row0, model_row1, model_row2] = Self::IDENTITY_MODEL;
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            extra: [
                Self::tc_gen_code(tc_gen),
                BakedColorTable::NONE,
                0,
                u32::MAX,
            ],
        }
    }
    pub fn transformed(matrix: Matrix, uv_row0: [f32; 4], uv_row1: [f32; 4], tc_gen: TcGen) -> Self {
        let [model_row0, model_row1, model_row2] = Self::model_rows(matrix);
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            extra: [
                Self::tc_gen_code(tc_gen),
                BakedColorTable::NONE,
                0,
                u32::MAX,
            ],
        }
    }
    pub fn static_prop_with_base(
        matrix: Matrix,
        color_offset: u32,
        vertex_base: u32,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        let [model_row0, model_row1, model_row2] = Self::model_rows(matrix);
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            extra: [Self::tc_gen_code(tc_gen), color_offset, vertex_base, u32::MAX],
        }
    }
    #[allow(dead_code)]
    pub fn static_prop(
        matrix: Matrix,
        color_offset: u32,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        Self::static_prop_with_base(matrix, color_offset, 0, uv_row0, uv_row1, tc_gen)
    }
    pub fn skinned_with_morphs(
        matrix: Matrix,
        morph_offset: u32,
        bone_offset: u32,
        light_offset: u32,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        let [model_row0, model_row1, model_row2] = Self::model_rows(matrix);
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            extra: [
                Self::tc_gen_code(tc_gen),
                morph_offset,
                bone_offset,
                light_offset,
            ],
        }
    }
    #[allow(dead_code)]
    pub fn skinned(
        matrix: Matrix,
        bone_offset: u32,
        light_offset: u32,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        Self::skinned_with_morphs(
            matrix,
            u32::MAX,
            bone_offset,
            light_offset,
            uv_row0,
            uv_row1,
            tc_gen,
        )
    }
}

#[derive(Clone, Default)]
pub enum DrawSource {
    #[default]
    World,
    /// Reads `scene.world.vb` with compacted per-frame indices in `Scene::world_merged_indices`.
    WorldMerged,
    Dynamic,
    Mesh(Mesh),
    Skinned(SkinnedMeshGpu),
}

pub struct Draw {
    /// `[m00, m01, m02, turb_amp]` (used when `instance_range` is `None`).
    pub uv_row0: [f32; 4],
    /// `[m10, m11, m12, turb_phase]` (used when `instance_range` is `None`).
    pub uv_row1: [f32; 4],
    pub tc_gen: TcGen,
    pub cull: CullMode,
    pub polygon_offset: bool,
    pub layer: Layer,
    pub source: DrawSource,
    pub indices: Range<u32>,
    /// Optional range into `Scene::instances` for instanced / transformed / skinned draws.
    /// When `None`, `Pipelines::encode` synthesizes a single identity-transform instance.
    pub instance_range: Option<Range<u32>>,
    pub diffuse: w::BindGroup,
    pub lightmap: w::BindGroup,
    /// Whether this draw actually samples a non-white lightmap texture (`false` skips lightmap fetch in the fragment shader).
    pub has_lightmap: bool,
    pub blend: Blend,
    pub alpha: AlphaTest,
}
impl Draw {
    pub fn is_skinned(&self) -> bool {
        matches!(self.source, DrawSource::Skinned(_))
    }
}

pub struct Scene {
    /// Optional world-space camera position used for `tcGen environment`.
    pub camera_pos: Option<[f32; 3]>,
    pub portal_background: bool,
    pub clear_stencil: bool,
    pub viewport: [u32; 4],
    pub uniforms: Uniform,
    pub draws: Vec<Draw>,
    /// Per-instance transforms, UVs, and storage offsets addressed by `Draw::instance_range`.
    pub instances: Vec<DrawInstance>,
    /// Concatenated bone palettes for GPU-skinned entities (`DrawInstance::extra[2]`).
    pub bones: Vec<GpuBone>,
    /// Per-entity lighting parameters for GPU-skinned entities (`DrawInstance::extra[3]`).
    pub entity_lights: Vec<GpuEntityLighting>,
    /// Per-entity compact morph target weights addressed by `DrawInstance::extra[1]`.
    pub morph_weights: Vec<f32>,
    /// Shared GPU buffers for skinned TIKI morph deltas and overflow (>4) bone weights.
    pub skinned_aux: Option<SkinnedAuxGpu>,
    /// Immutable map-wide packed RGBA8 baked vertex colors for instanced static props.
    pub prop_colors: Option<PropColors>,
    pub world: Option<Mesh>,
    /// Compacted per-frame index stream paired with `Scene::world`'s vertex buffer for `DrawSource::WorldMerged`.
    pub world_merged_indices: Vec<u32>,
    /// Pre-built dynamic mesh fallback (used when `dynamic_vertices`/`dynamic_indices` are empty).
    pub dynamic: Option<Mesh>,
    /// Per-frame dynamic vertices uploaded into `Pipelines`'s reusable grow-only GPU VB.
    pub dynamic_vertices: Vec<Vertex>,
    /// Per-frame dynamic indices uploaded into `Pipelines`'s reusable grow-only GPU IB.
    pub dynamic_indices: Vec<u32>,
}
pub fn depth_format(d: &w::Device) -> w::TextureFormat {
    if d.features().contains(w::Features::DEPTH32FLOAT_STENCIL8) {
        w::TextureFormat::Depth32FloatStencil8
    } else {
        w::TextureFormat::Depth24PlusStencil8
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DepthMode {
    /// Pure `Depth32Float` with `RENDER_ATTACHMENT` only (stays in TBDR on-chip tile memory).
    Fast,
    /// `depth_format(d)` with `RENDER_ATTACHMENT` (only when stencil is needed).
    Stencil,
}

fn select_depth_mode(needs_stencil: bool) -> DepthMode {
    if needs_stencil {
        DepthMode::Stencil
    } else {
        DepthMode::Fast
    }
}

struct Depth {
    size: [u32; 2],
    attachment: w::TextureView,
}
impl Depth {
    fn new(d: &w::Device, size: [u32; 2], samples: u32, mode: DepthMode) -> Self {
        let (label, format) = match mode {
            DepthMode::Fast => ("scene depth (fast)", w::TextureFormat::Depth32Float),
            DepthMode::Stencil => ("scene depth+stencil", depth_format(d)),
        };
        let t = d.create_texture(&w::TextureDescriptor {
            label: Some(label),
            size: w::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: w::TextureDimension::D2,
            format,
            usage: w::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let attachment = t.create_view(&Default::default());
        Self { size, attachment }
    }
}

struct GrowBuffer {
    buffer: w::Buffer,
    capacity: u64,
    usage: w::BufferUsages,
    label: &'static str,
    storage: bool,
}
impl GrowBuffer {
    fn new(
        d: &w::Device,
        label: &'static str,
        initial_bytes: u64,
        usage: w::BufferUsages,
        storage: bool,
    ) -> Self {
        let capacity = initial_bytes.max(16).next_power_of_two();
        let usage = usage | w::BufferUsages::COPY_DST;
        let buffer = d.create_buffer(&w::BufferDescriptor {
            label: Some(label),
            size: capacity,
            usage,
            mapped_at_creation: false,
        });
        Self {
            buffer,
            capacity,
            usage,
            label,
            storage,
        }
    }
    /// Uploads `bytes`, reallocating to next power of two only if `bytes.len() > capacity`.
    /// Returns `(ok, reallocated)`.
    fn write(&mut self, d: &w::Device, q: &w::Queue, bytes: &[u8]) -> (bool, bool) {
        if bytes.is_empty() {
            return (true, false);
        }
        let needed = bytes.len() as u64;
        let limits = d.limits();
        let max_size = if self.storage {
            limits
                .max_buffer_size
                .min(u64::from(limits.max_storage_buffer_binding_size))
        } else {
            limits.max_buffer_size
        };
        if needed > max_size {
            return (false, false);
        }
        let mut reallocated = false;
        if needed > self.capacity {
            let next = needed
                .checked_next_power_of_two()
                .unwrap_or(max_size)
                .min(max_size);
            self.buffer = d.create_buffer(&w::BufferDescriptor {
                label: Some(self.label),
                size: next,
                usage: self.usage,
                mapped_at_creation: false,
            });
            self.capacity = next;
            reallocated = true;
        }
        q.write_buffer(&self.buffer, 0, bytes);
        (true, reallocated)
    }
}

#[allow(clippy::too_many_arguments)]
fn camera_group(
    d: &w::Device,
    layout: &w::BindGroupLayout,
    buffer: &w::Buffer,
    instances: &w::Buffer,
    prop_colors: &w::Buffer,
    bones: &w::Buffer,
    entity_lights: &w::Buffer,
    morph_weights: &w::Buffer,
    morph_deltas: &w::Buffer,
    extra_weights: &w::Buffer,
) -> w::BindGroup {
    d.create_bind_group(&w::BindGroupDescriptor {
        label: Some("scene camera"),
        layout,
        entries: &[
            w::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 1,
                resource: instances.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 2,
                resource: prop_colors.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 3,
                resource: bones.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 4,
                resource: entity_lights.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 5,
                resource: morph_weights.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 6,
                resource: morph_deltas.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 7,
                resource: extra_weights.as_entire_binding(),
            },
        ],
    })
}

/// Initial per-scene GPU buffer ring capacity rotated across scenes encoded in the same
/// submission (e.g. portal sky + main view) so `queue.write_buffer` never clobbers an earlier
/// scene and steady-state frames perform zero buffer or bind-group allocations. Grows lazily
/// if a single command submission encodes more than `RING_SLOTS` scenes.
const RING_SLOTS: usize = 6;

struct SceneSlot {
    uniform_buf: w::Buffer,
    sky_uniform_buf: w::Buffer,
    instance_buf: GrowBuffer,
    world_ib: GrowBuffer,
    dynamic_vb: GrowBuffer,
    dynamic_ib: GrowBuffer,
    bone_palette_buf: GrowBuffer,
    entity_light_buf: GrowBuffer,
    morph_weight_buf: GrowBuffer,
    cached_prop_colors: w::Buffer,
    cached_morph_deltas: w::Buffer,
    cached_extra_weights: w::Buffer,
    main_group: w::BindGroup,
    sky_group: w::BindGroup,
}
impl SceneSlot {
    fn new(
        d: &w::Device,
        q: &w::Queue,
        layout: &w::BindGroupLayout,
        empty_prop_colors: &w::Buffer,
        empty_morph_deltas: &w::Buffer,
        empty_extra_weights: &w::Buffer,
    ) -> Self {
        let uniform_desc = |label| w::BufferDescriptor {
            label: Some(label),
            size: size_of::<GpuUniform>() as u64,
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        };
        let uniform_buf = d.create_buffer(&uniform_desc("scene uniforms"));
        let sky_uniform_buf = d.create_buffer(&uniform_desc("sky uniforms"));
        let instance_buf = GrowBuffer::new(
            d,
            "draw instances",
            (size_of::<DrawInstance>() * 16) as u64,
            w::BufferUsages::STORAGE,
            true,
        );
        let world_ib = GrowBuffer::new(
            d,
            "world merged indices",
            (size_of::<u32>() * 256) as u64,
            w::BufferUsages::INDEX,
            false,
        );
        let dynamic_vb = GrowBuffer::new(
            d,
            "dynamic vertices",
            (size_of::<Vertex>() * 64) as u64,
            w::BufferUsages::VERTEX,
            false,
        );
        let dynamic_ib = GrowBuffer::new(
            d,
            "dynamic indices",
            (size_of::<u32>() * 128) as u64,
            w::BufferUsages::INDEX,
            false,
        );
        let bone_palette_buf = GrowBuffer::new(
            d,
            "bone palettes",
            size_of::<GpuBone>() as u64,
            w::BufferUsages::STORAGE,
            true,
        );
        q.write_buffer(
            &bone_palette_buf.buffer,
            0,
            bytemuck::bytes_of(&GpuBone::IDENTITY),
        );
        let entity_light_buf = GrowBuffer::new(
            d,
            "entity lights",
            size_of::<GpuEntityLighting>() as u64,
            w::BufferUsages::STORAGE,
            true,
        );
        q.write_buffer(
            &entity_light_buf.buffer,
            0,
            bytemuck::bytes_of(&GpuEntityLighting::unlit([255; 4])),
        );
        let morph_weight_buf = GrowBuffer::new(
            d,
            "entity morph weights",
            (size_of::<f32>() * 16) as u64,
            w::BufferUsages::STORAGE,
            true,
        );
        q.write_buffer(&morph_weight_buf.buffer, 0, bytemuck::bytes_of(&0.0f32));
        let main_group = camera_group(
            d,
            layout,
            &uniform_buf,
            &instance_buf.buffer,
            empty_prop_colors,
            &bone_palette_buf.buffer,
            &entity_light_buf.buffer,
            &morph_weight_buf.buffer,
            empty_morph_deltas,
            empty_extra_weights,
        );
        let sky_group = camera_group(
            d,
            layout,
            &sky_uniform_buf,
            &instance_buf.buffer,
            empty_prop_colors,
            &bone_palette_buf.buffer,
            &entity_light_buf.buffer,
            &morph_weight_buf.buffer,
            empty_morph_deltas,
            empty_extra_weights,
        );
        Self {
            uniform_buf,
            sky_uniform_buf,
            instance_buf,
            world_ib,
            dynamic_vb,
            dynamic_ib,
            bone_palette_buf,
            entity_light_buf,
            morph_weight_buf,
            cached_prop_colors: empty_prop_colors.clone(),
            cached_morph_deltas: empty_morph_deltas.clone(),
            cached_extra_weights: empty_extra_weights.clone(),
            main_group,
            sky_group,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    blend: Blend,
    alpha: AlphaTest,
    /// `Layer::Viewmodel` is collapsed into `Layer::World` (only viewport depth range differs).
    layer: Layer,
    cull: CullMode,
    polygon_offset: bool,
    skinned: bool,
    /// `false` = pure `Depth32Float`, `true` = `depth_format(d)` with stencil.
    stencil_depth: bool,
    env_mode: bool,
    has_lightmap: bool,
    has_dlights: bool,
}

fn create_world_shader(d: &w::Device) -> w::ShaderModule {
    // SAFETY: alpha.wgsl + world.wgsl is a static, trusted internal shader whose storage
    // buffer reads and dynamic light loops are explicitly bounds-checked.
    unsafe {
        d.create_shader_module_trusted(
            w::ShaderModuleDescriptor {
                label: Some("world"),
                source: w::ShaderSource::Wgsl(
                    concat!(include_str!("alpha.wgsl"), "\n", include_str!("world.wgsl")).into(),
                ),
            },
            w::ShaderRuntimeChecks::unchecked(),
        )
    }
}

fn create_pipeline(
    d: &w::Device,
    layout: &w::PipelineLayout,
    shader: &w::ShaderModule,
    format: w::TextureFormat,
    samples: u32,
    cache: Option<&w::PipelineCache>,
    key: PipelineKey,
) -> w::RenderPipeline {
    let shadow = key.layer == Layer::ShadowFinish;
    let constants: HashMap<String, f64> = if shadow {
        HashMap::new()
    } else {
        HashMap::from([
            ("alpha_test".into(), key.alpha as u8 as f64),
            ("fog_mode".into(), key.blend.fog_mode().into()),
            ("env_mode".into(), f64::from(key.env_mode)),
            ("has_lightmap".into(), f64::from(key.has_lightmap)),
            ("has_dlights".into(), f64::from(key.has_dlights)),
        ])
    };
    let pass_depth_format = if key.stencil_depth {
        depth_format(d)
    } else {
        w::TextureFormat::Depth32Float
    };
    let depth = if key.layer == Layer::Sky {
        crate::sky::sky_depth_state(pass_depth_format)
    } else {
        w::DepthStencilState {
            format: pass_depth_format,
            // The stencil finish quad shades the world but has no physical depth.
            depth_write_enabled: key.blend == Blend::OPAQUE || shadow,
            depth_compare: w::CompareFunction::LessEqual,
            stencil: if shadow && key.stencil_depth {
                let face = w::StencilFaceState {
                    compare: w::CompareFunction::NotEqual,
                    ..Default::default()
                };
                w::StencilState {
                    front: face,
                    back: face,
                    read_mask: 255,
                    write_mask: 0,
                }
            } else {
                Default::default()
            },
            bias: if key.polygon_offset {
                w::DepthBiasState {
                    constant: -2,
                    slope_scale: -2.0,
                    clamp: 0.0,
                }
            } else {
                Default::default()
            },
        }
    };
    let static_attributes =
        w::vertex_attr_array![0=>Float32x3, 1=>Float32x2, 2=>Float32x2, 3=>Unorm8x4];
    let skinned_attributes = w::vertex_attr_array![
        0=>Float32x4, 1=>Float32x4, 2=>Float32x4, 3=>Float32x4,
        4=>Uint32x4, 5=>Float32x3, 6=>Float32x2, 7=>Uint32, 8=>Uint32
    ];
    let static_buffers = [w::VertexBufferLayout {
        array_stride: size_of::<Vertex>() as u64,
        step_mode: w::VertexStepMode::Vertex,
        attributes: &static_attributes,
    }];
    let skinned_buffers = [w::VertexBufferLayout {
        array_stride: size_of::<SkinnedVertex>() as u64,
        step_mode: w::VertexStepMode::Vertex,
        attributes: &skinned_attributes,
    }];
    let color_targets = [Some(w::ColorTargetState {
        format,
        blend: key.blend.state(),
        write_mask: w::ColorWrites::ALL,
    })];
    // Quake 3 / OpenMoHAA BSP, terrain, patch, and TIKI front faces wind clockwise in
    // WebGPU screen space (matching GL1's GL_CCW + glCullFace(GL_FRONT) for CT_FRONT_SIDED).
    // Skybox/clouds and shadow-finish quads disable culling.
    let cull_mode = if matches!(key.layer, Layer::Sky | Layer::ShadowFinish) {
        None
    } else {
        match key.cull {
            CullMode::Back => Some(w::Face::Back),
            CullMode::Front => Some(w::Face::Front),
            CullMode::None => None,
        }
    };
    d.create_render_pipeline(&w::RenderPipelineDescriptor {
        label: Some(if key.skinned {
            "world stage (skinned)"
        } else {
            "world stage"
        }),
        layout: Some(layout),
        vertex: w::VertexState {
            module: shader,
            entry_point: Some(if key.skinned { "vs_skinned" } else { "vs" }),
            compilation_options: Default::default(),
            buffers: if key.skinned {
                &skinned_buffers
            } else {
                &static_buffers
            },
        },
        primitive: w::PrimitiveState {
            topology: w::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: w::FrontFace::Cw,
            cull_mode,
            unclipped_depth: false,
            polygon_mode: w::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(depth),
        multisample: w::MultisampleState {
            count: samples,
            ..Default::default()
        },
        fragment: Some(w::FragmentState {
            module: shader,
            entry_point: Some(if shadow { "shadow_finish" } else { "fs" }),
            compilation_options: w::PipelineCompilationOptions {
                constants: &constants,
                ..Default::default()
            },
            targets: &color_targets,
        }),
        multiview: None,
        cache,
    })
}

fn prewarm_keys() -> Vec<PipelineKey> {
    let mut keys = Vec::with_capacity(48);
    let raster = |blend, alpha, layer, cull, polygon_offset, skinned, has_lightmap| PipelineKey {
        blend,
        alpha,
        layer,
        cull,
        polygon_offset,
        skinned,
        stencil_depth: false,
        env_mode: false,
        has_lightmap,
        has_dlights: false,
    };
    // Prioritize common opaque world + sky + static prop + skinned keys first (all pure Depth32Float).
    for blend in [Blend::OPAQUE, Blend::ALPHA, Blend::ADD] {
        keys.push(raster(
            blend,
            AlphaTest::None,
            Layer::Sky,
            CullMode::None,
            false,
            false,
            false,
        ));
    }
    // Static world (has_lightmap = true for BSP faces, false for static props & foliage).
    for has_lightmap in [true, false] {
        for cull in [CullMode::Back, CullMode::None] {
            for alpha in [
                AlphaTest::None,
                AlphaTest::GreaterZero,
                AlphaTest::AtLeastHalf,
            ] {
                keys.push(raster(
                    Blend::OPAQUE,
                    alpha,
                    Layer::World,
                    cull,
                    false,
                    false,
                    has_lightmap,
                ));
            }
            for alpha in [AlphaTest::None, AlphaTest::GreaterZero] {
                keys.push(raster(
                    Blend::ALPHA,
                    alpha,
                    Layer::World,
                    cull,
                    false,
                    false,
                    has_lightmap,
                ));
            }
            keys.push(raster(
                Blend::FILTER,
                AlphaTest::None,
                Layer::World,
                cull,
                false,
                false,
                has_lightmap,
            ));
        }
        for blend in [Blend::OPAQUE, Blend::ALPHA] {
            keys.push(raster(
                blend,
                AlphaTest::None,
                Layer::World,
                CullMode::Back,
                true,
                false,
                has_lightmap,
            ));
        }
    }
    for cull in [CullMode::Back, CullMode::None] {
        keys.push(raster(
            Blend::ADD,
            AlphaTest::None,
            Layer::World,
            cull,
            false,
            false,
            false,
        ));
    }
    // Skinned TIKI models & viewmodels (Layer::Viewmodel shares Layer::World PSOs; never lightmapped).
    for cull in [CullMode::Back, CullMode::None] {
        for alpha in [
            AlphaTest::None,
            AlphaTest::GreaterZero,
            AlphaTest::AtLeastHalf,
        ] {
            keys.push(raster(
                Blend::OPAQUE,
                alpha,
                Layer::World,
                cull,
                false,
                true,
                false,
            ));
        }
        for alpha in [AlphaTest::None, AlphaTest::GreaterZero] {
            keys.push(raster(
                Blend::ALPHA,
                alpha,
                Layer::World,
                cull,
                false,
                true,
                false,
            ));
        }
        keys.push(raster(
            Blend::ADD,
            AlphaTest::None,
            Layer::World,
            cull,
            false,
            true,
            false,
        ));
    }
    keys
}

struct PrewarmState {
    compiled: Mutex<HashMap<PipelineKey, w::RenderPipeline>>,
    claimed: Mutex<HashSet<PipelineKey>>,
    cancel: AtomicBool,
    ready: AtomicBool,
    remaining: AtomicUsize,
    done: AtomicBool,
}

struct WorkerDoneGuard(Arc<PrewarmState>);
impl Drop for WorkerDoneGuard {
    fn drop(&mut self) {
        if self.0.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.done.store(true, Ordering::Release);
        }
    }
}

struct BackgroundPrewarm {
    state: Arc<PrewarmState>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl BackgroundPrewarm {
    fn spawn(
        device: w::Device,
        layout: w::PipelineLayout,
        shader: w::ShaderModule,
        format: w::TextureFormat,
        samples: u32,
        cache: Option<w::PipelineCache>,
    ) -> Self {
        let state = Arc::new(PrewarmState {
            compiled: Mutex::new(HashMap::new()),
            claimed: Mutex::new(HashSet::new()),
            cancel: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            remaining: AtomicUsize::new(1),
            done: AtomicBool::new(false),
        });
        let queue = Arc::new((prewarm_keys(), AtomicUsize::new(0)));
        let worker_count = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
        let mut workers = Vec::with_capacity(worker_count);
        for worker_idx in 0..worker_count {
            let device = device.clone();
            let layout = layout.clone();
            let shader = shader.clone();
            let cache = cache.clone();
            let state = Arc::clone(&state);
            let queue = Arc::clone(&queue);
            state.remaining.fetch_add(1, Ordering::Relaxed);
            let guard = WorkerDoneGuard(Arc::clone(&state));
            if let Ok(handle) = std::thread::Builder::new()
                .name(format!("wgpu-prewarm-{worker_idx}"))
                .spawn(move || {
                    let _guard = guard;
                    while !state.cancel.load(Ordering::Relaxed) {
                        let idx = queue.1.fetch_add(1, Ordering::Relaxed);
                        let Some(&key) = queue.0.get(idx) else {
                            break;
                        };
                        {
                            let mut claimed =
                                state.claimed.lock().unwrap_or_else(|e| e.into_inner());
                            if !claimed.insert(key) {
                                continue;
                            }
                        }
                        let pipeline = create_pipeline(
                            &device,
                            &layout,
                            &shader,
                            format,
                            samples,
                            cache.as_ref(),
                            key,
                        );
                        if state.cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let mut compiled = state.compiled.lock().unwrap_or_else(|e| e.into_inner());
                        compiled.entry(key).or_insert(pipeline);
                        state.ready.store(true, Ordering::Release);
                    }
                })
            {
                workers.push(handle);
            }
        }
        if state.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            state.done.store(true, Ordering::Release);
        }
        Self { state, workers }
    }
}

impl Drop for BackgroundPrewarm {
    fn drop(&mut self) {
        self.state.cancel.store(true, Ordering::Relaxed);
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

pub struct Pipelines {
    pipeline_layout: w::PipelineLayout,
    world_shader: w::ShaderModule,
    pipeline_cache: Option<w::PipelineCache>,
    format: w::TextureFormat,
    uniforms: w::BindGroupLayout,
    empty_prop_colors: w::Buffer,
    empty_morph_deltas: w::Buffer,
    empty_extra_weights: w::Buffer,
    pipeline_list: Vec<w::RenderPipeline>,
    pipeline_map: HashMap<PipelineKey, usize>,
    prewarm: Option<BackgroundPrewarm>,
    slots: Vec<SceneSlot>,
    ring_cursor: usize,
    submission_used: usize,
    scratch_instances: Vec<DrawInstance>,
    scratch_ranges: Vec<Range<u32>>,
    scratch_pipelines: Vec<usize>,
    samples: u32,
    depth_size: Option<[u32; 2]>,
    depth_fast: Option<Depth>,
    depth_stencil: Option<Depth>,
}
impl Pipelines {
    #[allow(dead_code)]
    pub fn new(
        d: &w::Device,
        q: &w::Queue,
        format: w::TextureFormat,
        picture: &w::BindGroupLayout,
        samples: u32,
    ) -> Self {
        Self::new_with_cache(d, q, format, picture, samples, None)
    }

    pub fn new_with_cache(
        d: &w::Device,
        q: &w::Queue,
        format: w::TextureFormat,
        picture: &w::BindGroupLayout,
        samples: u32,
        pipeline_cache: Option<w::PipelineCache>,
    ) -> Self {
        let storage_ro = w::BufferBindingType::Storage { read_only: true };
        let storage_entry = |binding, visibility, min_size| w::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: w::BindingType::Buffer {
                ty: storage_ro,
                has_dynamic_offset: false,
                min_binding_size: std::num::NonZeroU64::new(min_size as u64),
            },
            count: None,
        };
        let uniforms = d.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("camera and lights"),
            entries: &[
                w::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: w::ShaderStages::VERTEX_FRAGMENT,
                    ty: w::BindingType::Buffer {
                        ty: w::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(size_of::<GpuUniform>() as u64),
                    },
                    count: None,
                },
                storage_entry(
                    1,
                    w::ShaderStages::VERTEX_FRAGMENT,
                    size_of::<DrawInstance>(),
                ),
                storage_entry(2, w::ShaderStages::VERTEX, size_of::<u32>()),
                storage_entry(3, w::ShaderStages::VERTEX, size_of::<GpuBone>()),
                storage_entry(4, w::ShaderStages::VERTEX, size_of::<GpuEntityLighting>()),
                storage_entry(5, w::ShaderStages::VERTEX, size_of::<f32>()),
                storage_entry(6, w::ShaderStages::VERTEX, size_of::<GpuMorphDelta>()),
                storage_entry(7, w::ShaderStages::VERTEX, size_of::<GpuExtraWeight>()),
            ],
        });
        let pipeline_layout = d.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("world materials"),
            bind_group_layouts: &[picture, picture, &uniforms],
            push_constant_ranges: &[],
        });
        let world_shader = create_world_shader(d);
        let empty_prop_colors = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("empty prop colors"),
            contents: bytemuck::bytes_of(&0xFFFF_FFFFu32),
            usage: w::BufferUsages::STORAGE,
        });
        let empty_morph_deltas = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("empty morph deltas"),
            contents: bytemuck::bytes_of(&GpuMorphDelta::default()),
            usage: w::BufferUsages::STORAGE,
        });
        let empty_extra_weights = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("empty extra weights"),
            contents: bytemuck::bytes_of(&GpuExtraWeight::default()),
            usage: w::BufferUsages::STORAGE,
        });
        let slots = (0..RING_SLOTS)
            .map(|_| {
                SceneSlot::new(
                    d,
                    q,
                    &uniforms,
                    &empty_prop_colors,
                    &empty_morph_deltas,
                    &empty_extra_weights,
                )
            })
            .collect();
        let prewarm = BackgroundPrewarm::spawn(
            d.clone(),
            pipeline_layout.clone(),
            world_shader.clone(),
            format,
            samples,
            pipeline_cache.clone(),
        );
        Self {
            pipeline_layout,
            world_shader,
            pipeline_cache,
            format,
            uniforms,
            pipeline_list: Vec::new(),
            pipeline_map: HashMap::new(),
            prewarm: Some(prewarm),
            empty_prop_colors,
            empty_morph_deltas,
            empty_extra_weights,
            slots,
            ring_cursor: 0,
            submission_used: 0,
            scratch_instances: Vec::new(),
            scratch_ranges: Vec::new(),
            scratch_pipelines: Vec::new(),
            depth_size: None,
            depth_fast: None,
            depth_stencil: None,
            samples,
        }
    }

    /// Marks the start of a new command encoder submission so previously submitted ring slots
    /// may be reused safely.
    pub fn begin_submission(&mut self) {
        self.submission_used = 0;
    }

    fn drain_prewarm(&mut self) {
        let Some(prewarm) = &self.prewarm else {
            return;
        };
        if prewarm.state.done.load(Ordering::Acquire)
            || prewarm.workers.iter().all(|h| h.is_finished())
        {
            let mut prewarm = self.prewarm.take().unwrap();
            for handle in prewarm.workers.drain(..) {
                let _ = handle.join();
            }
            let mut compiled = prewarm
                .state
                .compiled
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (key, pipeline) in compiled.drain() {
                if let std::collections::hash_map::Entry::Vacant(e) = self.pipeline_map.entry(key) {
                    let idx = self.pipeline_list.len();
                    self.pipeline_list.push(pipeline);
                    e.insert(idx);
                }
            }
            drop(compiled);
            drop(prewarm);
            return;
        }
        if prewarm.state.ready.load(Ordering::Acquire)
            && let Ok(mut compiled) = prewarm.state.compiled.try_lock()
        {
            prewarm.state.ready.store(false, Ordering::Release);
            for (key, pipeline) in compiled.drain() {
                if let std::collections::hash_map::Entry::Vacant(e) = self.pipeline_map.entry(key) {
                    let idx = self.pipeline_list.len();
                    self.pipeline_list.push(pipeline);
                    e.insert(idx);
                }
            }
        }
    }

    fn prepare(&mut self, d: &w::Device, key: PipelineKey) -> usize {
        if let Some(&idx) = self.pipeline_map.get(&key) {
            return idx;
        }
        if let Some(prewarm) = &self.prewarm {
            if prewarm.state.ready.load(Ordering::Acquire)
                && let Ok(mut compiled) = prewarm.state.compiled.lock()
                && let Some(pipeline) = compiled.remove(&key)
            {
                let idx = self.pipeline_list.len();
                self.pipeline_list.push(pipeline);
                self.pipeline_map.insert(key, idx);
                return idx;
            }
            if let Ok(mut claimed) = prewarm.state.claimed.lock() {
                claimed.insert(key);
            }
        }
        let pipeline = create_pipeline(
            d,
            &self.pipeline_layout,
            &self.world_shader,
            self.format,
            self.samples,
            self.pipeline_cache.as_ref(),
            key,
        );
        let idx = self.pipeline_list.len();
        self.pipeline_list.push(pipeline);
        self.pipeline_map.insert(key, idx);
        idx
    }
    pub fn encode(
        &mut self,
        (d, q): (&w::Device, &w::Queue),
        encoder: &mut w::CommandEncoder,
        (view, resolve_target): (&w::TextureView, Option<&w::TextureView>),
        size: [u32; 2],
        scene: &Scene,
        previous: bool,
    ) {
        self.drain_prewarm();
        if self.depth_size != Some(size) {
            self.depth_fast = None;
            self.depth_stencil = None;
            self.depth_size = Some(size);
        }

        let has_dlights_scene = scene.uniforms.counts[0] != 0;
        let key = |draw: &Draw, stencil_depth: bool| -> PipelineKey {
            let layer = if draw.layer == Layer::Viewmodel {
                Layer::World
            } else {
                draw.layer
            };
            let skinned = draw.is_skinned();
            let shadow = layer == Layer::ShadowFinish;
            let cull = if matches!(layer, Layer::Sky | Layer::ShadowFinish) {
                CullMode::None
            } else {
                draw.cull
            };
            PipelineKey {
                blend: draw.blend,
                alpha: draw.alpha,
                layer,
                cull,
                polygon_offset: draw.polygon_offset,
                skinned,
                stencil_depth,
                env_mode: !shadow && draw.tc_gen == TcGen::Environment && !skinned,
                has_lightmap: !shadow && draw.has_lightmap,
                has_dlights: !shadow && layer != Layer::Sky && has_dlights_scene,
            }
        };
        self.scratch_pipelines.clear();
        self.scratch_pipelines.reserve(scene.draws.len());
        let mut all_explicit_instances = true;
        let mut has_sky = false;
        let mut has_shadow_finish = false;
        let mut stencil_depth = scene.clear_stencil
            || scene
                .draws
                .last()
                .is_some_and(|d| d.layer == Layer::ShadowFinish);
        for draw in &scene.draws {
            all_explicit_instances &= draw.instance_range.is_some();
            match draw.layer {
                Layer::Sky => has_sky = true,
                Layer::ShadowFinish => has_shadow_finish = true,
                Layer::World | Layer::Viewmodel => {}
            }
            let pidx = self.prepare(d, key(draw, stencil_depth));
            self.scratch_pipelines.push(pidx);
        }
        let needs_stencil = scene.clear_stencil || has_shadow_finish;
        if needs_stencil && !stencil_depth {
            stencil_depth = true;
            self.scratch_pipelines.clear();
            for draw in &scene.draws {
                let pidx = self.prepare(d, key(draw, true));
                self.scratch_pipelines.push(pidx);
            }
        }
        let depth_mode = select_depth_mode(needs_stencil);
        debug_assert_eq!(stencil_depth, depth_mode == DepthMode::Stencil);
        let new_stencil =
            stencil_depth && self.depth_stencil.as_ref().is_none_or(|depth| depth.size != size);
        match depth_mode {
            DepthMode::Fast => {
                if self.depth_fast.as_ref().is_none_or(|depth| depth.size != size) {
                    self.depth_fast = Some(Depth::new(d, size, self.samples, DepthMode::Fast));
                }
            }
            DepthMode::Stencil => {
                if new_stencil {
                    self.depth_stencil =
                        Some(Depth::new(d, size, self.samples, DepthMode::Stencil));
                }
            }
        }

        // Zero-copy fast path when every draw supplies an explicit `instance_range`;
        // otherwise synthesize identity instances in reusable scratch storage.
        let base_instance_count = scene.instances.len() as u32;
        if !all_explicit_instances {
            self.scratch_instances.clear();
            self.scratch_instances.extend_from_slice(&scene.instances);
            self.scratch_ranges.clear();
            self.scratch_ranges.reserve(scene.draws.len());
            for draw in &scene.draws {
                if let Some(range) = &draw.instance_range {
                    let start = range.start.min(base_instance_count);
                    let end = range.end.min(base_instance_count);
                    self.scratch_ranges.push(start..end);
                } else {
                    let idx = self.scratch_instances.len() as u32;
                    self.scratch_instances.push(DrawInstance::world(
                        draw.uv_row0,
                        draw.uv_row1,
                        draw.tc_gen,
                    ));
                    self.scratch_ranges.push(idx..idx + 1);
                }
            }
        }

        let slot_idx = if self.submission_used >= self.slots.len() {
            self.slots.push(SceneSlot::new(
                d,
                q,
                &self.uniforms,
                &self.empty_prop_colors,
                &self.empty_morph_deltas,
                &self.empty_extra_weights,
            ));
            self.slots.len() - 1
        } else {
            let idx = self.ring_cursor % self.slots.len();
            self.ring_cursor = (idx + 1) % self.slots.len();
            idx
        };
        self.submission_used += 1;
        let slot = &mut self.slots[slot_idx];

        let cam_pos = scene.camera_pos.unwrap_or([0.; 3]);
        let gpu_uniform = GpuUniform::from_uniform(&scene.uniforms, cam_pos);
        q.write_buffer(&slot.uniform_buf, 0, bytemuck::bytes_of(&gpu_uniform));
        if has_sky {
            let sky_uniform = GpuUniform::from_uniform(
                &Uniform {
                    matrix: crate::sky::far_depth_matrix(scene.uniforms.matrix),
                    counts: [0; 4],
                    fog: [0.; 2],
                    ..scene.uniforms
                },
                cam_pos,
            );
            q.write_buffer(&slot.sky_uniform_buf, 0, bytemuck::bytes_of(&sky_uniform));
        }

        let mut storage_reallocated = false;
        let instances_slice: &[DrawInstance] = if all_explicit_instances {
            &scene.instances
        } else {
            &self.scratch_instances
        };
        let (instances_ok, inst_realloc) =
            slot.instance_buf
                .write(d, q, bytemuck::cast_slice(instances_slice));
        storage_reallocated |= inst_realloc;

        let mut world_merged_uploaded = false;
        if !scene.world_merged_indices.is_empty() {
            let (ib_ok, _) =
                slot.world_ib
                    .write(d, q, bytemuck::cast_slice(&scene.world_merged_indices));
            world_merged_uploaded = ib_ok;
        }
        let mut dynamic_uploaded = false;
        if !scene.dynamic_vertices.is_empty() && !scene.dynamic_indices.is_empty() {
            let (vb_ok, _) =
                slot.dynamic_vb
                    .write(d, q, bytemuck::cast_slice(&scene.dynamic_vertices));
            let (ib_ok, _) =
                slot.dynamic_ib
                    .write(d, q, bytemuck::cast_slice(&scene.dynamic_indices));
            dynamic_uploaded = vb_ok && ib_ok;
        }
        if !scene.bones.is_empty() {
            let (_, realloc) =
                slot.bone_palette_buf
                    .write(d, q, bytemuck::cast_slice(&scene.bones));
            storage_reallocated |= realloc;
        }
        if !scene.entity_lights.is_empty() {
            let (_, realloc) =
                slot.entity_light_buf
                    .write(d, q, bytemuck::cast_slice(&scene.entity_lights));
            storage_reallocated |= realloc;
        }
        if !scene.morph_weights.is_empty() {
            let (_, realloc) =
                slot.morph_weight_buf
                    .write(d, q, bytemuck::cast_slice(&scene.morph_weights));
            storage_reallocated |= realloc;
        }

        let prop_buf = scene
            .prop_colors
            .as_ref()
            .map_or(&self.empty_prop_colors, |p| &p.buf);
        let (morph_deltas_buf, extra_weights_buf) = scene.skinned_aux.as_ref().map_or(
            (&self.empty_morph_deltas, &self.empty_extra_weights),
            |aux| (&aux.morph_deltas, &aux.extra_weights),
        );

        let storage_changed = storage_reallocated
            || slot.cached_prop_colors != *prop_buf
            || slot.cached_morph_deltas != *morph_deltas_buf
            || slot.cached_extra_weights != *extra_weights_buf;
        if storage_changed {
            slot.cached_prop_colors = prop_buf.clone();
            slot.cached_morph_deltas = morph_deltas_buf.clone();
            slot.cached_extra_weights = extra_weights_buf.clone();
            slot.sky_group = camera_group(
                d,
                &self.uniforms,
                &slot.sky_uniform_buf,
                &slot.instance_buf.buffer,
                prop_buf,
                &slot.bone_palette_buf.buffer,
                &slot.entity_light_buf.buffer,
                &slot.morph_weight_buf.buffer,
                morph_deltas_buf,
                extra_weights_buf,
            );
            slot.main_group = camera_group(
                d,
                &self.uniforms,
                &slot.uniform_buf,
                &slot.instance_buf.buffer,
                prop_buf,
                &slot.bone_palette_buf.buffer,
                &slot.entity_light_buf.buffer,
                &slot.morph_weight_buf.buffer,
                morph_deltas_buf,
                extra_weights_buf,
            );
        }

        let slot = &self.slots[slot_idx];
        let pipeline_list = &self.pipeline_list;
        let scratch_pipelines = &self.scratch_pipelines;
        let scratch_ranges = &self.scratch_ranges;
        let depth_attachment = match depth_mode {
            DepthMode::Fast => &self.depth_fast.as_ref().unwrap().attachment,
            DepthMode::Stencil => &self.depth_stencil.as_ref().unwrap().attachment,
        };
        let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
            label: Some("3D scene"),
            color_attachments: &[Some(w::RenderPassColorAttachment {
                view,
                resolve_target,
                ops: w::Operations {
                    load: if previous {
                        w::LoadOp::Load
                    } else {
                        w::LoadOp::Clear(crate::sky::farplane_clear(
                            scene.uniforms.fog_color[..3].try_into().unwrap(),
                        ))
                    },
                    store: if resolve_target.is_some() {
                        w::StoreOp::Discard
                    } else {
                        w::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment {
                view: depth_attachment,
                depth_ops: Some(w::Operations {
                    load: w::LoadOp::Clear(1.),
                    store: w::StoreOp::Discard,
                }),
                stencil_ops: stencil_depth.then_some(w::Operations {
                    load: if scene.clear_stencil {
                        w::LoadOp::Clear(0)
                    } else if new_stencil {
                        // GL1 leaves mode 2 stencil untouched. Apple's GL drawable starts at 0xff
                        // (verified by GL_STENCIL_INDEX readback before RB_ShadowFinish).
                        w::LoadOp::Clear(if cfg!(target_os = "macos") { 255 } else { 0 })
                    } else {
                        w::LoadOp::Load
                    },
                    store: w::StoreOp::Store,
                }),
            }),
            ..Default::default()
        });
        let [x, y, w, h] = scene.viewport;
        pass.set_viewport(x as f32, y as f32, w as f32, h as f32, 0., 1.);
        pass.set_scissor_rect(x, y, w, h);
        if !instances_ok {
            return;
        }
        let mut bound_sky: Option<bool> = None;
        let mut bound_vm_depth = false;
        let mut bound_vb: Option<&w::Buffer> = None;
        let mut bound_ib: Option<&w::Buffer> = None;
        let mut bound_pipeline: Option<usize> = None;
        let mut bound_diffuse: Option<&w::BindGroup> = None;
        let mut bound_lightmap: Option<&w::BindGroup> = None;
        for (index, draw) in scene.draws.iter().enumerate() {
            let pidx = scratch_pipelines[index];
            let instances = if all_explicit_instances {
                let range = draw.instance_range.as_ref().unwrap();
                let start = range.start.min(base_instance_count);
                let end = range.end.min(base_instance_count);
                start..end
            } else {
                scratch_ranges[index].clone()
            };
            if instances.is_empty() || draw.indices.is_empty() {
                continue;
            }
            let (vb, ib) = match &draw.source {
                DrawSource::World => match scene.world.as_ref() {
                    Some(mesh) => (&mesh.vb, &mesh.ib),
                    None => continue,
                },
                DrawSource::WorldMerged => match scene.world.as_ref() {
                    Some(mesh) if world_merged_uploaded => (&mesh.vb, &slot.world_ib.buffer),
                    _ => continue,
                },
                DrawSource::Dynamic => {
                    if dynamic_uploaded {
                        (&slot.dynamic_vb.buffer, &slot.dynamic_ib.buffer)
                    } else if let Some(mesh) = scene.dynamic.as_ref() {
                        (&mesh.vb, &mesh.ib)
                    } else {
                        continue;
                    }
                }
                DrawSource::Mesh(mesh) => (&mesh.vb, &mesh.ib),
                DrawSource::Skinned(mesh) => (&mesh.vb, &mesh.ib),
            };
            let is_sky = draw.layer == Layer::Sky;
            if bound_sky != Some(is_sky) {
                bound_sky = Some(is_sky);
                pass.set_bind_group(
                    2,
                    if is_sky {
                        &slot.sky_group
                    } else {
                        &slot.main_group
                    },
                    &[],
                );
            }
            let is_vm = draw.layer == Layer::Viewmodel;
            if bound_vm_depth != is_vm {
                bound_vm_depth = is_vm;
                pass.set_viewport(
                    x as f32,
                    y as f32,
                    w as f32,
                    h as f32,
                    0.,
                    if is_vm { 0.3 } else { 1. },
                );
            }
            if bound_vb != Some(vb) {
                pass.set_vertex_buffer(0, vb.slice(..));
                bound_vb = Some(vb);
            }
            if bound_ib != Some(ib) {
                pass.set_index_buffer(ib.slice(..), w::IndexFormat::Uint32);
                bound_ib = Some(ib);
            }
            if bound_pipeline != Some(pidx) {
                pass.set_pipeline(&pipeline_list[pidx]);
                bound_pipeline = Some(pidx);
            }
            if bound_diffuse != Some(&draw.diffuse) {
                pass.set_bind_group(0, &draw.diffuse, &[]);
                bound_diffuse = Some(&draw.diffuse);
            }
            let reads_lm = draw.has_lightmap && draw.layer != Layer::ShadowFinish;
            if bound_lightmap.is_none() || (reads_lm && bound_lightmap != Some(&draw.lightmap)) {
                pass.set_bind_group(1, &draw.lightmap, &[]);
                bound_lightmap = Some(&draw.lightmap);
            }
            pass.draw_indexed(draw.indices.clone(), 0, instances);
        }
    }
}
pub fn color_load(previous: bool) -> w::LoadOp<w::Color> {
    if previous {
        w::LoadOp::Load
    } else {
        w::LoadOp::Clear(w::Color::BLACK)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_loads_scene_and_clears_ui_only_frame() {
        assert!(matches!(color_load(true), w::LoadOp::Load));
        assert!(matches!(
            color_load(false),
            w::LoadOp::Clear(w::Color::BLACK)
        ));
    }

    #[test]
    fn depth_mode_selection_and_skinned_aux_layouts() {
        assert_eq!(select_depth_mode(false), DepthMode::Fast);
        assert_eq!(select_depth_mode(true), DepthMode::Stencil);

        assert_eq!(size_of::<GpuUniform>(), 1168);
        assert_eq!(size_of::<DrawInstance>(), 96);
        assert_eq!(size_of::<GpuMorphDelta>(), 16);
        assert_eq!(size_of::<GpuExtraWeight>(), 32);
        assert_eq!(size_of::<SkinnedVertex>(), 108);

        let identity =
            crate::tiki::entity_matrix([0.; 3], [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], 1.);
        let prop = DrawInstance::static_prop_with_base(
            identity,
            42,
            1000,
            DrawInstance::IDENTITY_UV_ROW0,
            DrawInstance::IDENTITY_UV_ROW1,
            TcGen::Base,
        );
        assert_eq!(prop.extra, [0, 42, 1000, u32::MAX]);

        let skinned = DrawInstance::skinned_with_morphs(
            identity,
            7,
            12,
            3,
            DrawInstance::IDENTITY_UV_ROW0,
            DrawInstance::IDENTITY_UV_ROW1,
            TcGen::Environment,
        );
        assert_eq!(skinned.extra, [2, 7, 12, 3]);
    }
}

#[cfg(test)]
mod gpu_tests {
    use super::*;
    fn test_picture(
        device: &w::Device,
        queue: &w::Queue,
        layout: &w::BindGroupLayout,
        pixel: [u8; 4],
    ) -> w::BindGroup {
        let sampler = device.create_sampler(&Default::default());
        let t = device.create_texture_with_data(
            queue,
            &w::TextureDescriptor {
                label: None,
                size: w::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage: w::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            w::util::TextureDataOrder::LayerMajor,
            &pixel,
        );
        device.create_bind_group(&w::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: w::BindingResource::TextureView(&t.create_view(&Default::default())),
                },
                w::BindGroupEntry {
                    binding: 1,
                    resource: w::BindingResource::Sampler(&sampler),
                },
            ],
        })
    }
    fn test_scene(
        run: impl FnOnce(
            w::Device,
            w::Queue,
            Pipelines,
            Scene,
            w::Texture,
            w::BindGroupLayout,
            w::BindGroup,
        ),
    ) {
        let instance = w::Instance::new(&w::InstanceDescriptor {
            backends: crate::platform::BACKEND,
            ..Default::default()
        });
        let Some(adapter) = pollster::block_on(instance.request_adapter(&Default::default()))
        else {
            assert!(
                std::env::var_os("MOHAA_TEST_METAL").is_none(),
                "required test GPU unavailable"
            );
            eprintln!("GPU readback skipped: no adapter");
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
        let layout = picture_layout(&device);
        let format = w::TextureFormat::Rgba8Unorm;
        let pipelines = Pipelines::new(&device, &queue, format, &layout, 1);
        let texture = |width, height, usage| {
            device.create_texture(&w::TextureDescriptor {
                label: None,
                size: w::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let picture = |pixel| test_picture(&device, &queue, &layout, pixel);
        let lm = picture([128, 255, 255, 255]);
        let mut vs = Vec::new();
        let mut draws = Vec::new();
        for (depth, color, test) in [
            (0.4, [200, 0, 0, 255], AlphaTest::None),
            (0.8, [0, 255, 0, 255], AlphaTest::None),
            (0.1, [0, 0, 255, 90], AlphaTest::AtLeastHalf),
        ] {
            let start = vs.len() as u32;
            for [x, y] in [[-1., -1.], [3., -1.], [-1., 3.]] {
                vs.push(Vertex {
                    xyz: [x, y, depth],
                    uv: [0.; 2],
                    lm: [0.; 2],
                    color: [255; 4],
                });
            }
            draws.push(Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull: CullMode::None,
                polygon_offset: false,
                layer: Layer::World,
                source: DrawSource::World,
                indices: start..start + 3,
                instance_range: None,
                diffuse: picture(color),
                lightmap: lm.clone(),
                has_lightmap: true,
                blend: Blend::OPAQUE,
                alpha: test,
            });
        }
        let scene = Scene {
            camera_pos: None,
            portal_background: false,
            clear_stencil: false,
            viewport: [0, 0, 4, 4],
            uniforms: Uniform {
                matrix: std::array::from_fn(|i| std::array::from_fn(|j| u8::from(i == j) as f32)),
                lights: [Light::default(); 32],
                counts: [0; 4],
                fog_color: [0.; 4],
                fog: [0.; 2],
                foliage: [0.75; 2],
            },
            draws,
            instances: Vec::new(),
            bones: Vec::new(),
            entity_lights: Vec::new(),
            morph_weights: Vec::new(),
            skinned_aux: None,
            prop_colors: None,
            world: Mesh::new(&device, &vs, &(0..9).collect::<Vec<_>>()),
            world_merged_indices: Vec::new(),
            dynamic: None,
            dynamic_vertices: Vec::new(),
            dynamic_indices: Vec::new(),
        };
        let target = texture(
            4,
            4,
            w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
        );
        run(device, queue, pipelines, scene, target, layout, lm);
    }

    #[test]
    fn depth_alpha_test_and_lightmap_match_pixel_readback() {
        test_scene(
            |device, queue, mut pipelines, mut scene, target, layout, lm| {
                let mut encoder = device.create_command_encoder(&Default::default());
                pipelines.encode(
                    (&device, &queue),
                    &mut encoder,
                    (&target.create_view(&Default::default()), None),
                    [4, 4],
                    &scene,
                    false,
                );
                let result = device.create_buffer(&w::BufferDescriptor {
                    label: None,
                    size: 1024,
                    usage: w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                encoder.copy_texture_to_buffer(
                    target.as_image_copy(),
                    w::TexelCopyBufferInfo {
                        buffer: &result,
                        layout: w::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(256),
                            rows_per_image: None,
                        },
                    },
                    target.size(),
                );
                queue.submit([encoder.finish()]);
                let (tx, rx) = std::sync::mpsc::channel();
                result
                    .slice(..)
                    .map_async(w::MapMode::Read, move |status| tx.send(status).unwrap());
                device.poll(w::Maintain::Wait);
                rx.recv().unwrap().unwrap();
                let bytes = result.slice(..).get_mapped_range();
                for row in bytes.as_chunks::<256>().0 {
                    for pixel in row[..16].as_chunks::<4>().0 {
                        assert!(pixel[0].abs_diff(100) <= 1);
                        assert_eq!(&pixel[1..], &[0, 0, 255]);
                    }
                }
                drop(bytes);
                // The rear green surface is occluded above. With RF_DEPTHHACK it must win,
                // and fog at eye distance 1 should mix its green with blue at 50 percent.
                scene.draws[1].layer = Layer::Viewmodel;
                scene.uniforms.fog = [0., 2.];
                scene.uniforms.fog_color = [0., 0., 1., 1.];
                let mut encoder = device.create_command_encoder(&Default::default());
                pipelines.encode(
                    (&device, &queue),
                    &mut encoder,
                    (&target.create_view(&Default::default()), None),
                    [4, 4],
                    &scene,
                    false,
                );
                queue.submit([encoder.finish()]);
                let frame = crate::capture::read(&device, &queue, &target).unwrap();
                for pixel in frame.pixels() {
                    assert_eq!(pixel[0], 0);
                    assert!(pixel[1].abs_diff(128) <= 1 && pixel[2].abs_diff(128) <= 1);
                }

                scene.uniforms.fog = [0.; 2];
                for _ in 0..2 {
                    scene.draws.push(Draw {
                        uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                        uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                        tc_gen: TcGen::Base,
                        cull: CullMode::None,
                        polygon_offset: false,
                        layer: Layer::ShadowFinish,
                        source: DrawSource::World,
                        indices: 0..3,
                        instance_range: None,
                        diffuse: lm.clone(),
                        lightmap: lm.clone(),
                        has_lightmap: false,
                        blend: Blend::FILTER,
                        alpha: AlphaTest::None,
                    });
                }
                let mut sample = |s: &Scene| {
                    let mut encoder = device.create_command_encoder(&Default::default());
                    pipelines.encode(
                        (&device, &queue),
                        &mut encoder,
                        (&target.create_view(&Default::default()), None),
                        [4, 4],
                        s,
                        false,
                    );
                    queue.submit([encoder.finish()]);
                    crate::capture::read(&device, &queue, &target)
                        .unwrap()
                        .get_pixel(2, 2)
                        .0
                };
                assert_eq!(sample(&scene), [0, 255, 0, 255]); // viewmodel is in front of the finish quad
                scene.draws[1].layer = Layer::World;
                assert!(
                    sample(&scene)[0].abs_diff(if cfg!(target_os = "macos") { 36 } else { 100 })
                        <= 1
                );
                scene.clear_stencil = true;
                assert!(sample(&scene)[0].abs_diff(100) <= 1);
                scene.clear_stencil = false;
                assert!(sample(&scene)[0].abs_diff(100) <= 1); // preserve the cleared stencil across frames
                scene.draws.truncate(3);
                scene.uniforms.foliage = [0.25, 0.75];
                for (mode, alpha, should_pass) in [
                    (AlphaTest::GreaterZero, 12, false),
                    (AlphaTest::GreaterZero, 13, true),
                    (AlphaTest::LessFoliage1, 90, false),
                    (AlphaTest::AtLeastFoliage1, 90, true),
                    (AlphaTest::LessFoliage2, 90, true),
                    (AlphaTest::AtLeastFoliage2, 90, false),
                ] {
                    scene.draws[2].alpha = mode;
                    scene.draws[2].diffuse =
                        test_picture(&device, &queue, &layout, [0, 0, 255, alpha]);
                    assert_eq!(
                        sample(&scene)[2] == 255,
                        should_pass,
                        "{mode:?} alpha {alpha}"
                    );
                }
            },
        );
    }

    #[test]
    fn front_face_winding_and_cull_modes_match_quake_camera() {
        // Verify mathematically that a Quake front-facing triangle (outward normal pointing
        // toward camera at origin looking down +X, with +Y left and +Z up) projects CW in NDC
        // (signed 2D NDC area < 0), matching FrontFace::Cw and GL1 CT_FRONT_SIDED.
        let mut rd: crate::abi::refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 16;
        rd.height = 16;
        rd.fov_x = 90.;
        rd.fov_y = 90.;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let cam = crate::world::Camera::new(&rd, 1.).unwrap();
        let project = |p: [f32; 3]| -> [f32; 2] {
            let v = [p[0], p[1], p[2], 1.];
            let clip: [f32; 4] =
                std::array::from_fn(|j| (0..4).map(|i| v[i] * cam.matrix[i][j]).sum());
            [clip[0] / clip[3], clip[1] / clip[3]]
        };
        // Facing camera (-X normal): top-left (+Y,+Z) -> top-right (-Y,+Z) -> bottom-right (-Y,-Z) = CW.
        let cw_tri = [[10., 10., 10.], [10., -10., 10.], [10., -10., -10.]];
        let [a, b, c] = cw_tri.map(project);
        let ndc_area_cw = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
        assert!(
            ndc_area_cw < 0.,
            "Quake front face must be CW in NDC: {ndc_area_cw}"
        );

        // Back-facing (+X normal): reversed order = CCW in NDC (signed area > 0).
        let ccw_tri = [cw_tri[0], cw_tri[2], cw_tri[1]];
        let [a2, b2, c2] = ccw_tri.map(project);
        let ndc_area_ccw = (b2[0] - a2[0]) * (c2[1] - a2[1]) - (c2[0] - a2[0]) * (b2[1] - a2[1]);
        assert!(
            ndc_area_ccw > 0.,
            "Quake back face must be CCW in NDC: {ndc_area_ccw}"
        );

        test_scene(
            |device, queue, mut pipelines, mut scene, target, layout, lm| {
                let cw_quad = [
                    [10., 100., 100.],
                    [10., -100., 100.],
                    [10., -100., -100.],
                    [10., 100., -100.],
                ]
                .map(|xyz| Vertex {
                    xyz,
                    color: [255; 4],
                    ..Default::default()
                });
                // Indices 0..6 are CW (front-facing), 6..12 are CCW (back-facing).
                let indices = [0, 1, 2, 0, 2, 3, 0, 2, 1, 0, 3, 2];
                scene.world = Mesh::new(&device, &cw_quad, &indices);
                scene.uniforms.matrix = cam.matrix;
                scene.draws.truncate(1);
                scene.draws[0].diffuse = test_picture(&device, &queue, &layout, [200, 40, 20, 255]);
                scene.draws[0].lightmap = test_picture(&device, &queue, &layout, [255; 4]);
                let _ = lm;

                let mut render = |idx: Range<u32>, cull: CullMode| -> [u8; 4] {
                    scene.draws[0].indices = idx;
                    scene.draws[0].cull = cull;
                    let mut encoder = device.create_command_encoder(&Default::default());
                    pipelines.encode(
                        (&device, &queue),
                        &mut encoder,
                        (&target.create_view(&Default::default()), None),
                        [4, 4],
                        &scene,
                        false,
                    );
                    queue.submit([encoder.finish()]);
                    crate::capture::read(&device, &queue, &target)
                        .unwrap()
                        .get_pixel(2, 2)
                        .0
                };

                // Front-facing CW quad: drawn by Back and None, culled by Front.
                assert_eq!(render(0..6, CullMode::Back)[0], 200);
                assert_eq!(render(0..6, CullMode::None)[0], 200);
                assert_eq!(render(0..6, CullMode::Front)[0], 0);
                // Back-facing CCW quad: culled by Back, drawn by Front and None.
                assert_eq!(render(6..12, CullMode::Back)[0], 0);
                assert_eq!(render(6..12, CullMode::Front)[0], 200);
                assert_eq!(render(6..12, CullMode::None)[0], 200);
            },
        );
    }

    #[test]
    fn instanced_static_props_gpu_skinning_and_polygon_offset_render_correctly() {
        test_scene(|device, queue, mut pipelines, mut scene, _, layout, _| {
            let target = device.create_texture(&w::TextureDescriptor {
                label: Some("feature readback"),
                size: w::Extent3d {
                    width: 8,
                    height: 8,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let white = test_picture(&device, &queue, &layout, [255; 4]);
            let mut render = |s: &Scene| {
                let mut encoder = device.create_command_encoder(&Default::default());
                pipelines.encode(
                    (&device, &queue),
                    &mut encoder,
                    (&target.create_view(&Default::default()), None),
                    [8, 8],
                    s,
                    false,
                );
                queue.submit([encoder.finish()]);
                crate::capture::read(&device, &queue, &target).unwrap()
            };

            // 1. Instanced static prop with per-vertex baked RGB color offsets.
            // Local CW quad covering [0, 1] x [-1, 1] at z=0.5.
            let local_quad =
                [[0., 1., 0.5], [1., 1., 0.5], [1., -1., 0.5], [0., -1., 0.5]].map(|xyz| Vertex {
                    xyz,
                    color: [255; 4],
                    ..Default::default()
                });
            let prop_mesh = Mesh::new(&device, &local_quad, &[0, 1, 2, 0, 2, 3]).unwrap();
            let mut color_table = BakedColorTable::new();
            let left_off = color_table
                .push_rgb(&[240, 0, 0].repeat(4), 4, |c| c)
                .unwrap();
            let right_off = color_table
                .push_rgb(&[0, 220, 0].repeat(4), 4, |c| c)
                .unwrap();
            let left_mat = crate::tiki::entity_matrix(
                [-1., 0., 0.],
                [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                1.,
            );
            let right_mat = crate::tiki::entity_matrix(
                [0., 0., 0.],
                [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                1.,
            );
            scene.viewport = [0, 0, 8, 8];
            scene.prop_colors = PropColors::new(&device, color_table.as_slice());
            scene.instances = vec![
                DrawInstance::static_prop(
                    left_mat,
                    left_off,
                    DrawInstance::IDENTITY_UV_ROW0,
                    DrawInstance::IDENTITY_UV_ROW1,
                    TcGen::Base,
                ),
                DrawInstance::static_prop(
                    right_mat,
                    right_off,
                    DrawInstance::IDENTITY_UV_ROW0,
                    DrawInstance::IDENTITY_UV_ROW1,
                    TcGen::Base,
                ),
            ];
            scene.draws = vec![Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull: CullMode::Back,
                polygon_offset: false,
                layer: Layer::World,
                source: DrawSource::Mesh(prop_mesh),
                indices: 0..6,
                instance_range: Some(0..2),
                diffuse: white.clone(),
                lightmap: white.clone(),
                has_lightmap: false,
                blend: Blend::OPAQUE,
                alpha: AlphaTest::None,
            }];
            let img = render(&scene);
            assert!(img.get_pixel(1, 4)[0] >= 238 && img.get_pixel(1, 4)[1] == 0);
            assert!(img.get_pixel(6, 4)[1] >= 218 && img.get_pixel(6, 4)[0] == 0);

            // 2. GPU-skinned quad transformed by bone palette and lit by GpuEntityLighting.
            let skinned_verts =
                [[-1., 1., 0.], [1., 1., 0.], [1., -1., 0.], [-1., -1., 0.]].map(|off| {
                    SkinnedVertex {
                        offsets: [[off[0], off[1], off[2], 1.], [0.; 4], [0.; 4], [0.; 4]],
                        bones: [0; 4],
                        normal: [0., 0., 1.],
                        uv: [0., 0.],
                        morph_span: 0,
                        extra_weight_span: 0,
                    }
                });
            let skinned_gpu =
                SkinnedMeshGpu::new(&device, &skinned_verts, &[0, 1, 2, 0, 2, 3]).unwrap();
            let bone = GpuBone {
                row0: [1., 0., 0., 0.],
                row1: [0., 1., 0., 0.],
                row2: [0., 0., 1., 0.5],
            };
            let mut entity_light = GpuEntityLighting::unlit([255; 4]);
            entity_light.ambient_count = [50., 100., 20., 1.];
            entity_light.light_axis[0] = [0., 0., 1., 0.];
            entity_light.light_color[0] = [100., 50., 180., 0.];
            scene.bones = vec![bone];
            scene.entity_lights = vec![entity_light];
            scene.instances = vec![DrawInstance::skinned(
                crate::tiki::entity_matrix([0.; 3], [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], 1.),
                0,
                0,
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
            )];
            scene.draws = vec![Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull: CullMode::Back,
                polygon_offset: false,
                layer: Layer::World,
                source: DrawSource::Skinned(skinned_gpu),
                indices: 0..6,
                instance_range: Some(0..1),
                diffuse: white.clone(),
                lightmap: white.clone(),
                has_lightmap: false,
                blend: Blend::OPAQUE,
                alpha: AlphaTest::None,
            }];
            let skinned_px = render(&scene).get_pixel(4, 4).0;
            assert!(
                skinned_px[0].abs_diff(150) <= 2
                    && skinned_px[1].abs_diff(150) <= 2
                    && skinned_px[2].abs_diff(200) <= 2,
                "unexpected skinned lighting pixel: {skinned_px:?}"
            );

            // 3. Coplanar decal with polygon_offset=true wins depth test over earlier surface.
            let coplanar = [
                [-1., 1., 0.5],
                [1., 1., 0.5],
                [1., -1., 0.5],
                [-1., -1., 0.5],
            ]
            .map(|xyz| Vertex {
                xyz,
                color: [255; 4],
                ..Default::default()
            });
            scene.dynamic_vertices = coplanar.to_vec();
            scene.dynamic_indices = vec![0, 1, 2, 0, 2, 3];
            scene.instances.clear();
            let red = test_picture(&device, &queue, &layout, [220, 0, 0, 255]);
            let green = test_picture(&device, &queue, &layout, [0, 220, 0, 255]);
            scene.draws = vec![
                Draw {
                    uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                    uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                    tc_gen: TcGen::Base,
                    cull: CullMode::Back,
                    polygon_offset: false,
                    layer: Layer::World,
                    source: DrawSource::Dynamic,
                    indices: 0..6,
                    instance_range: None,
                    diffuse: red,
                    lightmap: white.clone(),
                    has_lightmap: false,
                    blend: Blend::OPAQUE,
                    alpha: AlphaTest::None,
                },
                Draw {
                    uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                    uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                    tc_gen: TcGen::Base,
                    cull: CullMode::Back,
                    polygon_offset: true,
                    layer: Layer::World,
                    source: DrawSource::Dynamic,
                    indices: 0..6,
                    instance_range: None,
                    diffuse: green,
                    lightmap: white,
                    has_lightmap: false,
                    blend: Blend::OPAQUE,
                    alpha: AlphaTest::None,
                },
            ];
            let decal_px = render(&scene).get_pixel(4, 4).0;
            assert!(
                decal_px[1] >= 218 && decal_px[0] == 0,
                "polygon_offset decal did not win coplanar depth test: {decal_px:?}"
            );
        });
    }

    #[test]
    fn ring_slots_grow_beyond_four_scenes_in_one_submission() {
        test_scene(|device, queue, mut pipelines, mut scene, _, layout, _| {
            let white = test_picture(&device, &queue, &layout, [255; 4]);
            let colors: [[u8; 4]; 8] = [
                [240, 20, 20, 255],
                [20, 240, 20, 255],
                [20, 20, 240, 255],
                [240, 240, 20, 255],
                [240, 20, 240, 255],
                [20, 240, 240, 255],
                [220, 120, 40, 255],
                [120, 40, 220, 255],
            ];
            let target = device.create_texture(&w::TextureDescriptor {
                label: Some("multi scene target"),
                size: w::Extent3d {
                    width: 32,
                    height: 4,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = target.create_view(&Default::default());
            scene.dynamic_indices = vec![0, 1, 2, 0, 2, 3];
            scene.draws = vec![Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull: CullMode::Back,
                polygon_offset: false,
                layer: Layer::World,
                source: DrawSource::Dynamic,
                indices: 0..6,
                instance_range: None,
                diffuse: white.clone(),
                lightmap: white,
                has_lightmap: false,
                blend: Blend::OPAQUE,
                alpha: AlphaTest::None,
            }];
            let render_all = |pipelines: &mut Pipelines, scene: &mut Scene| {
                pipelines.begin_submission();
                let mut encoder = device.create_command_encoder(&Default::default());
                for (i, color) in colors.iter().enumerate() {
                    scene.viewport = [i as u32 * 4, 0, 4, 4];
                    scene.dynamic_vertices = [
                        [-1., 1., 0.5],
                        [1., 1., 0.5],
                        [1., -1., 0.5],
                        [-1., -1., 0.5],
                    ]
                    .map(|xyz| Vertex {
                        xyz,
                        color: *color,
                        ..Default::default()
                    })
                    .to_vec();
                    pipelines.encode(
                        (&device, &queue),
                        &mut encoder,
                        (&view, None),
                        [32, 4],
                        scene,
                        i > 0,
                    );
                }
                queue.submit([encoder.finish()]);
                crate::capture::read(&device, &queue, &target).unwrap()
            };
            assert_eq!(pipelines.slots.len(), RING_SLOTS);
            let first_pass = render_all(&mut pipelines, &mut scene);
            assert_eq!(pipelines.slots.len(), 8);
            for (i, expected) in colors.iter().enumerate() {
                let got = first_pass.get_pixel(i as u32 * 4 + 2, 2).0;
                assert!(
                    got[0].abs_diff(expected[0]) <= 2
                        && got[1].abs_diff(expected[1]) <= 2
                        && got[2].abs_diff(expected[2]) <= 2,
                    "scene {i} clobbered in 8-scene submission: got {got:?}, expected {expected:?}"
                );
            }
            // Reusing the grown ring on the next submission allocates no extra slots.
            let second_pass = render_all(&mut pipelines, &mut scene);
            assert_eq!(pipelines.slots.len(), 8);
            for (i, expected) in colors.iter().enumerate() {
                let got = second_pass.get_pixel(i as u32 * 4 + 2, 2).0;
                assert!(
                    got[0].abs_diff(expected[0]) <= 2
                        && got[1].abs_diff(expected[1]) <= 2
                        && got[2].abs_diff(expected[2]) <= 2,
                    "scene {i} wrong on reused 8-slot ring: got {got:?}, expected {expected:?}"
                );
            }
        });
    }

    #[test]
    fn depth_modes_lazy_allocation_world_merged_prop_base_and_skinned_aux() {
        test_scene(|device, queue, mut pipelines, mut scene, _, layout, _| {
            let target = device.create_texture(&w::TextureDescriptor {
                label: Some("wave3 readback"),
                size: w::Extent3d {
                    width: 8,
                    height: 8,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let white = test_picture(&device, &queue, &layout, [255; 4]);
            let identity =
                crate::tiki::entity_matrix([0.; 3], [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], 1.);
            let render = |pipelines: &mut Pipelines, s: &Scene| {
                pipelines.begin_submission();
                let mut encoder = device.create_command_encoder(&Default::default());
                pipelines.encode(
                    (&device, &queue),
                    &mut encoder,
                    (&target.create_view(&Default::default()), None),
                    [8, 8],
                    s,
                    false,
                );
                queue.submit([encoder.finish()]);
                crate::capture::read(&device, &queue, &target).unwrap()
            };

            // 1. WorldMerged + DepthMode::Fast lazy allocation (no stencil depth).
            let verts = [
                [-1., 1., 0.5],
                [1., 1., 0.5],
                [1., -1., 0.5],
                [-1., -1., 0.5],
            ]
            .map(|xyz| Vertex {
                xyz,
                color: [20, 180, 240, 255],
                ..Default::default()
            });
            scene.viewport = [0, 0, 8, 8];
            scene.world = Mesh::new(&device, &verts, &[0, 1, 2]);
            scene.world_merged_indices = vec![0, 1, 2, 0, 2, 3];
            scene.instances = vec![DrawInstance::world(
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
            )];
            scene.draws = vec![Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull: CullMode::Back,
                polygon_offset: false,
                layer: Layer::World,
                source: DrawSource::WorldMerged,
                indices: 0..6,
                instance_range: Some(0..1),
                diffuse: white.clone(),
                lightmap: white.clone(),
                has_lightmap: false,
                blend: Blend::OPAQUE,
                alpha: AlphaTest::None,
            }];
            let merged_px = render(&mut pipelines, &scene).get_pixel(4, 4).0;
            assert_eq!(merged_px, [20, 180, 240, 255]);
            assert!(pipelines.depth_fast.is_some());
            assert!(pipelines.depth_stencil.is_none());

            // 2. PropMegaMesh vertex_base subtracts extra[2] when indexing prop_colors.
            let mut mega_verts = vec![Vertex::default(); 4];
            for xyz in [
                [-1., 1., 0.5],
                [1., 1., 0.5],
                [1., -1., 0.5],
                [-1., -1., 0.5],
            ] {
                mega_verts.push(Vertex {
                    xyz,
                    color: [255; 4],
                    ..Default::default()
                });
            }
            let mega_mesh = Mesh::new(&device, &mega_verts, &[4, 5, 6, 4, 6, 7]).unwrap();
            let mut colors = BakedColorTable::new();
            let off = colors.push_rgb(&[10, 230, 30].repeat(4), 4, |c| c).unwrap();
            scene.prop_colors = PropColors::new(&device, colors.as_slice());
            scene.instances = vec![DrawInstance::static_prop_with_base(
                identity,
                off,
                4,
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
            )];
            scene.draws[0].source = DrawSource::Mesh(mega_mesh);
            let mega_px = render(&mut pipelines, &scene).get_pixel(4, 4).0;
            assert!(
                mega_px[0].abs_diff(10) <= 1
                    && mega_px[1].abs_diff(230) <= 1
                    && mega_px[2].abs_diff(30) <= 1,
                "PropMegaMesh vertex_base color mismatch: {mega_px:?}"
            );

            // 3. GPU morph target + overflow (>4) 5th bone weight via SkinnedAuxGpu.
            // Base quad has off0.x in [-4, -2] with off0.w = 0.5 (x in [-2, -1], off-screen).
            // Morph delta (+2.0 X) shifts off0*0.5 to [-1.0, 0.0] (still left of pixel (4, 4)).
            // 5th extra weight (0.5 * bone1 translation +1.0 X) shifts final X to [-0.5, +0.5],
            // covering pixel (4, 4) ONLY when both morph targets and >4 weights are applied.
            let skinned_verts = [
                [-4., 1., 0.5],
                [-2., 1., 0.5],
                [-2., -1., 0.5],
                [-4., -1., 0.5],
            ]
            .map(|off| SkinnedVertex {
                offsets: [[off[0], off[1], off[2], 0.5], [0.; 4], [0.; 4], [0.; 4]],
                bones: [0; 4],
                normal: [0., 0., 1.],
                uv: [0., 0.],
                morph_span: 1,        // start=0, count=1
                extra_weight_span: 1, // start=0, count=1
            });
            let skinned_gpu =
                SkinnedMeshGpu::new(&device, &skinned_verts, &[0, 1, 2, 0, 2, 3]).unwrap();
            let morph_deltas = [GpuMorphDelta {
                offset: [2.0, 0.0, 0.0],
                slot: 0,
            }];
            let extra_weights = [GpuExtraWeight {
                offset: [0.0, 0.0, 0.5],
                weight: 0.5,
                bone: 1,
                pad: [0; 3],
            }];
            scene.skinned_aux = SkinnedAuxGpu::new(&device, &morph_deltas, &extra_weights);
            scene.morph_weights = vec![1.0];
            scene.bones = vec![
                GpuBone::IDENTITY,
                GpuBone {
                    row0: [1., 0., 0., 1.0],
                    row1: [0., 1., 0., 0.],
                    row2: [0., 0., 1., 0.],
                },
            ];
            let mut lit = GpuEntityLighting::unlit([255; 4]);
            lit.shader_rgba = [0.2, 0.8, 0.4, 1.0];
            scene.entity_lights = vec![lit];
            scene.instances = vec![DrawInstance::skinned_with_morphs(
                identity,
                0,
                0,
                0,
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
            )];
            scene.draws[0].source = DrawSource::Skinned(skinned_gpu);
            let aux_px = render(&mut pipelines, &scene).get_pixel(4, 4).0;
            assert!(
                aux_px[0].abs_diff(51) <= 2
                    && aux_px[1].abs_diff(204) <= 2
                    && aux_px[2].abs_diff(102) <= 2,
                "GPU morph/extra-weight skinned pixel mismatch: {aux_px:?}"
            );

            // 4. Stencil depth is only allocated when ShadowFinish / clear_stencil is active.
            assert!(pipelines.depth_stencil.is_none());
            scene.clear_stencil = true;
            let _ = render(&mut pipelines, &scene);
            assert!(pipelines.depth_stencil.is_some());
        });
    }

    #[test]
    fn prewarm_completion_drop_test() {
        test_scene(|_, _, mut pipelines, _, _, _, _| {
            // Joining prewarm workers and calling drain_prewarm must drop self.prewarm to None.
            if let Some(prewarm) = &mut pipelines.prewarm {
                for handle in prewarm.workers.drain(..) {
                    let _ = handle.join();
                }
            }
            pipelines.drain_prewarm();
            assert!(pipelines.prewarm.is_none());
            assert!(!pipelines.pipeline_map.is_empty());
        });
    }
}
