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

const OFFSCREEN_RING_LEN: usize = 4;
const UI_VERTEX_RING_LEN: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentSource {
    Frame,
    Scratch,
    FusedComposite {
        from_scratch: bool,
        with_bloom: bool,
    },
    FusedCompositeWithUi {
        from_scratch: bool,
        with_bloom: bool,
        ui_start: usize,
    },
    PresentWithUi {
        from_scratch: bool,
        ui_start: usize,
    },
    DirectUi {
        ui_start: usize,
    },
}

pub(crate) struct EncodedFrame {
    encoder: w::CommandEncoder,
    present_source: PresentSource,
    ui_vertex_slot: Option<usize>,
    ui_vertex_bytes: u64,
}

#[inline]
fn common_blend_index(blend: Blend) -> Option<usize> {
    match blend {
        Blend::OPAQUE => Some(0),
        Blend::ALPHA => Some(1),
        Blend::ADD => Some(2),
        Blend::FILTER => Some(3),
        Blend::SRC_ALPHA_ADD => Some(4),
        _ => None,
    }
}

struct UiPipelines {
    // [0] = fs_no_alpha_test (no switch/discard), [1] = fs (alpha_fails enabled)
    common: [[Option<w::RenderPipeline>; 5]; 2],
    extra: HashMap<(Blend, bool), w::RenderPipeline>,
}

