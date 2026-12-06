use crate::{assets::Blend, platform::*};
use bytemuck::{Pod, Zeroable};
use std::{
    collections::HashMap,
    ffi::{CStr, c_void},
    path::PathBuf,
    ptr,
};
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

enum Output {
    // Rust drops fields in declaration order. SDL's layer outlives the surface.
    Surface {
        surface: w::Surface<'static>,
        config: w::SurfaceConfiguration,
        native: Window,
        unsynced_mode: w::PresentMode,
    },
    Offscreen {
        texture: w::Texture,
        view: w::TextureView,
        format: w::TextureFormat,
        size: [u32; 2],
        last_submission: Option<w::SubmissionIndex>,
    },
}

#[derive(Default)]
struct TextureUploadBatch {
    active: bool,
    pending: Vec<(w::Texture, bool)>,
}

fn pipeline_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("openmohaa").join("wgpu-pipelines"));
    }
    #[cfg(target_os = "windows")]
    if let Some(dir) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("openmohaa").join("wgpu-pipelines"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(
            PathBuf::from(home)
                .join(".cache")
                .join("openmohaa")
                .join("wgpu-pipelines"),
        );
    }
    None
}

struct PipelineCacheStore {
    cache: w::PipelineCache,
    path: PathBuf,
}

impl PipelineCacheStore {
    fn load(device: &w::Device, adapter_info: &w::AdapterInfo) -> Option<Self> {
        if !device.features().contains(w::Features::PIPELINE_CACHE) {
            return None;
        }
        let key = w::util::pipeline_cache_key(adapter_info)?;
        let dir = pipeline_cache_dir()?;
        let path = dir.join(format!("{key}.bin"));
        let initial = std::fs::read(&path).ok();
        // SAFETY: data was produced by PipelineCache::get_data for this adapter key,
        // and fallback=true instructs wgpu/the driver to ignore incompatible blobs safely.
        let cache = unsafe {
            device.create_pipeline_cache(&w::PipelineCacheDescriptor {
                label: Some("wgpu pipeline cache"),
                data: initial.as_deref(),
                fallback: true,
            })
        };
        Some(Self { cache, path })
    }
}

