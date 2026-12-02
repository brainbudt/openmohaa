use crate::{assets::Blend, platform::*};
use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use wgpu as w;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct Vertex {
    pub xy: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
    pub alpha_test: u32,
    pub foliage: [f32; 2],
}
pub struct Batch {
    pub group: w::BindGroup,
    pub blend: Blend,
    pub clip: [u32; 4],
    pub range: std::ops::Range<u32>,
}
#[derive(Clone)]
pub struct PictureGroups {
    pub world: w::BindGroup,
    pub ui: w::BindGroup,
}
pub struct PictureTexture {
    texture: w::Texture,
    pub groups: PictureGroups,
    pub bytes: usize,
}

pub struct Gpu {
    // Rust drops fields in declaration order. SDL's layer outlives the surface.
    surface: w::Surface<'static>,
    pub device: w::Device,
    pub queue: w::Queue,
    pipelines: HashMap<Blend, w::RenderPipeline>,
    ui_shader: w::ShaderModule,
    ui_layout: w::PipelineLayout,
    sampler: w::Sampler,
    clamp: w::Sampler,
    ui_sampler: w::Sampler,
    ui_clamp: w::Sampler,
    mipgen: crate::mipgen::MipGenerator,
    post: crate::post::Post,
    targets: crate::post::Targets,
    picture_layout: w::BindGroupLayout,
    pub world: crate::world_gpu::Pipelines,
    pub backend: String,
    vertex_buffer: Option<w::Buffer>,
    max_buffer_size: u64,
    config: w::SurfaceConfiguration,
    native: Window,
    pub logical: [i32; 2],
    pub adapter_name: String,
    unsynced_mode: w::PresentMode,
}
fn unsynced_present_mode(supported: &[w::PresentMode]) -> w::PresentMode {
    use w::PresentMode::{Fifo, Immediate, Mailbox};
    [Immediate, Mailbox]
        .into_iter()
        .find(|mode| supported.contains(mode))
        .unwrap_or(Fifo)
}

// Clamp the final growth step on devices with a non-power-of-two buffer limit.
fn vertex_capacity(current: u64, required: u64, limit: u64) -> Option<u64> {
    if required <= current {
        Some(current)
    } else if required <= limit {
        Some(
            required
                .checked_next_power_of_two()
                .unwrap_or(limit)
                .min(limit),
        )
    } else {
        None
    }
}

