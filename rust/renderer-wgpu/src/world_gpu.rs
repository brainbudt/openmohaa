use crate::{
    assets::{AlphaTest, Blend, CullMode, TcGen},
    rt_bvh::{self, Bvh, BvhNode, BvhTri, RtUniform, SkyEnvironment},
    tiki::{BakedColorTable, GpuBone, GpuEntityLighting, SkinnedVertex},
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
}
impl GpuUniform {
    fn from_uniform(u: &Uniform, camera_pos: [f32; 3]) -> Self {
        Self {
            matrix: u.matrix,
            lights: u.lights,
            counts: u.counts,
            fog_color: u.fog_color,
            fog: u.fog,
            foliage: u.foliage,
            camera_pos: [camera_pos[0], camera_pos[1], camera_pos[2], 0.],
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
    pub rt_mat: [f32; 4],
    /// `[tc_gen, color_offset, bone_offset, light_offset]`
    pub extra: [u32; 4],
}
const _: () = assert!(size_of::<DrawInstance>() == 112);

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
    pub fn world(uv_row0: [f32; 4], uv_row1: [f32; 4], rt_mat: [f32; 4], tc_gen: TcGen) -> Self {
        let [model_row0, model_row1, model_row2] = Self::IDENTITY_MODEL;
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            rt_mat,
            extra: [
                Self::tc_gen_code(tc_gen),
                BakedColorTable::NONE,
                0,
                u32::MAX,
            ],
        }
    }
    pub fn transformed(
        matrix: Matrix,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        rt_mat: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        let [model_row0, model_row1, model_row2] = Self::model_rows(matrix);
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            rt_mat,
            extra: [
                Self::tc_gen_code(tc_gen),
                BakedColorTable::NONE,
                0,
                u32::MAX,
            ],
        }
    }
    pub fn static_prop(
        matrix: Matrix,
        color_offset: u32,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        rt_mat: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        let [model_row0, model_row1, model_row2] = Self::model_rows(matrix);
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            rt_mat,
            extra: [Self::tc_gen_code(tc_gen), color_offset, 0, u32::MAX],
        }
    }
    pub fn skinned(
        matrix: Matrix,
        bone_offset: u32,
        light_offset: u32,
        uv_row0: [f32; 4],
        uv_row1: [f32; 4],
        rt_mat: [f32; 4],
        tc_gen: TcGen,
    ) -> Self {
        let [model_row0, model_row1, model_row2] = Self::model_rows(matrix);
        Self {
            model_row0,
            model_row1,
            model_row2,
            uv_row0,
            uv_row1,
            rt_mat,
            extra: [
                Self::tc_gen_code(tc_gen),
                BakedColorTable::NONE,
                bone_offset,
                light_offset,
            ],
        }
    }
}

#[derive(Clone, Default)]
pub enum DrawSource {
    #[default]
    World,
    Dynamic,
    Mesh(Mesh),
    Skinned(SkinnedMeshGpu),
}

pub struct Draw {
    pub rt_mat: [f32; 4],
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
    pub blend: Blend,
    pub alpha: AlphaTest,
}
impl Draw {
    pub fn is_skinned(&self) -> bool {
        matches!(self.source, DrawSource::Skinned(_))
    }
}

pub struct Scene {
    pub rt: Option<Arc<RtResources>>,
    pub rt_uniform: RtUniform,
    /// Screen-space RT lighting resolution scale (`r_wgpu_rt_scale`, default `1.0`).
    pub rt_scale: f32,
    /// Optional world-space camera position used for `tcGen environment` even when RT is off.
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
    /// Immutable map-wide packed RGBA8 baked vertex colors for instanced static props.
    pub prop_colors: Option<PropColors>,
    pub world: Option<Mesh>,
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

pub struct RtResources {
    // The bind group retains both storage buffers and the sky texture.
    group: w::BindGroup,
    pub uniform_buf: w::Buffer,
    pub node_count: u32,
    pub tri_count: u32,
    pub sky_env: SkyEnvironment,
}
impl RtResources {
    fn empty_dummy(d: &w::Device, q: &w::Queue, layout: &w::BindGroupLayout) -> Self {
        let nodes_buf = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("RT empty BVH nodes"),
            contents: bytemuck::bytes_of(&BvhNode::default()),
            usage: w::BufferUsages::STORAGE,
        });
        let tris_buf = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("RT empty BVH triangles"),
            contents: bytemuck::bytes_of(&BvhTri::default()),
            usage: w::BufferUsages::STORAGE,
        });
        let uniform_buf = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("RT empty scene"),
            contents: bytemuck::bytes_of(&RtUniform::default()),
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
        });
        let sky_tex = d.create_texture_with_data(
            q,
            &w::TextureDescriptor {
                label: Some("RT dummy sky probe"),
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
            &[0, 0, 0, 255],
        );
        let sky_view = sky_tex.create_view(&Default::default());
        let sampler = d.create_sampler(&w::SamplerDescriptor {
            address_mode_u: w::AddressMode::Repeat,
            mag_filter: w::FilterMode::Linear,
            min_filter: w::FilterMode::Linear,
            ..Default::default()
        });
        let group = d.create_bind_group(&w::BindGroupDescriptor {
            label: Some("RT dummy world"),
            layout,
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: nodes_buf.as_entire_binding(),
                },
                w::BindGroupEntry {
                    binding: 1,
                    resource: tris_buf.as_entire_binding(),
                },
                w::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buf.as_entire_binding(),
                },
                w::BindGroupEntry {
                    binding: 3,
                    resource: w::BindingResource::TextureView(&sky_view),
                },
                w::BindGroupEntry {
                    binding: 4,
                    resource: w::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Self {
            group,
            uniform_buf,
            node_count: 0,
            tri_count: 0,
            sky_env: SkyEnvironment {
                sun_dir: [0., 0., 1.],
                sun_strength: 0.,
                sun_disk: 0.,
                sun_color: [0.; 3],
                zenith: [0.; 3],
                horizon: [0.; 3],
                has_sky_tex: false,
                rgba: Vec::new(),
            },
        }
    }

    pub fn new(
        d: &w::Device,
        q: &w::Queue,
        layout: &w::BindGroupLayout,
        bvh: Bvh,
        mut sky_env: SkyEnvironment,
    ) -> Result<Self, &'static str> {
        let storage = |label, bytes: &[u8]| {
            let limits = d.limits();
            if bytes.len() as u64
                > limits
                    .max_buffer_size
                    .min(limits.max_storage_buffer_binding_size.into())
            {
                return Err("RT geometry exceeds device storage buffer limit");
            }
            Ok(d.create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: w::BufferUsages::STORAGE,
            }))
        };
        let node_count = if bvh.is_empty() {
            0
        } else {
            bvh.nodes.len() as u32
        };
        let nodes_buf = storage("RT BVH nodes", bytemuck::cast_slice(&bvh.nodes))?;
        let tris_buf = storage("RT BVH triangles", bytemuck::cast_slice(&bvh.tris))?;
        let uniform_buf = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("RT scene"),
            contents: bytemuck::bytes_of(&RtUniform::default()),
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
        });
        let sky_tex = d.create_texture_with_data(
            q,
            &w::TextureDescriptor {
                label: Some("RT sky probe"),
                size: w::Extent3d {
                    width: rt_bvh::SKY_PROBE_W,
                    height: rt_bvh::SKY_PROBE_H,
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
            &std::mem::take(&mut sky_env.rgba),
        );
        let sky_view = sky_tex.create_view(&Default::default());
        let sampler = d.create_sampler(&w::SamplerDescriptor {
            address_mode_u: w::AddressMode::Repeat,
            mag_filter: w::FilterMode::Linear,
            min_filter: w::FilterMode::Linear,
            ..Default::default()
        });
        let group = d.create_bind_group(&w::BindGroupDescriptor {
            label: Some("RT world"),
            layout,
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: nodes_buf.as_entire_binding(),
                },
                w::BindGroupEntry {
                    binding: 1,
                    resource: tris_buf.as_entire_binding(),
                },
                w::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buf.as_entire_binding(),
                },
                w::BindGroupEntry {
                    binding: 3,
                    resource: w::BindingResource::TextureView(&sky_view),
                },
                w::BindGroupEntry {
                    binding: 4,
                    resource: w::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Ok(Self {
            group,
            uniform_buf,
            node_count,
            tri_count: bvh.real_tris,
            sky_env,
        })
    }
}
struct Depth {
    size: [u32; 2],
    attachment: w::TextureView,
    sampled: w::TextureView,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Stage {
    Color,
    RasterOnly,
    Reflective,
    RoughReflection,
    SharpReflection,
    ShadowOverlay,
    ReflectionSeed,
    VisibilitySeed,
}

struct ReflectionTargets {
    size: [u32; 2],
    hits: w::TextureView,
    local: Option<w::TextureView>,
    depth: w::TextureView,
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
    hits: &w::TextureView,
    visibility: &w::TextureView,
    local: &w::TextureView,
    instances: &w::Buffer,
    prop_colors: &w::Buffer,
    bones: &w::Buffer,
    entity_lights: &w::Buffer,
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
                resource: w::BindingResource::TextureView(hits),
            },
            w::BindGroupEntry {
                binding: 2,
                resource: w::BindingResource::TextureView(visibility),
            },
            w::BindGroupEntry {
                binding: 3,
                resource: w::BindingResource::TextureView(local),
            },
            w::BindGroupEntry {
                binding: 4,
                resource: instances.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 5,
                resource: prop_colors.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 6,
                resource: bones.as_entire_binding(),
            },
            w::BindGroupEntry {
                binding: 7,
                resource: entity_lights.as_entire_binding(),
            },
        ],
    })
}
fn reflection_texture(
    d: &w::Device,
    size: [u32; 2],
    format: w::TextureFormat,
    usage: w::TextureUsages,
) -> w::TextureView {
    d.create_texture(&w::TextureDescriptor {
        label: Some("reflection candidates"),
        size: w::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        dimension: w::TextureDimension::D2,
        format,
        usage,
        mip_level_count: 1,
        sample_count: 1,
        view_formats: &[],
    })
    .create_view(&Default::default())
}
impl ReflectionTargets {
    fn new(d: &w::Device, size: [u32; 2], layers: u32) -> Self {
        let extent = [size[0], size[1] * layers];
        Self {
            size,
            local: (layers == 1).then(|| {
                reflection_texture(
                    d,
                    size,
                    w::TextureFormat::Rgba16Float,
                    w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::TEXTURE_BINDING,
                )
            }),
            hits: reflection_texture(
                d,
                extent,
                w::TextureFormat::Rgba32Float,
                w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::TEXTURE_BINDING,
            ),
            depth: reflection_texture(
                d,
                extent,
                w::TextureFormat::Depth32Float,
                w::TextureUsages::RENDER_ATTACHMENT,
            ),
        }
    }
}

