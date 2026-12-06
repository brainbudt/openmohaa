//! Capped, depth-guided world lighting. Targets and bindings survive camera changes.
use crate::world::Matrix;
use bytemuck::{Pod, Zeroable};
use wgpu as w;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Settings {
    inv_view_proj: Matrix,
    viewport: [u32; 4],
    size: [u32; 2],
    fog: [f32; 2],
}

pub const BASE_CAP: [u32; 2] = [320, 180];
pub const MIN_SCALE: f32 = 0.5;
pub const MAX_SCALE: f32 = 4.0;

pub fn clamp_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        1.0
    }
}

pub fn field_size_scaled([w, h]: [u32; 2], scale: f32) -> [u32; 2] {
    let s = clamp_scale(scale);
    let cap_w = ((BASE_CAP[0] as f32 * s).round() as u32).max(1);
    let cap_h = ((BASE_CAP[1] as f32 * s).round() as u32).max(1);
    [(w / 2).clamp(1, cap_w), (h / 2).clamp(1, cap_h)]
}

impl Settings {
    pub fn new_scaled(
        matrix: Matrix,
        viewport: [u32; 4],
        fog: [f32; 2],
        scale: f32,
    ) -> Option<Self> {
        // Eliminate in f64 so translations far from the map origin retain precision.
        let mut a: [[f64; 8]; 4] = std::array::from_fn(|r| {
            std::array::from_fn(|c| {
                if c < 4 {
                    matrix[r][c] as f64
                } else {
                    f64::from(r == c - 4)
                }
            })
        });
        for i in 0..4 {
            let pivot = (i..4).max_by(|&r, &s| a[r][i].abs().total_cmp(&a[s][i].abs()))?;
            a.swap(i, pivot);
            let d = a[i][i];
            if d == 0. || !d.is_finite() {
                return None;
            }
            for v in &mut a[i] {
                *v /= d;
            }
            let row = a[i];
            for (r, other) in a.iter_mut().enumerate() {
                if r != i {
                    let k = other[i];
                    for (v, p) in other.iter_mut().zip(row) {
                        *v -= k * p;
                    }
                }
            }
        }
        let inv_view_proj = a.map(|r| std::array::from_fn(|c| r[4 + c] as f32));
        Some(Self {
            inv_view_proj,
            viewport,
            size: field_size_scaled([viewport[2], viewport[3]], scale),
            fog,
        })
    }

    #[cfg(test)]
    pub fn size(&self) -> [u32; 2] {
        self.size
    }
}

struct Fields {
    size: [u32; 2],
    views: [[w::TextureView; 2]; 2],
    inputs: [w::BindGroup; 2],
    local: w::TextureView,
}
pub struct ScreenRt {
    layout: w::BindGroupLayout,
    depth_binding: u32,
    uniform: w::Buffer,
    trace: w::RenderPipeline,
    horizontal: w::RenderPipeline,
    vertical: w::RenderPipeline,
    composite: w::RenderPipeline,
    composite_msaa: Option<w::RenderPipeline>,
    fields: Option<Fields>,
    active_size: [u32; 2],
}

impl ScreenRt {
    #[allow(dead_code)]
    pub fn new(
        d: &w::Device,
        rt: &w::BindGroupLayout,
        format: w::TextureFormat,
        samples: u32,
    ) -> Self {
        Self::new_with_cache(d, rt, format, samples, None)
    }

