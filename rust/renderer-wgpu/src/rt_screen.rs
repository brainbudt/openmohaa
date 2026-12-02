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

fn field_size([w, h]: [u32; 2]) -> [u32; 2] {
    [(w / 2).clamp(1, 320), (h / 2).clamp(1, 180)]
}

impl Settings {
    pub fn new(matrix: Matrix, viewport: [u32; 4], fog: [f32; 2]) -> Option<Self> {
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
            size: field_size([viewport[2], viewport[3]]),
            fog,
        })
    }
}

struct Fields {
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
}

impl ScreenRt {
    pub fn new(
        d: &w::Device,
        rt: &w::BindGroupLayout,
        format: w::TextureFormat,
        samples: u32,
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
                cache: None,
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
        }
    }
    pub fn invalidate_depth(&mut self) {
        self.fields = None;
    }
    pub fn prepare(
        &mut self,
        d: &w::Device,
        q: &w::Queue,
        depth: &w::TextureView,
        [local, visibility]: [&w::TextureView; 2],
        settings: &Settings,
        drawable: [u32; 2],
    ) {
        q.write_buffer(&self.uniform, 0, bytemuck::bytes_of(settings));
        let size = field_size(drawable);
        if self.fields.as_ref().is_some_and(|f| f.local == *local) {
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
        let fields = self.fields.as_ref().unwrap();
        let [w, h] = field_size([viewport[2], viewport[3]]);
        let (output, composite) = match (target.1, keep_color) {
            (Some(_), true) => (target.0, self.composite_msaa.as_ref().unwrap()),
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
        let s = Settings::new(m, vp, [0.; 2]).unwrap();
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
        assert!(Settings::new([[0.; 4]; 4], vp, [0.; 2]).is_none());
    }
}