/// Exact RGBA8 GPU byte footprint across all `mip_levels` of a 2D texture.
pub fn texture_bytes(width: u32, height: u32, mip_levels: u32) -> usize {
    if width == 0 || height == 0 || mip_levels == 0 {
        return 0;
    }
    let mut total = 0usize;
    let mut w = width;
    let mut h = height;
    for _ in 0..mip_levels {
        total = total.saturating_add((w as usize).saturating_mul(h as usize).saturating_mul(4));
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    total
}

impl Gpu {
    pub fn new(
        width: i32,
        height: i32,
        fullscreen: bool,
        resizable: bool,
        vsync: bool,
        samples: u32,
        anisotropy: u16,
    ) -> Result<Self, String> {
        let native = Window::new(width, height, fullscreen, resizable)?;
        let instance = w::Instance::new(&w::InstanceDescriptor {
            backends: BACKEND,
            ..Default::default()
        });
        let surface = native.surface(&instance)?;
        let adapter = pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .ok_or("no compatible GPU adapter")?;
        let (device, queue) = pollster::block_on(adapter.request_device(
            &w::DeviceDescriptor {
                required_limits: w::Limits::default().using_resolution(adapter.limits()),
                required_features: adapter.features() & w::Features::DEPTH32FLOAT_STENCIL8,
                ..Default::default()
            },
            None,
        ))
        .map_err(|e| e.to_string())?;
        let samples = if samples > 1
            && adapter
                .get_texture_format_features(crate::post::FORMAT)
                .flags
                .sample_count_supported(samples)
        {
            samples
        } else {
            1
        };
        let (logical, [dw, dh]) = native.sizes();
        crate::log(&format!(
            "wgpu: {}x{} window, {dw}x{dh} drawable, {samples}x MSAA\n",
            logical[0], logical[1]
        ));
        let max_dim = device.limits().max_texture_dimension_2d;
        let width = dw.max(1);
        let height = dh.max(1);
        if width > max_dim || height > max_dim {
            return Err("GPU drawable exceeds device texture limit".into());
        }
        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or("no presentation format")?;
        config.desired_maximum_frame_latency = 1;
        let capabilities = surface.get_capabilities(&adapter);
        config.usage |= capabilities.usages & w::TextureUsages::COPY_SRC;
        let unsynced_mode = unsynced_present_mode(&capabilities.present_modes);
        config.present_mode = if vsync {
            w::PresentMode::Fifo
        } else {
            unsynced_mode
        };
        // Match the original UI's byte-space texture and color modulation.
        config.format = [
            w::TextureFormat::Bgra8Unorm,
            w::TextureFormat::Rgba8Unorm,
            w::TextureFormat::Bgra8UnormSrgb,
            w::TextureFormat::Rgba8UnormSrgb,
        ]
        .into_iter()
        .find(|fmt| capabilities.formats.contains(fmt))
        .ok_or("presentation requires an 8-bit RGBA or BGRA surface")?;
        surface.configure(&device, &config);
        let shader = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("UI"),
            source: w::ShaderSource::Wgsl(
                concat!(include_str!("alpha.wgsl"), include_str!("ui.wgsl")).into(),
            ),
        });
        let picture_layout = crate::world_gpu::picture_layout(&device);
        let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("UI layout"),
            bind_group_layouts: &[&picture_layout],
            push_constant_ranges: &[],
        });
        let world = crate::world_gpu::Pipelines::new(
            &device,
            &queue,
            crate::post::FORMAT,
            &picture_layout,
            samples,
        );
        let mipgen = crate::mipgen::MipGenerator::new(&device);
        let post = crate::post::Post::new(&device, config.format, samples);
        let targets = post.targets(&device, width, height);
        let filtering = |address, anisotropy_clamp| {
            device.create_sampler(&w::SamplerDescriptor {
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: w::FilterMode::Linear,
                min_filter: w::FilterMode::Linear,
                mipmap_filter: w::FilterMode::Linear,
                anisotropy_clamp,
                ..Default::default()
            })
        };
        let sampler = filtering(w::AddressMode::Repeat, anisotropy);
        let clamp = filtering(w::AddressMode::ClampToEdge, anisotropy);
        let ui_sampler = filtering(w::AddressMode::Repeat, 1);
        let ui_clamp = filtering(w::AddressMode::ClampToEdge, 1);
        let max_buffer_size = device.limits().max_buffer_size;
        Ok(Self {
            surface,
            device,
            queue,
            pipelines: HashMap::new(),
            ui_shader: shader,
            ui_layout: layout,
            sampler,
            clamp,
            ui_sampler,
            ui_clamp,
            mipgen,
            post,
            targets,
            picture_layout,
            world,
            backend: format!("{:?}", adapter.get_info().backend),
            vertex_buffer: None,
            max_buffer_size,
            config,
            native,
            logical,
            adapter_name: adapter.get_info().name,
            unsynced_mode,
        })
    }
    fn ui_pipeline(
        device: &w::Device,
        layout: &w::PipelineLayout,
        shader: &w::ShaderModule,
        format: w::TextureFormat,
        blend: Blend,
    ) -> w::RenderPipeline {
        device.create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some("UI quads"),
                layout: Some(layout),
                vertex: w::VertexState {
                    module: shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[w::VertexBufferLayout {
                        array_stride: size_of::<Vertex>() as u64,
                        step_mode: w::VertexStepMode::Vertex,
                        attributes: &w::vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x4,3=>Uint32,4=>Float32x2],
                    }],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(w::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(w::ColorTargetState {
                        format,
                        blend: blend.state(),
                        write_mask: w::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
    }
    pub fn window(&self) -> *mut c_void {
        self.native.window
    }
    pub fn fullscreen(&self) -> bool {
        unsafe { renderer_fullscreen(self.window()) != 0 }
    }
    pub fn set_fullscreen(&self, enabled: bool) -> Result<(), String> {
        unsafe {
            if renderer_set_fullscreen(self.window(), enabled.into()) != 0 {
                let err = renderer_error();
                let msg = if err.is_null() {
                    "SDL fullscreen switch failed".to_string()
                } else {
                    CStr::from_ptr(err).to_string_lossy().into_owned()
                };
                return Err(msg);
            }
        }
        Ok(())
    }
    pub fn set_vsync(&mut self, enabled: bool) {
        let mode = if enabled {
            w::PresentMode::Fifo
        } else {
            self.unsynced_mode
        };
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.device, &self.config);
        }
    }
    pub fn max_texture(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }
    pub fn capture_target(&self) -> w::Texture {
        self.device.create_texture(&w::TextureDescriptor {
            label: Some("screenshot framebuffer"),
            size: w::Extent3d {
                width: self.config.width,
                height: self.config.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: self.config.format,
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }
    pub fn drawable(&self) -> [u32; 2] {
        [self.config.width, self.config.height]
    }
    pub fn resize(&mut self) -> bool {
        let (logical, [w, h]) = self.native.sizes();
        if logical.contains(&0)
            || w == 0
            || h == 0
            || w > self.max_texture()
            || h > self.max_texture()
        {
            return false;
        }
        // The engine keeps its registered logical dimensions until vid_restart.
        if self.drawable() != [w, h] {
            self.config.width = w;
            self.config.height = h;
            self.targets = self.post.targets(&self.device, w, h);
            self.surface.configure(&self.device, &self.config);
        }
        true
    }
    pub fn valid_picture(&self, wid: u32, ht: u32, data: &[u8]) -> bool {
        wid > 0
            && ht > 0
            && wid <= self.max_texture()
            && ht <= self.max_texture()
            && (wid as usize)
                .checked_mul(ht as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                == Some(data.len())
    }
    pub fn create_picture(&self, wid: u32, ht: u32, clamp: bool) -> PictureTexture {
        self.picture(wid, ht, clamp, 1)
    }
    pub fn material_picture(&self, wid: u32, ht: u32, clamp: bool) -> PictureTexture {
        let max_dim = wid.max(ht).max(1);
        self.picture(wid, ht, clamp, max_dim.ilog2() + 1)
    }
    fn picture(&self, wid: u32, ht: u32, clamp: bool, mip_levels: u32) -> PictureTexture {
        let limit = self.max_texture().max(1);
        let wid = wid.clamp(1, limit);
        let ht = ht.clamp(1, limit);
        let max_mips = wid.max(ht).ilog2() + 1;
        let mip_levels = mip_levels.clamp(1, max_mips);
        let size = w::Extent3d {
            width: wid,
            height: ht,
            depth_or_array_layers: 1,
        };
        let mut usage = w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST;
        if mip_levels > 1 {
            usage |= w::TextureUsages::RENDER_ATTACHMENT;
        }
        let t = self.device.create_texture(&w::TextureDescriptor {
            label: Some("UI picture"),
            size,
            mip_level_count: mip_levels,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        });
        let view = t.create_view(&Default::default());
        let group = |sampler| {
            self.device.create_bind_group(&w::BindGroupDescriptor {
                label: None,
                layout: &self.picture_layout,
                entries: &[
                    w::BindGroupEntry {
                        binding: 0,
                        resource: w::BindingResource::TextureView(&view),
                    },
                    w::BindGroupEntry {
                        binding: 1,
                        resource: w::BindingResource::Sampler(sampler),
                    },
                ],
            })
        };
        PictureTexture {
            texture: t,
            groups: PictureGroups {
                world: group(if clamp { &self.clamp } else { &self.sampler }),
                ui: group(if clamp {
                    &self.ui_clamp
                } else {
                    &self.ui_sampler
                }),
            },
            bytes: texture_bytes(wid, ht, mip_levels),
        }
    }
    pub fn write_picture(&self, picture: &PictureTexture, data: &[u8]) {
        let width = picture.texture.width();
        let height = picture.texture.height();
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        if expected != Some(data.len()) {
            return;
        }
        self.queue.write_texture(
            picture.texture.as_image_copy(),
            data,
            w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: None,
            },
            picture.texture.size(),
        );
        if picture.texture.mip_level_count() > 1 {
            let transparent = crate::mipgen::has_transparency(data);
            let mut encoder = self.device.create_command_encoder(&Default::default());
            self.mipgen
                .generate(&self.device, &mut encoder, &picture.texture, transparent);
            self.queue.submit([encoder.finish()]);
        }
    }
    pub fn acquire_frame(&self) -> Result<w::SurfaceTexture, w::SurfaceError> {
        match self.surface.get_current_texture() {
            Err(w::SurfaceError::Outdated | w::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.config);
                self.surface.get_current_texture()
            }
            other => other,
        }
    }
    pub fn copy_presented_frame(&self, view: &w::TextureView) {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.post.present(&mut encoder, &self.targets, view);
        self.queue.submit([encoder.finish()]);
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub fn capture_video_frame(
        &self,
        width: i32,
        height: i32,
        capture_buf: &mut [u8],
        encode_buf: &mut [u8],
        motion_jpeg: bool,
    ) -> Result<usize, String> {
        if width <= 0 || height <= 0 {
            return Err("invalid video frame dimensions".into());
        }
        let target = self.capture_target();
        self.copy_presented_frame(&target.create_view(&Default::default()));
        crate::capture::read_video_frame(
            &self.device,
            &self.queue,
            &target,
            width,
            height,
            capture_buf,
            encode_buf,
            motion_jpeg,
        )
    }

    pub(crate) fn draw_to(
        &mut self,
        view: &w::TextureView,
        vertices: &[Vertex],
        batches: &[Batch],
        scenes: &[(usize, crate::world_gpu::Scene)],
        effects: crate::post::Effects,
    ) -> Result<(), w::SurfaceError> {
        for batch in batches {
            self.pipelines.entry(batch.blend).or_insert_with(|| {
                Self::ui_pipeline(
                    &self.device,
                    &self.ui_layout,
                    &self.ui_shader,
                    crate::post::FORMAT,
                    batch.blend,
                )
            });
        }
        let bytes: &[u8] = bytemuck::cast_slice(vertices);
        let used = bytes.len() as u64;
        let current = self.vertex_buffer.as_ref().map_or(0, w::Buffer::size);
        let size = vertex_capacity(current, used, self.max_buffer_size)
            .ok_or(w::SurfaceError::OutOfMemory)?;
        if size > current {
            self.vertex_buffer = Some(self.device.create_buffer(&w::BufferDescriptor {
                label: Some("UI vertices"),
                size,
                usage: w::BufferUsages::VERTEX | w::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.vertex_buffer.as_ref().filter(|_| used != 0);
        if let Some(buffer) = buffer {
            // This write follows the previous frame's submission on the same queue.
            self.queue.write_buffer(buffer, 0, bytes);
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let draw_ui = |encoder: &mut w::CommandEncoder, segment: &[Batch], previous| {
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("UI"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: &self.targets.color,
                    resolve_target: None,
                    ops: w::Operations {
                        load: crate::world_gpu::color_load(previous),
                        store: w::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let Some(buffer) = buffer {
                pass.set_vertex_buffer(0, buffer.slice(..used));
                for batch in segment {
                    let Some(pipeline) = self.pipelines.get(&batch.blend) else {
                        continue;
                    };
                    pass.set_pipeline(pipeline);
                    let [x, y, w, h] = batch.clip;
                    pass.set_scissor_rect(x, y, w, h);
                    pass.set_bind_group(0, &batch.group, &[]);
                    pass.draw(batch.range.clone(), 0..1);
                }
            }
        };
        let size = self.drawable();
        let full = [0, 0, size[0], size[1]];
        self.post.update_full(&self.queue, full, effects);
        let mut start = 0;
        let mut previous = false;
        let mut wrote_rt = false;
        self.world.begin_submission();
        for (end, scene) in scenes {
            if let Some(rt) = &scene.rt {
                if wrote_rt {
                    // Queue writes precede a submission. Seal the prior camera/portal
                    // before replacing its uniform in the same map buffer.
                    self.queue.submit([encoder.finish()]);
                    self.world.begin_submission();
                    encoder = self.device.create_command_encoder(&Default::default());
                }
                self.queue
                    .write_buffer(&rt.uniform_buf, 0, bytemuck::bytes_of(&scene.rt_uniform));
                wrote_rt = true;
            }
            let end = (*end).min(batches.len());
            if start < end {
                draw_ui(&mut encoder, &batches[start..end], previous);
                previous = true;
            }
            let target = if let Some(msaa) = &self.targets.msaa {
                if previous {
                    self.post
                        .seed(&mut encoder, &self.targets, msaa, &self.post.full_settings);
                }
                (msaa, Some(&self.targets.color))
            } else {
                (&self.targets.color, None)
            };
            self.world.encode(
                (&self.device, &self.queue),
                &mut encoder,
                target,
                size,
                scene,
                previous,
            );
            // A portal sky and its foreground are one image for bloom and CAS.
            if !scene.portal_background && (effects.bloom > 0. || effects.sharpen > 0.) {
                let local;
                let params = if scene.viewport == full {
                    &self.post.full_settings
                } else {
                    local = self.post.settings(&self.device, scene.viewport, effects);
                    &local
                };
                self.post.scene(
                    &mut encoder,
                    &self.targets,
                    scene.viewport,
                    params,
                    effects.bloom > 0.,
                );
            }
            previous = true;
            start = end.max(start);
        }
        if start < batches.len() || !previous {
            draw_ui(&mut encoder, &batches[start..], previous);
        }
        self.post.present(&mut encoder, &self.targets, view);
        self.queue.submit([encoder.finish()]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use w::PresentMode::{Fifo, Immediate, Mailbox};

    // Reference CPU alpha-weighted mip downsample kept for unit-test coverage.
    fn alpha_mip(src: &image::RgbaImage, width: u32, height: u32) -> image::RgbaImage {
        let (sw, sh) = src.dimensions();
        image::RgbaImage::from_fn(width, height, |x, y| {
            let (left, right) = (x * sw, (x + 1) * sw);
            let (top, bottom) = (y * sh, (y + 1) * sh);
            let mut weighted = [0u64; 3];
            let mut plain = [0u64; 3];
            let mut alpha = 0u64;
            let area = u64::from(sw) * u64::from(sh);
            for sy in top / height..bottom.div_ceil(height) {
                let dy = bottom.min((sy + 1) * height) - top.max(sy * height);
                for sx in left / width..right.div_ceil(width) {
                    let dx = right.min((sx + 1) * width) - left.max(sx * width);
                    let coverage = u64::from(dx) * u64::from(dy);
                    let pixel = src.get_pixel(sx, sy);
                    let opacity = coverage * u64::from(pixel[3]);
                    alpha += opacity;
                    for c in 0..3 {
                        weighted[c] += opacity * u64::from(pixel[c]);
                        plain[c] += coverage * u64::from(pixel[c]);
                    }
                }
            }
            let (rgb, divisor) = if alpha == 0 {
                (plain, area)
            } else {
                (weighted, alpha)
            };
            let [r, g, b] = rgb.map(|sum| ((sum + divisor / 2) / divisor) as u8);
            image::Rgba([r, g, b, ((alpha + area / 2) / area) as u8])
        })
    }

    #[test]
    fn texture_bytes_sums_full_mip_chain_for_even_and_odd_sizes() {
        assert_eq!(texture_bytes(0, 16, 1), 0);
        assert_eq!(texture_bytes(16, 0, 1), 0);
        assert_eq!(texture_bytes(16, 16, 0), 0);
        assert_eq!(texture_bytes(1, 1, 1), 4);
        assert_eq!(texture_bytes(4, 4, 1), 64);
        // 4x4 (64) + 2x2 (16) + 1x1 (4) = 84
        assert_eq!(texture_bytes(4, 4, 3), 84);
        // 4x2 (32) + 2x1 (8) + 1x1 (4) = 44
        assert_eq!(texture_bytes(4, 2, 3), 44);
        // 3x1 (12) + 1x1 (4) = 16
        assert_eq!(texture_bytes(3, 1, 2), 16);
    }

    #[test]
    fn transparent_mips_keep_covered_color_and_average_alpha() {
        let src = image::RgbaImage::from_raw(2, 1, vec![0, 0, 0, 0, 255, 255, 255, 255]).unwrap();
        assert_eq!(
            alpha_mip(&src, 1, 1).get_pixel(0, 0).0,
            [255, 255, 255, 128]
        );
        let src =
            image::RgbaImage::from_raw(3, 1, vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0]).unwrap();
        assert_eq!(alpha_mip(&src, 1, 1).get_pixel(0, 0).0, [0, 85, 0, 0]);
    }

    #[test]
    fn vertex_capacity_reuses_storage_and_caps_final_growth() {
        let limit = 1536;
        assert_eq!(vertex_capacity(0, 0, limit), Some(0));
        assert_eq!(vertex_capacity(0, 192, limit), Some(256));
        for used in [0, 192, 256] {
            assert_eq!(vertex_capacity(256, used, limit), Some(256));
        }
        assert_eq!(vertex_capacity(256, 288, limit), Some(512));
        assert_eq!(vertex_capacity(512, 1504, limit), Some(limit));
        assert_eq!(vertex_capacity(limit, limit + 32, limit), None);
    }

    #[test]
    fn unsynced_mode_uses_the_best_supported_option() {
        assert_eq!(
            unsynced_present_mode(&[Fifo, Mailbox, Immediate]),
            Immediate
        );
        assert_eq!(unsynced_present_mode(&[Fifo, Mailbox]), Mailbox);
        assert_eq!(unsynced_present_mode(&[Fifo]), Fifo);
    }
}