    pub fn new_with_cache(
        d: &w::Device,
        rt: &w::BindGroupLayout,
        format: w::TextureFormat,
        samples: u32,
        cache: Option<&w::PipelineCache>,
    ) -> Self {
        let entry = |binding, ty| w::BindGroupLayoutEntry {
            binding,
            ty,
            count: None,
            visibility: w::ShaderStages::FRAGMENT,
        };
        let texture = |sample_type, multisampled| w::BindingType::Texture {
            sample_type,
            multisampled,
            view_dimension: w::TextureViewDimension::D2,
        };
        let depth_binding = if samples > 1 { 3 } else { 1 };
        let layout = d.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("screen RT inputs"),
            entries: &[
                entry(
                    0,
                    w::BindingType::Buffer {
                        ty: w::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: w::BufferSize::new(size_of::<Settings>() as u64),
                    },
                ),
                entry(
                    depth_binding,
                    texture(w::TextureSampleType::Depth, samples > 1),
                ),
                entry(
                    6,
                    texture(w::TextureSampleType::Float { filterable: false }, false),
                ),
                entry(
                    5,
                    texture(w::TextureSampleType::Float { filterable: false }, false),
                ),
                entry(
                    4,
                    texture(w::TextureSampleType::Float { filterable: false }, false),
                ),
                entry(
                    2,
                    texture(w::TextureSampleType::Float { filterable: false }, false),
                ),
            ],
        });
        let uniform = d.create_buffer(&w::BufferDescriptor {
            label: Some("screen RT camera"),
            size: size_of::<Settings>() as u64,
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bindings = d.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("screen RT"),
            bind_group_layouts: &[rt, &layout],
            push_constant_ranges: &[],
        });
        let shared = include_str!("rt.wgsl").replace("@group(3)", "@group(0)");
        let source = shared + include_str!("rt_screen.wgsl");
        let shader = d.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("screen RT"),
            source: w::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = |entry, compose, count| {
            let target = if compose {
                w::ColorTargetState {
                    format,
                    blend: Some(w::BlendState {
                        color: w::BlendComponent {
                            src_factor: w::BlendFactor::Dst,
                            dst_factor: w::BlendFactor::Src,
                            operation: w::BlendOperation::Add,
                        },
                        alpha: w::BlendComponent::REPLACE,
                    }),
                    write_mask: w::ColorWrites::COLOR,
                }
            } else {
                w::TextureFormat::Rgba16Float.into()
            };
            let targets = [Some(target), Some(w::TextureFormat::Rgba16Float.into())];
            d.create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&bindings),
                vertex: w::VertexState {
                    module: &shader,
                    entry_point: Some("triangle"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(w::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    targets: &targets[..if compose { 1 } else { 2 }],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: w::MultisampleState {
                    count,
                    ..Default::default()
                },
                multiview: None,
                cache,
            })
        };
        let compose = if samples > 1 {
            "composite_msaa"
        } else {
            "composite_1x"
        };
        Self {
            layout,
            depth_binding,
            uniform,
            trace: pipeline(
                if samples > 1 {
                    "evaluate_msaa"
                } else {
                    "evaluate_1x"
                },
                false,
                1,
            ),
            horizontal: pipeline("horizontal", false, 1),
            vertical: pipeline("vertical", false, 1),
            composite: pipeline(compose, true, 1),
            composite_msaa: (samples > 1).then(|| pipeline(compose, true, samples)),
            fields: None,
            active_size: [1, 1],
        }
    }
    pub fn invalidate_depth(&mut self) {
        self.fields = None;
    }
    #[cfg(test)]
    pub fn field_size(&self) -> Option<[u32; 2]> {
        self.fields.as_ref().map(|f| f.size)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_scaled(
        &mut self,
        d: &w::Device,
        q: &w::Queue,
        depth: &w::TextureView,
        [local, visibility]: [&w::TextureView; 2],
        settings: &Settings,
        drawable: [u32; 2],
        scale: f32,
    ) {
        let cap = field_size_scaled(drawable, scale);
        let alloc = [cap[0].max(settings.size[0]), cap[1].max(settings.size[1])];
        self.prepare_with_size(d, q, depth, [local, visibility], settings, alloc);
    }
    fn prepare_with_size(
        &mut self,
        d: &w::Device,
        q: &w::Queue,
        depth: &w::TextureView,
        [local, visibility]: [&w::TextureView; 2],
        settings: &Settings,
        alloc: [u32; 2],
    ) {
        let max_dim = d.limits().max_texture_dimension_2d.max(1);
        let size = [alloc[0].clamp(1, max_dim), alloc[1].clamp(1, max_dim)];
        let active = [
            settings.size[0].clamp(1, size[0]),
            settings.size[1].clamp(1, size[1]),
        ];
        let mut uploaded = *settings;
        uploaded.size = active;
        q.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uploaded));
        self.active_size = active;
        if self
            .fields
            .as_ref()
            .is_some_and(|f| f.local == *local && f.size == size)
        {
            return;
        }
        let views = std::array::from_fn(|_| {
            ["screen RT direct and AO", "screen RT bounce"].map(|label| {
                d.create_texture(&w::TextureDescriptor {
                    label: Some(label),
                    size: w::Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    dimension: w::TextureDimension::D2,
                    format: w::TextureFormat::Rgba16Float,
                    sample_count: 1,
                    mip_level_count: 1,
                    usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
            })
        });
        let inputs = views.each_ref().map(|view| {
            d.create_bind_group(&w::BindGroupDescriptor {
                label: Some("screen RT inputs"),
                layout: &self.layout,
                entries: &[
                    w::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform.as_entire_binding(),
                    },
                    w::BindGroupEntry {
                        binding: self.depth_binding,
                        resource: w::BindingResource::TextureView(depth),
                    },
                    w::BindGroupEntry {
                        binding: 2,
                        resource: w::BindingResource::TextureView(&view[0]),
                    },
                    w::BindGroupEntry {
                        binding: 6,
                        resource: w::BindingResource::TextureView(visibility),
                    },
                    w::BindGroupEntry {
                        binding: 5,
                        resource: w::BindingResource::TextureView(local),
                    },
                    w::BindGroupEntry {
                        binding: 4,
                        resource: w::BindingResource::TextureView(&view[1]),
                    },
                ],
            })
        });
        self.fields = Some(Fields {
            size,
            views,
            inputs,
            local: local.clone(),
        });
    }
    pub fn encode(
        &self,
        encoder: &mut w::CommandEncoder,
        rt: &w::BindGroup,
        target: (&w::TextureView, Option<&w::TextureView>),
        viewport: [u32; 4],
        keep_color: bool,
    ) {
        let Some(fields) = self.fields.as_ref() else {
            return;
        };
        let [w, h] = [
            self.active_size[0].min(fields.size[0]),
            self.active_size[1].min(fields.size[1]),
        ];
        let (output, composite) = match (target.1, keep_color) {
            (Some(_), true) => (
                target.0,
                self.composite_msaa.as_ref().unwrap_or(&self.composite),
            ),
            (Some(frame), false) => (frame, &self.composite),
            (None, _) => (target.0, &self.composite),
        };
        let area = [0, 0, w, h];
        for (pipeline, input, direct, bounce, area, compose) in [
            (
                &self.trace,
                1,
                &fields.views[0][0],
                Some(&fields.views[0][1]),
                area,
                false,
            ),
            (
                &self.horizontal,
                0,
                &fields.views[1][0],
                Some(&fields.views[1][1]),
                area,
                false,
            ),
            (
                &self.vertical,
                1,
                &fields.views[0][0],
                Some(&fields.views[0][1]),
                area,
                false,
            ),
            (composite, 0, output, None, viewport, true),
        ] {
            let attachment = |view| {
                Some(w::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: w::Operations {
                        load: if compose {
                            w::LoadOp::Load
                        } else {
                            w::LoadOp::Clear(w::Color::TRANSPARENT)
                        },
                        store: w::StoreOp::Store,
                    },
                })
            };
            let targets = [attachment(direct), bounce.and_then(attachment)];
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some(if compose {
                    "composite world lighting"
                } else {
                    "screen RT lighting"
                }),
                color_attachments: &targets[..if compose { 1 } else { 2 }],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, rt, &[]);
            pass.set_bind_group(1, &fields.inputs[input], &[]);
            pass.set_scissor_rect(area[0], area[1], area[2], area[3]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translated_perspective_round_trip_in_offset_viewport() {
        let mut rd: crate::abi::refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 1280;
        rd.height = 720;
        rd.fov_x = 95.;
        rd.fov_y = 61.;
        rd.vieworg = [-5350., 600., 160.];
        rd.viewaxis = [[0., 1., 0.], [-1., 0., 0.], [0., 0., 1.]];
        let vp = [104, 37, 2560, 1440];
        let m = crate::world::Camera::new(&rd, 4.).unwrap().matrix;
        let s = Settings::new_scaled(m, vp, [0.; 2], 1.0).unwrap();
        assert_eq!(size_of::<Settings>(), 96);
        assert_eq!(s.size, [320, 180]);
        let mul = |m: Matrix, v: [f32; 4]| -> [f32; 4] {
            std::array::from_fn(|r| (0..4).map(|c| m[c][r] * v[c]).sum())
        };
        for point in [[-5348., 620., 163., 1.], [-5400., 900., 180., 1.]] {
            let clip = mul(m, point);
            let [x, y, z, _] = clip.map(|v| v / clip[3]);
            let pixel = [
                (x + 1.) * 0.5 * vp[2] as f32 + vp[0] as f32,
                (1. - y) * 0.5 * vp[3] as f32 + vp[1] as f32,
            ];
            let ndc = [
                (pixel[0] - vp[0] as f32) * 2. / vp[2] as f32 - 1.,
                1. - (pixel[1] - vp[1] as f32) * 2. / vp[3] as f32,
                z,
                1.,
            ];
            let h = mul(s.inv_view_proj, ndc);
            for k in 0..3 {
                assert!((h[k] / h[3] - point[k]).abs() < 0.05);
            }
        }
        assert!(Settings::new_scaled([[0.; 4]; 4], vp, [0.; 2], 1.0).is_none());
    }

    #[test]
    fn scaled_settings_clamp_range_and_respect_half_drawable_cap() {
        let mut rd: crate::abi::refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 1280;
        rd.height = 720;
        rd.fov_x = 90.;
        rd.fov_y = 60.;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let m = crate::world::Camera::new(&rd, 4.).unwrap().matrix;
        let vp_4k = [0, 0, 3840, 2160];
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], 1.0).unwrap().size(),
            [320, 180]
        );
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], 0.5).unwrap().size(),
            [160, 90]
        );
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], 2.0).unwrap().size(),
            [640, 360]
        );
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], 4.0).unwrap().size(),
            [1280, 720]
        );
        // Scale clamps to [0.5, 4.0], and NaN/Inf fall back to 1.0.
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], 0.1).unwrap().size(),
            [160, 90]
        );
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], 8.0).unwrap().size(),
            [1280, 720]
        );
        assert_eq!(
            Settings::new_scaled(m, vp_4k, [0.; 2], f32::NAN)
                .unwrap()
                .size(),
            [320, 180]
        );
        // Small viewport stays clamped to drawable / 2 even at high scale.
        let vp_small = [0, 0, 800, 600];
        assert_eq!(
            Settings::new_scaled(m, vp_small, [0.; 2], 4.0)
                .unwrap()
                .size(),
            [400, 300]
        );
    }

    #[test]
    fn gpu_prepare_scaled_reallocates_when_scale_changes() {
        let instance = w::Instance::new(&w::InstanceDescriptor {
            backends: crate::platform::BACKEND,
            ..Default::default()
        });
        let Some(adapter) = pollster::block_on(instance.request_adapter(&Default::default()))
        else {
            assert_ne!(
                std::env::var("MOHAA_TEST_METAL").as_deref(),
                Ok("1"),
                "Metal adapter required"
            );
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
        let picture = crate::world_gpu::picture_layout(&device);
        let pipelines =
            crate::world_gpu::Pipelines::new(&device, &queue, crate::post::FORMAT, &picture, 1);
        let mut screen = ScreenRt::new(&device, &pipelines.rt_layout, crate::post::FORMAT, 1);

        let depth = device
            .create_texture(&w::TextureDescriptor {
                label: Some("rt test depth"),
                size: w::Extent3d {
                    width: 1920,
                    height: 1080,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Depth32Float,
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let stub = device
            .create_texture(&w::TextureDescriptor {
                label: Some("rt test stub"),
                size: w::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba32Float,
                usage: w::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

        let color = device
            .create_texture(&w::TextureDescriptor {
                label: Some("rt test color"),
                size: w::Extent3d {
                    width: 1920,
                    height: 1080,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: crate::post::FORMAT,
                usage: w::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let empty_bvh = crate::rt_bvh::Bvh::empty();
        let nodes_buf = device.create_buffer(&w::BufferDescriptor {
            label: Some("rt test nodes"),
            size: size_of::<crate::rt_bvh::BvhNode>() as u64,
            usage: w::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let tris_buf = device.create_buffer(&w::BufferDescriptor {
            label: Some("rt test tris"),
            size: size_of::<crate::rt_bvh::BvhTri>() as u64,
            usage: w::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let uniform_buf = device.create_buffer(&w::BufferDescriptor {
            label: Some("rt test uniform"),
            size: size_of::<crate::rt_bvh::RtUniform>() as u64,
            usage: w::BufferUsages::UNIFORM,
            mapped_at_creation: false,
        });
        let sky_view = device
            .create_texture(&w::TextureDescriptor {
                label: Some("rt test sky"),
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
            })
            .create_view(&Default::default());
        let sky_sampler = device.create_sampler(&Default::default());
        let rt_group = device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("rt test group"),
            layout: &pipelines.rt_layout,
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
                    resource: w::BindingResource::Sampler(&sky_sampler),
                },
            ],
        });
        let _ = empty_bvh;

        let mut rd: crate::abi::refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 1920;
        rd.height = 1080;
        rd.fov_x = 90.;
        rd.fov_y = 60.;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let m = crate::world::Camera::new(&rd, 4.).unwrap().matrix;
        let drawable = [1920, 1080];
        let vp = [0, 0, 1920, 1080];

        let run = |screen: &ScreenRt| {
            let mut encoder = device.create_command_encoder(&Default::default());
            screen.encode(&mut encoder, &rt_group, (&color, None), vp, false);
            queue.submit([encoder.finish()]);
            device.poll(w::Maintain::Wait);
        };

        let s1 = Settings::new_scaled(m, vp, [0.; 2], 1.0).unwrap();
        screen.prepare_scaled(&device, &queue, &depth, [&stub, &stub], &s1, drawable, 1.0);
        assert_eq!(screen.field_size(), Some([320, 180]));
        run(&screen);

        let s2 = Settings::new_scaled(m, vp, [0.; 2], 2.0).unwrap();
        screen.prepare_scaled(&device, &queue, &depth, [&stub, &stub], &s2, drawable, 2.0);
        assert_eq!(screen.field_size(), Some([640, 360]));
        run(&screen);

        let s3 = Settings::new_scaled(m, vp, [0.; 2], 0.5).unwrap();
        screen.prepare_scaled(&device, &queue, &depth, [&stub, &stub], &s3, drawable, 0.5);
        assert_eq!(screen.field_size(), Some([160, 90]));
        run(&screen);
    }
}
