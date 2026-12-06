//! Drawable-sized color targets shared by ordered UI, world and presentation passes.
use bytemuck::{Pod, Zeroable};
use std::sync::OnceLock;
use wgpu as w;

pub const FORMAT: w::TextureFormat = w::TextureFormat::Rgba16Float;

const FULL_RING_LEN: usize = 3;
const SUB_RING_INITIAL: usize = 12;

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

const _: () = assert!(size_of::<Settings>() == size_of::<[u32; 12]>());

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

struct UniformSlot {
    buffer: w::Buffer,
    group: w::BindGroup,
    last: Option<[u32; 12]>,
}

struct ScratchTarget {
    texture: w::Texture,
    view: w::TextureView,
    from_scratch: w::BindGroup,
}

struct BloomTargets {
    #[cfg(test)]
    bloom_a_tex: w::Texture,
    bloom_a: w::TextureView,
    bloom_b: w::TextureView,
    extract_from_frame: w::BindGroup,
    extract_from_scratch: OnceLock<w::BindGroup>,
    vblur_b_to_a: w::BindGroup,
    frame_and_bloom: w::BindGroup,
}

pub struct Post {
    images: w::BindGroupLayout,
    bloom_compute_layout: w::BindGroupLayout,
    settings: w::BindGroupLayout,
    sampler: w::Sampler,
    seed: w::RenderPipeline,
    present: w::RenderPipeline,
    bloom_extract_hblur: w::ComputePipeline,
    bloom_vblur: w::ComputePipeline,
    composite: w::RenderPipeline,
    composite_present: w::RenderPipeline,
    samples: u32,
    full_ring: [UniformSlot; FULL_RING_LEN],
    full_slot: usize,
    last_full_settings: Option<[u32; 12]>,
    sub_ring: Vec<UniformSlot>,
    sub_cursor: usize,
    sub_used_in_submission: usize,
}

pub struct Targets {
    device: w::Device,
    size: [u32; 2],
    frame: w::Texture,
    pub color: w::TextureView,
    pub msaa: Option<w::TextureView>,
    from_frame: w::BindGroup,
    scratch: OnceLock<ScratchTarget>,
    bloom: OnceLock<BloomTargets>,
    scratch_and_bloom: OnceLock<w::BindGroup>,
}

impl Targets {
    pub fn color_view(&self, post: &Post, from_scratch: bool) -> &w::TextureView {
        if from_scratch {
            &self.ensure_scratch(post).view
        } else {
            &self.color
        }
    }

    pub fn scratch_view(&self, post: &Post) -> &w::TextureView {
        &self.ensure_scratch(post).view
    }

    fn ensure_scratch(&self, post: &Post) -> &ScratchTarget {
        self.scratch.get_or_init(|| {
            let texture = create_target_texture(
                &self.device,
                "post scratch",
                self.size,
                1,
                w::TextureUsages::TEXTURE_BINDING
                    | w::TextureUsages::COPY_SRC
                    | w::TextureUsages::COPY_DST,
            );
            let view = texture.create_view(&Default::default());
            let from_scratch = post.image_group(&self.device, &view, &view);
            ScratchTarget {
                texture,
                view,
                from_scratch,
            }
        })
    }

    fn ensure_bloom(&self, post: &Post) -> &BloomTargets {
        self.bloom.get_or_init(|| {
            let quarter = [(self.size[0] / 4).max(1), (self.size[1] / 4).max(1)];
            let bloom_a_tex = create_bloom_texture(&self.device, "bloom A", quarter);
            let bloom_a = bloom_a_tex.create_view(&Default::default());
            let bloom_b = create_bloom_texture(&self.device, "bloom B", quarter)
                .create_view(&Default::default());
            let extract_from_frame = post.bloom_compute_group(&self.device, &self.color, &bloom_b);
            let vblur_b_to_a = post.bloom_compute_group(&self.device, &bloom_b, &bloom_a);
            let frame_and_bloom = post.image_group(&self.device, &self.color, &bloom_a);
            BloomTargets {
                #[cfg(test)]
                bloom_a_tex,
                bloom_a,
                bloom_b,
                extract_from_frame,
                extract_from_scratch: OnceLock::new(),
                vblur_b_to_a,
                frame_and_bloom,
            }
        })
    }