impl UiPipelines {
    fn new() -> Self {
        Self {
            common: [const { [const { None }; 5] }; 2],
            extra: HashMap::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure(
        &mut self,
        device: &w::Device,
        layout: &w::PipelineLayout,
        shader: &w::ShaderModule,
        format: w::TextureFormat,
        blend: Blend,
        alpha_test: bool,
        cache: Option<&w::PipelineCache>,
    ) {
        if let Some(idx) = common_blend_index(blend) {
            let slot = &mut self.common[usize::from(alpha_test)][idx];
            if slot.is_none() {
                *slot = Some(Gpu::ui_pipeline(
                    device, layout, shader, format, blend, alpha_test, cache,
                ));
            }
        } else {
            self.extra.entry((blend, alpha_test)).or_insert_with(|| {
                Gpu::ui_pipeline(device, layout, shader, format, blend, alpha_test, cache)
            });
        }
    }

    #[inline]
    fn get(&self, blend: Blend, alpha_test: bool) -> Option<&w::RenderPipeline> {
        if let Some(idx) = common_blend_index(blend) {
            self.common[usize::from(alpha_test)][idx].as_ref()
        } else {
            self.extra.get(&(blend, alpha_test))
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum Output {
    // Rust drops fields in declaration order. SDL's layer outlives the surface.
    Surface {
        surface: w::Surface<'static>,
        config: w::SurfaceConfiguration,
        native: Window,
        unsynced_mode: w::PresentMode,
    },
    Offscreen {
        textures: [w::Texture; OFFSCREEN_RING_LEN],
        views: [w::TextureView; OFFSCREEN_RING_LEN],
        groups: Option<[w::BindGroup; OFFSCREEN_RING_LEN]>,
        format: w::TextureFormat,
        size: [u32; 2],
        submissions: [Option<w::SubmissionIndex>; OFFSCREEN_RING_LEN],
        slot: usize,
        last_slot: Option<usize>,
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
    pipelines: UiPipelines,
    output_pipelines: UiPipelines,
    ui_shader: w::ShaderModule,
    ui_layout: w::PipelineLayout,
    sampler: w::Sampler,
    clamp: w::Sampler,
    ui_sampler: w::Sampler,
    ui_clamp: w::Sampler,
    mipgen: Option<crate::mipgen::MipGenerator>,
    upload_batch: TextureUploadBatch,
    post: crate::post::Post,
    targets: crate::post::Targets,
    last_present: PresentSource,
    picture_layout: w::BindGroupLayout,
    pub backend: String,
    vertex_buffers: [Option<w::Buffer>; UI_VERTEX_RING_LEN],
    vertex_slot: usize,
    ui_alpha_flags: Vec<bool>,
    max_buffer_size: u64,
    pub logical: [i32; 2],
    pub adapter_name: String,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.wait_idle();
    }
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
        let flags = if cfg!(debug_assertions) {
            w::InstanceFlags::from_build_config()
        } else {
            w::InstanceFlags::DISCARD_HAL_LABELS
        };
        let instance = w::Instance::new(&w::InstanceDescriptor {
            backends: BACKEND,
            flags,
            ..Default::default()
        });
        let wanted_features = w::Features::DEPTH32FLOAT_STENCIL8
            | w::Features::PIPELINE_CACHE
            | w::Features::MAPPABLE_PRIMARY_BUFFERS;
        let (adapter, device, queue, mut output, logical, [dw, dh], format, samples) = if headless {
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
            let textures = std::array::from_fn(|_| {
                device.create_texture(&w::TextureDescriptor {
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
                    usage: w::TextureUsages::RENDER_ATTACHMENT
                        | w::TextureUsages::COPY_SRC
                        | w::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            });
            let views = std::array::from_fn(|i| textures[i].create_view(&Default::default()));
            let output = Output::Offscreen {
                textures,
                views,
                groups: None,
                format,
                size: [dw, dh],
                submissions: [const { None }; OFFSCREEN_RING_LEN],
                slot: 0,
                last_slot: None,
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
            config.desired_maximum_frame_latency = 2;
            let capabilities = surface.get_capabilities(&adapter);
            // On Metal, omitting COPY_SRC lets wgpu set CAMetalLayer.framebufferOnly = YES,
            // enabling lossless framebuffer compression and direct scanout. Screenshots fall
            // back to copy_presented_frame() into capture_target() when COPY_SRC is absent.
            config.usage = if cfg!(target_os = "macos") {
                w::TextureUsages::RENDER_ATTACHMENT
            } else {
                w::TextureUsages::RENDER_ATTACHMENT
                    | (capabilities.usages & w::TextureUsages::COPY_SRC)
            };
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
        // SAFETY: alpha.wgsl + ui.wgsl is a static, trusted internal shader with
        // no buffer indexing or out-of-bounds texture loads.
        let shader = unsafe {
            device.create_shader_module_trusted(
                w::ShaderModuleDescriptor {
                    label: Some("UI"),
                    source: w::ShaderSource::Wgsl(
                        concat!(include_str!("alpha.wgsl"), include_str!("ui.wgsl")).into(),
                    ),
                },
                w::ShaderRuntimeChecks::unchecked(),
            )
        };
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
        let post = crate::post::Post::new_with_cache(&device, format, samples, cache_ref);
        if let Output::Offscreen { views, groups, .. } = &mut output {
            *groups = Some(std::array::from_fn(|i| {
                post.image_group(&device, &views[i], &views[i])
            }));
        }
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
            pipelines: UiPipelines::new(),
            output_pipelines: UiPipelines::new(),
            ui_shader: shader,
            ui_layout: layout,
            sampler,
            clamp,
            ui_sampler,
            ui_clamp,
            mipgen: None,
            upload_batch: TextureUploadBatch::default(),
            post,
            targets,
            last_present: PresentSource::Frame,
            picture_layout,
            backend: format!("{:?}", adapter_info.backend),
            vertex_buffers: [const { None }; UI_VERTEX_RING_LEN],
            vertex_slot: 0,
            ui_alpha_flags: Vec::new(),
            max_buffer_size,
            logical,
            adapter_name: adapter_info.name,
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn ui_pipeline(
        device: &w::Device,
        layout: &w::PipelineLayout,
        shader: &w::ShaderModule,
        format: w::TextureFormat,
        blend: Blend,
        alpha_test: bool,
        cache: Option<&w::PipelineCache>,
    ) -> w::RenderPipeline {
        device.create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some(if alpha_test {
                    "UI quads (alpha test)"
                } else {
                    "UI quads"
                }),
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
                    entry_point: Some(if alpha_test { "fs" } else { "fs_no_alpha_test" }),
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
                    self.last_present = PresentSource::Frame;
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
        let cache_ref = self.pipeline_cache.as_ref().map(|c| &c.cache);
        let mipgen = self
            .mipgen
            .get_or_insert_with(|| crate::mipgen::MipGenerator::new_with_cache(&self.device, cache_ref));
        for (texture, transparent) in pending {
            mipgen.generate(&self.device, &mut encoder, &texture, transparent);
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
                let cache_ref = self.pipeline_cache.as_ref().map(|c| &c.cache);
                let mipgen = self.mipgen.get_or_insert_with(|| {
                    crate::mipgen::MipGenerator::new_with_cache(&self.device, cache_ref)
                });
                let mut encoder = self.device.create_command_encoder(&Default::default());
                mipgen.generate(&self.device, &mut encoder, &picture.texture, transparent);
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
        let offscreen_group = match &self.output {
            Output::Offscreen {
                groups: Some(groups),
                last_slot: Some(slot),
                ..
            } => Some(&groups[*slot]),
            _ => None,
        };
        match self.last_present {
            PresentSource::Frame => {
                self.post.present(&mut encoder, &self.targets, view);
            }
            PresentSource::Scratch => {
                self.post
                    .present_from_scratch(&mut encoder, &self.targets, view);
            }
            PresentSource::FusedComposite {
                from_scratch,
                with_bloom,
            } => {
                self.post.composite_present(
                    &mut encoder,
                    &self.targets,
                    from_scratch,
                    with_bloom,
                    view,
                );
            }
            PresentSource::FusedCompositeWithUi {
                from_scratch,
                with_bloom,
                ..
            } => {
                if let Some(group) = offscreen_group {
                    self.post.present_group(&mut encoder, group, view);
                } else {
                    self.post.composite_present(
                        &mut encoder,
                        &self.targets,
                        from_scratch,
                        with_bloom,
                        view,
                    );
                }
            }
            PresentSource::PresentWithUi { from_scratch, .. } => {
                if let Some(group) = offscreen_group {
                    self.post.present_group(&mut encoder, group, view);
                } else {
                    self.post
                        .present_from(&mut encoder, &self.targets, from_scratch, view);
                }
            }
            PresentSource::DirectUi { .. } => {
                if let Some(group) = offscreen_group {
                    self.post.present_group(&mut encoder, group, view);
                } else {
                    let _clear = encoder.begin_render_pass(&w::RenderPassDescriptor {
                        label: Some("copy direct UI fallback"),
                        color_attachments: &[Some(w::RenderPassColorAttachment {
                            view,
                            resolve_target: None,
                            ops: w::Operations {
                                load: crate::world_gpu::color_load(false),
                                store: w::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                }
            }
        }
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

    pub(crate) fn encode_frame_to_targets(
        &mut self,
        vertices: &[Vertex],
        batches: &[Batch],
        scenes: &[(usize, crate::world_gpu::Scene)],
        effects: crate::post::Effects,
        allow_direct_ui: bool,
    ) -> Result<EncodedFrame, w::SurfaceError> {
        self.flush_upload_batch();
        let output_format = self.format();
        let direct_ui = allow_direct_ui && effects.gamma == 1.0 && !output_format.is_srgb();
        let cache_ref = self.pipeline_cache.as_ref().map(|c| &c.cache);
        self.ui_alpha_flags.clear();
        self.ui_alpha_flags.reserve(batches.len());
        for batch in batches {
            let b_start = (batch.range.start as usize).min(vertices.len());
            let b_end = (batch.range.end as usize).min(vertices.len());
            let alpha_test =
                b_start < b_end && vertices[b_start..b_end].iter().any(|v| v.alpha_test != 0);
            self.ui_alpha_flags.push(alpha_test);
        }
        let trailing_start = scenes
            .iter()
            .fold(0usize, |s, (end, _)| (*end).min(batches.len()).max(s));
        for (batch, &alpha_test) in batches[..trailing_start]
            .iter()
            .zip(&self.ui_alpha_flags[..trailing_start])
        {
            self.pipelines.ensure(
                &self.device,
                &self.ui_layout,
                &self.ui_shader,
                crate::post::FORMAT,
                batch.blend,
                alpha_test,
                cache_ref,
            );
        }
        let (trailing_pipelines, trailing_format) = if direct_ui {
            (&mut self.output_pipelines, output_format)
        } else {
            (&mut self.pipelines, crate::post::FORMAT)
        };
        for (batch, &alpha_test) in batches[trailing_start..]
            .iter()
            .zip(&self.ui_alpha_flags[trailing_start..])
        {
            trailing_pipelines.ensure(
                &self.device,
                &self.ui_layout,
                &self.ui_shader,
                trailing_format,
                batch.blend,
                alpha_test,
                cache_ref,
            );
        }
        let bytes: &[u8] = bytemuck::cast_slice(vertices);
        let used = bytes.len() as u64;
        let ui_vertex_slot = if used != 0 {
            let slot = self.vertex_slot;
            self.vertex_slot = (slot + 1) % UI_VERTEX_RING_LEN;
            let current = self.vertex_buffers[slot].as_ref().map_or(0, w::Buffer::size);
            let size = vertex_capacity(current, used, self.max_buffer_size)
                .ok_or(w::SurfaceError::OutOfMemory)?;
            if size > current {
                self.vertex_buffers[slot] = Some(self.device.create_buffer(&w::BufferDescriptor {
                    label: Some("UI vertices"),
                    size,
                    usage: w::BufferUsages::VERTEX | w::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            if let Some(buf) = self.vertex_buffers[slot].as_ref() {
                self.queue.write_buffer(buf, 0, bytes);
            }
            Some(slot)
        } else {
            None
        };
        let buffer = ui_vertex_slot.and_then(|slot| self.vertex_buffers[slot].as_ref());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let size = self.drawable();
        let full = [0, 0, size[0], size[1]];
        self.post.update_full(&self.queue, full, effects);
        self.post.begin_submission();
        let mut start = 0usize;
        let mut previous = false;
        let mut active_scratch = false;
        let mut msaa_live = false;
        let mut trailing_ui_drawn = false;
        let mut present_source = PresentSource::Frame;
        self.world.begin_submission();
        for (idx, (end, scene)) in scenes.iter().enumerate() {
            let end = (*end).min(batches.len());
            if start < end {
                debug_assert!(!msaa_live);
                let target_view = self.targets.color_view(&self.post, active_scratch);
                draw_ui_pass(
                    &mut encoder,
                    target_view,
                    &self.pipelines,
                    buffer,
                    used,
                    &batches[start..end],
                    &self.ui_alpha_flags[start..end],
                    previous,
                );
                previous = true;
            }
            let next_start = end.max(start);
            // Portal-sky MSAA live pass-through: keep 4x MSAA live across a portal sky and
            // its foreground scene (skipping resolve + discard + post.seed) when viewports
            // match and there is no intervening UI.
            let keep_msaa_live = self.targets.msaa.is_some()
                && scene.portal_background
                && scenes.get(idx + 1).is_some_and(|(next_end, next_scene)| {
                    (*next_end).min(batches.len()) <= next_start
                        && next_scene.viewport == scene.viewport
                });
            let active_view = self.targets.color_view(&self.post, active_scratch);
            let target = if let Some(msaa) = &self.targets.msaa {
                if previous && !msaa_live {
                    self.post.seed_from(
                        &mut encoder,
                        &self.targets,
                        active_scratch,
                        msaa,
                        self.post.full_settings(),
                    );
                }
                (msaa, (!keep_msaa_live).then_some(active_view))
            } else {
                (active_view, None)
            };
            self.world.encode(
                (&self.device, &self.queue),
                &mut encoder,
                target,
                size,
                scene,
                previous,
            );
            msaa_live = keep_msaa_live;
            previous = true;
            start = next_start;

            // A portal sky and its foreground are one image for bloom and CAS.
            if !scene.portal_background && (effects.bloom > 0. || effects.sharpen > 0.) {
                let with_bloom = effects.bloom > 0.;
                let is_full = scene.viewport == full;
                let is_last = idx + 1 == scenes.len();
                if is_full && is_last {
                    if with_bloom {
                        self.post.bloom_passes(
                            &mut encoder,
                            &self.targets,
                            active_scratch,
                            scene.viewport,
                            self.post.full_settings(),
                        );
                    }
                    if start < batches.len() {
                        if direct_ui {
                            // Fuse composite_present + trailing UI directly onto the output
                            // texture in a single tile RenderPass, eliminating scratch writes
                            // and the extra present_from_scratch pass.
                            trailing_ui_drawn = true;
                            present_source = PresentSource::FusedCompositeWithUi {
                                from_scratch: active_scratch,
                                with_bloom,
                                ui_start: start,
                            };
                        } else {
                            // Merge post.composite and trailing UI into ONE RenderPass on the
                            // inactive HDR target (stays on Apple Silicon tile memory, zero blit).
                            let dst_view = self.targets.color_view(&self.post, !active_scratch);
                            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                                label: Some("composite + UI"),
                                color_attachments: &[Some(w::RenderPassColorAttachment {
                                    view: dst_view,
                                    resolve_target: None,
                                    ops: w::Operations {
                                        load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                                        store: w::StoreOp::Store,
                                    },
                                })],
                                ..Default::default()
                            });
                            self.post.encode_composite(
                                &mut pass,
                                &self.targets,
                                active_scratch,
                                with_bloom,
                                self.post.full_settings(),
                                None,
                            );
                            encode_ui_batches(
                                &mut pass,
                                &self.pipelines,
                                buffer,
                                used,
                                &batches[start..],
                                &self.ui_alpha_flags[start..],
                            );
                            drop(pass);
                            active_scratch = !active_scratch;
                            trailing_ui_drawn = true;
                            present_source = if active_scratch {
                                PresentSource::Scratch
                            } else {
                                PresentSource::Frame
                            };
                        }
                    } else {
                        // No trailing UI: fuse composite + present directly onto the output view.
                        trailing_ui_drawn = true;
                        present_source = PresentSource::FusedComposite {
                            from_scratch: active_scratch,
                            with_bloom,
                        };
                    }
                } else if is_full {
                    // Non-final full-viewport scene: composite into the inactive target and
                    // flip active_scratch without a full-screen copy_texture_to_texture blit.
                    self.post.composite_into(
                        &mut encoder,
                        &self.targets,
                        active_scratch,
                        scene.viewport,
                        self.post.full_settings(),
                        with_bloom,
                    );
                    active_scratch = !active_scratch;
                } else {
                    let local =
                        self.post
                            .settings(&self.device, &self.queue, scene.viewport, effects);
                    self.post.scene_on(
                        &mut encoder,
                        &self.targets,
                        active_scratch,
                        scene.viewport,
                        &local,
                        with_bloom,
                    );
                }
            }
        }
        if !trailing_ui_drawn {
            if direct_ui && previous && start < batches.len() {
                present_source = PresentSource::PresentWithUi {
                    from_scratch: active_scratch,
                    ui_start: start,
                };
            } else if direct_ui && !previous {
                present_source = PresentSource::DirectUi { ui_start: start };
            } else {
                if start < batches.len() || !previous {
                    let target_view = self.targets.color_view(&self.post, active_scratch);
                    draw_ui_pass(
                        &mut encoder,
                        target_view,
                        &self.pipelines,
                        buffer,
                        used,
                        &batches[start..],
                        &self.ui_alpha_flags[start..],
                        previous,
                    );
                }
                present_source = if active_scratch {
                    PresentSource::Scratch
                } else {
                    PresentSource::Frame
                };
            }
        }
        Ok(EncodedFrame {
            encoder,
            present_source,
            ui_vertex_slot,
            ui_vertex_bytes: used,
        })
    }

    pub(crate) fn present_encoded(
        &mut self,
        mut encoded: EncodedFrame,
        view: &w::TextureView,
        batches: &[Batch],
    ) -> w::SubmissionIndex {
        let ui_buffer = encoded
            .ui_vertex_slot
            .and_then(|slot| self.vertex_buffers[slot].as_ref());
        match encoded.present_source {
            PresentSource::Frame => {
                self.post
                    .present(&mut encoded.encoder, &self.targets, view);
            }
            PresentSource::Scratch => {
                self.post
                    .present_from_scratch(&mut encoded.encoder, &self.targets, view);
            }
            PresentSource::FusedComposite {
                from_scratch,
                with_bloom,
            } => {
                self.post.composite_present(
                    &mut encoded.encoder,
                    &self.targets,
                    from_scratch,
                    with_bloom,
                    view,
                );
            }
            PresentSource::FusedCompositeWithUi {
                from_scratch,
                with_bloom,
                ui_start,
            } => {
                let mut pass = encoded.encoder.begin_render_pass(&w::RenderPassDescriptor {
                    label: Some("composite_present + UI"),
                    color_attachments: &[Some(w::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: w::Operations {
                            load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                            store: w::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.post.encode_composite_present(
                    &mut pass,
                    &self.targets,
                    from_scratch,
                    with_bloom,
                );
                encode_ui_batches(
                    &mut pass,
                    &self.output_pipelines,
                    ui_buffer,
                    encoded.ui_vertex_bytes,
                    &batches[ui_start..],
                    &self.ui_alpha_flags[ui_start..],
                );
            }
            PresentSource::PresentWithUi {
                from_scratch,
                ui_start,
            } => {
                let mut pass = encoded.encoder.begin_render_pass(&w::RenderPassDescriptor {
                    label: Some("present + UI"),
                    color_attachments: &[Some(w::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: w::Operations {
                            load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                            store: w::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.post
                    .encode_present(&mut pass, &self.targets, from_scratch);
                encode_ui_batches(
                    &mut pass,
                    &self.output_pipelines,
                    ui_buffer,
                    encoded.ui_vertex_bytes,
                    &batches[ui_start..],
                    &self.ui_alpha_flags[ui_start..],
                );
            }
            PresentSource::DirectUi { ui_start } => {
                let mut pass = encoded.encoder.begin_render_pass(&w::RenderPassDescriptor {
                    label: Some("direct UI"),
                    color_attachments: &[Some(w::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: w::Operations {
                            load: crate::world_gpu::color_load(false),
                            store: w::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                encode_ui_batches(
                    &mut pass,
                    &self.output_pipelines,
                    ui_buffer,
                    encoded.ui_vertex_bytes,
                    &batches[ui_start..],
                    &self.ui_alpha_flags[ui_start..],
                );
            }
        }
        self.last_present = encoded.present_source;
        self.queue.submit([encoded.encoder.finish()])
    }

    /// Encode all frame passes to internal targets BEFORE acquiring the swapchain
    /// drawable, minimizing CPU wait time inside `CAMetalLayer.nextDrawable()`.
    #[allow(dead_code)]
    pub(crate) fn present_surface(
        &mut self,
        vertices: &[Vertex],
        batches: &[Batch],
        scenes: &[(usize, crate::world_gpu::Scene)],
        effects: crate::post::Effects,
        allow_direct_ui: bool,
    ) -> Result<w::SurfaceTexture, w::SurfaceError> {
        let encoded =
            self.encode_frame_to_targets(vertices, batches, scenes, effects, allow_direct_ui)?;
        let frame = self.acquire_frame()?;
        let view = frame.texture.create_view(&Default::default());
        self.present_encoded(encoded, &view, batches);
        Ok(frame)
    }

    pub(crate) fn draw_to(
        &mut self,
        view: &w::TextureView,
        vertices: &[Vertex],
        batches: &[Batch],
        scenes: &[(usize, crate::world_gpu::Scene)],
        effects: crate::post::Effects,
    ) -> Result<w::SubmissionIndex, w::SurfaceError> {
        let encoded = self.encode_frame_to_targets(vertices, batches, scenes, effects, false)?;
        if let Output::Offscreen { last_slot, .. } = &mut self.output {
            *last_slot = None;
        }
        Ok(self.present_encoded(encoded, view, batches))
    }

    pub(crate) fn present_offscreen(
        &mut self,
        vertices: &[Vertex],
        batches: &[Batch],
        scenes: &[(usize, crate::world_gpu::Scene)],
        effects: crate::post::Effects,
    ) -> Result<w::Texture, w::SurfaceError> {
        let (slot_idx, old_sub, view, texture) = match &mut self.output {
            Output::Offscreen {
                textures,
                views,
                submissions,
                slot,
                ..
            } => {
                let idx = *slot;
                let old_sub = submissions[idx].take();
                (idx, old_sub, views[idx].clone(), textures[idx].clone())
            }
            Output::Surface { .. } => return Err(w::SurfaceError::Lost),
        };
        if let Some(sub) = old_sub {
            self.device.poll(w::Maintain::WaitForSubmissionIndex(sub));
        }
        let encoded = self.encode_frame_to_targets(vertices, batches, scenes, effects, true)?;
        let sub = self.present_encoded(encoded, &view, batches);
        if let Output::Offscreen {
            submissions,
            slot,
            last_slot,
            ..
        } = &mut self.output
        {
            submissions[slot_idx] = Some(sub);
            *last_slot = Some(slot_idx);
            *slot = (slot_idx + 1) % OFFSCREEN_RING_LEN;
        }
        Ok(texture)
    }
}

fn encode_ui_batches(
    pass: &mut w::RenderPass<'_>,
    pipelines: &UiPipelines,
    buffer: Option<&w::Buffer>,
    used: u64,
    segment: &[Batch],
    alpha_flags: &[bool],
) {
    let Some(buffer) = buffer else {
        return;
    };
    if segment.is_empty() {
        return;
    }
    pass.set_vertex_buffer(0, buffer.slice(..used));
    let mut bound_pipeline: Option<(Blend, bool)> = None;
    let mut bound_clip: Option<[u32; 4]> = None;
    let mut bound_group: Option<&w::BindGroup> = None;
    for (batch, &alpha_test) in segment.iter().zip(alpha_flags) {
        if batch.range.is_empty() {
            continue;
        }
        let key = (batch.blend, alpha_test);
        if bound_pipeline != Some(key) {
            let Some(pipeline) = pipelines.get(batch.blend, alpha_test) else {
                continue;
            };
            pass.set_pipeline(pipeline);
            bound_pipeline = Some(key);
        }
        if bound_clip != Some(batch.clip) {
            let [x, y, w, h] = batch.clip;
            pass.set_scissor_rect(x, y, w, h);
            bound_clip = Some(batch.clip);
        }
        if bound_group != Some(&batch.group) {
            pass.set_bind_group(0, &batch.group, &[]);
            bound_group = Some(&batch.group);
        }
        pass.draw(batch.range.clone(), 0..1);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ui_pass(
    encoder: &mut w::CommandEncoder,
    target: &w::TextureView,
    pipelines: &UiPipelines,
    buffer: Option<&w::Buffer>,
    used: u64,
    segment: &[Batch],
    alpha_flags: &[bool],
    previous: bool,
) {
    let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
        label: Some("UI"),
        color_attachments: &[Some(w::RenderPassColorAttachment {
            view: target,
            resolve_target: None,
            ops: w::Operations {
                load: crate::world_gpu::color_load(previous),
                store: w::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    encode_ui_batches(&mut pass, pipelines, buffer, used, segment, alpha_flags);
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

        // Frame 2: exercises the 4-slot offscreen ring and wait_idle().
        let batch2 = Batch {
            group: white.groups.ui.clone(),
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

        // Frames 3..6: wrap around the 4-slot offscreen & UI vertex buffer rings, verify
        // lazy mipgen remains uninitialized, and verify copy_presented_frame parity.
        assert!(gpu.mipgen.is_none());
        let mut last_tex = tex2;
        for step in 0..4u8 {
            let r = 32u8 + step * 50;
            let verts = fullscreen_quad([f32::from(r) / 255.0, 100.0 / 255.0, 200.0 / 255.0, 1.0]);
            let batch = Batch {
                group: white.groups.ui.clone(),
                blend: Blend::OPAQUE,
                clip: [0, 0, 64, 32],
                range: 0..6,
            };
            last_tex = gpu
                .present_offscreen(&verts, &[batch], &[], effects)
                .expect("offscreen ring wrap frame");
        }
        let img_last = crate::capture::read(&gpu.device, &gpu.queue, &last_tex).unwrap();
        let px_last = img_last.get_pixel(16, 16).0;
        assert!(
            px_last[0].abs_diff(182) <= 1
                && px_last[1].abs_diff(100) <= 1
                && px_last[2].abs_diff(200) <= 1,
            "unexpected ring-wrapped frame pixel: {px_last:?}"
        );
        let cap = gpu.capture_target();
        gpu.copy_presented_frame(&cap.create_view(&Default::default()));
        let img_copy = crate::capture::read(&gpu.device, &gpu.queue, &cap).unwrap();
        assert_eq!(img_copy.get_pixel(16, 16).0, px_last);
        assert!(gpu.mipgen.is_none());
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

    #[test]
    fn direct_ui_and_fused_composite_with_ui_match_scratch_path() {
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
        let white = gpu.create_picture(1, 1, false);
        gpu.write_picture(&white, &[255, 255, 255, 255]);
        let quad = |x0: f32, y0: f32, x1: f32, y1: f32, color: [f32; 4]| {
            [
                [x0, y0],
                [x1, y0],
                [x0, y1],
                [x0, y1],
                [x1, y0],
                [x1, y1],
            ]
            .map(|xy| Vertex {
                xy,
                uv: [0.5, 0.5],
                color,
                alpha_test: 0,
                foliage: [0.75, 0.75],
            })
        };

        // 1. Pure UI frame with gamma == 1.0 uses DirectUi fast path on present_offscreen
        //    and matches draw_to (Frame path) + copy_presented_frame bit-for-bit.
        let mut verts = Vec::with_capacity(12);
        verts.extend_from_slice(&quad(-1.0, -1.0, 1.0, 1.0, [0.25, 0.5, 0.75, 1.0]));
        verts.extend_from_slice(&quad(-0.5, -0.5, 0.5, 0.5, [1.0, 0.25, 0.0, 0.5]));
        let batches = [
            Batch {
                group: white.groups.ui.clone(),
                blend: Blend::OPAQUE,
                clip: [0, 0, 64, 32],
                range: 0..6,
            },
            Batch {
                group: white.groups.ui.clone(),
                blend: Blend::ALPHA,
                clip: [0, 0, 64, 32],
                range: 6..12,
            },
        ];
        let effects_id = crate::post::Effects {
            gamma: 1.0,
            bloom: 0.0,
            sharpen: 0.0,
        };
        let direct_tex = gpu
            .present_offscreen(&verts, &batches, &[], effects_id)
            .expect("direct UI offscreen");
        assert!(matches!(gpu.last_present, PresentSource::DirectUi { ui_start: 0 }));
        let direct_img = crate::capture::read(&gpu.device, &gpu.queue, &direct_tex).unwrap();

        let copy_tex = gpu.capture_target();
        gpu.copy_presented_frame(&copy_tex.create_view(&Default::default()));
        let copy_img = crate::capture::read(&gpu.device, &gpu.queue, &copy_tex).unwrap();
        assert_eq!(direct_img.as_raw(), copy_img.as_raw());

        let ref_tex = gpu.capture_target();
        gpu.draw_to(
            &ref_tex.create_view(&Default::default()),
            &verts,
            &batches,
            &[],
            effects_id,
        )
        .expect("draw_to fallback");
        assert_eq!(gpu.last_present, PresentSource::Frame);
        let ref_img = crate::capture::read(&gpu.device, &gpu.queue, &ref_tex).unwrap();
        // Verify copy_presented_frame retains full UI when allow_direct_ui=false and
        // offscreen_group is None (surface video capture path).
        let surface_copy_tex = gpu.capture_target();
        gpu.copy_presented_frame(&surface_copy_tex.create_view(&Default::default()));
        let surface_copy_img =
            crate::capture::read(&gpu.device, &gpu.queue, &surface_copy_tex).unwrap();
        assert_eq!(ref_img.as_raw(), surface_copy_img.as_raw());
        for (px, (a, b)) in direct_img.as_raw().iter().zip(ref_img.as_raw()).enumerate() {
            assert!(
                a.abs_diff(*b) <= 1,
                "DirectUi vs Frame mismatch at byte {px}: direct={a} ref={b}"
            );
        }

        // 2. gamma != 1.0 must fall back to the HDR target path (not DirectUi).
        let effects_gamma = crate::post::Effects {
            gamma: 1.5,
            bloom: 0.0,
            sharpen: 0.0,
        };
        let gamma_tex = gpu
            .present_offscreen(&verts, &batches, &[], effects_gamma)
            .expect("gamma offscreen");
        assert_eq!(gpu.last_present, PresentSource::Frame);
        let gamma_img = crate::capture::read(&gpu.device, &gpu.queue, &gamma_tex).unwrap();
        let gamma_copy = gpu.capture_target();
        gpu.copy_presented_frame(&gamma_copy.create_view(&Default::default()));
        let gamma_copy_img = crate::capture::read(&gpu.device, &gpu.queue, &gamma_copy).unwrap();
        assert_eq!(gamma_img.as_raw(), gamma_copy_img.as_raw());

        // 3. FusedCompositeWithUi and PresentWithUi match scratch composite + UI + present
        //    with active CAS sharpen edge (x=0.0) and bloom highlight strip (x in [0.75, 1.0]).
        let mut bg_verts = Vec::with_capacity(18);
        bg_verts.extend_from_slice(&quad(-1.0, -1.0, 0.0, 1.0, [0.25, 0.5, 0.75, 1.0]));
        bg_verts.extend_from_slice(&quad(0.0, -1.0, 0.75, 1.0, [0.5, 0.6, 0.4, 1.0]));
        bg_verts.extend_from_slice(&quad(0.75, -1.0, 1.0, 1.0, [1.0, 1.0, 1.0, 1.0]));
        let bg_batch = [Batch {
            group: white.groups.ui.clone(),
            blend: Blend::OPAQUE,
            clip: [0, 0, 64, 32],
            range: 0..18,
        }];
        let seed_tex = gpu.capture_target();
        gpu.draw_to(
            &seed_tex.create_view(&Default::default()),
            &bg_verts,
            &bg_batch,
            &[],
            effects_id,
        )
        .expect("seed targets.frame");
        let hud_verts = quad(-0.5, -0.5, 0.25, 0.5, [1.0, 0.25, 0.0, 0.5]);
        let hud_batches = [Batch {
            group: white.groups.ui.clone(),
            blend: Blend::ALPHA,
            clip: [0, 0, 64, 32],
            range: 0..6,
        }];
        let effects_post = crate::post::Effects {
            gamma: 1.0,
            bloom: 0.35,
            sharpen: 0.4,
        };
        let full = [0, 0, 64, 32];
        let cache_ref = gpu.pipeline_cache.as_ref().map(|c| &c.cache);
        let out_fmt = gpu.format();
        gpu.output_pipelines.ensure(
            &gpu.device,
            &gpu.ui_layout,
            &gpu.ui_shader,
            out_fmt,
            Blend::ALPHA,
            false,
            cache_ref,
        );
        gpu.pipelines.ensure(
            &gpu.device,
            &gpu.ui_layout,
            &gpu.ui_shader,
            crate::post::FORMAT,
            Blend::ALPHA,
            false,
            cache_ref,
        );
        let hud_bytes: &[u8] = bytemuck::cast_slice(&hud_verts);
        let hud_used = hud_bytes.len() as u64;
        let hud_buf = gpu.vertex_buffers[0].as_ref().expect("vertex slot 0");
        gpu.queue.write_buffer(hud_buf, 0, hud_bytes);
        gpu.ui_alpha_flags.clear();
        gpu.ui_alpha_flags.push(false);
        gpu.post.begin_submission();
        gpu.post.update_full(&gpu.queue, full, effects_post);

        // Reference: bloom + composite + UI onto scratch -> present_from_scratch.
        let scratch_out = gpu.capture_target();
        {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            gpu.post
                .bloom_passes(&mut enc, &gpu.targets, false, full, gpu.post.full_settings());
            let dst_view = gpu.targets.scratch_view(&gpu.post);
            let mut pass = enc.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("ref composite + UI"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: dst_view,
                    resolve_target: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                        store: w::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            gpu.post.encode_composite(
                &mut pass,
                &gpu.targets,
                false,
                true,
                gpu.post.full_settings(),
                None,
            );
            encode_ui_batches(
                &mut pass,
                &gpu.pipelines,
                gpu.vertex_buffers[0].as_ref(),
                hud_used,
                &hud_batches,
                &gpu.ui_alpha_flags,
            );
            drop(pass);
            gpu.post.present_from_scratch(
                &mut enc,
                &gpu.targets,
                &scratch_out.create_view(&Default::default()),
            );
            gpu.queue.submit([enc.finish()]);
        }
        let scratch_img = crate::capture::read(&gpu.device, &gpu.queue, &scratch_out).unwrap();

        // Fused: bloom + FusedCompositeWithUi directly onto output in 1 RenderPass.
        let fused_out = gpu.capture_target();
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        gpu.post
            .bloom_passes(&mut enc, &gpu.targets, false, full, gpu.post.full_settings());
        let encoded = EncodedFrame {
            encoder: enc,
            present_source: PresentSource::FusedCompositeWithUi {
                from_scratch: false,
                with_bloom: true,
                ui_start: 0,
            },
            ui_vertex_slot: Some(0),
            ui_vertex_bytes: hud_used,
        };
        gpu.present_encoded(
            encoded,
            &fused_out.create_view(&Default::default()),
            &hud_batches,
        );
        let fused_img = crate::capture::read(&gpu.device, &gpu.queue, &fused_out).unwrap();
        for (px, (a, b)) in scratch_img
            .as_raw()
            .iter()
            .zip(fused_img.as_raw())
            .enumerate()
        {
            assert!(
                a.abs_diff(*b) <= 1,
                "FusedCompositeWithUi vs scratch mismatch at byte {px}: scratch={a} fused={b}"
            );
        }

        // PresentWithUi directly onto output in 1 RenderPass (no post effects).
        gpu.post.update_full(&gpu.queue, full, effects_id);
        let present_ui_out = gpu.capture_target();
        let encoded = EncodedFrame {
            encoder: gpu.device.create_command_encoder(&Default::default()),
            present_source: PresentSource::PresentWithUi {
                from_scratch: false,
                ui_start: 0,
            },
            ui_vertex_slot: Some(0),
            ui_vertex_bytes: hud_used,
        };
        gpu.present_encoded(
            encoded,
            &present_ui_out.create_view(&Default::default()),
            &hud_batches,
        );
        let present_ui_img =
            crate::capture::read(&gpu.device, &gpu.queue, &present_ui_out).unwrap();
        // Verify bloom/sharpen actually changed pixels relative to un-filtered PresentWithUi.
        assert_ne!(fused_img.as_raw(), present_ui_img.as_raw());
        let mut combined_verts = bg_verts;
        combined_verts.extend_from_slice(&hud_verts);
        let combined_batches = [
            Batch {
                group: white.groups.ui.clone(),
                blend: Blend::OPAQUE,
                clip: [0, 0, 64, 32],
                range: 0..18,
            },
            Batch {
                group: white.groups.ui.clone(),
                blend: Blend::ALPHA,
                clip: [0, 0, 64, 32],
                range: 18..24,
            },
        ];
        let present_ref_out = gpu.capture_target();
        gpu.draw_to(
            &present_ref_out.create_view(&Default::default()),
            &combined_verts,
            &combined_batches,
            &[],
            effects_id,
        )
        .expect("draw_to present_ui reference");
        let present_ref_img =
            crate::capture::read(&gpu.device, &gpu.queue, &present_ref_out).unwrap();
        for (px, (a, b)) in present_ref_img
            .as_raw()
            .iter()
            .zip(present_ui_img.as_raw())
            .enumerate()
        {
            assert!(
                a.abs_diff(*b) <= 1,
                "PresentWithUi vs ref mismatch at byte {px}: ref={a} present_ui={b}"
            );
        }
    }
}