/// Initial per-scene GPU buffer ring capacity rotated across scenes encoded in the same
/// submission (e.g. portal sky + main view) so `queue.write_buffer` never clobbers an earlier
/// scene and steady-state frames perform zero buffer or bind-group allocations. Grows lazily
/// if a single command submission encodes more than `RING_SLOTS` scenes.
const RING_SLOTS: usize = 4;

struct SceneSlot {
    uniform_buf: w::Buffer,
    sky_uniform_buf: w::Buffer,
    instance_buf: GrowBuffer,
    dynamic_vb: GrowBuffer,
    dynamic_ib: GrowBuffer,
    bone_palette_buf: GrowBuffer,
    entity_light_buf: GrowBuffer,
    cached_prop_colors: w::Buffer,
    cached_refl: w::TextureView,
    cached_vis: w::TextureView,
    cached_local: w::TextureView,
    main_group: w::BindGroup,
    sky_group: w::BindGroup,
    seed_group: w::BindGroup,
}
impl SceneSlot {
    fn new(
        d: &w::Device,
        q: &w::Queue,
        layout: &w::BindGroupLayout,
        empty_hits: &w::TextureView,
        empty_prop_colors: &w::Buffer,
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
        let main_group = camera_group(
            d,
            layout,
            &uniform_buf,
            empty_hits,
            empty_hits,
            empty_hits,
            &instance_buf.buffer,
            empty_prop_colors,
            &bone_palette_buf.buffer,
            &entity_light_buf.buffer,
        );
        let sky_group = camera_group(
            d,
            layout,
            &sky_uniform_buf,
            empty_hits,
            empty_hits,
            empty_hits,
            &instance_buf.buffer,
            empty_prop_colors,
            &bone_palette_buf.buffer,
            &entity_light_buf.buffer,
        );
        let seed_group = camera_group(
            d,
            layout,
            &uniform_buf,
            empty_hits,
            empty_hits,
            empty_hits,
            &instance_buf.buffer,
            empty_prop_colors,
            &bone_palette_buf.buffer,
            &entity_light_buf.buffer,
        );
        Self {
            uniform_buf,
            sky_uniform_buf,
            instance_buf,
            dynamic_vb,
            dynamic_ib,
            bone_palette_buf,
            entity_light_buf,
            cached_prop_colors: empty_prop_colors.clone(),
            cached_refl: empty_hits.clone(),
            cached_vis: empty_hits.clone(),
            cached_local: empty_hits.clone(),
            main_group,
            sky_group,
            seed_group,
        }
    }
}

type PipelineKey = (Blend, AlphaTest, Layer, Stage, CullMode, bool, bool);

fn uses_rt_shader(stage: Stage, layer: Layer) -> bool {
    stage != Stage::RasterOnly && layer != Layer::ShadowFinish
}

fn create_raster_shader(d: &w::Device) -> w::ShaderModule {
    let common = include_str!("world.wgsl")
        .split("override rt_enabled")
        .next()
        .expect("world.wgsl defines override rt_enabled");
    let source = format!(
        "{}{}{}",
        include_str!("alpha.wgsl"),
        common,
        include_str!("world_raster.wgsl"),
    );
    d.create_shader_module(w::ShaderModuleDescriptor {
        label: Some("world raster"),
        source: w::ShaderSource::Wgsl(source.into()),
    })
}