    fn bloom_extract_group(&self, post: &Post, from_scratch: bool) -> &w::BindGroup {
        let bloom = self.ensure_bloom(post);
        if from_scratch {
            bloom.extract_from_scratch.get_or_init(|| {
                let scratch = self.ensure_scratch(post);
                post.bloom_compute_group(&self.device, &scratch.view, &bloom.bloom_b)
            })
        } else {
            &bloom.extract_from_frame
        }
    }

    fn source_group(&self, post: &Post, from_scratch: bool) -> &w::BindGroup {
        if from_scratch {
            &self.ensure_scratch(post).from_scratch
        } else {
            &self.from_frame
        }
    }

    fn composite_group(&self, post: &Post, from_scratch: bool, with_bloom: bool) -> &w::BindGroup {
        match (from_scratch, with_bloom) {
            (false, false) => &self.from_frame,
            (false, true) => &self.ensure_bloom(post).frame_and_bloom,
            (true, false) => &self.ensure_scratch(post).from_scratch,
            (true, true) => self.scratch_and_bloom.get_or_init(|| {
                let scratch = self.ensure_scratch(post);
                let bloom = self.ensure_bloom(post);
                post.image_group(&self.device, &scratch.view, &bloom.bloom_a)
            }),
        }
    }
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
                visibility: w::ShaderStages::FRAGMENT | w::ShaderStages::COMPUTE,
                ty: w::BindingType::Buffer {
                    ty: w::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: w::BufferSize::new(size_of::<Settings>() as u64),
                },
                count: None,
            }],
        });
        let bloom_compute_layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("post bloom compute"),
            entries: &[
                w::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: w::ShaderStages::COMPUTE,
                    ty: w::BindingType::Texture {
                        sample_type: w::TextureSampleType::Float { filterable: true },
                        view_dimension: w::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                w::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: w::ShaderStages::COMPUTE,
                    ty: w::BindingType::Sampler(w::SamplerBindingType::Filtering),
                    count: None,
                },
                w::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: w::ShaderStages::COMPUTE,
                    ty: w::BindingType::StorageTexture {
                        access: w::StorageTextureAccess::WriteOnly,
                        format: FORMAT,
                        view_dimension: w::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("frame effects"),
            bind_group_layouts: &[&images, &settings],
            push_constant_ranges: &[],
        });
        let bloom_compute_pipeline_layout =
            device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
                label: Some("bloom compute"),
                bind_group_layouts: &[&bloom_compute_layout, &settings],
                push_constant_ranges: &[],
            });
        // SAFETY: post.wgsl is a static, trusted internal shader with bounded
        // textureLoad / textureSampleLevel / textureStore / workgroup array accesses
        // and fixed Settings uniform reads.
        let shader = unsafe {
            device.create_shader_module_trusted(
                w::include_wgsl!("post.wgsl"),
                w::ShaderRuntimeChecks::unchecked(),
            )
        };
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
        let compute_pipeline = |entry| {
            device.create_compute_pipeline(&w::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&bloom_compute_pipeline_layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache,
            })
        };
        let full_ring =
            std::array::from_fn(|_| create_uniform_slot(device, &settings, "full-frame parameters"));
        let sub_ring = (0..SUB_RING_INITIAL)
            .map(|_| create_uniform_slot(device, &settings, "post parameters"))
            .collect();
        Self {
            images,
            bloom_compute_layout,
            settings,
            full_ring,
            full_slot: 0,
            last_full_settings: None,
            sub_ring,
            sub_cursor: 0,
            sub_used_in_submission: 0,
            samples,
            sampler: device.create_sampler(&w::SamplerDescriptor {
                min_filter: w::FilterMode::Linear,
                mag_filter: w::FilterMode::Linear,
                ..Default::default()
            }),
            seed: pipeline("seed", FORMAT, samples),
            present: pipeline("present", output, 1),
            bloom_extract_hblur: compute_pipeline("cs_extract_hblur"),
            bloom_vblur: compute_pipeline("cs_vblur"),
            composite: pipeline("composite", FORMAT, 1),
            composite_present: pipeline("composite_present", output, 1),
        }
    }

    pub fn image_group(
        &self,
        device: &w::Device,
        source: &w::TextureView,
        glow: &w::TextureView,
    ) -> w::BindGroup {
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
    }

    fn bloom_compute_group(
        &self,
        device: &w::Device,
        source: &w::TextureView,
        dst: &w::TextureView,
    ) -> w::BindGroup {
        device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("bloom compute inputs"),
            layout: &self.bloom_compute_layout,
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: w::BindingResource::TextureView(source),
                },
                w::BindGroupEntry {
                    binding: 2,
                    resource: w::BindingResource::Sampler(&self.sampler),
                },
                w::BindGroupEntry {
                    binding: 3,
                    resource: w::BindingResource::TextureView(dst),
                },
            ],
        })
    }

    pub fn targets(&self, device: &w::Device, width: u32, height: u32) -> Targets {
        use w::TextureUsages as U;
        let frame = create_target_texture(
            device,
            "frame",
            [width, height],
            1,
            U::TEXTURE_BINDING | U::COPY_DST | U::COPY_SRC,
        );
        let color = frame.create_view(&Default::default());
        let msaa = (self.samples > 1).then(|| {
            create_target_texture(device, "MSAA scene", [width, height], self.samples, U::empty())
                .create_view(&Default::default())
        });
        let from_frame = self.image_group(device, &color, &color);
        Targets {
            device: device.clone(),
            size: [width, height],
            frame,
            color,
            msaa,
            from_frame,
            scratch: OnceLock::new(),
            bloom: OnceLock::new(),
            scratch_and_bloom: OnceLock::new(),
        }
    }

    pub fn full_settings(&self) -> &w::BindGroup {
        &self.full_ring[self.full_slot].group
    }

    pub fn begin_submission(&mut self) {
        self.sub_used_in_submission = 0;
    }

    pub fn update_full(&mut self, queue: &w::Queue, viewport: [u32; 4], effects: Effects) {
        let settings = Settings::new(viewport, effects);
        let raw: [u32; 12] = bytemuck::cast(settings);
        if self.last_full_settings == Some(raw) {
            return;
        }
        if self.last_full_settings.is_some() {
            self.full_slot = (self.full_slot + 1) % FULL_RING_LEN;
        }
        let slot = &mut self.full_ring[self.full_slot];
        if slot.last != Some(raw) {
            queue.write_buffer(&slot.buffer, 0, bytemuck::bytes_of(&settings));
            slot.last = Some(raw);
        }
        self.last_full_settings = Some(raw);
    }

    pub fn settings(
        &mut self,
        device: &w::Device,
        queue: &w::Queue,
        viewport: [u32; 4],
        effects: Effects,
    ) -> w::BindGroup {
        let settings = Settings::new(viewport, effects);
        let raw: [u32; 12] = bytemuck::cast(settings);
        let idx = if self.sub_used_in_submission >= self.sub_ring.len() {
            let slot = create_uniform_slot(device, &self.settings, "post parameters");
            self.sub_ring.push(slot);
            self.sub_ring.len() - 1
        } else {
            let idx = self.sub_cursor % self.sub_ring.len();
            self.sub_cursor = (idx + 1) % self.sub_ring.len();
            idx
        };
        self.sub_used_in_submission += 1;
        let slot = &mut self.sub_ring[idx];
        if slot.last != Some(raw) {
            queue.write_buffer(&slot.buffer, 0, bytemuck::bytes_of(&settings));
            slot.last = Some(raw);
        }
        slot.group.clone()
    }

    #[allow(dead_code)]
    pub fn seed(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        msaa: &w::TextureView,
        settings: &w::BindGroup,
    ) {
        self.seed_from(encoder, t, false, msaa, settings);
    }

    pub fn seed_from(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        from_scratch: bool,
        msaa: &w::TextureView,
        settings: &w::BindGroup,
    ) {
        draw(
            encoder,
            msaa,
            &self.seed,
            t.source_group(self, from_scratch),
            settings,
            None,
        );
    }

    pub fn present(&self, encoder: &mut w::CommandEncoder, t: &Targets, output: &w::TextureView) {
        self.present_from(encoder, t, false, output);
    }

    pub fn present_from_scratch(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        output: &w::TextureView,
    ) {
        self.present_from(encoder, t, true, output);
    }

    pub fn present_from(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        from_scratch: bool,
        output: &w::TextureView,
    ) {
        self.present_group(encoder, t.source_group(self, from_scratch), output);
    }

    pub fn present_group(
        &self,
        encoder: &mut w::CommandEncoder,
        images: &w::BindGroup,
        output: &w::TextureView,
    ) {
        draw(
            encoder,
            output,
            &self.present,
            images,
            self.full_settings(),
            None,
        );
    }

    pub fn encode_present(
        &self,
        pass: &mut w::RenderPass<'_>,
        t: &Targets,
        from_scratch: bool,
    ) {
        pass.set_pipeline(&self.present);
        pass.set_bind_group(0, t.source_group(self, from_scratch), &[]);
        pass.set_bind_group(1, self.full_settings(), &[]);
        pass.draw(0..3, 0..1);
    }

    pub fn bloom_passes(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        from_scratch: bool,
        viewport: [u32; 4],
        settings: &w::BindGroup,
    ) {
        let bloom = t.ensure_bloom(self);
        let extract_group = t.bloom_extract_group(self, from_scratch);
        let [qw, qh] = quarter_size(viewport);
        let mut pass = encoder.begin_compute_pass(&w::ComputePassDescriptor {
            label: Some("bloom compute"),
            timestamp_writes: None,
        });
        pass.set_bind_group(1, settings, &[]);

        pass.set_pipeline(&self.bloom_extract_hblur);
        pass.set_bind_group(0, extract_group, &[]);
        pass.dispatch_workgroups(qw.div_ceil(64), qh.div_ceil(4), 1);

        pass.set_pipeline(&self.bloom_vblur);
        pass.set_bind_group(0, &bloom.vblur_b_to_a, &[]);
        pass.dispatch_workgroups(qw.div_ceil(8), qh.div_ceil(32), 1);
    }

    pub fn encode_composite(
        &self,
        pass: &mut w::RenderPass<'_>,
        t: &Targets,
        from_scratch: bool,
        bloom: bool,
        settings: &w::BindGroup,
        area: Option<[u32; 4]>,
    ) {
        pass.set_pipeline(&self.composite);
        pass.set_bind_group(0, t.composite_group(self, from_scratch, bloom), &[]);
        pass.set_bind_group(1, settings, &[]);
        if let Some([x, y, w, h]) = area {
            pass.set_scissor_rect(x, y, w, h);
        }
        pass.draw(0..3, 0..1);
    }

    pub fn encode_composite_present(
        &self,
        pass: &mut w::RenderPass<'_>,
        t: &Targets,
        from_scratch: bool,
        bloom: bool,
    ) {
        pass.set_pipeline(&self.composite_present);
        pass.set_bind_group(0, t.composite_group(self, from_scratch, bloom), &[]);
        pass.set_bind_group(1, self.full_settings(), &[]);
        pass.draw(0..3, 0..1);
    }

    pub fn composite_into(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        from_scratch: bool,
        viewport: [u32; 4],
        settings: &w::BindGroup,
        bloom: bool,
    ) {
        if bloom {
            self.bloom_passes(encoder, t, from_scratch, viewport, settings);
        }
        let target = if from_scratch {
            &t.color
        } else {
            t.scratch_view(self)
        };
        draw(
            encoder,
            target,
            &self.composite,
            t.composite_group(self, from_scratch, bloom),
            settings,
            Some(viewport),
        );
    }

    pub fn composite_present(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        from_scratch: bool,
        bloom: bool,
        output: &w::TextureView,
    ) {
        draw(
            encoder,
            output,
            &self.composite_present,
            t.composite_group(self, from_scratch, bloom),
            self.full_settings(),
            None,
        );
    }

    #[allow(dead_code)]
    pub fn scene(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        viewport: [u32; 4],
        settings: &w::BindGroup,
        bloom: bool,
    ) {
        self.scene_on(encoder, t, false, viewport, settings, bloom);
    }

    pub fn scene_on(
        &self,
        encoder: &mut w::CommandEncoder,
        t: &Targets,
        from_scratch: bool,
        viewport: [u32; 4],
        settings: &w::BindGroup,
        bloom: bool,
    ) {
        self.composite_into(encoder, t, from_scratch, viewport, settings, bloom);
        let [x, y, width, height] = viewport;
        let origin = w::Origin3d { x, y, z: 0 };
        let scratch = &t.ensure_scratch(self).texture;
        let (src_tex, dst_tex) = if from_scratch {
            (&t.frame, scratch)
        } else {
            (scratch, &t.frame)
        };
        encoder.copy_texture_to_texture(
            w::TexelCopyTextureInfo {
                origin,
                ..src_tex.as_image_copy()
            },
            w::TexelCopyTextureInfo {
                origin,
                ..dst_tex.as_image_copy()
            },
            w::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}

fn create_bloom_texture(
    device: &w::Device,
    label: &str,
    [width, height]: [u32; 2],
) -> w::Texture {
    let mut usage = w::TextureUsages::STORAGE_BINDING | w::TextureUsages::TEXTURE_BINDING;
    if cfg!(test) {
        usage |= w::TextureUsages::COPY_SRC;
    }
    device.create_texture(&w::TextureDescriptor {
        label: Some(label),
        size: w::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: w::TextureDimension::D2,
        format: FORMAT,
        usage,
        view_formats: &[],
    })
}

fn create_target_texture(
    device: &w::Device,
    label: &str,
    [width, height]: [u32; 2],
    sample_count: u32,
    usage: w::TextureUsages,
) -> w::Texture {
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
        usage: w::TextureUsages::RENDER_ATTACHMENT | usage,
        view_formats: &[],
    })
}

