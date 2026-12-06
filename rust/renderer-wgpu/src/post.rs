//! Drawable-sized color targets shared by ordered UI, world and presentation passes.
use bytemuck::{Pod, Zeroable};
use wgpu::{self as w, util::DeviceExt};

pub const FORMAT: w::TextureFormat = w::TextureFormat::Rgba16Float;

#[derive(Clone, Copy)]
pub struct Effects {
    pub gamma: f32,
    pub bloom: f32,
    pub sharpen: f32,
}

#[derive(Copy, Clone, Pod, Zeroable)]
#[repr(C)]
struct Settings {
    viewport: [u32; 4],
    quarter: [u32; 2],
    bloom: f32,
    sharpen: f32,
    gamma: f32,
    padding: [u32; 3],
}

impl Settings {
    fn new(viewport: [u32; 4], effects: Effects) -> Self {
        Self {
            viewport,
            quarter: quarter_size(viewport),
            gamma: effects.gamma,
            bloom: effects.bloom,
            sharpen: effects.sharpen,
            padding: [0; 3],
        }
    }
}

pub struct Post {
    images: w::BindGroupLayout,
    settings: w::BindGroupLayout,
    sampler: w::Sampler,
    seed: w::RenderPipeline,
    present: w::RenderPipeline,
    extract: w::RenderPipeline,
    horizontal: w::RenderPipeline,
    vertical: w::RenderPipeline,
    composite: w::RenderPipeline,
    samples: u32,
    full_buffer: w::Buffer,
    pub full_settings: w::BindGroup,
}

pub struct Targets {
    frame: w::Texture,
    pub color: w::TextureView,
    pub msaa: Option<w::TextureView>,
    scratch: w::Texture,
    scratch_view: w::TextureView,
    bloom_a: w::TextureView,
    bloom_b: w::TextureView,
    from_frame: w::BindGroup,
    from_a: w::BindGroup,
    from_b: w::BindGroup,
    frame_and_bloom: w::BindGroup,
}

impl Post {
    #[allow(dead_code)]
    pub fn new(device: &w::Device, output: w::TextureFormat, samples: u32) -> Self {
        Self::new_with_cache(device, output, samples, None)
    }