impl Drop for PipelineCacheStore {
    fn drop(&mut self) {
        let Some(data) = self.cache.get_data() else {
            return;
        };
        if data.is_empty() {
            return;
        }
        let Some(parent) = self.path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let mut tmp_name = self.path.as_os_str().to_owned();
        tmp_name.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp_name);
        if std::fs::write(&tmp, &data).is_ok() {
            if std::fs::rename(&tmp, &self.path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

pub struct Gpu {
    // Rust drops fields in declaration order:
    // 1. output (Surface drops before native Window; Offscreen drops before device)
    // 2. world (joins background prewarm workers before persisting pipeline_cache)
    // 3. pipeline_cache (saves cache data while device is still alive)
    output: Output,
    pub world: crate::world_gpu::Pipelines,
    pipeline_cache: Option<PipelineCacheStore>,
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
    upload_batch: TextureUploadBatch,
    post: crate::post::Post,
    targets: crate::post::Targets,
    picture_layout: w::BindGroupLayout,
    pub backend: String,
    vertex_buffer: Option<w::Buffer>,
    max_buffer_size: u64,
    pub logical: [i32; 2],
    pub adapter_name: String,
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
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        width: i32,
        height: i32,
        fullscreen: bool,
        resizable: bool,
        vsync: bool,
        samples: u32,
        anisotropy: u16,
        headless: bool,
    ) -> Result<Self, String> {
        let instance = w::Instance::new(&w::InstanceDescriptor {
            backends: BACKEND,
            ..Default::default()
        });
        let wanted_features = w::Features::DEPTH32FLOAT_STENCIL8 | w::Features::PIPELINE_CACHE;
        let (adapter, device, queue, output, logical, [dw, dh], format, samples) = if headless {
            let adapter = pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions {
                compatible_surface: None,
                ..Default::default()
            }))
            .ok_or("no compatible GPU adapter")?;
            let (device, queue) = pollster::block_on(adapter.request_device(
                &w::DeviceDescriptor {
                    required_limits: w::Limits::default().using_resolution(adapter.limits()),
                    required_features: adapter.features() & wanted_features,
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
            let logical = [
                if width > 0 { width } else { 1280 },
                if height > 0 { height } else { 720 },
            ];
            let dw = logical[0] as u32;
            let dh = logical[1] as u32;
            crate::log(&format!(
                "wgpu: {dw}x{dh} offscreen (headless), {samples}x MSAA\n"
            ));
            let max_dim = device.limits().max_texture_dimension_2d;
            if dw > max_dim || dh > max_dim {
                return Err("GPU drawable exceeds device texture limit".into());
            }
            let format = w::TextureFormat::Bgra8Unorm;
            let texture = device.create_texture(&w::TextureDescriptor {
                label: Some("offscreen framebuffer"),
                size: w::Extent3d {
                    width: dw,
                    height: dh,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format,
                usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let output = Output::Offscreen {
                texture,
                view,
                format,
                size: [dw, dh],
                last_submission: None,
            };
            (
                adapter,
                device,
                queue,
                output,
                logical,
                [dw, dh],
                format,
                samples,
            )
        } else {
            let native = Window::new(width, height, fullscreen, resizable)?;
            let surface = native.surface(&instance)?;
            let adapter = pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
            .ok_or("no compatible GPU adapter")?;
            let (device, queue) = pollster::block_on(adapter.request_device(
                &w::DeviceDescriptor {
                    required_limits: w::Limits::default().using_resolution(adapter.limits()),
                    required_features: adapter.features() & wanted_features,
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
            let dw = dw.max(1);
            let dh = dh.max(1);
            if dw > max_dim || dh > max_dim {
                return Err("GPU drawable exceeds device texture limit".into());
            }
            let mut config = surface
                .get_default_config(&adapter, dw, dh)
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
            let format = config.format;
            surface.configure(&device, &config);
            let output = Output::Surface {
                surface,
                config,
                native,
                unsynced_mode,
            };
            (
                adapter,
                device,
                queue,
                output,
                logical,
                [dw, dh],
                format,
                samples,
            )
        };
        let adapter_info = adapter.get_info();
        let pipeline_cache = PipelineCacheStore::load(&device, &adapter_info);
        let cache_ref = pipeline_cache.as_ref().map(|c| &c.cache);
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
        let world = crate::world_gpu::Pipelines::new_with_cache(
            &device,
            &queue,
            crate::post::FORMAT,
            &picture_layout,
            samples,
            cache_ref.cloned(),
        );
        let mipgen = crate::mipgen::MipGenerator::new_with_cache(&device, cache_ref);
        let post = crate::post::Post::new_with_cache(&device, format, samples, cache_ref);
        let targets = post.targets(&device, dw, dh);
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
            output,
            world,
            pipeline_cache,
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
            upload_batch: TextureUploadBatch::default(),
            post,
            targets,
            picture_layout,
            backend: format!("{:?}", adapter_info.backend),
            vertex_buffer: None,
            max_buffer_size,
            logical,
            adapter_name: adapter_info.name,
        })
    }
    fn ui_pipeline(
        device: &w::Device,
        layout: &w::PipelineLayout,
        shader: &w::ShaderModule,
        format: w::TextureFormat,
        blend: Blend,
        cache: Option<&w::PipelineCache>,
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
                cache,
            })
    }
    pub fn window(&self) -> *mut c_void {
        match &self.output {
            Output::Surface { native, .. } => native.window,
            Output::Offscreen { .. } => ptr::null_mut(),
        }
    }
    pub fn is_offscreen(&self) -> bool {
        matches!(self.output, Output::Offscreen { .. })
    }
    pub fn fullscreen(&self) -> bool {
        match &self.output {
            Output::Surface { native, .. } => unsafe { renderer_fullscreen(native.window) != 0 },
            Output::Offscreen { .. } => false,
        }
    }
    pub fn set_fullscreen(&self, enabled: bool) -> Result<(), String> {
        let Output::Surface { native, .. } = &self.output else {
            return Ok(());
        };
        unsafe {
            if renderer_set_fullscreen(native.window, enabled.into()) != 0 {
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
        let Output::Surface {
            surface,
            config,
            unsynced_mode,
            ..
        } = &mut self.output
        else {
            return;
        };
        let mode = if enabled {
            w::PresentMode::Fifo
        } else {
            *unsynced_mode
        };
        if config.present_mode != mode {
            config.present_mode = mode;
            surface.configure(&self.device, config);
        }
    }
    pub fn max_texture(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }
    pub fn format(&self) -> w::TextureFormat {
        match &self.output {
            Output::Surface { config, .. } => config.format,
            Output::Offscreen { format, .. } => *format,
        }
    }
    pub fn capture_target(&self) -> w::Texture {
        let [width, height] = self.drawable();
        self.device.create_texture(&w::TextureDescriptor {
            label: Some("screenshot framebuffer"),
            size: w::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: self.format(),
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }
    pub fn drawable(&self) -> [u32; 2] {
        match &self.output {
            Output::Surface { config, .. } => [config.width, config.height],
            Output::Offscreen { size, .. } => *size,
        }
    }
    pub fn resize(&mut self) -> bool {
        let max_tex = self.max_texture();
        match &mut self.output {
            Output::Offscreen { size, .. } => {
                size[0] > 0 && size[1] > 0 && size[0] <= max_tex && size[1] <= max_tex
            }
            Output::Surface {
                surface,
                config,
                native,
                ..
            } => {
                let (logical, [w, h]) = native.sizes();
                if logical.contains(&0) || w == 0 || h == 0 || w > max_tex || h > max_tex {
                    return false;
                }
                // The engine keeps its registered logical dimensions until vid_restart.
                if [config.width, config.height] != [w, h] {
                    config.width = w;
                    config.height = h;
                    self.targets = self.post.targets(&self.device, w, h);
                    surface.configure(&self.device, config);
                }
                true
            }
        }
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
    pub fn material_picture(&self, wid: u32, ht: u32, clamp: bool) -> PictureTexture {
        let max_dim = wid.max(ht).max(1);
        self.picture(wid, ht, clamp, max_dim.ilog2() + 1, true)
    }
    pub fn picture_precomputed_mips(
        &self,
        wid: u32,
        ht: u32,
        clamp: bool,
        mip_levels: u32,
    ) -> PictureTexture {
        self.picture(wid, ht, clamp, mip_levels, false)
    }
    pub fn create_picture(&self, wid: u32, ht: u32, clamp: bool) -> PictureTexture {
        self.picture(wid, ht, clamp, 1, false)
    }
    fn picture(
        &self,
        wid: u32,
        ht: u32,
        clamp: bool,
        mip_levels: u32,
        gpu_mipgen: bool,
    ) -> PictureTexture {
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
        if gpu_mipgen && mip_levels > 1 {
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
    pub fn begin_upload_batch(&mut self) {
        self.upload_batch.active = true;
    }
    pub fn is_upload_batch_active(&self) -> bool {
        self.upload_batch.active
    }
    pub fn flush_upload_batch(&mut self) -> usize {
        if self.upload_batch.pending.is_empty() {
            return 0;
        }
        let pending = std::mem::take(&mut self.upload_batch.pending);
        let count = pending.len();
        let mut encoder = self
            .device
            .create_command_encoder(&w::CommandEncoderDescriptor {
                label: Some("batched mipgen"),
            });
        for (texture, transparent) in pending {
            self.mipgen
                .generate(&self.device, &mut encoder, &texture, transparent);
        }
        self.queue.submit([encoder.finish()]);
        count
    }
    pub fn end_upload_batch(&mut self) {
        self.upload_batch.active = false;
        self.flush_upload_batch();
    }
    pub fn clear_upload_batch(&mut self) {
        self.upload_batch.active = false;
        self.upload_batch.pending.clear();
    }
    /// Upload all precomputed RGBA8 mip levels directly via `queue.write_texture`
    /// without scheduling any GPU mipgen render passes.
    pub fn write_picture_mip_chain(
        &self,
        picture: &PictureTexture,
        mip_data: &[u8],
        mip_offsets: &[u32],
    ) {
        let levels = picture.texture.mip_level_count();
        if mip_offsets.len() != levels as usize + 1 {
            return;
        }
        let width = picture.texture.width();
        let height = picture.texture.height();
        for level in 0..levels {
            let lw = (width >> level).max(1);
            let lh = (height >> level).max(1);
            let start = mip_offsets[level as usize] as usize;
            let end = mip_offsets[level as usize + 1] as usize;
            let Some(expected) = (lw as usize)
                .checked_mul(lh as usize)
                .and_then(|p| p.checked_mul(4))
            else {
                return;
            };
            if end > mip_data.len() || end.saturating_sub(start) != expected {
                return;
            }
            self.queue.write_texture(
                w::TexelCopyTextureInfo {
                    mip_level: level,
                    ..picture.texture.as_image_copy()
                },
                &mip_data[start..end],
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * lw),
                    rows_per_image: None,
                },
                w::Extent3d {
                    width: lw,
                    height: lh,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    pub fn write_picture(&mut self, picture: &PictureTexture, data: &[u8]) {
        self.write_picture_with_transparency(picture, data, None);
    }
    pub fn write_picture_with_transparency(
        &mut self,
        picture: &PictureTexture,
        data: &[u8],
        transparent: Option<bool>,
    ) {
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
            let transparent = transparent.unwrap_or_else(|| crate::mipgen::has_transparency(data));
            if self.upload_batch.active {
                if let Some((_, existing)) = self
                    .upload_batch
                    .pending
                    .iter_mut()
                    .find(|(tex, _)| *tex == picture.texture)
                {
                    *existing = transparent;
                } else {
                    self.upload_batch
                        .pending
                        .push((picture.texture.clone(), transparent));
                }
            } else {
                let mut encoder = self.device.create_command_encoder(&Default::default());
                self.mipgen
                    .generate(&self.device, &mut encoder, &picture.texture, transparent);
                self.queue.submit([encoder.finish()]);
            }
        }
    }
    pub fn acquire_frame(&self) -> Result<w::SurfaceTexture, w::SurfaceError> {
        let Output::Surface {
            surface, config, ..
        } = &self.output
        else {
            return Err(w::SurfaceError::Lost);
        };
        match surface.get_current_texture() {
            Err(w::SurfaceError::Outdated | w::SurfaceError::Lost) => {
                surface.configure(&self.device, config);
                surface.get_current_texture()
            }
            other => other,
        }
    }
    pub fn wait_idle(&self) {
        self.device.poll(w::Maintain::Wait);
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
    ) -> Result<w::SubmissionIndex, w::SurfaceError> {
        self.flush_upload_batch();
        let cache_ref = self.pipeline_cache.as_ref().map(|c| &c.cache);
        for batch in batches {
            self.pipelines.entry(batch.blend).or_insert_with(|| {
                Self::ui_pipeline(
                    &self.device,
                    &self.ui_layout,
                    &self.ui_shader,
                    crate::post::FORMAT,
                    batch.blend,
                    cache_ref,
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
        Ok(self.queue.submit([encoder.finish()]))
    }
    pub(crate) fn present_offscreen(
        &mut self,
        vertices: &[Vertex],
        batches: &[Batch],
        scenes: &[(usize, crate::world_gpu::Scene)],
        effects: crate::post::Effects,
    ) -> Result<w::Texture, w::SurfaceError> {
        let (prev, view, texture) = match &mut self.output {
            Output::Offscreen {
                texture,
                view,
                last_submission,
                ..
            } => (last_submission.take(), view.clone(), texture.clone()),
            Output::Surface { .. } => return Err(w::SurfaceError::Lost),
        };
        if let Some(sub) = prev {
            self.device.poll(w::Maintain::WaitForSubmissionIndex(sub));
        }
        let sub = self.draw_to(&view, vertices, batches, scenes, effects)?;
        if let Output::Offscreen {
            last_submission, ..
        } = &mut self.output
        {
            *last_submission = Some(sub);
        }
        Ok(texture)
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

    #[test]
    fn headless_offscreen_gpu_renders_and_reads_back_without_sdl() {
        let mut gpu = match Gpu::new(64, 32, false, false, false, 1, 1, true) {
            Ok(gpu) => gpu,
            Err(err) => {
                assert_ne!(
                    std::env::var("MOHAA_TEST_METAL").as_deref(),
                    Ok("1"),
                    "headless Metal GPU required: {err}"
                );
                return;
            }
        };
        assert!(gpu.is_offscreen());
        assert!(gpu.window().is_null());
        assert!(!gpu.fullscreen());
        assert!(gpu.set_fullscreen(true).is_ok());
        assert_eq!(gpu.logical, [64, 32]);
        assert_eq!(gpu.drawable(), [64, 32]);
        assert_eq!(gpu.format(), w::TextureFormat::Bgra8Unorm);
        assert!(gpu.resize());

        let white = gpu.create_picture(1, 1, false);
        gpu.write_picture(&white, &[255, 255, 255, 255]);
        let effects = crate::post::Effects {
            gamma: 1.0,
            bloom: 0.0,
            sharpen: 0.0,
        };
        let fullscreen_quad = |color: [f32; 4]| {
            [
                [-1.0, -1.0],
                [1.0, -1.0],
                [-1.0, 1.0],
                [-1.0, 1.0],
                [1.0, -1.0],
                [1.0, 1.0],
            ]
            .map(|xy| Vertex {
                xy,
                uv: [0.5, 0.5],
                color,
                alpha_test: 0,
                foliage: [0.75, 0.75],
            })
        };
        let batch = Batch {
            group: white.groups.ui.clone(),
            blend: Blend::OPAQUE,
            clip: [0, 0, 64, 32],
            range: 0..6,
        };

        // Frame 1: teal quad rendered purely offscreen and read back.
        let verts1 = fullscreen_quad([64.0 / 255.0, 192.0 / 255.0, 128.0 / 255.0, 1.0]);
        let tex1 = gpu
            .present_offscreen(&verts1, &[batch], &[], effects)
            .expect("offscreen frame 1");
        let img1 = crate::capture::read(&gpu.device, &gpu.queue, &tex1).unwrap();
        assert_eq!(img1.dimensions(), (64, 32));
        let px1 = img1.get_pixel(32, 16).0;
        assert!(
            px1[0].abs_diff(64) <= 1 && px1[1].abs_diff(192) <= 1 && px1[2].abs_diff(128) <= 1,
            "unexpected frame 1 pixel: {px1:?}"
        );

        // Frame 2: exercises the 1-frame latency SubmissionIndex poll and wait_idle().
        let batch2 = Batch {
            group: white.groups.ui,
            blend: Blend::OPAQUE,
            clip: [0, 0, 64, 32],
            range: 0..6,
        };
        let verts2 = fullscreen_quad([240.0 / 255.0, 32.0 / 255.0, 80.0 / 255.0, 1.0]);
        let tex2 = gpu
            .present_offscreen(&verts2, &[batch2], &[], effects)
            .expect("offscreen frame 2");
        gpu.wait_idle();
        let img2 = crate::capture::read(&gpu.device, &gpu.queue, &tex2).unwrap();
        let px2 = img2.get_pixel(10, 10).0;
        assert!(
            px2[0].abs_diff(240) <= 1 && px2[1].abs_diff(32) <= 1 && px2[2].abs_diff(80) <= 1,
            "unexpected frame 2 pixel: {px2:?}"
        );
    }

    #[test]
    fn headless_offscreen_defaults_non_positive_dimensions_and_batches_mipgen() {
        let mut gpu = match Gpu::new(0, -1, false, false, false, 1, 1, true) {
            Ok(gpu) => gpu,
            Err(err) => {
                assert_ne!(
                    std::env::var("MOHAA_TEST_METAL").as_deref(),
                    Ok("1"),
                    "headless Metal GPU required: {err}"
                );
                return;
            }
        };
        assert_eq!(gpu.logical, [1280, 720]);
        assert_eq!(gpu.drawable(), [1280, 720]);

        gpu.begin_upload_batch();
        assert!(gpu.is_upload_batch_active());
        let opaque_pic = gpu.material_picture(4, 4, false);
        let alpha_pic = gpu.material_picture(2, 1, false);
        let opaque_data = [200u8, 100, 50, 255].repeat(16);
        let alpha_data = [0u8, 0, 0, 0, 255, 255, 255, 255];
        gpu.write_picture_with_transparency(&opaque_pic, &opaque_data, Some(false));
        gpu.write_picture_with_transparency(&alpha_pic, &alpha_data, Some(true));
        assert_eq!(gpu.flush_upload_batch(), 2);
        assert_eq!(gpu.flush_upload_batch(), 0);
        gpu.end_upload_batch();
        assert!(!gpu.is_upload_batch_active());

        // Sample mip level 1 directly via single-mip views (ui.wgsl samples level 0 of the view).
        let mip1_group = |pic: &PictureTexture| {
            let view = pic.texture.create_view(&w::TextureViewDescriptor {
                base_mip_level: 1,
                mip_level_count: Some(1),
                ..Default::default()
            });
            gpu.device.create_bind_group(&w::BindGroupDescriptor {
                label: Some("mip1 verify"),
                layout: &gpu.picture_layout,
                entries: &[
                    w::BindGroupEntry {
                        binding: 0,
                        resource: w::BindingResource::TextureView(&view),
                    },
                    w::BindGroupEntry {
                        binding: 1,
                        resource: w::BindingResource::Sampler(&gpu.ui_clamp),
                    },
                ],
            })
        };
        let quad = |px: u32, py: u32| {
            let x0 = (px as f32 / 1280.0) * 2.0 - 1.0;
            let x1 = ((px + 4) as f32 / 1280.0) * 2.0 - 1.0;
            let y0 = 1.0 - (py as f32 / 720.0) * 2.0;
            let y1 = 1.0 - ((py + 4) as f32 / 720.0) * 2.0;
            [
                ([x0, y0], [0.5, 0.5]),
                ([x1, y0], [0.5, 0.5]),
                ([x0, y1], [0.5, 0.5]),
                ([x0, y1], [0.5, 0.5]),
                ([x1, y0], [0.5, 0.5]),
                ([x1, y1], [0.5, 0.5]),
            ]
            .map(|(xy, uv)| Vertex {
                xy,
                uv,
                color: [1.0; 4],
                alpha_test: 0,
                foliage: [0.75, 0.75],
            })
        };
        let mut verts = Vec::with_capacity(12);
        verts.extend_from_slice(&quad(4, 4));
        verts.extend_from_slice(&quad(16, 4));
        let batches = [
            Batch {
                group: mip1_group(&opaque_pic),
                blend: Blend::OPAQUE,
                clip: [0, 0, 1280, 720],
                range: 0..6,
            },
            Batch {
                group: mip1_group(&alpha_pic),
                blend: Blend::OPAQUE,
                clip: [0, 0, 1280, 720],
                range: 6..12,
            },
        ];
        let tex = gpu
            .present_offscreen(
                &verts,
                &batches,
                &[],
                crate::post::Effects {
                    gamma: 1.0,
                    bloom: 0.0,
                    sharpen: 0.0,
                },
            )
            .expect("offscreen mip sample");
        let img = crate::capture::read(&gpu.device, &gpu.queue, &tex).unwrap();
        let opaque_px = img.get_pixel(6, 6).0;
        assert!(
            opaque_px[0].abs_diff(200) <= 2
                && opaque_px[1].abs_diff(100) <= 2
                && opaque_px[2].abs_diff(50) <= 2,
            "batched opaque mip sample mismatch: {opaque_px:?}"
        );
        let alpha_px = img.get_pixel(18, 6).0;
        assert!(
            alpha_px[0] >= 250 && alpha_px[1] >= 250 && alpha_px[2] >= 250,
            "batched alpha-weighted mip sample mismatch (expected white, got dark halo): {alpha_px:?}"
        );
    }
}