fn create_uniform_slot(
    device: &w::Device,
    layout: &w::BindGroupLayout,
    label: &str,
) -> UniformSlot {
    let buffer = device.create_buffer(&w::BufferDescriptor {
        label: Some(label),
        size: size_of::<Settings>() as u64,
        usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let group = bind_settings(device, layout, &buffer);
    UniformSlot {
        buffer,
        group,
        last: None,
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
        let mut post = Post::new(&device, w::TextureFormat::Rgba8Unorm, 1);
        let t = post.targets(&device, 32, 12);
        // Lazy targets remain unallocated until actually requested.
        assert!(t.scratch.get().is_none());
        assert!(t.bloom.get().is_none());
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
        let mut render = |viewport, bloom, sharpen| {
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
            post.begin_submission();
            post.update_full(&queue, [0, 0, 32, 12], effects);
            let settings = post.settings(&device, &queue, viewport, effects);
            let mut encoder = device.create_command_encoder(&Default::default());
            post.scene(&mut encoder, &t, viewport, &settings, bloom > 0.);
            post.present(&mut encoder, &t, &output.create_view(&Default::default()));
            queue.submit([encoder.finish()]);
            crate::capture::read(&device, &queue, &output).unwrap()
        };
        let sharp = render([4, 2, 24, 8], 0., 0.35);
        assert!(t.scratch.get().is_some());
        assert!(t.bloom.get().is_none());
        assert!(sharp.get_pixel(8, 5)[0] < 64 && sharp.get_pixel(9, 5)[0] > 128);
        assert_eq!(sharp.get_pixel(4, 2)[0], 64);
        let glow = render([4, 2, 24, 8], 0.5, 0.);
        assert!(t.bloom.get().is_some());
        assert!(glow.get_pixel(15, 5)[0] > 128);
        assert_eq!(glow.get_pixel(3, 5)[0], 255);
        let tiny = render([4, 2, 1, 1], 1., 1.);
        assert_eq!(tiny.get_pixel(4, 2)[0], 64);
        assert_eq!(tiny.get_pixel(9, 5)[0], 128);
    }

    #[test]
    fn fused_composite_present_and_scratch_present_match_scene_present() {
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
        let mut post = Post::new(&device, w::TextureFormat::Rgba8Unorm, 1);
        let t_ref = post.targets(&device, 32, 12);
        let t_fused = post.targets(&device, 32, 12);
        let output = device.create_texture(&w::TextureDescriptor {
            label: Some("post parity readback"),
            size: t_ref.frame.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let pixels: Vec<[u16; 4]> = (0..32 * 12)
            .map(|i| {
                let x = i % 32;
                let value = if x < 10 {
                    0x3400 // 0.25
                } else if (16..20).contains(&x) {
                    0x4000 // 2.0
                } else {
                    0x3800 // 0.5
                };
                [value, value, value, 0x3c00]
            })
            .collect();
        let upload = |target: &Targets| {
            queue.write_texture(
                target.frame.as_image_copy(),
                bytemuck::cast_slice(&pixels),
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(32 * 8),
                    rows_per_image: None,
                },
                target.frame.size(),
            );
        };
        let full = [0, 0, 32, 12];
        let effects = Effects {
            gamma: 1.2,
            bloom: 0.35,
            sharpen: 0.4,
        };
        // Dirty check + ring rotation: first update uses slot 0, identical update keeps slot 0,
        // changed update rotates to slot 1.
        post.update_full(&queue, full, effects);
        assert_eq!(post.full_slot, 0);
        post.update_full(&queue, full, effects);
        assert_eq!(post.full_slot, 0);

        // Reference path: scene (composite + copy_texture_to_texture) + present.
        upload(&t_ref);
        let mut enc = device.create_command_encoder(&Default::default());
        post.scene(&mut enc, &t_ref, full, post.full_settings(), true);
        post.present(&mut enc, &t_ref, &output.create_view(&Default::default()));
        queue.submit([enc.finish()]);
        let img_ref = crate::capture::read(&device, &queue, &output).unwrap();

        // Fused path: bloom_passes + composite_present directly onto output (scratch stays None!).
        upload(&t_fused);
        let mut enc = device.create_command_encoder(&Default::default());
        post.bloom_passes(&mut enc, &t_fused, false, full, post.full_settings());
        post.composite_present(
            &mut enc,
            &t_fused,
            false,
            true,
            &output.create_view(&Default::default()),
        );
        queue.submit([enc.finish()]);
        assert!(t_fused.scratch.get().is_none());
        let img_fused = crate::capture::read(&device, &queue, &output).unwrap();

        // Scratch path: composite_into (no copy_texture_to_texture) + present_from_scratch.
        let mut enc = device.create_command_encoder(&Default::default());
        post.composite_into(&mut enc, &t_fused, false, full, post.full_settings(), true);
        post.present_from_scratch(&mut enc, &t_fused, &output.create_view(&Default::default()));
        queue.submit([enc.finish()]);
        assert!(t_fused.scratch.get().is_some());
        let img_scratch = crate::capture::read(&device, &queue, &output).unwrap();

        for (px, ((r, f), s)) in img_ref
            .as_raw()
            .iter()
            .zip(img_fused.as_raw())
            .zip(img_scratch.as_raw())
            .enumerate()
        {
            assert_eq!(
                r, s,
                "composite_into + present_from_scratch mismatch at byte {px}: ref={r} scratch={s}"
            );
            assert!(
                r.abs_diff(*f) <= 1,
                "fused composite_present mismatch at byte {px}: ref={r} fused={f}"
            );
        }

        // Changing effects rotates the 3-slot full_ring instead of clobbering slot 0.
        post.update_full(
            &queue,
            full,
            Effects {
                gamma: 1.5,
                ..effects
            },
        );
        assert_eq!(post.full_slot, 1);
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
        let mut post = Post::new(&device, w::TextureFormat::Rgba8Unorm, 4);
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
        post.seed(&mut encoder, &t, msaa_view, post.full_settings());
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

    fn f16_to_f32(bits: u16) -> f32 {
        let sign = u32::from(bits >> 15) << 31;
        let exp = u32::from((bits >> 10) & 0x1f);
        let frac = u32::from(bits & 0x3ff);
        let f = if exp == 0 {
            if frac == 0 {
                sign
            } else {
                let mut m = frac;
                let mut e = -14i32;
                while (m & 0x400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                sign | (((e + 127) as u32) << 23) | ((m & 0x3ff) << 13)
            }
        } else if exp == 0x1f {
            sign | (0xff << 23) | (frac << 13)
        } else {
            sign | ((exp + 112) << 23) | (frac << 13)
        };
        f32::from_bits(f)
    }

    fn read_rgba16f(device: &w::Device, queue: &w::Queue, texture: &w::Texture) -> Vec<[f32; 4]> {
        let (width, height) = (texture.width(), texture.height());
        let stride = (width * 8).next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&w::BufferDescriptor {
            label: Some("bloom f16 readback"),
            size: u64::from(stride) * u64::from(height),
            usage: w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            w::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(w::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device.poll(w::Maintain::Wait);
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range();
        let mut out = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            let row = &data[(y * stride) as usize..];
            for x in 0..width {
                let off = (x * 8) as usize;
                let px = std::array::from_fn(|c| {
                    let b = [row[off + c * 2], row[off + c * 2 + 1]];
                    f16_to_f32(u16::from_le_bytes(b))
                });
                out.push(px);
            }
        }
        out
    }

    fn binomial_reference(grid: &[f32], qw: usize, qh: usize) -> Vec<f32> {
        const W: [f32; 5] = [0.0625, 0.25, 0.375, 0.25, 0.0625];
        let mut h = vec![0.0f32; qw * qh];
        for y in 0..qh {
            for x in 0..qw {
                let mut sum = 0.0f32;
                for (k, &weight) in W.iter().enumerate() {
                    let sx = (x as isize + k as isize - 2).clamp(0, qw as isize - 1) as usize;
                    sum += grid[y * qw + sx] * weight;
                }
                h[y * qw + x] = sum;
            }
        }
        let mut v = vec![0.0f32; qw * qh];
        for y in 0..qh {
            for x in 0..qw {
                let mut sum = 0.0f32;
                for (k, &weight) in W.iter().enumerate() {
                    let sy = (y as isize + k as isize - 2).clamp(0, qh as isize - 1) as usize;
                    sum += h[sy * qw + x] * weight;
                }
                v[y * qw + x] = sum;
            }
        }
        v
    }

    #[test]
    fn compute_bloom_matches_exact_binomial_kernel_on_tiny_and_standard_viewports() {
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
        let mut post = Post::new(&device, w::TextureFormat::Rgba8Unorm, 1);
        let effects = Effects {
            gamma: 1.0,
            bloom: 0.5,
            sharpen: 0.0,
        };
        // Binary16 2.0 -> luma = 2.0, knee = 0.2, contribution = max(1.15, 0.1) = 1.15.
        const EXPECTED_HIGHLIGHT_2: f32 = 1.15;

        // 1. Tiny 1x1 and 3x3 viewports (including NaN/Inf input sanitization).
        for (w, h, pixels, expected_exact) in [
            (1u32, 1u32, vec![[0x4000u16, 0x4000, 0x4000, 0x3c00]], Some(EXPECTED_HIGHLIGHT_2)),
            (3u32, 3u32, vec![[0x4000u16, 0x4000, 0x4000, 0x3c00]; 9], Some(EXPECTED_HIGHLIGHT_2)),
            (
                3u32,
                3u32,
                vec![
                    [0x7e00u16, 0x7c00, 0xfc00, 0x3c00], // NaN, +Inf, -Inf
                    [0x4000, 0x4000, 0x4000, 0x3c00],
                    [0x3c00, 0x3c00, 0x3c00, 0x3c00],
                    [0x4000, 0x4000, 0x4000, 0x3c00],
                    [0x4000, 0x4000, 0x4000, 0x3c00],
                    [0x3800, 0x3800, 0x3800, 0x3c00],
                    [0x3800, 0x3800, 0x3800, 0x3c00],
                    [0x3800, 0x3800, 0x3800, 0x3c00],
                    [0x3800, 0x3800, 0x3800, 0x3c00],
                ],
                None,
            ),
        ] {
            let t = post.targets(&device, w, h);
            queue.write_texture(
                t.frame.as_image_copy(),
                bytemuck::cast_slice(&pixels),
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 8),
                    rows_per_image: None,
                },
                t.frame.size(),
            );
            let viewport = [0, 0, w, h];
            post.begin_submission();
            post.update_full(&queue, viewport, effects);
            let mut enc = device.create_command_encoder(&Default::default());
            post.bloom_passes(&mut enc, &t, false, viewport, post.full_settings());
            queue.submit([enc.finish()]);
            let bloom_tex = &t.bloom.get().expect("bloom allocated").bloom_a_tex;
            assert_eq!((bloom_tex.width(), bloom_tex.height()), (1, 1));
            let px = read_rgba16f(&device, &queue, bloom_tex)[0];
            for ch in px {
                assert!(ch.is_finite(), "non-finite bloom output on {w}x{h}: {px:?}");
                assert!(ch >= 0.0, "negative bloom output on {w}x{h}: {px:?}");
            }
            assert!((px[3] - 1.0).abs() <= 0.002);
            if let Some(exp) = expected_exact {
                for ch in &px[..3] {
                    assert!(
                        (*ch - exp).abs() <= 0.005,
                        "tiny {w}x{h} bloom mismatch: got {ch}, expected {exp}"
                    );
                }
            }
        }

        // 2. Standard 128x64 (quarter 32x16) AND multi-workgroup 260x136 (quarter 65x34)
        //    covering workgroup seams (63/64 horizontally, 31/32 vertically), corners,
        //    interior impulses, and both from_scratch=false and from_scratch=true.
        for (w, h, impulses, from_scratch) in [
            (128u32, 64u32, &[(0usize, 0usize), (10, 7), (31, 15)][..], false),
            (128u32, 64u32, &[(0usize, 0usize), (10, 7), (31, 15)][..], true),
            (
                260u32,
                136u32,
                &[(0usize, 0usize), (63, 31), (64, 32), (64, 33)][..],
                false,
            ),
        ] {
            let qw = (w / 4) as usize;
            let qh = (h / 4) as usize;
            let mut expected_extract = vec![0.0f32; qw * qh];
            for &(ix, iy) in impulses {
                expected_extract[iy * qw + ix] = EXPECTED_HIGHLIGHT_2;
            }
            let expected = binomial_reference(&expected_extract, qw, qh);
            let mut pixels = vec![[0u16; 4]; (w * h) as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let val = if expected_extract[(y / 4) * qw + (x / 4)] > 0.0 {
                        0x4000u16 // 2.0
                    } else {
                        0x0000u16 // 0.0
                    };
                    pixels[y * w as usize + x] = [val, val, val, 0x3c00];
                }
            }
            let t = post.targets(&device, w, h);
            let upload_tex = if from_scratch {
                &t.ensure_scratch(&post).texture
            } else {
                &t.frame
            };
            queue.write_texture(
                upload_tex.as_image_copy(),
                bytemuck::cast_slice(&pixels),
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 8),
                    rows_per_image: None,
                },
                upload_tex.size(),
            );
            let viewport = [0, 0, w, h];
            post.begin_submission();
            post.update_full(&queue, viewport, effects);
            let mut enc = device.create_command_encoder(&Default::default());
            post.bloom_passes(&mut enc, &t, from_scratch, viewport, post.full_settings());
            queue.submit([enc.finish()]);
            let bloom_tex = &t.bloom.get().expect("bloom allocated").bloom_a_tex;
            let actual = read_rgba16f(&device, &queue, bloom_tex);
            assert_eq!(actual.len(), qw * qh);
            for (idx, (&px, &exp)) in actual.iter().zip(&expected).enumerate() {
                let (qx, qy) = (idx % qw, idx / qw);
                for ch in px {
                    assert!(
                        ch.is_finite(),
                        "non-finite bloom at ({qx},{qy}) on {w}x{h} (scratch={from_scratch}): {px:?}"
                    );
                }
                assert!((px[3] - 1.0).abs() <= 0.002);
                for ch in &px[..3] {
                    assert!(
                        (*ch - exp).abs() <= 0.003,
                        "bloom mismatch at ({qx},{qy}) on {w}x{h} (scratch={from_scratch}): got {ch}, expected {exp}"
                    );
                }
            }
        }
    }
}