fn create_rt_shader(d: &w::Device) -> w::ShaderModule {
    d.create_shader_module(w::ShaderModuleDescriptor {
        label: Some("world RT"),
        source: w::ShaderSource::Wgsl(
            concat!(
                include_str!("alpha.wgsl"),
                include_str!("rt.wgsl"),
                include_str!("world.wgsl")
            )
            .into(),
        ),
    })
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
    let (blend, alpha, layer, stage, cull, polygon_offset, skinned) = key;
    let seed = matches!(stage, Stage::ReflectionSeed | Stage::VisibilitySeed);
    let shadow = layer == Layer::ShadowFinish;
    let rt_shader = uses_rt_shader(stage, layer);
    let constants: HashMap<String, f64> = if rt_shader {
        HashMap::from([
            ("alpha_test".into(), alpha as u8 as f64),
            ("fog_mode".into(), blend.fog_mode().into()),
            (
                "rt_rough_cache".into(),
                f64::from(stage == Stage::RoughReflection),
            ),
            (
                "rt_cached".into(),
                f64::from(matches!(
                    stage,
                    Stage::RoughReflection | Stage::SharpReflection
                )),
            ),
            ("rt_enabled".into(), f64::from(stage != Stage::RasterOnly)),
            (
                "rt_reflective".into(),
                f64::from(matches!(
                    stage,
                    Stage::Reflective | Stage::RoughReflection | Stage::SharpReflection
                )),
            ),
        ])
    } else {
        HashMap::from([
            ("alpha_test".into(), alpha as u8 as f64),
            ("fog_mode".into(), blend.fog_mode().into()),
        ])
    };
    let depth = if layer == Layer::Sky {
        crate::sky::sky_depth_state(depth_format(d))
    } else {
        w::DepthStencilState {
            format: if seed {
                w::TextureFormat::Depth32Float
            } else {
                depth_format(d)
            },
            // The stencil finish quad shades the world but has no physical depth.
            depth_write_enabled: seed
                || blend == Blend::OPAQUE
                || (shadow && matches!(stage, Stage::Color | Stage::RasterOnly)),
            depth_compare: w::CompareFunction::LessEqual,
            stencil: if shadow {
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
            bias: if polygon_offset {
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
        4=>Uint32x4, 5=>Float32x3, 6=>Float32x2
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
    let color_targets = [
        Some(w::ColorTargetState {
            format: if seed {
                w::TextureFormat::Rgba32Float
            } else {
                format
            },
            blend: if seed { None } else { blend.state() },
            write_mask: w::ColorWrites::ALL,
        }),
        Some(w::TextureFormat::Rgba16Float.into()),
    ];
    // Quake 3 / OpenMoHAA BSP, terrain, patch, and TIKI front faces wind clockwise in
    // WebGPU screen space (matching GL1's GL_CCW + glCullFace(GL_FRONT) for CT_FRONT_SIDED).
    // Skybox/clouds and shadow-finish quads disable culling.
    let cull_mode = if matches!(layer, Layer::Sky | Layer::ShadowFinish) {
        None
    } else {
        match cull {
            CullMode::Back => Some(w::Face::Back),
            CullMode::Front => Some(w::Face::Front),
            CullMode::None => None,
        }
    };
    d.create_render_pipeline(&w::RenderPipelineDescriptor {
        label: Some(if skinned {
            "world stage (skinned)"
        } else {
            "world stage"
        }),
        layout: Some(layout),
        vertex: w::VertexState {
            module: shader,
            entry_point: Some(if skinned { "vs_skinned" } else { "vs" }),
            compilation_options: Default::default(),
            buffers: if skinned {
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
            count: if seed { 1 } else { samples },
            ..Default::default()
        },
        fragment: Some(w::FragmentState {
            module: shader,
            entry_point: Some(if stage == Stage::VisibilitySeed {
                "visibility_seed"
            } else if seed {
                "reflection_seed"
            } else if shadow {
                "shadow_finish"
            } else {
                "fs"
            }),
            compilation_options: w::PipelineCompilationOptions {
                constants: &constants,
                ..Default::default()
            },
            targets: &color_targets[..if stage == Stage::VisibilitySeed { 2 } else { 1 }],
        }),
        multiview: None,
        cache,
    })
}

fn prewarm_keys() -> Vec<PipelineKey> {
    let mut keys = Vec::with_capacity(38);
    // Prioritize common opaque world + sky + viewmodel keys first so early frames hit warm PSOs.
    for blend in [Blend::OPAQUE, Blend::ALPHA, Blend::ADD] {
        keys.push((
            blend,
            AlphaTest::None,
            Layer::Sky,
            Stage::RasterOnly,
            CullMode::None,
            false,
            false,
        ));
    }
    for skinned in [false, true] {
        for cull in [CullMode::Back, CullMode::None] {
            for alpha in [
                AlphaTest::None,
                AlphaTest::GreaterZero,
                AlphaTest::AtLeastHalf,
            ] {
                keys.push((
                    Blend::OPAQUE,
                    alpha,
                    Layer::World,
                    Stage::RasterOnly,
                    cull,
                    false,
                    skinned,
                ));
            }
            for alpha in [AlphaTest::None, AlphaTest::GreaterZero] {
                keys.push((
                    Blend::ALPHA,
                    alpha,
                    Layer::World,
                    Stage::RasterOnly,
                    cull,
                    false,
                    skinned,
                ));
            }
            keys.push((
                Blend::ADD,
                AlphaTest::None,
                Layer::World,
                Stage::RasterOnly,
                cull,
                false,
                skinned,
            ));
            keys.push((
                Blend::ALPHA,
                AlphaTest::None,
                Layer::Viewmodel,
                Stage::RasterOnly,
                cull,
                false,
                skinned,
            ));
        }
        keys.push((
            Blend::OPAQUE,
            AlphaTest::None,
            Layer::Viewmodel,
            Stage::RasterOnly,
            CullMode::Back,
            false,
            skinned,
        ));
    }
    for cull in [CullMode::Back, CullMode::None] {
        keys.push((
            Blend::FILTER,
            AlphaTest::None,
            Layer::World,
            Stage::RasterOnly,
            cull,
            false,
            false,
        ));
    }
    for blend in [Blend::OPAQUE, Blend::ALPHA] {
        keys.push((
            blend,
            AlphaTest::None,
            Layer::World,
            Stage::RasterOnly,
            CullMode::Back,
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
            if let Ok(handle) = std::thread::Builder::new()
                .name(format!("wgpu-prewarm-{worker_idx}"))
                .spawn(move || {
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
                    }
                })
            {
                workers.push(handle);
            }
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
    pub rt_layout: w::BindGroupLayout,
    empty_rt: Option<RtResources>,
    raster_layout: w::PipelineLayout,
    rt_pipeline_layout: w::PipelineLayout,
    raster_shader: w::ShaderModule,
    rt_shader: Option<w::ShaderModule>,
    pipeline_cache: Option<w::PipelineCache>,
    format: w::TextureFormat,
    uniforms: w::BindGroupLayout,
    empty_hits: w::TextureView,
    empty_prop_colors: w::Buffer,
    reflections: Option<ReflectionTargets>,
    visibility: Option<ReflectionTargets>,
    pipelines: HashMap<PipelineKey, w::RenderPipeline>,
    prewarm: Option<BackgroundPrewarm>,
    slots: Vec<SceneSlot>,
    ring_cursor: usize,
    submission_used: usize,
    scratch_instances: Vec<DrawInstance>,
    scratch_ranges: Vec<Range<u32>>,
    samples: u32,
    depth: Option<Depth>,
    screen: Option<crate::rt_screen::ScreenRt>,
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
        let sampled = |binding| w::BindGroupLayoutEntry {
            binding,
            visibility: w::ShaderStages::FRAGMENT,
            ty: w::BindingType::Texture {
                sample_type: w::TextureSampleType::Float { filterable: false },
                view_dimension: w::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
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
                sampled(1),
                sampled(2),
                sampled(3),
                storage_entry(
                    4,
                    w::ShaderStages::VERTEX_FRAGMENT,
                    size_of::<DrawInstance>(),
                ),
                storage_entry(5, w::ShaderStages::VERTEX, size_of::<u32>()),
                storage_entry(6, w::ShaderStages::VERTEX, size_of::<GpuBone>()),
                storage_entry(7, w::ShaderStages::VERTEX, size_of::<GpuEntityLighting>()),
            ],
        });
        let buffer = |ty, size| w::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(size as u64),
        };
        let entry = |binding, ty| w::BindGroupLayoutEntry {
            binding,
            ty,
            count: None,
            visibility: w::ShaderStages::FRAGMENT,
        };
        let rt_layout = d.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("RT world"),
            entries: &[
                entry(0, buffer(storage_ro, size_of::<BvhNode>())),
                entry(1, buffer(storage_ro, size_of::<BvhTri>())),
                entry(
                    2,
                    buffer(w::BufferBindingType::Uniform, size_of::<RtUniform>()),
                ),
                entry(
                    3,
                    w::BindingType::Texture {
                        sample_type: w::TextureSampleType::Float { filterable: true },
                        view_dimension: w::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(4, w::BindingType::Sampler(w::SamplerBindingType::Filtering)),
            ],
        });
        let raster_layout = d.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("world raster materials"),
            bind_group_layouts: &[picture, picture, &uniforms],
            push_constant_ranges: &[],
        });
        let rt_pipeline_layout = d.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("world RT materials"),
            bind_group_layouts: &[picture, picture, &uniforms, &rt_layout],
            push_constant_ranges: &[],
        });
        let raster_shader = create_raster_shader(d);
        let empty_hits = reflection_texture(
            d,
            [1, 1],
            w::TextureFormat::Rgba32Float,
            w::TextureUsages::TEXTURE_BINDING,
        );
        let empty_prop_colors = d.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("empty prop colors"),
            contents: bytemuck::bytes_of(&0xFFFF_FFFFu32),
            usage: w::BufferUsages::STORAGE,
        });
        let slots = (0..RING_SLOTS)
            .map(|_| SceneSlot::new(d, q, &uniforms, &empty_hits, &empty_prop_colors))
            .collect();
        let prewarm = BackgroundPrewarm::spawn(
            d.clone(),
            raster_layout.clone(),
            raster_shader.clone(),
            format,
            samples,
            pipeline_cache.clone(),
        );
        Self {
            rt_layout,
            empty_rt: None,
            raster_layout,
            rt_pipeline_layout,
            raster_shader,
            rt_shader: None,
            pipeline_cache,
            format,
            uniforms,
            pipelines: HashMap::new(),
            prewarm: Some(prewarm),
            empty_hits,
            empty_prop_colors,
            reflections: None,
            visibility: None,
            slots,
            ring_cursor: 0,
            submission_used: 0,
            scratch_instances: Vec::new(),
            scratch_ranges: Vec::new(),
            depth: None,
            screen: None,
            samples,
        }
    }

    #[cfg(test)]
    fn replace_raster_shader(&mut self, shader: w::ShaderModule) {
        self.prewarm = None;
        self.pipelines.clear();
        self.raster_shader = shader;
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
        if let Ok(mut compiled) = prewarm.state.compiled.try_lock() {
            for (key, pipeline) in compiled.drain() {
                self.pipelines.entry(key).or_insert(pipeline);
            }
        }
        if prewarm.workers.iter().all(|h| h.is_finished()) {
            let prewarm = self.prewarm.take().unwrap();
            let mut compiled = prewarm
                .state
                .compiled
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (key, pipeline) in compiled.drain() {
                self.pipelines.entry(key).or_insert(pipeline);
            }
            drop(compiled);
            drop(prewarm);
        }
    }

    fn prepare(&mut self, d: &w::Device, key: PipelineKey) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        if let Some(prewarm) = &self.prewarm {
            if let Ok(mut compiled) = prewarm.state.compiled.lock()
                && let Some(pipeline) = compiled.remove(&key)
            {
                self.pipelines.insert(key, pipeline);
                return;
            }
            if let Ok(mut claimed) = prewarm.state.claimed.lock() {
                claimed.insert(key);
            }
        }
        let pipeline = if uses_rt_shader(key.3, key.2) {
            let rt_shader = self.rt_shader.get_or_insert_with(|| create_rt_shader(d));
            create_pipeline(
                d,
                &self.rt_pipeline_layout,
                rt_shader,
                self.format,
                self.samples,
                self.pipeline_cache.as_ref(),
                key,
            )
        } else {
            create_pipeline(
                d,
                &self.raster_layout,
                &self.raster_shader,
                self.format,
                self.samples,
                self.pipeline_cache.as_ref(),
                key,
            )
        };
        self.pipelines.insert(key, pipeline);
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
        let [width, height] = size;
        let new_depth = self.depth.as_ref().is_none_or(|depth| depth.size != size);
        if new_depth {
            let t = d.create_texture(&w::TextureDescriptor {
                label: Some("scene depth"),
                size: w::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: self.samples,
                dimension: w::TextureDimension::D2,
                format: depth_format(d),
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            self.depth = Some(Depth {
                size,
                attachment: t.create_view(&Default::default()),
                sampled: t.create_view(&w::TextureViewDescriptor {
                    aspect: w::TextureAspect::DepthOnly,
                    ..Default::default()
                }),
            });
            self.reflections = None;
            self.visibility = None;
            if let Some(screen) = &mut self.screen {
                screen.invalidate_depth();
            }
        }

        let rt = &scene.rt_uniform;
        let rt_scale = if scene.rt_scale > 0. && scene.rt_scale.is_finite() {
            scene.rt_scale
        } else {
            1.0
        };
        let settings = (rt.counts[0] != 0
            && rt.counts[2] != 0
            && (rt.params[0] > 0.001 || rt.params[1] > 0.001 || rt.effects[0] > 0.001))
            .then(|| {
                crate::rt_screen::Settings::new_scaled(
                    scene.uniforms.matrix,
                    scene.viewport,
                    scene.uniforms.fog,
                    rt_scale,
                )
            })
            .flatten();
        let cached = rt.counts[0] != 0
            && rt.counts[2] != 0
            && (settings.is_some() || width >= 64)
            && rt.params[2] > 0.001
            && scene.draws.iter().any(|d| d.rt_mat[0] > 0.01);
        let key = |draw: &Draw| -> PipelineKey {
            (
                draw.blend,
                draw.alpha,
                draw.layer,
                if settings.is_some() && draw.layer == Layer::ShadowFinish {
                    Stage::ShadowOverlay
                } else if rt.counts[0] == 0 || (draw.rt_mat[3] == 0. && draw.rt_mat[2] != 1.0) {
                    Stage::RasterOnly
                } else if rt.params[2] > 0.001 && draw.rt_mat[0] > 0.01 {
                    if cached && draw.rt_mat[2] == 2. {
                        Stage::RoughReflection
                    } else if cached {
                        Stage::SharpReflection
                    } else {
                        Stage::Reflective
                    }
                } else {
                    Stage::Color
                },
                draw.cull,
                draw.polygon_offset,
                draw.is_skinned(),
            )
        };
        let shade_cache = rt.counts[0] != 0
            && (rt.counts[3] > 0
                || (settings.is_some() && rt.effects[3] > 0.)
                || (rt.params[0] > 0.001 && (rt.effects[1] > 0.0 || scene.uniforms.counts[0] > 0)));
        let seed_key = |draw: &Draw, stage| -> PipelineKey {
            (
                Blend::OPAQUE,
                draw.alpha,
                Layer::World,
                stage,
                draw.cull,
                draw.polygon_offset,
                draw.is_skinned(),
            )
        };
        for draw in &scene.draws {
            self.prepare(d, key(draw));
            if cached && draw.rt_mat[0] > 0.01 {
                self.prepare(d, seed_key(draw, Stage::ReflectionSeed));
            }
            if shade_cache && draw.rt_mat[3] > 0.0 {
                self.prepare(d, seed_key(draw, Stage::VisibilitySeed));
            }
        }
        if cached {
            self.reflections.get_or_insert_with(|| {
                ReflectionTargets::new(
                    d,
                    [(width / 4).clamp(2, 384), (height / 4).clamp(2, 216)],
                    3,
                )
            });
        }
        if shade_cache {
            self.visibility.get_or_insert_with(|| {
                ReflectionTargets::new(
                    d,
                    [(width / 2).clamp(2, 224), (height / 2).clamp(2, 126)],
                    1,
                )
            });
        }
        let reflections = self.reflections.as_ref().filter(|_| cached);
        let visibility = self.visibility.as_ref().filter(|_| shade_cache);

        // Assemble contiguous instance buffer data without per-frame heap allocation.
        self.scratch_instances.clear();
        self.scratch_instances.extend_from_slice(&scene.instances);
        let base_instance_count = self.scratch_instances.len() as u32;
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
                    draw.rt_mat,
                    draw.tc_gen,
                ));
                self.scratch_ranges.push(idx..idx + 1);
            }
        }

        let slot_idx = if self.submission_used >= self.slots.len() {
            self.slots.push(SceneSlot::new(
                d,
                q,
                &self.uniforms,
                &self.empty_hits,
                &self.empty_prop_colors,
            ));
            self.slots.len() - 1
        } else {
            let idx = self.ring_cursor % self.slots.len();
            self.ring_cursor = (idx + 1) % self.slots.len();
            idx
        };
        self.submission_used += 1;
        let slot = &mut self.slots[slot_idx];

        let cam_pos = scene.camera_pos.unwrap_or([
            scene.rt_uniform.camera_pos[0],
            scene.rt_uniform.camera_pos[1],
            scene.rt_uniform.camera_pos[2],
        ]);
        let gpu_uniform = GpuUniform::from_uniform(&scene.uniforms, cam_pos);
        q.write_buffer(&slot.uniform_buf, 0, bytemuck::bytes_of(&gpu_uniform));
        let has_sky = scene.draws.iter().any(|d| d.layer == Layer::Sky);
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
        let (instances_ok, inst_realloc) =
            slot.instance_buf
                .write(d, q, bytemuck::cast_slice(&self.scratch_instances));
        storage_reallocated |= inst_realloc;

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

        let prop_buf = scene
            .prop_colors
            .as_ref()
            .map_or(&self.empty_prop_colors, |p| &p.buf);
        let refl_view = reflections.map_or(&self.empty_hits, |r| &r.hits);
        let vis_view = visibility.map_or(&self.empty_hits, |r| &r.hits);
        let local_view = visibility
            .and_then(|r| r.local.as_ref())
            .unwrap_or(&self.empty_hits);

        let storage_changed = storage_reallocated || slot.cached_prop_colors != *prop_buf;
        let textures_changed = slot.cached_refl != *refl_view
            || slot.cached_vis != *vis_view
            || slot.cached_local != *local_view;
        if storage_changed {
            slot.cached_prop_colors = prop_buf.clone();
            slot.sky_group = camera_group(
                d,
                &self.uniforms,
                &slot.sky_uniform_buf,
                &self.empty_hits,
                &self.empty_hits,
                &self.empty_hits,
                &slot.instance_buf.buffer,
                prop_buf,
                &slot.bone_palette_buf.buffer,
                &slot.entity_light_buf.buffer,
            );
            slot.seed_group = camera_group(
                d,
                &self.uniforms,
                &slot.uniform_buf,
                &self.empty_hits,
                &self.empty_hits,
                &self.empty_hits,
                &slot.instance_buf.buffer,
                prop_buf,
                &slot.bone_palette_buf.buffer,
                &slot.entity_light_buf.buffer,
            );
        }
        if storage_changed || textures_changed {
            slot.cached_refl = refl_view.clone();
            slot.cached_vis = vis_view.clone();
            slot.cached_local = local_view.clone();
            slot.main_group = camera_group(
                d,
                &self.uniforms,
                &slot.uniform_buf,
                refl_view,
                vis_view,
                local_view,
                &slot.instance_buf.buffer,
                prop_buf,
                &slot.bone_palette_buf.buffer,
                &slot.entity_light_buf.buffer,
            );
        }

        let screen = settings.as_ref().map(|settings| {
            let screen = self.screen.get_or_insert_with(|| {
                crate::rt_screen::ScreenRt::new_with_cache(
                    d,
                    &self.rt_layout,
                    self.format,
                    self.samples,
                    self.pipeline_cache.as_ref(),
                )
            });
            let local = visibility.and_then(|r| r.local.as_ref());
            screen.prepare_scaled(
                d,
                q,
                &self.depth.as_ref().unwrap().sampled,
                [
                    local.unwrap_or(&self.empty_hits),
                    visibility.map_or(&self.empty_hits, |r| &r.hits),
                ],
                settings,
                size,
                rt_scale,
            );
            &*screen
        });
        let needs_rt_group = rt.counts[0] != 0 || settings.is_some() || cached || shade_cache;
        let rt_group = if needs_rt_group {
            Some(match &scene.rt {
                Some(res) => &res.group,
                None => {
                    &self
                        .empty_rt
                        .get_or_insert_with(|| RtResources::empty_dummy(d, q, &self.rt_layout))
                        .group
                }
            })
        } else {
            None
        };
        let slot = &self.slots[slot_idx];
        let pipelines = &self.pipelines;
        let scratch_ranges = &self.scratch_ranges;
        let split = screen.is_some() && scene.draws.iter().any(|d| d.layer == Layer::Viewmodel);
        let draw_scene =
            |pass: &mut w::RenderPass<'_>, area: [u32; 4], stage: Stage, viewmodels: bool| {
                let [x, y, w, h] = area;
                pass.set_viewport(x as f32, y as f32, w as f32, h as f32, 0., 1.);
                pass.set_scissor_rect(x, y, w, h);
                if !instances_ok {
                    return;
                }
                if let Some(rt_group) = rt_group {
                    pass.set_bind_group(3, rt_group, &[]);
                }
                let mut bound_layer: Option<Layer> = None;
                let mut bound_vb: Option<&w::Buffer> = None;
                let mut bound_ib: Option<&w::Buffer> = None;
                let mut bound_pipeline: Option<PipelineKey> = None;
                let mut bound_diffuse: Option<&w::BindGroup> = None;
                let mut bound_lightmap: Option<&w::BindGroup> = None;
                for (index, draw) in scene.draws.iter().enumerate() {
                    let instances = scratch_ranges[index].clone();
                    if instances.is_empty() || draw.indices.is_empty() {
                        continue;
                    }
                    if (stage == Stage::ReflectionSeed
                        && (draw.rt_mat[0] <= 0.01 || y / h != draw.rt_mat[2] as u32))
                        || (stage == Stage::VisibilitySeed && draw.rt_mat[3] <= 0.)
                        || (stage == Stage::Color
                            && split
                            && (draw.layer == Layer::Viewmodel) != viewmodels)
                    {
                        continue;
                    }
                    let (vb, ib) = match &draw.source {
                        DrawSource::World => match scene.world.as_ref() {
                            Some(mesh) => (&mesh.vb, &mesh.ib),
                            None => continue,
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
                    if bound_layer != Some(draw.layer) {
                        bound_layer = Some(draw.layer);
                        pass.set_bind_group(
                            2,
                            if matches!(stage, Stage::VisibilitySeed | Stage::ReflectionSeed) {
                                &slot.seed_group
                            } else if draw.layer == Layer::Sky {
                                &slot.sky_group
                            } else {
                                &slot.main_group
                            },
                            &[],
                        );
                        pass.set_viewport(
                            x as f32,
                            y as f32,
                            w as f32,
                            h as f32,
                            0.,
                            if draw.layer == Layer::Viewmodel {
                                0.3
                            } else {
                                1.
                            },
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
                    let pkey = if stage == Stage::Color {
                        key(draw)
                    } else {
                        seed_key(draw, stage)
                    };
                    if bound_pipeline != Some(pkey) {
                        pass.set_pipeline(&pipelines[&pkey]);
                        bound_pipeline = Some(pkey);
                    }
                    if bound_diffuse != Some(&draw.diffuse) {
                        pass.set_bind_group(0, &draw.diffuse, &[]);
                        bound_diffuse = Some(&draw.diffuse);
                    }
                    if bound_lightmap != Some(&draw.lightmap) {
                        pass.set_bind_group(1, &draw.lightmap, &[]);
                        bound_lightmap = Some(&draw.lightmap);
                    }
                    pass.draw_indexed(draw.indices.clone(), 0, instances);
                }
            };
        for (stage, cache) in [
            (Stage::ReflectionSeed, reflections),
            (Stage::VisibilitySeed, visibility),
        ] {
            let Some(cache) = cache else { continue };
            let attachment = |view| {
                Some(w::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                        store: w::StoreOp::Store,
                    },
                })
            };
            let targets = [
                attachment(&cache.hits),
                cache.local.as_ref().and_then(attachment),
            ];
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some(if stage == Stage::ReflectionSeed {
                    "trace reflection candidates"
                } else {
                    "trace local light visibility"
                }),
                color_attachments: &targets[..if cache.local.is_some() { 2 } else { 1 }],
                depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment {
                    view: &cache.depth,
                    depth_ops: Some(w::Operations {
                        load: w::LoadOp::Clear(1.),
                        store: w::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            let layers = if stage == Stage::ReflectionSeed { 3 } else { 1 };
            for layer in 0..layers {
                draw_scene(
                    &mut pass,
                    [0, layer * cache.size[1], cache.size[0], cache.size[1]],
                    stage,
                    false,
                );
            }
        }
        for viewmodels in [false, true] {
            if viewmodels && !split {
                break;
            }
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("3D scene"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view,
                    resolve_target: if split && !viewmodels {
                        None
                    } else {
                        resolve_target
                    },
                    ops: w::Operations {
                        load: if previous || viewmodels {
                            w::LoadOp::Load
                        } else {
                            w::LoadOp::Clear(crate::sky::farplane_clear(
                                scene.uniforms.fog_color[..3].try_into().unwrap(),
                            ))
                        },
                        store: if resolve_target.is_some() && (viewmodels || !split) {
                            w::StoreOp::Discard
                        } else {
                            w::StoreOp::Store
                        },
                    },
                })],
                depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment {
                    view: &self.depth.as_ref().unwrap().attachment,
                    depth_ops: Some(w::Operations {
                        load: if viewmodels {
                            w::LoadOp::Load
                        } else {
                            w::LoadOp::Clear(1.)
                        },
                        store: if screen.is_some() && !viewmodels {
                            w::StoreOp::Store
                        } else {
                            w::StoreOp::Discard
                        },
                    }),
                    stencil_ops: Some(w::Operations {
                        load: if viewmodels {
                            w::LoadOp::Load
                        } else if scene.clear_stencil {
                            w::LoadOp::Clear(0)
                        } else if new_depth {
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
            draw_scene(&mut pass, scene.viewport, Stage::Color, viewmodels);
            drop(pass);
            if !viewmodels
                && let Some(screen) = screen
                && let Some(rt_group) = rt_group
            {
                screen.encode(
                    encoder,
                    rt_group,
                    (view, resolve_target),
                    scene.viewport,
                    split,
                );
            }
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
    #[test]
    fn ui_loads_scene_and_clears_ui_only_frame() {
        use super::*;
        assert!(matches!(color_load(true), w::LoadOp::Load));
        assert!(matches!(
            color_load(false),
            w::LoadOp::Clear(w::Color::BLACK)
        ));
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
                rt_mat: [0.; 4],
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
                blend: Blend::OPAQUE,
                alpha: test,
            });
        }
        let scene = Scene {
            rt: None,
            rt_uniform: RtUniform::default(),
            rt_scale: 1.0,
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
            prop_colors: None,
            world: Mesh::new(&device, &vs, &(0..9).collect::<Vec<_>>()),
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
                        rt_mat: [0.; 4],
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
    fn screen_rays_and_bilateral_filter_preserve_depth_edges() {
        test_scene(|device, queue, mut pipelines, mut scene, _, layout, _| {
            let image = device.create_texture(&w::TextureDescriptor {
                label: Some("lighting readback"),
                size: w::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                mip_level_count: 1,
                sample_count: 1,
                view_formats: &[],
            });
            let render_mesh = |right: f32| {
                let mut vertices = Vec::new();
                for (left, right_x, z) in [(-1., 0., 20.), (0., 1., right)] {
                    for [x, y] in [
                        [left, -1.],
                        [right_x, -1.],
                        [right_x, 1.],
                        [left, -1.],
                        [right_x, 1.],
                        [left, 1.],
                    ] {
                        vertices.push(Vertex {
                            xyz: [x * z, y * z, z],
                            color: [255; 4],
                            ..Default::default()
                        });
                    }
                }
                Mesh::new(&device, &vertices, &(0..12).collect::<Vec<_>>())
            };
            let rt_layout = pipelines.rt_layout.clone();
            let blockers = |edge, z, color| {
                let pts = [
                    [-1000., -1000., z],
                    [edge, -1000., z],
                    [edge, 1000., z],
                    [-1000., 1000., z],
                ];
                let tris = [[0, 1, 2], [0, 2, 3]]
                    .map(|[a, b, c]| rt_bvh::triangle(pts[a], pts[b], pts[c], color, 0).unwrap());
                Arc::new(
                    RtResources::new(
                        &device,
                        &queue,
                        &rt_layout,
                        Bvh::build(tris.to_vec()),
                        rt_bvh::build_sky_environment(None, &[None; 6], [0.; 3]),
                    )
                    .unwrap(),
                )
            };
            scene.rt = Some(blockers(0., 19.55, [1.; 3]));
            scene.rt_uniform = RtUniform {
                counts: [1, 1, 2, 0],
                sun_dir: [0., 0., -1., 1.],
                sun_color: [1.; 4],
                params: [0.75, 0., 0., 0.],
                ..Default::default()
            };
            scene.viewport = [0, 0, 64, 64];
            scene.uniforms.matrix = [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 1.],
                [0., 0., -1., 0.],
            ];
            scene.draws.truncate(1);
            scene.draws[0].indices = 0..12;
            scene.draws[0].diffuse = test_picture(&device, &queue, &layout, [100; 4]);
            scene.draws[0].lightmap = test_picture(&device, &queue, &layout, [255; 4]);
            let mut read = |s: &Scene| {
                queue.write_buffer(
                    &s.rt.as_ref().unwrap().uniform_buf,
                    0,
                    bytemuck::bytes_of(&s.rt_uniform),
                );
                let mut encoder = device.create_command_encoder(&Default::default());
                pipelines.encode(
                    (&device, &queue),
                    &mut encoder,
                    (&image.create_view(&Default::default()), None),
                    [64, 64],
                    s,
                    false,
                );
                queue.submit([encoder.finish()]);
                crate::capture::read(&device, &queue, &image).unwrap()
            };
            scene.world = render_mesh(20.);
            let flat = read(&scene);
            let red = |img: &image::RgbaImage, x| img.get_pixel(x, 32)[0];
            assert!(red(&flat, 12).abs_diff(42) <= 1 && red(&flat, 52).abs_diff(195) <= 1);
            assert!(
                (35..117).contains(&red(&flat, 31)),
                "equal-depth penumbra {}",
                red(&flat, 31)
            );
            scene.world = render_mesh(400.);
            let edge = read(&scene);
            assert!(
                red(&edge, 31).abs_diff(42) <= 1,
                "depth edge {}",
                red(&edge, 31)
            );
            scene.rt_uniform.params = [0., 1., 0., 0.];
            scene.rt = Some(blockers(1000., 16., [1.; 3]));
            assert!(red(&read(&scene), 12).abs_diff(30) <= 2);
            scene.rt = Some(blockers(1000., -25., [1.; 3]));
            assert_eq!(red(&read(&scene), 12), 100);
            // Isolate indirect light. A red bounce within 180 units must reach
            // the receiver even when contact AO and direct sunlight are both off.
            scene.rt_uniform.params = [0.; 4];
            scene.rt_uniform.effects[0] = 0.65;
            scene.rt = Some(blockers(1000., -25., [1., 0., 0.]));
            let bounced = read(&scene);
            let px = bounced.get_pixel(12, 32);
            assert!(
                px[0].abs_diff(165) <= 1 && px[1] == 100 && px[2] == 100,
                "{px:?}"
            );
            scene.rt_uniform.sky_horizon = [0., 0., 1., 0.];
            scene.rt_uniform.sky_zenith = scene.rt_uniform.sky_horizon;
            scene.rt_uniform.sun_dir[3] = 0.;
            scene.rt = Some(blockers(1000., -300., [1., 0., 0.]));
            let sky_fill = read(&scene);
            let px = sky_fill.get_pixel(12, 32);
            assert!(px[2].abs_diff(142) <= 1 && px[0] == 100, "{px:?}");
        });
    }

    #[derive(Clone, Copy)]
    enum RtCheck {
        Fog,
        Shadow,
        Reflection,
        Disabled,
    }
    fn check_rt(check: RtCheck) {
        test_scene(
            |device, queue, mut pipelines, mut scene, target, layout, _| {
                let resource = |z, x| {
                    let tri = rt_bvh::triangle(
                        [x - 100., -100., z],
                        [x + 100., -100., z],
                        [x, 100., z],
                        [0., 1., 0.],
                        0,
                    )
                    .unwrap();
                    Arc::new(
                        RtResources::new(
                            &device,
                            &queue,
                            &pipelines.rt_layout,
                            Bvh::build(vec![tri]),
                            rt_bvh::build_sky_environment(None, &[None; 6], [0.; 3]),
                        )
                        .unwrap(),
                    )
                };
                // Only the red receiver at z=.4 is rasterized. The green BVH wall
                // at z=4 is behind the camera (z=2), between the receiver and light.
                let wall = resource(4., 0.);
                let miss = resource(4., 1000.);
                scene.draws.truncate(1);
                scene.draws[0].rt_mat = [0.85, 0.04, 1., 1.];
                scene.rt = Some(wall.clone());
                scene.rt_uniform = RtUniform {
                    camera_pos: [0., 0., 2., 0.],
                    counts: [0, 1, 1, 0],
                    sun_dir: [0., 0., 1., 1.],
                    sun_color: [1.; 4],
                    ..Default::default()
                };
                let read = |p: &mut Pipelines, s: &Scene| {
                    queue.write_buffer(
                        &s.rt.as_ref().unwrap().uniform_buf,
                        0,
                        bytemuck::bytes_of(&s.rt_uniform),
                    );
                    let mut encoder = device.create_command_encoder(&Default::default());
                    p.encode(
                        (&device, &queue),
                        &mut encoder,
                        (&target.create_view(&Default::default()), None),
                        [4, 4],
                        s,
                        false,
                    );
                    queue.submit([encoder.finish()]);
                    crate::capture::read(&device, &queue, &target).unwrap()
                };
                match check {
                    RtCheck::Fog => {
                        // This projection has clip W = 1. Render an open and a
                        // blocked receiver through the actual post-fog blend.
                        scene.rt_uniform.counts[0] = 1;
                        scene.rt_uniform.params = [0.75, 0.65, 0.95, 0.];
                        scene.rt_uniform.effects[0] = 0.65;
                        scene.rt_uniform.sky_horizon = [0.4; 4];
                        scene.rt_uniform.sky_zenith = [0.4; 4];
                        scene.uniforms.fog_color = [113. / 255., 127. / 255., 139. / 255., 1.];
                        let fog = [113, 127, 139];
                        let mut unfogged = Vec::new();
                        for geometry in [wall, miss] {
                            scene.rt = Some(geometry);
                            scene.uniforms.fog = [0.25, 0.];
                            unfogged.push(read(&mut pipelines, &scene).get_pixel(2, 2).0);
                            for end in [0.75, 1.] {
                                scene.uniforms.fog = [0.25, end];
                                assert_eq!(
                                    read(&mut pipelines, &scene).get_pixel(2, 2).0[..3],
                                    fog
                                );
                            }
                        }
                        assert_ne!(unfogged[0], unfogged[1]);
                    }
                    RtCheck::Shadow => {
                        scene.uniforms.lights[0] = Light {
                            position_radius: [0., 0., 10., 32.],
                            color: [0.5; 4],
                        };
                        scene.uniforms.counts[0] = 1;
                        scene.rt_uniform.params[0] = 1.;
                        let off = read(&mut pipelines, &scene).get_pixel(2, 2)[0];
                        scene.rt_uniform.counts[0] = 1;
                        let blocked = read(&mut pipelines, &scene).get_pixel(2, 2)[0];
                        scene.rt = Some(miss.clone());
                        let clear = read(&mut pipelines, &scene).get_pixel(2, 2)[0];
                        assert!(
                            blocked + 30 < off && clear > off,
                            "blocked={blocked} off={off} clear={clear}"
                        );
                        // The same offscreen blocker must occlude a BSP light through
                        // the visibility texture, independently of dynamic scene lights.
                        scene.uniforms.counts[0] = 0;
                        scene.rt_uniform.sun_dir[3] = 0.;
                        scene.rt_uniform.points[0] = scene.uniforms.lights[0];
                        scene.rt_uniform.cones[0][3] = -1.;
                        scene.rt_uniform.counts[3] = 1;
                        scene.rt = Some(wall);
                        let blocked = read(&mut pipelines, &scene).get_pixel(2, 2)[0];
                        scene.rt = Some(miss);
                        let clear = read(&mut pipelines, &scene).get_pixel(2, 2)[0];
                        assert!(
                            clear > blocked.saturating_add(30),
                            "BSP light {clear} / {blocked}"
                        );
                    }
                    RtCheck::Reflection => {
                        scene.rt_uniform.sun_dir[3] = 0.; // Isolate reflected geometry from the analytic sun.
                        scene.rt_uniform.params[2] = 1.;
                        let off = read(&mut pipelines, &scene);
                        scene.rt_uniform.counts[0] = 1;
                        let hit = read(&mut pipelines, &scene);
                        scene.rt = Some(miss.clone());
                        let clear = read(&mut pipelines, &scene);
                        // Enable the screen pass with a dark sun to compare cached and direct rays.
                        scene.rt_uniform.params[0] = 1.;
                        assert_eq!(clear, read(&mut pipelines, &scene));
                        scene.rt = Some(wall);
                        assert_eq!(hit, read(&mut pipelines, &scene));
                        // Split wall at x=-0.25 on a 32x32 target (8x8 reflection cache) so
                        // full-res pixel x=15 (hit.x≈-0.10, right half) inherits cache texel
                        // cx=3 (hit.x≈-0.41, left half), forcing a cached-triangle miss that
                        // must fall back to rt_trace_closest without sky cracks.
                        let split = -0.25;
                        let seam_tris = [
                            ([-100., -100., 4.], [split, -100., 4.], [split, 100., 4.]),
                            ([-100., -100., 4.], [split, 100., 4.], [-100., 100., 4.]),
                            ([split, -100., 4.], [100., -100., 4.], [100., 100., 4.]),
                            ([split, -100., 4.], [100., 100., 4.], [split, 100., 4.]),
                        ]
                        .map(|(a, b, c)| rt_bvh::triangle(a, b, c, [0., 1., 0.], 0).unwrap());
                        let seam_rt = Arc::new(
                            RtResources::new(
                                &device,
                                &queue,
                                &pipelines.rt_layout,
                                Bvh::build(seam_tris.to_vec()),
                                rt_bvh::build_sky_environment(None, &[None; 6], [0.; 3]),
                            )
                            .unwrap(),
                        );
                        let seam_target = device.create_texture(&w::TextureDescriptor {
                            label: Some("reflection seam target"),
                            size: w::Extent3d {
                                width: 32,
                                height: 32,
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: w::TextureDimension::D2,
                            format: target.format(),
                            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                            view_formats: &[],
                        });
                        scene.viewport = [0, 0, 32, 32];
                        scene.rt_uniform.counts = [1, seam_rt.node_count, seam_rt.tri_count, 0];
                        scene.rt = Some(seam_rt);
                        queue.write_buffer(
                            &scene.rt.as_ref().unwrap().uniform_buf,
                            0,
                            bytemuck::bytes_of(&scene.rt_uniform),
                        );
                        // Check both animated water and a planar window. The planar
                        // seam stays fixed when water wave parameters change.
                        for kind in [1., 0.] {
                            scene.draws[0].rt_mat[2] = kind;
                            let mut encoder = device.create_command_encoder(&Default::default());
                            pipelines.encode(
                                (&device, &queue),
                                &mut encoder,
                                (&seam_target.create_view(&Default::default()), None),
                                [32, 32],
                                &scene,
                                false,
                            );
                            queue.submit([encoder.finish()]);
                            let seam = crate::capture::read(&device, &queue, &seam_target).unwrap();
                            for p in seam.pixels() {
                                assert!(
                                    p[1] >= 8,
                                    "sky crack across reflected triangle seam: {p:?}"
                                );
                            }
                        }
                        for ((a, b), c) in off.pixels().zip(hit.pixels()).zip(clear.pixels()) {
                            assert_eq!(a[1], 0);
                            assert_eq!(c[1], 0);
                            assert!(b[1] >= 8 && b[0] < a[0], "off={a:?} hit={b:?} miss={c:?}");
                        }
                    }
                    RtCheck::Disabled => {
                        scene.rt_uniform.params = [1.; 4];
                        scene.uniforms.fog = [0., 2.];
                        scene.uniforms.fog_color = [0.25, 0.5, 0.75, 1.];
                        scene.uniforms.lights[0] = Light {
                            position_radius: [0., 0., 3., 5.],
                            color: [0.4; 4],
                        };
                        scene.uniforms.counts[0] = 1;
                        let off = read(&mut pipelines, &scene);
                        let world = include_str!("world.wgsl")
                            .split("@fragment")
                            .next()
                            .unwrap();
                        let reference = format!(
                            "{}{}{}",
                            include_str!("alpha.wgsl"),
                            world,
                            r#"
@fragment fn fs(v:Output)->@location(0) vec4<f32> {
    let base = textureSample(diffuse, diffuse_sampler, v.uv) * v.color;
    var lighting = textureSample(lightmap, lightmap_sampler, v.lm).rgb;
    if alpha_fails(alpha_test, base.a, scene.foliage) { discard; }
    for (var i=0u; i<scene.counts.x; i++) {
        let light=scene.lights[i];
        let attenuation=max(0.0,1.0-distance(v.position, light.position_radius.xyz)/light.position_radius.w);
        lighting += light.color.rgb * attenuation;
    }
    var rgb=base.rgb*lighting;
    if fog_mode != 3u && scene.fog.y>scene.fog.x {
        let amount=clamp((v.clip_w-scene.fog.x)/(scene.fog.y-scene.fog.x),0.0,1.0);
        var fog_color=scene.fog_color.rgb;
        if fog_mode==1u {fog_color=vec3<f32>(0.0);}
        if fog_mode==2u {fog_color=vec3<f32>(1.0);}
        rgb=mix(rgb,fog_color,amount);
    }
    return vec4<f32>(rgb,base.a);
}"#
                        );
                        let mut baseline =
                            Pipelines::new(&device, &queue, target.format(), &layout, 1);
                        baseline.replace_raster_shader(device.create_shader_module(
                            w::ShaderModuleDescriptor {
                                label: Some("pre-RT fragment reference"),
                                source: w::ShaderSource::Wgsl(reference.into()),
                            },
                        ));
                        let expected = read(&mut baseline, &scene);
                        assert_eq!(off, expected);
                    }
                }
            },
        );
    }
    #[test]
    fn perspective_fog_and_visibility_reuse_match_at_distance_500() {
        // Real perspective matrix where world +X is eye distance z=500, so
        // vertex clip.w = 500, WGSL fragment @builtin(position).w = 1/500,
        // and rt_screen position_at().w = 500.
        let mut rd: crate::abi::refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 16;
        rd.height = 16;
        rd.fov_x = 90.;
        rd.fov_y = 90.;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let cam = crate::world::Camera::new(&rd, 4.).unwrap();
        test_scene(
            |device, queue, mut pipelines, mut scene, _target, layout, _| {
                let target = device.create_texture(&w::TextureDescriptor {
                    label: Some("perspective z=500 readback"),
                    size: w::Extent3d {
                        width: 16,
                        height: 16,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: w::TextureDimension::D2,
                    format: w::TextureFormat::Rgba8Unorm,
                    usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let verts = [
                    [500., -1000., -1000.],
                    [500., 1000., -1000.],
                    [500., 1000., 1000.],
                    [500., -1000., 1000.],
                ]
                .map(|xyz| Vertex {
                    xyz,
                    color: [255; 4],
                    ..Default::default()
                });
                let tri = rt_bvh::triangle(
                    [5000., -10., -10.],
                    [5000., 10., -10.],
                    [5000., 0., 10.],
                    [1.; 3],
                    0,
                )
                .unwrap();
                let rt = Arc::new(
                    RtResources::new(
                        &device,
                        &queue,
                        &pipelines.rt_layout,
                        Bvh::build(vec![tri]),
                        rt_bvh::build_sky_environment(None, &[None; 6], [0.; 3]),
                    )
                    .unwrap(),
                );
                scene.world = Mesh::new(&device, &verts, &[0, 1, 2, 0, 2, 3]);
                scene.viewport = [0, 0, 16, 16];
                scene.uniforms.matrix = cam.matrix;
                scene.draws.truncate(1);
                scene.draws[0].indices = 0..6;
                scene.draws[0].diffuse =
                    test_picture(&device, &queue, &layout, [180, 180, 180, 255]);
                scene.draws[0].lightmap = test_picture(&device, &queue, &layout, [255; 4]);
                scene.rt = Some(rt.clone());
                scene.rt_uniform = RtUniform {
                    camera_pos: [0., 0., 0., 0.],
                    sun_dir: [-1., 0., 0., 1.],
                    sun_color: [1.; 4],
                    params: [1., 0., 0., 0.],
                    counts: [1, rt.node_count, rt.tri_count, 0],
                    effects: [0., 0.5, 0., 1.], // overcast (z=0) + daylight (w=1)
                    ..Default::default()
                };
                let mut render = |s: &Scene| {
                    queue.write_buffer(
                        &s.rt.as_ref().unwrap().uniform_buf,
                        0,
                        bytemuck::bytes_of(&s.rt_uniform),
                    );
                    let mut encoder = device.create_command_encoder(&Default::default());
                    pipelines.encode(
                        (&device, &queue),
                        &mut encoder,
                        (&target.create_view(&Default::default()), None),
                        [16, 16],
                        s,
                        false,
                    );
                    queue.submit([encoder.finish()]);
                    crate::capture::read(&device, &queue, &target).unwrap()
                };
                // 1. Proves D1: at z=500, tap.y (=1/500) * pos.w (=500) == 1.0, so
                // surface_light reads the visibility cache (overcast reflective flag
                // reduces sun gain compared to matte even with reflections disabled).
                scene.uniforms.fog = [0., 0.];
                scene.draws[0].rt_mat = [0., 0.04, 0., 1.]; // matte
                let matte = render(&scene).get_pixel(8, 8)[0];
                scene.draws[0].rt_mat = [0., 0.08, 2., 1.]; // reflective guide bit set, refl off
                let metal = render(&scene).get_pixel(8, 8)[0];
                assert!(
                    matte > metal.saturating_add(15),
                    "surface_light cache missed at z=500: matte={matte} metal={metal}"
                );
                // 2. Proves D2: at z=500, world.wgsl (1/v.clip.w = 500) and
                // rt_screen.wgsl (pos.w = 500) agree on distance fog.
                let fog = [113, 127, 139];
                scene.uniforms.fog_color = [
                    fog[0] as f32 / 255.,
                    fog[1] as f32 / 255.,
                    fog[2] as f32 / 255.,
                    1.,
                ];
                scene.uniforms.fog = [200., 500.];
                assert_eq!(render(&scene).get_pixel(8, 8).0[..3], fog);
                scene.uniforms.fog = [1000., 2000.];
                assert_eq!(render(&scene).get_pixel(8, 8)[0], metal);
            },
        );
    }
    #[test]
    fn screen_composite_retains_exact_farplane_fog_color() {
        check_rt(RtCheck::Fog);
    }
    #[test]
    fn rt_shadow_occlusion_readback() {
        check_rt(RtCheck::Shadow);
    }
    #[test]
    fn rt_offscreen_reflection_readback() {
        check_rt(RtCheck::Reflection);
    }
    #[test]
    fn rt_off_matches_pre_rt_pixels() {
        check_rt(RtCheck::Disabled);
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
                    [0.; 4],
                    TcGen::Base,
                ),
                DrawInstance::static_prop(
                    right_mat,
                    right_off,
                    DrawInstance::IDENTITY_UV_ROW0,
                    DrawInstance::IDENTITY_UV_ROW1,
                    [0.; 4],
                    TcGen::Base,
                ),
            ];
            scene.draws = vec![Draw {
                rt_mat: [0.; 4],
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
                [0.; 4],
                TcGen::Base,
            )];
            scene.draws = vec![Draw {
                rt_mat: [0.; 4],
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
                    rt_mat: [0.; 4],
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
                    blend: Blend::OPAQUE,
                    alpha: AlphaTest::None,
                },
                Draw {
                    rt_mat: [0.; 4],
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
            let colors: [[u8; 4]; 6] = [
                [240, 20, 20, 255],
                [20, 240, 20, 255],
                [20, 20, 240, 255],
                [240, 240, 20, 255],
                [240, 20, 240, 255],
                [20, 240, 240, 255],
            ];
            let target = device.create_texture(&w::TextureDescriptor {
                label: Some("multi scene target"),
                size: w::Extent3d {
                    width: 24,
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
                rt_mat: [0.; 4],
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
                blend: Blend::OPAQUE,
                alpha: AlphaTest::None,
            }];
            let render_six = |pipelines: &mut Pipelines, scene: &mut Scene| {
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
                        [24, 4],
                        scene,
                        i > 0,
                    );
                }
                queue.submit([encoder.finish()]);
                crate::capture::read(&device, &queue, &target).unwrap()
            };
            let first_pass = render_six(&mut pipelines, &mut scene);
            assert_eq!(pipelines.slots.len(), 6);
            for (i, expected) in colors.iter().enumerate() {
                let got = first_pass.get_pixel(i as u32 * 4 + 2, 2).0;
                assert!(
                    got[0].abs_diff(expected[0]) <= 2
                        && got[1].abs_diff(expected[1]) <= 2
                        && got[2].abs_diff(expected[2]) <= 2,
                    "scene {i} clobbered in 6-scene submission: got {got:?}, expected {expected:?}"
                );
            }
            // Reusing the grown ring on the next submission allocates no extra slots.
            let second_pass = render_six(&mut pipelines, &mut scene);
            assert_eq!(pipelines.slots.len(), 6);
            for (i, expected) in colors.iter().enumerate() {
                let got = second_pass.get_pixel(i as u32 * 4 + 2, 2).0;
                assert!(
                    got[0].abs_diff(expected[0]) <= 2
                        && got[1].abs_diff(expected[1]) <= 2
                        && got[2].abs_diff(expected[2]) <= 2,
                    "scene {i} wrong on reused 6-slot ring: got {got:?}, expected {expected:?}"
                );
            }
        });
    }

    #[test]
    fn raster_only_defers_rt_shader_and_empty_rt_until_needed() {
        test_scene(|device, queue, mut pipelines, mut scene, target, _, _| {
            assert!(pipelines.rt_shader.is_none());
            assert!(pipelines.empty_rt.is_none());

            // Raster-only encode must not instantiate RT shader or empty_rt.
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
            assert!(pipelines.rt_shader.is_none());
            assert!(pipelines.empty_rt.is_none());

            // Enabling RT without scene.rt lazily instantiates both rt_shader and 1x1 empty_rt.
            scene.rt = None;
            scene.rt_uniform.counts = [1, 0, 0, 0];
            scene.draws[0].rt_mat = [0.0, 0.04, 0.0, 1.0];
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
            assert!(pipelines.rt_shader.is_some());
            assert!(pipelines.empty_rt.is_some());
        });
    }
}