    pub fn new_with_cache(
        device: &w::Device,
        output: w::TextureFormat,
        samples: u32,
        cache: Option<&w::PipelineCache>,
    ) -> Self {
        let image = |binding| w::BindGroupLayoutEntry {
            binding,
            visibility: w::ShaderStages::FRAGMENT,
            ty: w::BindingType::Texture {
                sample_type: w::TextureSampleType::Float { filterable: true },
                view_dimension: w::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let images = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("post textures"),
            entries: &[
                image(0),
                image(1),
                w::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: w::ShaderStages::FRAGMENT,
                    ty: w::BindingType::Sampler(w::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let settings = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("post settings"),
            entries: &[w::BindGroupLayoutEntry {
                binding: 0,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Buffer {
                    ty: w::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: w::BufferSize::new(size_of::<Settings>() as u64),
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("frame effects"),
            bind_group_layouts: &[&images, &settings],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(w::include_wgsl!("post.wgsl"));
        let pipeline = |entry, format: w::TextureFormat, count| {
            device.create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                vertex: w::VertexState {
                    module: &shader,
                    entry_point: Some("triangle"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: w::MultisampleState {
                    count,
                    ..Default::default()
                },
                fragment: Some(w::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: w::PipelineCompilationOptions {
                        constants: &[("srgb_surface".into(), f64::from(format.is_srgb()))].into(),
                        ..Default::default()
                    },
                    targets: &[Some(format.into())],
                }),
                multiview: None,
                cache,
            })
        };
        let full_buffer = device.create_buffer(&w::BufferDescriptor {
            label: Some("full-frame parameters"),
            size: size_of::<Settings>() as u64,
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let full_settings = bind_settings(device, &settings, &full_buffer);
        Self {
            images,
            settings,
            full_buffer,
            full_settings,
            samples,
            sampler: device.create_sampler(&w::SamplerDescriptor {
                min_filter: w::FilterMode::Linear,
                mag_filter: w::FilterMode::Linear,
                ..Default::default()
            }),
            seed: pipeline("seed", FORMAT, samples),
            present: pipeline("present", output, 1),
            extract: pipeline("extract", FORMAT, 1),
            horizontal: pipeline("horizontal", FORMAT, 1),
            vertical: pipeline("vertical", FORMAT, 1),
            composite: pipeline("composite", FORMAT, 1),
        }
    }

    pub fn targets(&self, device: &w::Device, width: u32, height: u32) -> Targets {
        use w::TextureUsages as U;
        let quarter = [(width / 4).max(1), (height / 4).max(1)];
        let texture = |label, [width, height]: [u32; 2], sample_count, usage| {
            device.create_texture(&w::TextureDescriptor {
                label: Some(label),
                size: w::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count,
                dimension: w::TextureDimension::D2,
                format: FORMAT,
                usage: U::RENDER_ATTACHMENT | usage,
                view_formats: &[],
            })
        };
        let frame = texture(
            "frame",
            [width, height],
            1,
            U::TEXTURE_BINDING | U::COPY_DST,
        );
        let color = frame.create_view(&Default::default());
        let scratch = texture("post scratch", [width, height], 1, U::COPY_SRC);
        let scratch_view = scratch.create_view(&Default::default());
        let msaa = (self.samples > 1).then(|| {
            texture("MSAA scene", [width, height], self.samples, U::empty())
                .create_view(&Default::default())
        });
        let bloom =
            |label| texture(label, quarter, 1, U::TEXTURE_BINDING).create_view(&Default::default());
        let bloom_a = bloom("bloom A");
        let bloom_b = bloom("bloom B");
        let group = |source, glow| {
            device.create_bind_group(&w::BindGroupDescriptor {
                label: Some("post inputs"),
                layout: &self.images,
                entries: &[
                    w::BindGroupEntry {
                        binding: 0,
                        resource: w::BindingResource::TextureView(source),
                    },
                    w::BindGroupEntry {
                        binding: 1,
                        resource: w::BindingResource::TextureView(glow),
                    },
                    w::BindGroupEntry {
                        binding: 2,
                        resource: w::BindingResource::Sampler(&self.sampler),
                    },
                ],
            })
        };
        Targets {
            from_frame: group(&color, &color),
            from_a: group(&bloom_a, &bloom_a),
            from_b: group(&bloom_b, &bloom_b),
            frame_and_bloom: group(&color, &bloom_a),
            frame,
            color,
            msaa,
            scratch,
            scratch_view,
            bloom_a,
            bloom_b,
        }
    }

    pub fn update_full(&self, queue: &w::Queue, viewport: [u32; 4], effects: Effects) {
        queue.write_buffer(
            &self.full_buffer,
            0,
            bytemuck::bytes_of(&Settings::new(viewport, effects)),
        );
    }

    pub fn settings(
        &self,
        device: &w::Device,
        viewport: [u32; 4],
        effects: Effects,
    ) -> w::BindGroup {
        let buffer = device.create_buffer_init(&w::util::BufferInitDescriptor {
            label: Some("post parameters"),
            usage: w::BufferUsages::UNIFORM,
            contents: bytemuck::bytes_of(&Settings::new(viewport, effects)),
        });
        bind_settings(device, &self.settings, &buffer)
    }

    pub fn seed(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        msaa: &w::TextureView,
        settings: &w::BindGroup,
    ) {
        draw(encoder, msaa, &self.seed, &t.from_frame, settings, None);
    }

    pub fn present(&self, encoder: &mut w::CommandEncoder, t: &Targets, output: &w::TextureView) {
        draw(
            encoder,
            output,
            &self.present,
            &t.from_frame,
            &self.full_settings,
            None,
        );
    }

    pub fn scene(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        viewport: [u32; 4],
        settings: &w::BindGroup,
        bloom: bool,
    ) {
        if bloom {
            let [w, h] = quarter_size(viewport);
            let area = Some([0, 0, w, h]);
            draw(
                encoder,
                &t.bloom_a,
                &self.extract,
                &t.from_frame,
                settings,
                area,
            );
            draw(
                encoder,
                &t.bloom_b,
                &self.horizontal,
                &t.from_a,
                settings,
                area,
            );
            draw(
                encoder,
                &t.bloom_a,
                &self.vertical,
                &t.from_b,
                settings,
                area,
            );
        }
        draw(
            encoder,
            &t.scratch_view,
            &self.composite,
            &t.frame_and_bloom,
            settings,
            Some(viewport),
        );
        let [x, y, width, height] = viewport;
        let origin = w::Origin3d { x, y, z: 0 };
        encoder.copy_texture_to_texture(
            w::TexelCopyTextureInfo {
                origin,
                ..t.scratch.as_image_copy()
            },
            w::TexelCopyTextureInfo {
                origin,
                ..t.frame.as_image_copy()
            },
            w::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}

fn bind_settings(
    device: &w::Device,
    layout: &w::BindGroupLayout,
    buffer: &w::Buffer,
) -> w::BindGroup {
    device.create_bind_group(&w::BindGroupDescriptor {
        label: Some("post parameters"),
        layout,
        entries: &[w::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    })
}

fn quarter_size([_, _, w, h]: [u32; 4]) -> [u32; 2] {
    [(w / 4).max(1), (h / 4).max(1)]
}

fn draw(
    encoder: &mut w::CommandEncoder,
    target: &w::TextureView,
    pipeline: &w::RenderPipeline,
    images: &w::BindGroup,
    settings: &w::BindGroup,
    area: Option<[u32; 4]>,
) {
    let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
        label: Some("frame effects"),
        color_attachments: &[Some(w::RenderPassColorAttachment {
            view: target,
            resolve_target: None,
            ops: w::Operations {
                load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                store: w::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, images, &[]);
    pass.set_bind_group(1, settings, &[]);
    if let Some([x, y, w, h]) = area {
        pass.set_scissor_rect(x, y, w, h);
    }
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cas_and_bloom_filter_only_the_scene_viewport() {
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
        let post = Post::new(&device, w::TextureFormat::Rgba8Unorm, 1);
        let t = post.targets(&device, 32, 12);
        let output = device.create_texture(&w::TextureDescriptor {
            label: Some("post readback"),
            size: t.frame.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // Binary16 values for 1, 0.25, 0.5 and 2. The white border is outside the viewport.
        let pixels: Vec<[u16; 4]> = (0..32 * 12)
            .map(|i| {
                let (x, y) = (i % 32, i / 32);
                let value = if !(2..10).contains(&y) || !(4..28).contains(&x) {
                    0x3c00
                } else if x < 9 {
                    0x3400
                } else if (16..20).contains(&x) {
                    0x4000
                } else {
                    0x3800
                };
                [value, value, value, 0x3c00]
            })
            .collect();
        let render = |viewport, bloom, sharpen| {
            queue.write_texture(
                t.frame.as_image_copy(),
                bytemuck::cast_slice(&pixels),
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(32 * 8),
                    rows_per_image: None,
                },
                t.frame.size(),
            );
            let effects = Effects {
                gamma: 1.,
                bloom,
                sharpen,
            };
            post.update_full(&queue, [0, 0, 32, 12], effects);
            let settings = post.settings(&device, viewport, effects);
            let mut encoder = device.create_command_encoder(&Default::default());
            post.scene(&mut encoder, &t, viewport, &settings, bloom > 0.);
            post.present(&mut encoder, &t, &output.create_view(&Default::default()));
            queue.submit([encoder.finish()]);
            crate::capture::read(&device, &queue, &output).unwrap()
        };
        let sharp = render([4, 2, 24, 8], 0., 0.35);
        assert!(sharp.get_pixel(8, 5)[0] < 64 && sharp.get_pixel(9, 5)[0] > 128);
        assert_eq!(sharp.get_pixel(4, 2)[0], 64);
        let glow = render([4, 2, 24, 8], 0.5, 0.);
        assert!(glow.get_pixel(15, 5)[0] > 128);
        assert_eq!(glow.get_pixel(3, 5)[0], 255);
        let tiny = render([4, 2, 1, 1], 1., 1.);
        assert_eq!(tiny.get_pixel(4, 2)[0], 64);
        assert_eq!(tiny.get_pixel(9, 5)[0], 128);
    }

    #[test]
    fn msaa_seed_and_resolve_preserves_pre_scene_frame() {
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
        if !adapter
            .get_texture_format_features(FORMAT)
            .flags
            .sample_count_supported(4)
        {
            return;
        }
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
        let post = Post::new(&device, w::TextureFormat::Rgba8Unorm, 4);
        let t = post.targets(&device, 16, 8);
        let msaa_view = t.msaa.as_ref().expect("4x MSAA attachment");
        let output = device.create_texture(&w::TextureDescriptor {
            label: Some("msaa readback"),
            size: t.frame.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let pixels: Vec<[u16; 4]> = vec![[0x3400, 0x3800, 0x3c00, 0x3c00]; 16 * 8];
        queue.write_texture(
            t.frame.as_image_copy(),
            bytemuck::cast_slice(&pixels),
            w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16 * 8),
                rows_per_image: None,
            },
            t.frame.size(),
        );
        let effects = Effects {
            gamma: 1.,
            bloom: 0.,
            sharpen: 0.,
        };
        post.update_full(&queue, [0, 0, 16, 8], effects);
        let mut encoder = device.create_command_encoder(&Default::default());
        post.seed(&mut encoder, &t, msaa_view, &post.full_settings);
        // Resolve the seeded MSAA buffer back to frame without drawing any 3D geometry.
        {
            let _resolve = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("msaa resolve check"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: msaa_view,
                    resolve_target: Some(&t.color),
                    ops: w::Operations {
                        load: w::LoadOp::Load,
                        store: w::StoreOp::Discard,
                    },
                })],
                ..Default::default()
            });
        }
        post.present(&mut encoder, &t, &output.create_view(&Default::default()));
        queue.submit([encoder.finish()]);
        let img = crate::capture::read(&device, &queue, &output).unwrap();
        assert_eq!(img.get_pixel(8, 4).0, [64, 128, 255, 255]);
    }
}
