use crate::{
    assets::{AlphaTest, Blend},
    rt_bvh::{self, Bvh, BvhNode, BvhTri, RtUniform, SkyEnvironment},
    world::{Matrix, Vertex},
};
use bytemuck::{Pod, Zeroable};
use std::{collections::HashMap, ops::Range, sync::Arc};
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
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    Sky,
    World,
    Viewmodel,
    ShadowFinish,
}
#[repr(C)]
#[derive(Pod, Zeroable, Clone, Copy)]
struct DrawInstance {
    uv_transform: [f32; 4],
    rt_mat: [f32; 4],
}
pub struct Draw {
    pub rt_mat: [f32; 4],
    pub uv_transform: [f32; 4],
    pub layer: Layer,
    pub dynamic: bool,
    pub indices: Range<u32>,
    pub diffuse: w::BindGroup,
    pub lightmap: w::BindGroup,
    pub blend: Blend,
    pub alpha: AlphaTest,
}
pub struct Scene {
    pub rt: Option<Arc<RtResources>>,
    pub rt_uniform: RtUniform,
    pub portal_background: bool,
    pub clear_stencil: bool,
    pub viewport: [u32; 4],
    pub uniforms: Uniform,
    pub draws: Vec<Draw>,
    pub world: Option<Mesh>,
    pub dynamic: Option<Mesh>,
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
    camera: w::Buffer,
    group: w::BindGroup,
}
fn camera_group(
    d: &w::Device,
    layout: &w::BindGroupLayout,
    buffer: &w::Buffer,
    hits: &w::TextureView,
    visibility: &w::TextureView,
    local: &w::TextureView,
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
    fn new(
        d: &w::Device,
        layout: &w::BindGroupLayout,
        empty: &w::TextureView,
        size: [u32; 2],
        layers: u32,
    ) -> Self {
        let extent = [size[0], size[1] * layers];
        let camera = d.create_buffer(&w::BufferDescriptor {
            label: Some("reflection camera"),
            size: size_of::<Uniform>() as u64,
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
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
            group: camera_group(d, layout, &camera, empty, empty, empty),
            camera,
        }
    }
}

pub struct Pipelines {
    pub rt_layout: w::BindGroupLayout,
    empty_rt: RtResources,
    layout: w::PipelineLayout,
    shader: w::ShaderModule,
    format: w::TextureFormat,
    uniforms: w::BindGroupLayout,
    empty_hits: w::TextureView,
    reflections: Option<ReflectionTargets>,
    visibility: Option<ReflectionTargets>,
    pipelines: HashMap<(Blend, AlphaTest, Layer, Stage), w::RenderPipeline>,
    samples: u32,
    depth: Option<Depth>,
    screen: Option<crate::rt_screen::ScreenRt>,
}
impl Pipelines {
    pub fn new(
        d: &w::Device,
        q: &w::Queue,
        format: w::TextureFormat,
        picture: &w::BindGroupLayout,
        samples: u32,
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
        let uniforms = d.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("camera and lights"),
            entries: &[
                w::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: w::ShaderStages::VERTEX_FRAGMENT,
                    ty: w::BindingType::Buffer {
                        ty: w::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(size_of::<Uniform>() as u64),
                    },
                    count: None,
                },
                sampled(1),
                sampled(2),
                sampled(3),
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
        let storage = w::BufferBindingType::Storage { read_only: true };
        let rt_layout = d.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("RT world"),
            entries: &[
                entry(0, buffer(storage, size_of::<BvhNode>())),
                entry(1, buffer(storage, size_of::<BvhTri>())),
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
        let empty_rt = RtResources::new(
            d,
            q,
            &rt_layout,
            Bvh::build(vec![]),
            rt_bvh::build_sky_environment(None, &[None; 6], [0.; 3]),
        )
        .expect("device supports sentinel storage buffers");
        let layout = d.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("world materials"),
            bind_group_layouts: &[picture, picture, &uniforms, &rt_layout],
            push_constant_ranges: &[],
        });
        let shader = d.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("world"),
            source: w::ShaderSource::Wgsl(
                concat!(
                    include_str!("alpha.wgsl"),
                    include_str!("rt.wgsl"),
                    include_str!("world.wgsl")
                )
                .into(),
            ),
        });
        Self {
            rt_layout,
            empty_rt,
            layout,
            shader,
            format,
            uniforms,
            pipelines: HashMap::new(),
            empty_hits: reflection_texture(
                d,
                [1, 1],
                w::TextureFormat::Rgba32Float,
                w::TextureUsages::TEXTURE_BINDING,
            ),
            reflections: None,
            visibility: None,
            depth: None,
            screen: None,
            samples,
        }
    }
    fn prepare(&mut self, d: &w::Device, key: (Blend, AlphaTest, Layer, Stage)) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        let (blend, alpha, layer, stage) = key;
        let seed = matches!(stage, Stage::ReflectionSeed | Stage::VisibilitySeed);
        let shadow = layer == Layer::ShadowFinish;
        let constants = HashMap::from([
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
        ]);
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
                bias: Default::default(),
            }
        };
        let attributes = w::vertex_attr_array![0=>Float32x3,1=>Float32x2,2=>Float32x2,3=>Unorm8x4];
        let transforms = w::vertex_attr_array![4=>Float32x4,5=>Float32x4];
        let buffers = [
            w::VertexBufferLayout {
                array_stride: size_of::<Vertex>() as u64,
                step_mode: w::VertexStepMode::Vertex,
                attributes: &attributes,
            },
            w::VertexBufferLayout {
                array_stride: size_of::<DrawInstance>() as u64,
                step_mode: w::VertexStepMode::Instance,
                attributes: &transforms,
            },
        ];
        let color_targets = [
            Some(w::ColorTargetState {
                format: if seed {
                    w::TextureFormat::Rgba32Float
                } else {
                    self.format
                },
                blend: if seed { None } else { blend.state() },
                write_mask: w::ColorWrites::ALL,
            }),
            Some(w::TextureFormat::Rgba16Float.into()),
        ];
        let pipeline = d.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: Some("world stage"),
            layout: Some(&self.layout),
            vertex: w::VertexState {
                module: &self.shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &buffers,
            },
            primitive: Default::default(),
            depth_stencil: Some(depth),
            multisample: w::MultisampleState {
                count: if seed { 1 } else { self.samples },
                ..Default::default()
            },
            fragment: Some(w::FragmentState {
                module: &self.shader,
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
            cache: None,
        });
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
        let settings = (rt.counts[0] != 0
            && rt.counts[2] != 0
            && (rt.params[0] > 0.001 || rt.params[1] > 0.001 || rt.effects[0] > 0.001))
            .then(|| {
                crate::rt_screen::Settings::new(
                    scene.uniforms.matrix,
                    scene.viewport,
                    scene.uniforms.fog,
                )
            })
            .flatten();
        let cached = rt.counts[0] != 0
            && rt.counts[2] != 0
            && (settings.is_some() || width >= 64)
            && rt.params[2] > 0.001
            && scene.draws.iter().any(|d| d.rt_mat[0] > 0.01);
        let key = |draw: &Draw| {
            (
                draw.blend,
                draw.alpha,
                draw.layer,
                if settings.is_some() && draw.layer == Layer::ShadowFinish {
                    Stage::ShadowOverlay
                } else if rt.counts[0] == 0 || draw.rt_mat[3] == 0. {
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
            )
        };
        let shade_cache = rt.counts[0] != 0
            && (rt.counts[3] > 0
                || (settings.is_some() && rt.effects[3] > 0.)
                || (rt.params[0] > 0.001 && (rt.effects[1] > 0.0 || scene.uniforms.counts[0] > 0)));
        let seed_key = |draw: &Draw, stage| (Blend::OPAQUE, draw.alpha, Layer::World, stage);
        for draw in &scene.draws {
            self.prepare(d, key(draw));
            if cached && draw.rt_mat[0] > 0.01 {
                self.prepare(d, seed_key(draw, Stage::ReflectionSeed));
            }
            if shade_cache && draw.rt_mat[3] > 0.0 {
                self.prepare(d, seed_key(draw, Stage::VisibilitySeed));
            }
        }
        let targets = |slot: &mut Option<ReflectionTargets>, size, layers| {
            let cache = slot.get_or_insert_with(|| {
                ReflectionTargets::new(d, &self.uniforms, &self.empty_hits, size, layers)
            });
            q.write_buffer(&cache.camera, 0, bytemuck::bytes_of(&scene.uniforms));
        };
        if cached {
            targets(
                &mut self.reflections,
                [(width / 4).clamp(2, 384), (height / 4).clamp(2, 216)],
                3,
            );
        }
        if shade_cache {
            targets(
                &mut self.visibility,
                [(width / 2).clamp(2, 224), (height / 2).clamp(2, 126)],
                1,
            );
        }
        let reflections = self.reflections.as_ref().filter(|_| cached);
        let visibility = self.visibility.as_ref().filter(|_| shade_cache);
        let uniform_group = |value: &Uniform| {
            let uniform = d.create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some("scene uniforms"),
                contents: bytemuck::bytes_of(value),
                usage: w::BufferUsages::UNIFORM,
            });
            camera_group(
                d,
                &self.uniforms,
                &uniform,
                reflections.map_or(&self.empty_hits, |r| &r.hits),
                visibility.map_or(&self.empty_hits, |r| &r.hits),
                visibility
                    .and_then(|r| r.local.as_ref())
                    .unwrap_or(&self.empty_hits),
            )
        };
        let group = uniform_group(&scene.uniforms);
        let sky_group = scene.draws.iter().any(|d| d.layer == Layer::Sky).then(|| {
            uniform_group(&Uniform {
                matrix: crate::sky::far_depth_matrix(scene.uniforms.matrix),
                counts: [0; 4],
                fog: [0.; 2],
                ..scene.uniforms
            })
        });
        let transforms: Vec<_> = scene
            .draws
            .iter()
            .map(|d| DrawInstance {
                uv_transform: d.uv_transform,
                rt_mat: d.rt_mat,
            })
            .collect();
        let transform_buffer = (!transforms.is_empty()).then(|| {
            d.create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some("material texture transforms"),
                contents: bytemuck::cast_slice(&transforms),
                usage: w::BufferUsages::VERTEX,
            })
        });
        let screen = settings.as_ref().map(|settings| {
            let screen = self.screen.get_or_insert_with(|| {
                crate::rt_screen::ScreenRt::new(d, &self.rt_layout, self.format, self.samples)
            });
            let local = visibility.and_then(|r| r.local.as_ref());
            screen.prepare(
                d,
                q,
                &self.depth.as_ref().unwrap().sampled,
                [
                    local.unwrap_or(&self.empty_hits),
                    visibility.map_or(&self.empty_hits, |r| &r.hits),
                ],
                settings,
                size,
            );
            &*screen
        });
        let rt_group = &scene.rt.as_deref().unwrap_or(&self.empty_rt).group;
        let split = screen.is_some() && scene.draws.iter().any(|d| d.layer == Layer::Viewmodel);
        let draw_scene =
            |pass: &mut w::RenderPass<'_>, area: [u32; 4], stage: Stage, viewmodels: bool| {
                let [x, y, w, h] = area;
                pass.set_viewport(x as f32, y as f32, w as f32, h as f32, 0., 1.);
                pass.set_scissor_rect(x, y, w, h);

                pass.set_bind_group(3, rt_group, &[]);
                if let Some(buffer) = &transform_buffer {
                    pass.set_vertex_buffer(1, buffer.slice(..));
                }
                let mut source = None;
                let mut layer = None;
                for (index, draw) in scene.draws.iter().enumerate() {
                    if (stage == Stage::ReflectionSeed
                        && (draw.rt_mat[0] <= 0.01 || y / h != draw.rt_mat[2] as u32))
                        || (stage == Stage::VisibilitySeed && draw.rt_mat[3] <= 0.)
                        || (stage == Stage::Color
                            && split
                            && (draw.layer == Layer::Viewmodel) != viewmodels)
                    {
                        continue;
                    }
                    if layer != Some(draw.layer) {
                        layer = Some(draw.layer);
                        pass.set_bind_group(
                            2,
                            if stage == Stage::VisibilitySeed {
                                &visibility.unwrap().group
                            } else if stage == Stage::ReflectionSeed {
                                &reflections.unwrap().group
                            } else if draw.layer == Layer::Sky {
                                sky_group.as_ref().unwrap()
                            } else {
                                &group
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
                    if source != Some(draw.dynamic) {
                        let Some(mesh) = (if draw.dynamic {
                            &scene.dynamic
                        } else {
                            &scene.world
                        })
                        .as_ref() else {
                            continue;
                        };
                        pass.set_vertex_buffer(0, mesh.vb.slice(..));
                        pass.set_index_buffer(mesh.ib.slice(..), w::IndexFormat::Uint32);
                        source = Some(draw.dynamic);
                    }
                    pass.set_pipeline(
                        &self.pipelines[&if stage == Stage::Color {
                            key(draw)
                        } else {
                            seed_key(draw, stage)
                        }],
                    );
                    pass.set_bind_group(0, &draw.diffuse, &[]);
                    pass.set_bind_group(1, &draw.lightmap, &[]);
                    pass.draw_indexed(draw.indices.clone(), 0, index as u32..index as u32 + 1);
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
            if !viewmodels && let Some(screen) = screen {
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
                uv_transform: [1., 1., 0., 0.],
                layer: Layer::World,
                dynamic: false,
                indices: start..start + 3,
                diffuse: picture(color),
                lightmap: lm.clone(),
                blend: Blend::OPAQUE,
                alpha: test,
            });
        }
        let scene = Scene {
            rt: None,
            rt_uniform: RtUniform::default(),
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
            world: Mesh::new(&device, &vs, &(0..9).collect::<Vec<_>>()),
            dynamic: None,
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
                        uv_transform: [1., 1., 0., 0.],
                        layer: Layer::ShadowFinish,
                        dynamic: false,
                        indices: 0..3,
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
        let amount=clamp((1.0/v.clip.w-scene.fog.x)/(scene.fog.y-scene.fog.x),0.0,1.0);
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
                        baseline.shader = device.create_shader_module(w::ShaderModuleDescriptor {
                            label: Some("pre-RT fragment reference"),
                            source: w::ShaderSource::Wgsl(reference.into()),
                        });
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
}
