use crate::{
    abi::*,
    assets::{self, AlphaTest, Blend},
    cache::{
        CacheWriterPool, CachedEntTextureInput, LooseTracker, MaterialDb, SearchDirs, TcacheBuild,
        serialize_tcache, write_atomic_and_prune,
    },
    font::Font,
    metal::{Batch, Gpu, PictureGroups, PictureTexture, Vertex},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::{CStr, CString, c_char},
    path::PathBuf,
    ptr,
    sync::Arc,
};
pub struct Texture<T = crate::metal::PictureGroups> {
    pub name: CString,
    pub width: i32,
    pub height: i32,
    pub bytes: usize,
    pub group: T,
}
#[allow(clippy::too_many_arguments)]
fn store_texture<T>(
    textures: &mut Vec<Option<Texture<T>>>,
    free_slots: &mut Vec<i32>,
    texture_bytes: &mut usize,
    name: &str,
    width: u32,
    height: u32,
    group: T,
    bytes: usize,
    slot: Option<i32>,
) -> Option<i32> {
    if let Some(handle) = slot {
        let idx = usize::try_from(handle).ok()?;
        let entry = textures.get_mut(idx)?;
        if let Some(texture) = entry.as_mut() {
            *texture_bytes = texture_bytes
                .saturating_sub(texture.bytes)
                .saturating_add(bytes);
            (texture.width, texture.height, texture.group) = (width as i32, height as i32, group);
            texture.bytes = bytes;
            return Some(handle);
        }
        let cname = CString::new(name).ok()?;
        free_slots.retain(|&free| free != handle);
        *entry = Some(Texture {
            name: cname,
            width: width as i32,
            height: height as i32,
            bytes,
            group,
        });
        *texture_bytes = texture_bytes.saturating_add(bytes);
        return Some(handle);
    }
    let cname = CString::new(name).ok()?;
    while let Some(handle) = free_slots.pop() {
        if let Ok(idx) = usize::try_from(handle)
            && idx > 0
            && let Some(entry) = textures.get_mut(idx)
            && entry.is_none()
        {
            *entry = Some(Texture {
                name: cname,
                width: width as i32,
                height: height as i32,
                bytes,
                group,
            });
            *texture_bytes = texture_bytes.saturating_add(bytes);
            return Some(handle);
        }
    }
    let handle = i32::try_from(textures.len()).ok()?;
    textures.push(Some(Texture {
        name: cname,
        width: width as i32,
        height: height as i32,
        bytes,
        group,
    }));
    *texture_bytes = texture_bytes.saturating_add(bytes);
    Some(handle)
}
// Active slots occupy the prefix in draw order. Only the unused suffix can be reused.
struct CinematicPool<T> {
    slots: Vec<([u32; 2], T)>,
    active: usize,
}

const CACHED_CINEMATICS: usize = 4;

impl<T> CinematicPool<T> {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            active: 0,
        }
    }

    fn acquire(&mut self, size: [u32; 2], create: impl FnOnce() -> T) -> usize {
        let index = self.active;
        let found = self.slots[index..].iter().position(|(key, _)| *key == size);
        let source = match found {
            Some(offset) => index + offset,
            None => {
                self.slots.push((size, create()));
                self.slots.len() - 1
            }
        };
        self.slots.swap(index, source);
        self.active += 1;
        index
    }

    fn release_frame(&mut self) {
        self.slots.truncate(CACHED_CINEMATICS);
        self.active = 0;
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.active = 0;
    }
}

fn eval_2d_shader_time(frame_seconds: f64, initial_time: f64) -> f64 {
    (frame_seconds - initial_time).max(0.)
}

fn line_loop_quads(
    points: &[[f32; 2]],
    pixel_size: [f32; 2],
) -> (Vec<[f32; 2]>, Vec<[f32; 2]>, Vec<usize>) {
    if points.len() < 2 {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let sx = pixel_size[0].abs();
    let sy = pixel_size[1].abs();
    if !sx.is_finite() || !sy.is_finite() || sx <= f32::EPSILON || sy <= f32::EPSILON {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let seg_count = if points.len() == 2 { 1 } else { points.len() };
    let mut verts = Vec::with_capacity(seg_count * 4);
    let mut uvs = Vec::with_capacity(seg_count * 4);
    let mut indices = Vec::with_capacity(seg_count * 6);
    for i in 0..seg_count {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite() {
            continue;
        }
        let dx_px = (b[0] - a[0]) / sx;
        let dy_px = (b[1] - a[1]) / sy;
        let len_px = dx_px.hypot(dy_px);
        if !len_px.is_finite() || len_px <= 1e-6 {
            continue;
        }
        let nx_px = -dy_px / len_px;
        let ny_px = dx_px / len_px;
        let ox = nx_px * 0.5 * sx;
        let oy = ny_px * 0.5 * sy;
        let base = verts.len();
        verts.extend_from_slice(&[
            [a[0] + ox, a[1] + oy],
            [b[0] + ox, b[1] + oy],
            [b[0] - ox, b[1] - oy],
            [a[0] - ox, a[1] - oy],
        ]);
        uvs.extend_from_slice(&[[0., 0.]; 4]);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (verts, uvs, indices)
}

fn starts_with_norm_prefix(s: &str, prefix: &str) -> bool {
    if s.len() < prefix.len() {
        return false;
    }
    s.bytes()
        .zip(prefix.bytes())
        .all(|(a, b)| (if a == b'\\' { b'/' } else { a.to_ascii_lowercase() }) == b)
}

pub(crate) fn should_skip_picmip(
    name: &str,
    path: &str,
    no_picmip: bool,
    no_mipmaps: bool,
) -> bool {
    if no_picmip || no_mipmaps {
        return true;
    }
    let is_ui_or_font = |s: &str| {
        starts_with_norm_prefix(s, "textures/menu/")
            || starts_with_norm_prefix(s, "textures/hud/")
            || starts_with_norm_prefix(s, "gfx/2d/")
            || starts_with_norm_prefix(s, "gfx/fonts/")
            || starts_with_norm_prefix(s, "fonts/")
    };
    is_ui_or_font(name) || is_ui_or_font(path)
}

pub(crate) fn apply_picmip(img: image::RgbaImage, picmip: u32) -> image::RgbaImage {
    if picmip == 0 {
        return img;
    }
    let (w, h) = img.dimensions();
    let min_w = w.clamp(1, 16);
    let min_h = h.clamp(1, 16);
    let shift = picmip.min(4);
    let target_w = (w >> shift).max(min_w);
    let target_h = (h >> shift).max(min_h);
    if target_w == w && target_h == h {
        return img;
    }
    image::imageops::resize(
        &img,
        target_w,
        target_h,
        image::imageops::FilterType::Triangle,
    )
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct ShaderMeta {
    pub cull: assets::CullMode,
    pub polygon_offset: bool,
    pub transparent: bool,
    pub has_any_deform: bool,
    pub has_cpu_deform: bool,
    pub is_autosprite: bool,
    pub has_tcgen_lightmap: bool,
    pub has_env_tcgen: bool,
    pub cinematic_slot: Option<i32>,
    pub deforms: Vec<assets::Deform>,
}

fn parse_cinematic_slot(handle: i32, name: &str) -> Option<i32> {
    if handle <= 0 {
        return None;
    }
    name.strip_prefix("*scratch")
        .or_else(|| name.strip_prefix("scratchImage"))
        .and_then(|s| s.parse::<i32>().ok())
}

impl ShaderMeta {
    pub fn build(
        handle: i32,
        tex_name: &str,
        material: Option<&assets::Material>,
        stages: Option<&[ResolvedStage]>,
        is_autosprite: bool,
    ) -> Self {
        let cull = material.map_or(assets::CullMode::Back, |m| m.cull);
        let polygon_offset = material.is_some_and(|m| m.polygon_offset);
        let transparent = stages
            .and_then(|st| st.first())
            .is_some_and(|st| st.definition.blend != Blend::OPAQUE);
        let mut deforms = material.map(|m| m.deforms.clone()).unwrap_or_default();
        if is_autosprite
            && !deforms
                .iter()
                .any(|d| matches!(d, assets::Deform::AutoSprite | assets::Deform::AutoSprite2))
        {
            deforms.push(assets::Deform::AutoSprite);
        }
        let has_any_deform = !deforms.is_empty();
        let has_cpu_deform = deforms
            .iter()
            .any(|d| !matches!(d, assets::Deform::Move { .. }));
        let has_tcgen_lightmap = stages.is_some_and(|st| {
            st.iter()
                .any(|s| s.definition.tc_gen == assets::TcGen::Lightmap)
        });
        let has_env_tcgen = stages.is_some_and(|st| {
            st.iter()
                .any(|s| s.definition.tc_gen == assets::TcGen::Environment)
        });
        let cinematic_slot = parse_cinematic_slot(handle, tex_name);
        Self {
            cull,
            polygon_offset,
            transparent,
            has_any_deform,
            has_cpu_deform,
            is_autosprite,
            has_tcgen_lightmap,
            has_env_tcgen,
            cinematic_slot,
            deforms,
        }
    }

    pub fn white_default() -> Self {
        Self::build(0, "*white", None, None, false)
    }
}

impl Default for ShaderMeta {
    fn default() -> Self {
        Self::white_default()
    }
}

fn set_stage_slot(
    stages: &mut HashMap<i32, Vec<ResolvedStage>>,
    stages_vec: &mut Vec<Option<Vec<ResolvedStage>>>,
    handle: i32,
    resolved: Vec<ResolvedStage>,
) {
    if let Ok(idx) = usize::try_from(handle) {
        if stages_vec.len() <= idx {
            stages_vec.resize_with(idx + 1, || None);
        }
        stages_vec[idx] = Some(resolved.clone());
    }
    stages.insert(handle, resolved);
}

fn remove_stage_slot(
    stages: &mut HashMap<i32, Vec<ResolvedStage>>,
    stages_vec: &mut [Option<Vec<ResolvedStage>>],
    handle: i32,
) {
    if let Ok(idx) = usize::try_from(handle)
        && let Some(slot) = stages_vec.get_mut(idx)
    {
        *slot = None;
    }
    stages.remove(&handle);
}

fn set_meta_slot(shader_meta: &mut Vec<ShaderMeta>, handle: i32, meta: ShaderMeta) {
    if let Ok(idx) = usize::try_from(handle) {
        if shader_meta.len() <= idx {
            shader_meta.resize_with(idx + 1, ShaderMeta::white_default);
        }
        shader_meta[idx] = meta;
    }
}

fn sync_shader_meta_slot<T>(
    textures: &[Option<Texture<T>>],
    stages_vec: &[Option<Vec<ResolvedStage>>],
    autosprites: &HashSet<i32>,
    shader_remaps: &HashMap<String, String>,
    materials: &MaterialDb,
    shader_meta: &mut Vec<ShaderMeta>,
    handle: i32,
) {
    let Ok(idx) = usize::try_from(handle) else {
        return;
    };
    let Some(tex) = textures.get(idx).and_then(Option::as_ref) else {
        set_meta_slot(shader_meta, handle, ShaderMeta::white_default());
        return;
    };
    let tex_name = tex.name.to_str().unwrap_or_default();
    let key = assets::shader_key_cow(tex_name);
    let mat = shader_remaps
        .get(key.as_ref())
        .and_then(|target| materials.get(target))
        .or_else(|| materials.get(key.as_ref()));
    let stages = stages_vec.get(idx).and_then(Option::as_deref);
    let is_autosprite = autosprites.contains(&handle);
    let meta = ShaderMeta::build(handle, tex_name, mat.as_deref(), stages, is_autosprite);
    set_meta_slot(shader_meta, handle, meta);
}

enum GlyphPageMode<'a> {
    Skip,
    Single {
        group: &'a wgpu::BindGroup,
        blend: Blend,
        alpha_test: u32,
    },
    Multi(&'a [ResolvedStage]),
}

fn resolve_glyph_page<'a>(
    handle: i32,
    seconds: f64,
    textures: &'a [Option<Texture>],
    stages_vec: &'a [Option<Vec<ResolvedStage>>],
    fallback: &'a wgpu::BindGroup,
) -> GlyphPageMode<'a> {
    let stages = usize::try_from(handle)
        .ok()
        .filter(|&i| i > 0)
        .and_then(|i| stages_vec.get(i))
        .and_then(Option::as_deref);
    if let Some(stages) = stages {
        if stages.len() == 1 {
            let stage = &stages[0];
            if stage.handles.is_empty() {
                return GlyphPageMode::Skip;
            }
            let def = &stage.definition;
            let frame = def.frame(seconds, stage.handles.len());
            let tex_handle = stage.handles[frame];
            let group = usize::try_from(tex_handle)
                .ok()
                .and_then(|i| textures.get(i))
                .and_then(Option::as_ref)
                .map_or(fallback, |t| &t.group.ui);
            GlyphPageMode::Single {
                group,
                blend: def.blend,
                alpha_test: def.test as u32,
            }
        } else {
            GlyphPageMode::Multi(stages)
        }
    } else {
        let group = usize::try_from(handle)
            .ok()
            .and_then(|i| textures.get(i))
            .and_then(Option::as_ref)
            .map_or(fallback, |t| &t.group.ui);
        GlyphPageMode::Single {
            group,
            blend: Blend::ALPHA,
            alpha_test: AlphaTest::None as u32,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn push_ui_quad(
    vertices: &mut Vec<Vertex>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    [s, t_uv, u, v]: [f32; 4],
    color: [f32; 4],
    alpha_test: u32,
    foliage: [f32; 2],
) {
    let v0 = Vertex {
        xy: [x0, y0],
        uv: [s, t_uv],
        color,
        alpha_test,
        foliage,
    };
    let v1 = Vertex {
        xy: [x1, y0],
        uv: [u, t_uv],
        color,
        alpha_test,
        foliage,
    };
    let v2 = Vertex {
        xy: [x0, y1],
        uv: [s, v],
        color,
        alpha_test,
        foliage,
    };
    let v3 = Vertex {
        xy: [x1, y1],
        uv: [u, v],
        color,
        alpha_test,
        foliage,
    };
    vertices.extend_from_slice(&[v0, v1, v2, v2, v1, v3]);
}

#[derive(Clone, Copy)]
pub enum Picture {
    Shader(i32),
    #[allow(dead_code)]
    Glyph(i32),
    Cinematic(usize),
    AddBox,
}

pub struct Ui {
    pub gpu: Gpu,
    pub textures: Vec<Option<Texture>>,
    white: Texture,
    free_slots: Vec<i32>,
    texture_bytes: usize,
    pub stages: HashMap<i32, Vec<ResolvedStage>>,
    pub stages_vec: Vec<Option<Vec<ResolvedStage>>>,
    pub shader_meta: Vec<ShaderMeta>,
    default_shader_meta: ShaderMeta,
    clock: std::time::Instant,
    frame_seconds: f64,
    shader_start_time: f64,
    pub color: [f32; 4],
    viewport: [i32; 4],
    bounds: [f32; 4],
    clip: [i32; 4],
    cached_clip: Option<[u32; 4]>,
    vertices: Vec<Vertex>,
    batches: Vec<Batch>,
    cinematics: CinematicPool<PictureTexture>,
    uploaded_cinematics: HashMap<i32, ([u32; 2], PictureTexture)>,
    cinematic_rgba: Vec<u8>,
    effect_cvars: [*const cvar_t; 3],
    foliage_cvars: [*const cvar_t; 2],
    pub foliage_thresholds: [f32; 2],
    pub visible: bool,
    pub captures: Vec<crate::capture::Request>,
    pub video_capture_frames: u8,
    scenes: Vec<(usize, crate::world_gpu::Scene)>,
}
impl Ui {
    fn new(mut gpu: Gpu, ri: &RefImport, effect_cvars: [*const cvar_t; 3]) -> Self {
        let white_img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255; 4]));
        let white_pic = gpu.create_picture(1, 1, false);
        gpu.write_picture(&white_pic, &white_img);
        let white_bytes = white_pic.bytes;
        let white_slot = Texture {
            name: CString::from(c"*white"),
            width: 1,
            height: 1,
            bytes: white_bytes,
            group: white_pic.groups,
        };
        let white_fallback = Texture {
            name: CString::from(c"*white"),
            width: 1,
            height: 1,
            bytes: 0,
            group: white_slot.group.clone(),
        };
        let default_shader_meta = ShaderMeta::white_default();
        let mut ui = Self {
            gpu,
            textures: vec![Some(white_slot)],
            white: white_fallback,
            free_slots: Vec::new(),
            texture_bytes: white_bytes,
            stages: HashMap::new(),
            stages_vec: vec![None],
            shader_meta: vec![default_shader_meta.clone()],
            default_shader_meta,
            clock: std::time::Instant::now(),
            frame_seconds: 0.,
            shader_start_time: 0.,
            color: [1.; 4],
            viewport: [0; 4],
            bounds: [0.; 4],
            clip: [0; 4],
            cached_clip: None,
            vertices: Vec::new(),
            batches: Vec::new(),
            cinematics: CinematicPool::new(),
            uploaded_cinematics: HashMap::new(),
            cinematic_rgba: Vec::new(),
            effect_cvars,
            foliage_cvars: [c"r_alpha_foliage1", c"r_alpha_foliage2"].map(|name| {
                ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                    get(name.as_ptr(), c"0.75".as_ptr(), 512)
                })
            }),
            foliage_thresholds: [0.75; 2],
            visible: false,
            captures: Vec::new(),
            video_capture_frames: 0,
            scenes: Vec::new(),
        };
        ui.begin();
        ui
    }
    pub(crate) fn store_slot(
        &mut self,
        name: &str,
        width: u32,
        height: u32,
        group: PictureGroups,
        bytes: usize,
        slot: Option<i32>,
    ) -> Option<i32> {
        let was_existing = slot
            .and_then(|h| usize::try_from(h).ok())
            .and_then(|i| self.textures.get(i))
            .is_some_and(Option::is_some);
        let handle = store_texture(
            &mut self.textures,
            &mut self.free_slots,
            &mut self.texture_bytes,
            name,
            width,
            height,
            group,
            bytes,
            slot,
        )?;
        if let Ok(idx) = usize::try_from(handle) {
            if self.stages_vec.len() <= idx {
                self.stages_vec.resize_with(idx + 1, || None);
            }
            if !was_existing {
                self.stages_vec[idx] = None;
                set_meta_slot(
                    &mut self.shader_meta,
                    handle,
                    ShaderMeta::build(handle, name, None, None, false),
                );
            } else if self.shader_meta.len() <= idx {
                let tex_name = self.textures[idx]
                    .as_ref()
                    .and_then(|t| t.name.to_str().ok())
                    .unwrap_or(name);
                set_meta_slot(
                    &mut self.shader_meta,
                    handle,
                    ShaderMeta::build(handle, tex_name, None, None, false),
                );
            }
        }
        Some(handle)
    }
    pub fn set_stages(&mut self, handle: i32, resolved: Vec<ResolvedStage>) {
        set_stage_slot(&mut self.stages, &mut self.stages_vec, handle, resolved);
    }
    #[allow(dead_code)]
    pub fn remove_stages(&mut self, handle: i32) {
        remove_stage_slot(&mut self.stages, &mut self.stages_vec, handle);
    }
    #[allow(dead_code)]
    pub fn clear_stages(&mut self) {
        self.stages.clear();
        self.stages_vec.fill(None);
    }
    #[allow(dead_code)]
    #[inline]
    pub fn stages_slice(&self, handle: i32) -> Option<&[ResolvedStage]> {
        if handle <= 0 {
            return None;
        }
        self.stages_vec
            .get(handle as usize)
            .and_then(Option::as_deref)
    }
    #[allow(dead_code)]
    #[inline]
    pub fn shader_meta(&self, handle: i32) -> &ShaderMeta {
        if handle <= 0 {
            return &self.default_shader_meta;
        }
        self.shader_meta
            .get(handle as usize)
            .unwrap_or(&self.default_shader_meta)
    }
    #[allow(dead_code)]
    pub(crate) fn upload(
        &mut self,
        name: &str,
        data: &image::RgbaImage,
        clamp: bool,
        replace: Option<i32>,
    ) -> Option<i32> {
        self.upload_rgba(name, data, true, clamp, data.dimensions(), replace)
    }
    #[allow(dead_code)]
    pub(crate) fn upload_rgba(
        &mut self,
        name: &str,
        data: &image::RgbaImage,
        mipmaps: bool,
        clamp: bool,
        logical_size: (u32, u32),
        replace: Option<i32>,
    ) -> Option<i32> {
        let (w, h) = data.dimensions();
        if !self.gpu.valid_picture(w, h, data) {
            return None;
        }
        let picture = if mipmaps {
            self.gpu.material_picture(w, h, clamp)
        } else {
            self.gpu.create_picture(w, h, clamp)
        };
        let transparent = Some(mipmaps && crate::mipgen::has_transparency(data.as_raw()));
        self.gpu
            .write_picture_with_transparency(&picture, data, transparent);
        self.store_slot(
            name,
            logical_size.0,
            logical_size.1,
            picture.groups,
            picture.bytes,
            replace,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_mip_chain(
        &mut self,
        name: &str,
        tex_w: u32,
        tex_h: u32,
        mip_count: u32,
        mip_data: &[u8],
        mip_offsets: &[u32],
        clamp: bool,
        logical_size: (u32, u32),
        replace: Option<i32>,
    ) -> Option<i32> {
        let limit = self.gpu.max_texture();
        if tex_w == 0 || tex_h == 0 || tex_w > limit || tex_h > limit || mip_count == 0 {
            return None;
        }
        let picture = self
            .gpu
            .picture_precomputed_mips(tex_w, tex_h, clamp, mip_count);
        self.gpu
            .write_picture_mip_chain(&picture, mip_data, mip_offsets);
        self.store_slot(
            name,
            logical_size.0,
            logical_size.1,
            picture.groups,
            picture.bytes,
            replace,
        )
    }
    pub(crate) fn store_prewarmed_group(
        &mut self,
        name: &str,
        logical_size: (u32, u32),
        groups: PictureGroups,
        bytes: usize,
        replace: Option<i32>,
    ) -> Option<i32> {
        self.store_slot(
            name,
            logical_size.0,
            logical_size.1,
            groups,
            bytes,
            replace,
        )
    }
    pub fn texture(&self, h: i32) -> &Texture {
        usize::try_from(h)
            .ok()
            .and_then(|i| self.textures.get(i))
            .and_then(Option::as_ref)
            .unwrap_or(&self.white)
    }
    #[allow(dead_code)]
    pub fn texture_bytes(&self) -> usize {
        let pool_bytes: usize = self.cinematics.slots.iter().map(|(_, p)| p.bytes).sum();
        let uploaded_bytes: usize = self
            .uploaded_cinematics
            .values()
            .map(|(_, p)| p.bytes)
            .sum();
        self.texture_bytes
            .saturating_add(pool_bytes)
            .saturating_add(uploaded_bytes)
    }
    fn clear_frame(&mut self) {
        self.scenes.clear();
        self.batches.clear();
        self.vertices.clear();
        self.shader_start_time = 0.;
        // Previous draws have been submitted on the upload queue or discarded.
        self.cinematics.release_frame();
    }
    pub fn begin(&mut self) {
        let seconds = crate::IMPORTS
            .get()
            .Milliseconds
            .map(|ms| f64::from(unsafe { ms() }) / 1000.)
            .unwrap_or_else(|| self.clock.elapsed().as_secs_f64());
        self.begin_at(seconds);
    }
    pub(crate) fn begin_at(&mut self, seconds: f64) {
        self.clear_frame();
        self.frame_seconds = seconds;
        self.foliage_thresholds = self
            .foliage_cvars
            .map(|p| unsafe { p.as_ref() }.map_or(0.75, |cv| cv.value.clamp(0., 1.)));
        self.visible = self.gpu.resize();
        let [w, h] = self.gpu.logical;
        self.window([0, 0, w, h], [0., w as f32, h as f32, 0.]);
    }
    #[allow(dead_code)]
    pub fn set_2d_initial_shader_time(&mut self, time: f32) {
        self.shader_start_time = if time.is_finite() && time >= 0. {
            f64::from(time)
        } else {
            0.
        };
    }
    pub fn push_scene(&mut self, scene: crate::world_gpu::Scene) {
        self.scenes.push((self.batches.len(), scene));
    }
    pub fn window(&mut self, viewport: [i32; 4], bounds: [f32; 4]) {
        self.viewport = viewport;
        self.clip = viewport;
        self.bounds = bounds;
        self.update_drawable_clip();
    }
    pub fn scissor(&mut self, clip: [i32; 4]) {
        self.clip = clip;
        self.update_drawable_clip();
    }
    fn update_drawable_clip(&mut self) {
        self.cached_clip = self.drawable_clip();
    }
    fn drawable_clip(&self) -> Option<[u32; 4]> {
        let [w, h] = self.gpu.logical.map(f64::from);
        let [dw, dh] = self.gpu.drawable().map(f64::from);
        let [x, y, cw, ch] = self.clip.map(f64::from);
        let [vx, vy, vw, vh] = self.viewport.map(f64::from);
        let px = |x: f64| (x * dw / w).round().clamp(0., dw) as u32;
        let py = |y: f64| ((h - y) * dh / h).round().clamp(0., dh) as u32;
        let (l, r, t, b) = (
            px(x.max(vx)),
            px((x + cw).min(vx + vw)),
            py((y + ch).min(vy + vh)),
            py(y.max(vy)),
        );
        (r > l && b > t).then(|| [l, t, r - l, b - t])
    }
    pub fn draw(
        &mut self,
        points: &[[f32; 2]],
        uv: &[[f32; 2]],
        indices: &[usize],
        picture: Picture,
    ) {
        if !self.visible {
            return;
        }
        let Some(clip) = self.cached_clip else {
            return;
        };
        let [w, h] = self.gpu.logical.map(|i| i as f32);
        let [x, y, vw, vh] = self.viewport.map(|i| i as f32);
        let [l, r, b, t] = self.bounds;
        if r == l || t == b || w == 0. || h == 0. {
            return;
        }
        if indices.iter().any(|&i| i >= points.len() || i >= uv.len()) {
            return;
        }
        let sx = (2. * vw) / ((r - l) * w);
        let sy = (2. * vh) / ((t - b) * h);
        let bx = 2. * x / w - 1.;
        let by = 2. * y / h - 1.;
        let textures = &self.textures;
        let stages_vec = &self.stages_vec;
        let fallback = &self.white.group.ui;
        let seconds = eval_2d_shader_time(self.frame_seconds, self.shader_start_time);
        let boundary = self.scenes.last().map_or(0, |(end, _)| *end);
        let foliage = self.foliage_thresholds;
        let vertices = &mut self.vertices;
        let batches = &mut self.batches;
        let mut emit = |group: &wgpu::BindGroup, blend, test: AlphaTest, color| {
            let start = vertices.len() as u32;
            vertices.reserve(indices.len());
            for &i in indices {
                let [vx, vy] = points[i];
                vertices.push(Vertex {
                    xy: [(vx - l) * sx + bx, (vy - b) * sy + by],
                    uv: uv[i],
                    color,
                    alpha_test: test as u32,
                    foliage,
                });
            }
            let end = vertices.len() as u32;
            if let Some(last) = batches[boundary..].last_mut()
                && same_batch(last.clip, clip, &last.group, group, last.blend, blend)
            {
                last.range.end = end;
                return;
            }
            batches.push(Batch {
                group: group.clone(),
                blend,
                clip,
                range: start..end,
            });
        };
        match picture {
            Picture::Shader(handle) | Picture::Glyph(handle) => {
                let stages = usize::try_from(handle)
                    .ok()
                    .filter(|&i| i > 0)
                    .and_then(|i| stages_vec.get(i))
                    .and_then(Option::as_deref);
                if let Some(stages) = stages {
                    for (index, stage) in stages.iter().enumerate() {
                        if stage.handles.is_empty() {
                            continue;
                        }
                        let def = &stage.definition;
                        let frame = def.frame(seconds, stage.handles.len());
                        let tex_handle = stage.handles[frame];
                        let group = usize::try_from(tex_handle)
                            .ok()
                            .and_then(|i| textures.get(i))
                            .and_then(Option::as_ref)
                            .map_or(fallback, |t| &t.group.ui);
                        emit(
                            group,
                            def.blend,
                            def.test,
                            if index == 0 && matches!(picture, Picture::Glyph(_)) {
                                self.color
                            } else {
                                def.color(self.color, seconds)
                            },
                        );
                    }
                } else {
                    let group = usize::try_from(handle)
                        .ok()
                        .and_then(|i| textures.get(i))
                        .and_then(Option::as_ref)
                        .map_or(fallback, |t| &t.group.ui);
                    emit(group, Blend::ALPHA, AlphaTest::None, self.color);
                }
            }
            Picture::AddBox => emit(fallback, Blend::ADD, AlphaTest::None, self.color),
            Picture::Cinematic(slot) => {
                if let Some((_, pic)) = self.cinematics.slots.get(slot) {
                    emit(&pic.groups.ui, Blend::OPAQUE, AlphaTest::None, self.color);
                }
            }
        }
    }
    pub fn draw_font_string(
        &mut self,
        font: &Font,
        text: &[u8],
        x: f32,
        y: f32,
        scale: [f32; 2],
    ) {
        if !self.visible || text.is_empty() {
            return;
        }
        let Some(clip) = self.cached_clip else {
            return;
        };
        let [w, h] = self.gpu.logical.map(|i| i as f32);
        let [vx, vy, vw, vh] = self.viewport.map(|i| i as f32);
        let [l, r, b, t] = self.bounds;
        if r == l || t == b || w == 0. || h == 0. {
            return;
        }
        let sx = (2. * vw) / ((r - l) * w);
        let sy = (2. * vh) / ((t - b) * h);
        let bx = 2. * vx / w - 1.;
        let by = 2. * vy / h - 1.;
        let seconds = eval_2d_shader_time(self.frame_seconds, self.shader_start_time);
        let boundary = self.scenes.last().map_or(0, |(end, _)| *end);
        let color = self.color;
        let foliage = self.foliage_thresholds;

        let textures = &self.textures;
        let stages_vec = &self.stages_vec;
        let fallback = &self.white.group.ui;
        let vertices = &mut self.vertices;
        let batches = &mut self.batches;
        vertices.reserve(text.len().min(1024) * 6);

        let mut active_single: Option<(i32, u32)> = None;

        font.layout(text, |[dx, dy, gw, gh], uv, handle| {
            let gx = (x + dx) * scale[0];
            let gy = (y + dy) * scale[1];
            let gx1 = gx + gw * scale[0];
            let gy1 = gy + gh * scale[1];
            let x0 = (gx - l) * sx + bx;
            let y0 = (gy - b) * sy + by;
            let x1 = (gx1 - l) * sx + bx;
            let y1 = (gy1 - b) * sy + by;

            if let Some((cached_handle, alpha_test)) = active_single
                && cached_handle == handle
            {
                push_ui_quad(vertices, x0, y0, x1, y1, uv, color, alpha_test, foliage);
                return;
            }

            if active_single.take().is_some()
                && let Some(last) = batches[boundary..].last_mut()
            {
                last.range.end = vertices.len() as u32;
            }

            match resolve_glyph_page(handle, seconds, textures, stages_vec, fallback) {
                GlyphPageMode::Skip => {}
                GlyphPageMode::Single {
                    group,
                    blend,
                    alpha_test,
                } => {
                    let start = vertices.len() as u32;
                    push_ui_quad(vertices, x0, y0, x1, y1, uv, color, alpha_test, foliage);
                    let end = vertices.len() as u32;
                    if let Some(last) = batches[boundary..].last_mut()
                        && same_batch(last.clip, clip, &last.group, group, last.blend, blend)
                    {
                        last.range.end = end;
                    } else {
                        batches.push(Batch {
                            group: group.clone(),
                            blend,
                            clip,
                            range: start..end,
                        });
                    }
                    active_single = Some((handle, alpha_test));
                }
                GlyphPageMode::Multi(stages) => {
                    for (index, stage) in stages.iter().enumerate() {
                        if stage.handles.is_empty() {
                            continue;
                        }
                        let def = &stage.definition;
                        let frame = def.frame(seconds, stage.handles.len());
                        let tex_handle = stage.handles[frame];
                        let group = usize::try_from(tex_handle)
                            .ok()
                            .and_then(|i| textures.get(i))
                            .and_then(Option::as_ref)
                            .map_or(fallback, |t| &t.group.ui);
                        let stage_color = if index == 0 {
                            color
                        } else {
                            def.color(color, seconds)
                        };
                        let start = vertices.len() as u32;
                        push_ui_quad(
                            vertices,
                            x0,
                            y0,
                            x1,
                            y1,
                            uv,
                            stage_color,
                            def.test as u32,
                            foliage,
                        );
                        let end = vertices.len() as u32;
                        if let Some(last) = batches[boundary..].last_mut()
                            && same_batch(last.clip, clip, &last.group, group, last.blend, def.blend)
                        {
                            last.range.end = end;
                        } else {
                            batches.push(Batch {
                                group: group.clone(),
                                blend: def.blend,
                                clip,
                                range: start..end,
                            });
                        }
                    }
                }
            }
        });

        if active_single.is_some()
            && let Some(last) = batches[boundary..].last_mut()
        {
            last.range.end = vertices.len() as u32;
        }
    }
    pub fn quad(&mut self, rect: [f32; 4], uv: [f32; 4], shader: i32, rotation: [f32; 2]) {
        let mut rect = rect;
        if rect[2] <= 0. {
            let tex = self.texture(shader);
            rect[2] = tex.width as f32;
            rect[3] = tex.height as f32;
        }
        self.quad_sized(rect, uv, Picture::Shader(shader), rotation);
    }
    pub fn quad_sized(
        &mut self,
        rect: [f32; 4],
        uv: [f32; 4],
        picture: Picture,
        rotation: [f32; 2],
    ) {
        let [x, y, w, h] = rect;
        let [cos, sin] = rotation;
        let center = [x + w * 0.5, y + h * 0.5];
        let points = [[-0.5, -0.5], [0.5, -0.5], [-0.5, 0.5], [0.5, 0.5]].map(|[dx, dy]| {
            [
                center[0] + dx * w * cos - dy * h * sin,
                center[1] + dx * w * sin + dy * h * cos,
            ]
        });
        let [s, t, u, v] = uv;
        self.draw(
            &points,
            &[[s, t], [u, t], [s, v], [u, v]],
            &[0, 1, 2, 2, 1, 3],
            picture,
        );
    }
    pub fn tile(&mut self, rect: [f32; 4], shader: i32, dx: i32, dy: i32) {
        let [x, y, mut w, mut h] = rect;
        let tex = self.texture(shader);
        let (tw, th) = (tex.width as f32, tex.height as f32);
        if w <= 0. {
            w = tw;
            h = th
        }
        self.quad(
            [x + dx as f32, y + dy as f32, w, h],
            [x / tw, y / th, (x + w) / tw, (y + h) / th],
            shader,
            [1., 0.],
        )
    }
    pub fn raw(&mut self, mut rect: [f32; 4], cols: u32, rows: u32, data: &[u8]) {
        if !self.visible || !self.gpu.valid_picture(cols, rows, data) {
            return;
        }
        let slot = self
            .cinematics
            .acquire([cols, rows], || self.gpu.create_picture(cols, rows, false));
        // Picture::Cinematic renders with Blend::OPAQUE, ignoring source alpha without
        // copying or rewriting the frame buffer on the CPU.
        self.gpu.write_picture(&self.cinematics.slots[slot].1, data);
        if rect[2] <= 0. {
            rect[2] = cols as f32;
            rect[3] = rows as f32;
        }
        let color = self.color;
        self.color = [1.; 4];
        self.quad_sized(rect, [0., 0., 1., 1.], Picture::Cinematic(slot), [1., 0.]);
        self.color = color;
    }
    #[allow(dead_code)]
    pub fn upload_cinematic(
        &mut self,
        handle: i32,
        cols: u32,
        rows: u32,
        data: &[u8],
        dirty: bool,
    ) {
        if handle < 0 || !self.gpu.valid_picture(cols, rows, data) {
            return;
        }
        let size = [cols, rows];
        let needs_alloc = self
            .uploaded_cinematics
            .get(&handle)
            .is_none_or(|(current, _)| *current != size);
        if !needs_alloc && !dirty {
            return;
        }
        // Match GL1 RE_UploadCinematic RGB8 storage by forcing opaque alpha.
        self.cinematic_rgba.clear();
        self.cinematic_rgba.extend_from_slice(data);
        for pixel in self.cinematic_rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        if needs_alloc {
            let picture = self.gpu.create_picture(cols, rows, true);
            self.gpu.write_picture(&picture, &self.cinematic_rgba);
            self.uploaded_cinematics.insert(handle, (size, picture));
        } else if let Some((_, picture)) = self.uploaded_cinematics.get(&handle) {
            self.gpu.write_picture(picture, &self.cinematic_rgba);
        }
    }
    #[allow(dead_code)]
    pub fn cinematic_groups(&self, handle: i32) -> Option<&crate::metal::PictureGroups> {
        self.uploaded_cinematics
            .get(&handle)
            .map(|(_, picture)| &picture.groups)
    }
    #[allow(dead_code)]
    pub fn draw_line_loop(&mut self, points: &[[f32; 2]]) {
        if points.len() < 2 || !self.visible {
            return;
        }
        let [_, _, vw, vh] = self.viewport.map(|i| i as f32);
        let [l, r, b, t] = self.bounds;
        if vw == 0. || vh == 0. || r == l || t == b {
            return;
        }
        let pixel_size = [(r - l).abs() / vw.abs(), (t - b).abs() / vh.abs()];
        let (verts, uvs, indices) = line_loop_quads(points, pixel_size);
        if !indices.is_empty() {
            self.draw(&verts, &uvs, &indices, Picture::Shader(0));
        }
    }
    fn effects(&self) -> crate::post::Effects {
        let [gamma, bloom, sharpen] = self.effect_cvars;
        let value = |p: *const cvar_t, default, min, max| {
            unsafe { p.as_ref() }
                .map(|cv| cv.value)
                .filter(|v| v.is_finite())
                .unwrap_or(default)
                .clamp(min, max)
        };
        crate::post::Effects {
            gamma: value(gamma, 1., 0.5, 3.),
            bloom: value(bloom, 0.25, 0., 1.),
            sharpen: value(sharpen, 0.35, 0., 1.),
        }
    }
    pub fn draw_to(&mut self, view: &wgpu::TextureView) -> Result<(), wgpu::SurfaceError> {
        let effects = self.effects();
        self.gpu
            .draw_to(view, &self.vertices, &self.batches, &self.scenes, effects)
            .map(|_| ())
    }
    pub fn draw_offscreen(&mut self) -> Result<wgpu::Texture, wgpu::SurfaceError> {
        let effects = self.effects();
        self.gpu
            .present_offscreen(&self.vertices, &self.batches, &self.scenes, effects)
    }
    // CL_SaveShot_f submits a menu-free scene and calls screenshot synchronously before EndFrame.
    pub fn request_capture(&mut self, request: crate::capture::Request, sized: bool) {
        if !self.visible {
            crate::log("wgpu: screenshot dropped because the window is not visible\n");
            return;
        }
        if sized && !self.scenes.is_empty() {
            let target = self.gpu.capture_target();
            let result = self
                .draw_to(&target.create_view(&Default::default()))
                .map_err(|e| e.to_string())
                .and_then(|()| crate::capture::read(&self.gpu.device, &self.gpu.queue, &target));
            match result {
                Ok(img) => crate::capture::write(img, vec![request]),
                Err(e) => crate::log(&format!("wgpu readback: {e}\n")),
            }
        } else {
            self.captures.push(request);
        }
    }
    fn present(&mut self) -> Result<(), wgpu::SurfaceError> {
        if self.gpu.is_offscreen() {
            let target = self.draw_offscreen()?;
            if !self.captures.is_empty() {
                let requests = std::mem::take(&mut self.captures);
                match crate::capture::read(&self.gpu.device, &self.gpu.queue, &target) {
                    Ok(img) => crate::capture::write(img, requests),
                    Err(e) => crate::log(&format!("wgpu readback: {e}\n")),
                }
            }
            return Ok(());
        }
        if self.captures.is_empty() {
            let effects = self.effects();
            let allow_direct_ui = self.video_capture_frames == 0;
            self.video_capture_frames = self.video_capture_frames.saturating_sub(1);
            let frame = self.gpu.present_surface(
                &self.vertices,
                &self.batches,
                &self.scenes,
                effects,
                allow_direct_ui,
            )?;
            frame.present();
            return Ok(());
        }
        let frame = self.gpu.acquire_frame()?;
        self.draw_to(&frame.texture.create_view(&Default::default()))?;
        if !self.captures.is_empty() {
            // Some presentation backends only allow render-attachment usage on the surface.
            let offscreen;
            let source = if frame
                .texture
                .usage()
                .contains(wgpu::TextureUsages::COPY_SRC)
            {
                &frame.texture
            } else {
                offscreen = self.gpu.capture_target();
                self.gpu
                    .copy_presented_frame(&offscreen.create_view(&Default::default()));
                &offscreen
            };
            let requests = std::mem::take(&mut self.captures);
            match crate::capture::read(&self.gpu.device, &self.gpu.queue, source) {
                Ok(img) => crate::capture::write(img, requests),
                Err(e) => crate::log(&format!("wgpu readback: {e}\n")),
            }
        }
        frame.present();
        Ok(())
    }
    pub fn end(&mut self) {
        if self.visible
            && let Err(e) = self.present()
            && e != wgpu::SurfaceError::Timeout
        {
            crate::log(&format!("wgpu presentation failed: {e}\n"));
        }
        self.clear_frame();
    }
}
fn same_batch<T: PartialEq>(
    a: [u32; 4],
    b: [u32; 4],
    texture: &T,
    next: &T,
    blend: Blend,
    next_blend: Blend,
) -> bool {
    a == b && texture == next && blend == next_blend
}
#[derive(Clone)]
pub struct ResolvedStage {
    pub definition: assets::Stage,
    pub handles: Vec<i32>,
}
#[derive(Clone)]
struct RemapBackup {
    handle: i32,
    stages: Option<Vec<ResolvedStage>>,
    autosprite: bool,
}
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebugLine {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub color: [f32; 4],
}

fn collect_pinned_handles(
    font_handles: &HashSet<i32>,
    stages: &HashMap<i32, Vec<ResolvedStage>>,
) -> HashSet<i32> {
    let mut pinned = HashSet::with_capacity(font_handles.len() + 1);
    pinned.insert(0);
    for &handle in font_handles {
        if handle > 0 {
            pinned.insert(handle);
            if let Some(resolved) = stages.get(&handle) {
                for stage in resolved {
                    for &frame in &stage.handles {
                        if frame > 0 {
                            pinned.insert(frame);
                        }
                    }
                }
            }
        }
    }
    pinned
}

#[allow(clippy::too_many_arguments)]
fn reset_shader_state<T>(
    textures: &mut Vec<Option<Texture<T>>>,
    free_slots: &mut Vec<i32>,
    texture_bytes: &mut usize,
    stages: &mut HashMap<i32, Vec<ResolvedStage>>,
    stages_vec: &mut Vec<Option<Vec<ResolvedStage>>>,
    shader_meta: &mut Vec<ShaderMeta>,
    materials: &MaterialDb,
    extra_images: &mut HashMap<(String, bool), i32>,
    lookup: &mut HashMap<String, i32>,
    autosprites: &mut HashSet<i32>,
    shader_remaps: &mut HashMap<String, String>,
    remap_backups: &mut HashMap<String, RemapBackup>,
    font_handles: &HashSet<i32>,
) {
    // Restore remapped handles before collecting pinned slots so font handles retain
    // their original textures and stages.
    let mut restored_handles = Vec::new();
    for (key, backup) in remap_backups.drain() {
        lookup.insert(key, backup.handle);
        match backup.stages {
            Some(original) => set_stage_slot(stages, stages_vec, backup.handle, original),
            None => remove_stage_slot(stages, stages_vec, backup.handle),
        }
        if backup.autosprite {
            autosprites.insert(backup.handle);
        } else {
            autosprites.remove(&backup.handle);
        }
        restored_handles.push(backup.handle);
    }
    shader_remaps.clear();

    let pinned = collect_pinned_handles(font_handles, stages);

    for (index, slot) in textures.iter_mut().enumerate().skip(1) {
        let handle = index as i32;
        if !pinned.contains(&handle) {
            if let Some(old) = slot.take() {
                *texture_bytes = texture_bytes.saturating_sub(old.bytes);
            }
            if let Some(st_slot) = stages_vec.get_mut(index) {
                *st_slot = None;
            }
            if let Some(meta_slot) = shader_meta.get_mut(index) {
                *meta_slot = ShaderMeta::white_default();
            }
        }
    }
    while textures.len() > 1 && textures.last().is_some_and(Option::is_none) {
        textures.pop();
    }
    stages_vec.truncate(textures.len());
    shader_meta.truncate(textures.len());
    if stages_vec.len() < textures.len() {
        stages_vec.resize_with(textures.len(), || None);
    }
    if shader_meta.len() < textures.len() {
        shader_meta.resize_with(textures.len(), ShaderMeta::white_default);
    }
    free_slots.clear();
    for index in (1..textures.len()).rev() {
        if textures[index].is_none() {
            free_slots.push(index as i32);
        }
    }

    stages.retain(|handle, _| pinned.contains(handle));
    extra_images.retain(|_, handle| pinned.contains(handle));
    lookup.retain(|_, handle| *handle > 0 && pinned.contains(handle));
    autosprites.retain(|handle| pinned.contains(handle));

    for handle in restored_handles {
        if pinned.contains(&handle) {
            sync_shader_meta_slot(
                textures,
                stages_vec,
                autosprites,
                shader_remaps,
                materials,
                shader_meta,
                handle,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_shader_remap<T>(
    old_key: &str,
    new_key: &str,
    new_handle: i32,
    time_offset: &str,
    textures: &[Option<Texture<T>>],
    lookup: &mut HashMap<String, i32>,
    stages: &mut HashMap<i32, Vec<ResolvedStage>>,
    stages_vec: &mut Vec<Option<Vec<ResolvedStage>>>,
    shader_meta: &mut Vec<ShaderMeta>,
    materials: &MaterialDb,
    autosprites: &mut HashSet<i32>,
    shader_remaps: &mut HashMap<String, String>,
    remap_backups: &mut HashMap<String, RemapBackup>,
) {
    if old_key.is_empty() {
        return;
    }
    if new_key.is_empty() || new_key == old_key {
        let was_remapped = shader_remaps.remove(old_key).is_some();
        if let Some(backup) = remap_backups.remove(old_key) {
            lookup.insert(old_key.to_string(), backup.handle);
            match backup.stages {
                Some(original) => set_stage_slot(stages, stages_vec, backup.handle, original),
                None => remove_stage_slot(stages, stages_vec, backup.handle),
            }
            if backup.autosprite {
                autosprites.insert(backup.handle);
            } else {
                autosprites.remove(&backup.handle);
            }
            sync_shader_meta_slot(
                textures,
                stages_vec,
                autosprites,
                shader_remaps,
                materials,
                shader_meta,
                backup.handle,
            );
        } else if was_remapped {
            lookup.remove(old_key);
        }
        return;
    }

    if !remap_backups.contains_key(old_key)
        && let Some(&old_handle) = lookup.get(old_key).filter(|&&h| h > 0)
    {
        remap_backups.insert(
            old_key.to_string(),
            RemapBackup {
                handle: old_handle,
                stages: stages.get(&old_handle).cloned(),
                autosprite: autosprites.contains(&old_handle),
            },
        );
    }

    shader_remaps.insert(old_key.to_string(), new_key.to_string());

    if new_handle <= 0 {
        if let Some(backup) = remap_backups.get(old_key) {
            sync_shader_meta_slot(
                textures,
                stages_vec,
                autosprites,
                shader_remaps,
                materials,
                shader_meta,
                backup.handle,
            );
        }
        return;
    }

    let offset = time_offset
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.);

    lookup.insert(old_key.to_string(), new_handle);

    if let Some(backup) = remap_backups.get(old_key) {
        let old_handle = backup.handle;
        if old_handle != new_handle {
            let mut remapped_stages = stages.get(&new_handle).cloned().unwrap_or_else(|| {
                vec![ResolvedStage {
                    definition: assets::Stage {
                        lightmap: true,
                        blend: Blend::OPAQUE,
                        rgb_gen: assets::Generator::Global,
                        alpha_gen: assets::Generator::Global,
                        ..Default::default()
                    },
                    handles: vec![new_handle],
                }]
            });
            if offset != 0. {
                for stage in &mut remapped_stages {
                    stage.definition.phase -= offset;
                    if let assets::Generator::Wave(wave) = &mut stage.definition.rgb_gen {
                        wave.phase -= offset * wave.frequency;
                    }
                    if let assets::Generator::Wave(wave) = &mut stage.definition.alpha_gen {
                        wave.phase -= offset * wave.frequency;
                    }
                }
            }
            set_stage_slot(stages, stages_vec, old_handle, remapped_stages);
            if autosprites.contains(&new_handle) {
                autosprites.insert(old_handle);
            } else {
                autosprites.remove(&old_handle);
            }
            sync_shader_meta_slot(
                textures,
                stages_vec,
                autosprites,
                shader_remaps,
                materials,
                shader_meta,
                old_handle,
            );
        }
    }
}
pub struct FogSettings {
    near: *const cvar_t,
    farclip: *const cvar_t,
    picmip: *const cvar_t,
    colorbits: *const cvar_t,
    distance: *const cvar_t,
    sky_distance: *const cvar_t,
    bias: *const cvar_t,
    color: *const cvar_t,
    nofog: *const cvar_t,
    nocull: *const cvar_t,
}
impl FogSettings {
    fn new(ri: &RefImport) -> Self {
        let get = |key: &CStr, value: &CStr, flags: i32| {
            ri.Cvar_Get.map_or(ptr::null(), |f| unsafe {
                f(key.as_ptr(), value.as_ptr(), flags)
            })
        };
        Self {
            near: get(c"r_znear", c"4", 512),
            farclip: get(c"r_farclip", c"0", ARCHIVE),
            picmip: get(c"r_picmip", c"0", ARCHIVE | LATCH),
            colorbits: get(c"r_colorbits", c"0", ARCHIVE | LATCH),
            distance: get(c"r_farplane", c"0", 512),
            sky_distance: get(c"r_skybox_farplane", c"0", 512),
            bias: get(c"r_farplane_bias", c"0", 512),
            color: get(c"r_farplane_color", c".5 .5 .5", 512),
            nofog: get(c"r_farplane_nofog", c"0", 512),
            nocull: get(c"r_farplane_nocull", c"0", 512),
        }
    }
    pub fn near(&self) -> f32 {
        unsafe { self.near.as_ref() }.map_or(4., |v| v.value.clamp(0.001, 200.))
    }
    pub fn apply(&self, rd: &mut refdef_t, portal: bool) -> bool {
        let value = |p: *const cvar_t| unsafe { p.as_ref() }.map_or(0., |v| v.value);
        let mut clip = value(self.farclip);
        if clip == 0. && (value(self.picmip) > 1. || value(self.colorbits) == 16.) {
            clip = 2800.;
        }
        if !portal && clip > 0. && rd.farclipOverride > -0.99 && rd.farclipOverride < 15900. {
            let cutoff = if rd.farclipOverride != 0. {
                rd.farclipOverride
            } else {
                clip
            };
            if rd.farplaneColorOverride.iter().all(|v| *v >= 0.) {
                rd.farplane_color = rd.farplaneColorOverride;
            }
            if rd.farplane_distance <= 0. || cutoff <= rd.farplane_distance {
                rd.farplane_bias = if rd.farplane_bias == 0. || rd.farplane_distance <= 500. {
                    cutoff * 0.18
                } else {
                    cutoff / rd.farplane_distance
                };
                rd.farplane_distance = cutoff;
            }
            rd.farplane_cull = 1;
        }
        let distance = value(if portal {
            self.sky_distance
        } else {
            self.distance
        });
        if distance > 0. {
            rd.farplane_distance = distance;
            rd.farplane_bias = value(self.bias);
            rd.farplane_cull = (value(self.nocull) <= 0.).into();
            if let Some(rgb) = unsafe { self.color.as_ref() }
                .and_then(|v| crate::sky::parse_farplane_color(&unsafe { assets::name_cow(v.string) }))
            {
                rd.farplane_color = rgb;
            }
        } else if rd.farplane_bias == 0. {
            rd.farplane_bias = rd.farplane_distance * 0.18;
        }
        value(self.nofog) == 0.
    }
}
#[derive(Clone)]
pub(crate) struct PrewarmedTexture {
    pub groups: PictureGroups,
    pub logical_w: u32,
    pub logical_h: u32,
    pub bytes: usize,
    pub claimed: bool,
}

/// Keyed by `(image_path_lower, picmip_applied, mipmaps, clamp)`.
pub(crate) type PrewarmedTexKey = (String, bool, bool, bool);

pub struct Renderer {
    pub image_options: assets::ImageOptions,
    pub(crate) picmip: u32,
    swap_interval_cvar: *const cvar_t,
    fullscreen_cvar: *const cvar_t,
    nograb_cvar: *const cvar_t,
    pub shadows: *const cvar_t,
    pub stencil_bits: i32,
    pub entity_light_scale: *const cvar_t,
    pub fog: FogSettings,
    pub ui: Ui,
    lookup: HashMap<String, i32>,
    #[allow(dead_code)]
    pub shader_remaps: HashMap<String, String>,
    remap_backups: HashMap<String, RemapBackup>,
    font_handles: HashSet<i32>,
    pub materials: MaterialDb,
    pub shader_db_key16: [u8; 16],
    pub cache_writers: CacheWriterPool,
    pub cache_max_bytes: u64,
    pub(crate) prewarmed_textures: HashMap<PrewarmedTexKey, PrewarmedTexture>,
    pub(crate) prewarmed_missing: HashSet<String>,
    tcache_target: Option<(PathBuf, [u8; 32])>,
    recording_ent_textures: bool,
    recorded_ent_dirty: bool,
    recorded_ent_textures: HashMap<PrewarmedTexKey, CachedEntTextureInput>,
    recorded_ent_missing: HashSet<String>,
    ent_loose_tracker: Option<LooseTracker>,
    pub autosprites: HashSet<i32>,
    pub models: crate::tiki::ModelRegistry,
    extra_images: HashMap<(String, bool), i32>,
    pub sprites: HashMap<i32, crate::scene::SpriteModel>,
    pub map: Option<crate::scene::Map>,
    // This allocation stays fixed until shutdown because GetRenderEntity lends pointers to the client.
    pub frame_entities: Vec<refEntity_t>,
    #[allow(dead_code)]
    pub debug_lines: Vec<DebugLine>,
    pub submission: crate::scene::Submission,
    pub pending_vis: *const u8,
    pub front: std::time::Duration,
    pub fonts: Vec<Font>,
    fonts_by_name: HashMap<String, usize>,
    fonts_by_ptr: HashMap<usize, usize>,
    pub timing: bool,
    pub awaiting_first_3d_frame: bool,
    pub first_3d_scene_start: Option<std::time::Instant>,
}
const ARCHIVE: i32 = 1;
const LATCH: i32 = 32;

fn cvar(ri: &RefImport, name: &CStr, default: &CStr, flags: i32) -> i32 {
    let cv = ri
        .Cvar_Get
        .map(|get| unsafe { get(name.as_ptr(), default.as_ptr(), flags) })
        .unwrap_or(ptr::null_mut());
    unsafe { cv.as_ref() }.map_or_else(
        || {
            default
                .to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        },
        |v| v.integer,
    )
}
#[inline]
fn read_cached_cvar(
    ri: &RefImport,
    ptr: *const cvar_t,
    name: &CStr,
    default: &CStr,
    flags: i32,
    default_int: i32,
) -> i32 {
    let Some(cv) = (unsafe { ptr.as_ref() }) else {
        return default_int;
    };
    // Promote pending latchedString if a previous renderer registered this cvar with CVAR_LATCH.
    if !cv.latchedString.is_null() {
        return cvar(ri, name, default, flags);
    }
    cv.integer
}
pub fn image_options(ri: &RefImport) -> assets::ImageOptions {
    assets::ImageOptions {
        load_jpg: cvar(ri, c"r_loadjpg", c"1", LATCH) != 0,
        compressed: cvar(ri, c"r_ext_compressed_textures", c"0", ARCHIVE | LATCH) != 0
            && cvar(ri, c"r_allowExtensions", c"1", ARCHIVE | LATCH) != 0,
    }
}
fn record_fullscreen(ri: &RefImport, enabled: bool) {
    if let Some(set) = ri.Cvar_Set {
        let value = if enabled { c"1" } else { c"0" };
        unsafe { set(c"r_fullscreen".as_ptr(), value.as_ptr()) };
    }
}

fn requested_fullscreen_cached(
    ri: &RefImport,
    fullscreen_cvar: *const cvar_t,
    nograb_cvar: *const cvar_t,
) -> bool {
    let requested = read_cached_cvar(ri, fullscreen_cvar, c"r_fullscreen", c"1", ARCHIVE, 1) != 0;
    if requested {
        let nograb = unsafe { nograb_cvar.as_ref() }.map_or_else(
            || {
                ri.Cvar_VariableIntegerValue
                    .is_some_and(|read| unsafe { read(c"in_nograb".as_ptr()) != 0 })
            },
            |cv| cv.integer != 0,
        );
        if nograb {
            crate::log("Fullscreen not allowed with in_nograb 1\n");
            record_fullscreen(ri, false);
            return false;
        }
    }
    requested
}

fn insert_font_entry(
    fonts: &mut Vec<Font>,
    fonts_by_name: &mut HashMap<String, usize>,
    fonts_by_ptr: &mut HashMap<usize, usize>,
    key: String,
    font: Font,
) -> *mut fontheader_t {
    let idx = fonts.len();
    fonts.push(font);
    let header_ptr = ptr::from_mut(&mut *fonts[idx].header);
    fonts_by_name.insert(key, idx);
    fonts_by_ptr.insert(header_ptr as usize, idx);
    header_ptr
}

#[inline]
fn lookup_font_by_ptr<'a>(
    fonts: &'a [Font],
    fonts_by_ptr: &HashMap<usize, usize>,
    ptr: *const fontheader_t,
) -> Option<&'a Font> {
    if ptr.is_null() {
        return None;
    }
    let &idx = fonts_by_ptr.get(&(ptr as usize))?;
    fonts.get(idx)
}

impl Renderer {
    pub fn new(ri: &RefImport) -> Result<Self, String> {
        let picmip = cvar(ri, c"r_picmip", c"0", ARCHIVE | LATCH);
        let cap = cvar(ri, c"r_picmip_cap", c"0", ARCHIVE | LATCH);
        if cap > picmip
            && let Some(set) = ri.Cvar_Set
            && let Ok(value) = CString::new(cap.to_string())
        {
            unsafe {
                set(c"r_picmip".as_ptr(), value.as_ptr());
            }
        }
        let effective_picmip = picmip.max(cap).clamp(0, 4) as u32;
        // Expansion clients and map scripts select both the BSP and their entity population here.
        cvar(
            ri,
            c"r_largemap",
            if picmip.max(cap) < 2 { c"1" } else { c"0" },
            0,
        );
        let mode = cvar(ri, c"r_mode", c"-2", ARCHIVE | LATCH);
        let modes = [
            [320, 240],
            [400, 300],
            [512, 384],
            [640, 480],
            [800, 600],
            [960, 720],
            [1024, 768],
            [1152, 864],
            [1280, 1024],
            [1600, 1200],
            [2048, 1536],
            [856, 480],
        ];
        let [w, h] = if mode == -2 {
            [0, 0]
        } else if mode == -1 {
            [
                cvar(ri, c"r_customwidth", c"1600", ARCHIVE | LATCH).clamp(1, 16384),
                cvar(ri, c"r_customheight", c"900", ARCHIVE | LATCH).clamp(1, 16384),
            ]
        } else {
            modes.get(mode as usize).copied().unwrap_or([1280, 720])
        };
        let headless =
            cvar(ri, c"r_headless", c"0", LATCH) != 0 || crate::env_enabled("MOHAA_HEADLESS");
        let timing = crate::timing_enabled(headless);
        let swap_interval_cvar = ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
            get(c"r_swapInterval".as_ptr(), c"0".as_ptr(), ARCHIVE)
        });
        let fullscreen_cvar = ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
            get(c"r_fullscreen".as_ptr(), c"1".as_ptr(), ARCHIVE)
        });
        let nograb_cvar = ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
            get(c"in_nograb".as_ptr(), c"0".as_ptr(), 0)
        });
        let (fullscreen, resizable, vsync) = if headless {
            (false, false, false)
        } else {
            (
                requested_fullscreen_cached(ri, fullscreen_cvar, nograb_cvar),
                cvar(ri, c"r_allowResize", c"0", ARCHIVE | LATCH) != 0,
                read_cached_cvar(ri, swap_interval_cvar, c"r_swapInterval", c"0", ARCHIVE, 0) != 0,
            )
        };
        let samples = if cvar(ri, c"r_wgpu_msaa", c"4", ARCHIVE | LATCH) >= 2 {
            4
        } else {
            1
        };
        let anisotropy = cvar(ri, c"r_wgpu_anisotropy", c"16", ARCHIVE | LATCH).clamp(1, 16) as u16;
        let effect_cvars = [
            (c"r_gamma", c"1"),
            (c"r_wgpu_bloom", c"0.25"),
            (c"r_wgpu_sharpen", c"0.35"),
        ]
        .map(|(name, default)| {
            ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                get(name.as_ptr(), default.as_ptr(), ARCHIVE)
            })
        });
        let init_start = std::time::Instant::now();
        let m = Gpu::new(
            w, h, fullscreen, resizable, vsync, samples, anisotropy, headless,
        )?;
        if timing {
            let [dw, dh] = m.drawable();
            crate::emit_timing(
                "wgpu_device_init",
                init_start.elapsed(),
                &format!(
                    "{} ({}) {}x{} headless={} msaa={}",
                    m.backend, m.adapter_name, dw, dh, headless, samples
                ),
            );
        }
        if !headless && m.fullscreen() != fullscreen {
            record_fullscreen(ri, m.fullscreen());
        }
        let cache_writers = CacheWriterPool::new();
        let cache_max_bytes = crate::cache::cache_max_bytes(ri);
        let mat_start = std::time::Instant::now();
        let (materials, shader_db_key16, shader_db_hit) =
            crate::cache::load_or_build_materials(ri, &cache_writers);
        if timing {
            let elapsed = mat_start.elapsed();
            if shader_db_hit {
                crate::emit_timing(
                    "wgpu_shader_db_cache_hit",
                    elapsed,
                    &format!("{} materials", materials.len()),
                );
            }
            crate::emit_timing(
                "wgpu_materials_parse",
                elapsed,
                &format!(
                    "{} materials (cache_hit={})",
                    materials.len(),
                    u8::from(shader_db_hit)
                ),
            );
        }
        Ok(Self {
            image_options: image_options(ri),
            picmip: effective_picmip,
            stencil_bits: cvar(
                ri,
                c"r_stencilbits",
                if cfg!(target_os = "linux") {
                    c"0"
                } else {
                    c"8"
                },
                ARCHIVE | LATCH,
            ),
            swap_interval_cvar,
            fullscreen_cvar,
            nograb_cvar,
            shadows: ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                get(c"cg_shadows".as_ptr(), c"1".as_ptr(), 0)
            }),
            entity_light_scale: ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                get(c"r_entlight_scale".as_ptr(), c"1.3".as_ptr(), 512)
            }),
            fog: FogSettings::new(ri),
            ui: Ui::new(m, ri, effect_cvars),
            lookup: HashMap::new(),
            shader_remaps: HashMap::new(),
            remap_backups: HashMap::new(),
            font_handles: HashSet::new(),
            materials,
            shader_db_key16,
            cache_writers,
            cache_max_bytes,
            prewarmed_textures: HashMap::new(),
            prewarmed_missing: HashSet::new(),
            tcache_target: None,
            recording_ent_textures: false,
            recorded_ent_dirty: false,
            recorded_ent_textures: HashMap::new(),
            recorded_ent_missing: HashSet::new(),
            ent_loose_tracker: None,
            autosprites: Default::default(),
            models: Default::default(),
            extra_images: HashMap::new(),
            sprites: HashMap::new(),
            map: None,
            submission: Default::default(),
            frame_entities: Vec::with_capacity(crate::scene::ENTITY_LIMIT),
            debug_lines: Vec::new(),
            pending_vis: ptr::null(),
            front: Default::default(),
            fonts: Vec::new(),
            fonts_by_name: HashMap::new(),
            fonts_by_ptr: HashMap::new(),
            timing,
            awaiting_first_3d_frame: false,
            first_3d_scene_start: None,
        })
    }
    #[allow(dead_code)]
    pub fn count_texture_memory(&self) -> i32 {
        self.ui.texture_bytes().min(i32::MAX as usize) as i32
    }
    #[allow(dead_code)]
    pub fn take_video_frame(
        &mut self,
        width: i32,
        height: i32,
        capture_buf: &mut [u8],
        encode_buf: &mut [u8],
        motion_jpeg: bool,
    ) -> Option<usize> {
        if width <= 0 || height <= 0 {
            return None;
        }
        // Keep internal targets populated (disable direct-to-swapchain UI) while AVI
        // recording is active so copy_presented_frame() captures HUD/UI on Surface outputs.
        self.ui.video_capture_frames = 4;
        let result =
            if self.ui.visible && (!self.ui.scenes.is_empty() || !self.ui.batches.is_empty()) {
                let target = self.ui.gpu.capture_target();
                self.ui
                    .draw_to(&target.create_view(&Default::default()))
                    .map_err(|e| e.to_string())
                    .and_then(|()| {
                        crate::capture::read_video_frame(
                            &self.ui.gpu.device,
                            &self.ui.gpu.queue,
                            &target,
                            width,
                            height,
                            capture_buf,
                            encode_buf,
                            motion_jpeg,
                        )
                    })
            } else {
                self.ui
                    .gpu
                    .capture_video_frame(width, height, capture_buf, encode_buf, motion_jpeg)
            };
        match result {
            Ok(len) => Some(len),
            Err(e) => {
                crate::log(&format!("wgpu video frame: {e}\n"));
                None
            }
        }
    }
    #[allow(dead_code)]
    pub fn add_debug_line(&mut self, start: [f32; 3], end: [f32; 3], color: [f32; 4]) {
        const MAX_DEBUG_LINES: usize = 16384;
        if self.debug_lines.len() >= MAX_DEBUG_LINES {
            return;
        }
        if !start
            .iter()
            .chain(&end)
            .chain(&color)
            .all(|v| v.is_finite())
        {
            return;
        }
        self.debug_lines.push(DebugLine { start, end, color });
    }
    pub fn config(&self) -> glconfig_t {
        let mut cfg: glconfig_t = unsafe { std::mem::zeroed() };
        assets::field(
            &mut cfg.renderer_string,
            &format!("wgpu ({})", self.ui.gpu.backend),
        );
        assets::field(&mut cfg.vendor_string, &self.ui.gpu.adapter_name);
        assets::field(
            &mut cfg.version_string,
            &format!("wgpu 24 / {}", self.ui.gpu.backend),
        );
        [cfg.vidWidth, cfg.vidHeight] = self.ui.gpu.logical;
        cfg.windowAspect = cfg.vidWidth as f32 / cfg.vidHeight.max(1) as f32;
        cfg.maxTextureSize = self.ui.gpu.max_texture() as i32;
        cfg.numTextureUnits = 2;
        cfg.depthBits = match crate::world_gpu::depth_format(&self.ui.gpu.device) {
            wgpu::TextureFormat::Depth32FloatStencil8 => 32,
            _ => 24,
        };
        cfg.stencilBits = if self.stencil_bits > 0 { 8 } else { 0 };
        cfg.colorBits = 32;
        cfg.isFullscreen = self.ui.gpu.fullscreen().into();
        cfg
    }
    /// Present the frame and return `true` if the caller must invoke `ri.IN_Restart()`
    /// outside the `STATE` borrow after a fullscreen transition.
    pub fn end_frame(&mut self, ri: &RefImport) -> bool {
        let offscreen = self.ui.gpu.is_offscreen();
        if self.ui.visible && !offscreen {
            let vsync = read_cached_cvar(
                ri,
                self.swap_interval_cvar,
                c"r_swapInterval",
                c"0",
                ARCHIVE,
                0,
            ) != 0;
            self.ui.gpu.set_vsync(vsync);
        }
        let first_3d = self.awaiting_first_3d_frame && !self.ui.scenes.is_empty();
        let frame_start = first_3d.then(std::time::Instant::now);
        let scene_count = self.ui.scenes.len();
        self.ui.end();
        if let Some(start) = frame_start {
            self.awaiting_first_3d_frame = false;
            self.finish_first_3d_frame_caching();
            let elapsed_start = self.first_3d_scene_start.take().unwrap_or(start);
            if self.timing {
                self.ui.gpu.wait_idle();
                let [dw, dh] = self.ui.gpu.drawable();
                crate::emit_timing(
                    "wgpu_first_3d_frame",
                    elapsed_start.elapsed(),
                    &format!("{dw}x{dh} scenes={scene_count}"),
                );
            }
        }
        if offscreen {
            return false;
        }
        let fullscreen = requested_fullscreen_cached(ri, self.fullscreen_cvar, self.nograb_cvar);
        if fullscreen != self.ui.gpu.fullscreen() {
            if let Err(e) = self.ui.gpu.set_fullscreen(fullscreen) {
                crate::log(&format!("SDL fullscreen switch failed: {e}\n"));
            }
            let actual = self.ui.gpu.fullscreen();
            if actual != fullscreen {
                record_fullscreen(ri, actual);
            }
            return true;
        }
        false
    }
    pub(crate) fn clear_ent_texture_cache_state(&mut self) {
        self.prewarmed_textures.clear();
        self.prewarmed_missing.clear();
        self.tcache_target = None;
        self.recording_ent_textures = false;
        self.recorded_ent_dirty = false;
        self.recorded_ent_textures.clear();
        self.recorded_ent_missing.clear();
        self.ent_loose_tracker = None;
    }
    pub(crate) fn start_ent_texture_recording(
        &mut self,
        tcache_path: PathBuf,
        config_hash: [u8; 32],
        ri: &RefImport,
    ) {
        self.tcache_target = Some((tcache_path, config_hash));
        self.recording_ent_textures = true;
        self.recorded_ent_dirty = false;
        self.recorded_ent_textures.clear();
        self.recorded_ent_missing.clear();
        self.ent_loose_tracker = Some(LooseTracker::new(&SearchDirs::from_engine(ri)));
    }
    fn spawn_tcache_write(&mut self) {
        if !self.recording_ent_textures || !self.recorded_ent_dirty {
            return;
        }
        let Some((path, config_hash)) = self.tcache_target.clone() else {
            return;
        };
        if self.recorded_ent_textures.is_empty() && self.recorded_ent_missing.is_empty() {
            return;
        }
        let (loose_dirs, loose_files) = self
            .ent_loose_tracker
            .as_ref()
            .map(LooseTracker::finalize)
            .unwrap_or_default();
        let mut textures: Vec<CachedEntTextureInput> =
            self.recorded_ent_textures.values().cloned().collect();
        textures.sort_by(|a, b| {
            (&a.key, a.picmip_applied, a.mipmaps, a.clamp).cmp(&(
                &b.key,
                b.picmip_applied,
                b.mipmaps,
                b.clamp,
            ))
        });
        let mut missing_images: Vec<String> = self.recorded_ent_missing.iter().cloned().collect();
        missing_images.sort_unstable();
        let build = TcacheBuild {
            config_hash,
            loose_dirs,
            loose_files,
            textures,
            missing_images,
        };
        let max_bytes = self.cache_max_bytes;
        self.recorded_ent_dirty = false;
        self.cache_writers.spawn(move || {
            if let Some(blob) = serialize_tcache(&build) {
                let _ = write_atomic_and_prune(&path, &blob, max_bytes);
            }
        });
    }
    pub fn on_end_registration(&mut self) {
        self.spawn_tcache_write();
    }
    fn finish_first_3d_frame_caching(&mut self) {
        self.spawn_tcache_write();
        self.clear_ent_texture_cache_state();
    }
    pub fn reset(&mut self) {
        // UIFont can retain a page pointer until CL_InitRef bumps the client
        // sequence. Keep slot 0 (*white) and pinned font page handles (plus any
        // stage frames they reference) at stable indices while releasing all
        // other map/world GPU textures to avoid VRAM leaks across map changes.
        self.ui.gpu.clear_upload_batch();
        self.clear_ent_texture_cache_state();
        self.awaiting_first_3d_frame = false;
        self.first_3d_scene_start = None;
        self.sprites.clear();
        self.map = None;
        self.submission.clear();
        self.frame_entities.clear();
        self.debug_lines.clear();
        self.pending_vis = ptr::null();
        reset_shader_state(
            &mut self.ui.textures,
            &mut self.ui.free_slots,
            &mut self.ui.texture_bytes,
            &mut self.ui.stages,
            &mut self.ui.stages_vec,
            &mut self.ui.shader_meta,
            &self.materials,
            &mut self.extra_images,
            &mut self.lookup,
            &mut self.autosprites,
            &mut self.shader_remaps,
            &mut self.remap_backups,
            &self.font_handles,
        );
        self.ui.visible = false;
        self.ui.clear_frame();
        self.ui.cinematics.clear();
        self.ui.uploaded_cinematics.clear();
        self.ui.color = [1.; 4];
    }
    fn sync_shader_meta(&mut self, handle: i32) {
        sync_shader_meta_slot(
            &self.ui.textures,
            &self.ui.stages_vec,
            &self.autosprites,
            &self.shader_remaps,
            &self.materials,
            &mut self.ui.shader_meta,
            handle,
        );
    }
    #[allow(dead_code)]
    #[inline]
    pub fn shader_meta(&self, handle: i32) -> &ShaderMeta {
        self.ui.shader_meta(handle)
    }
    #[allow(dead_code)]
    #[inline]
    pub fn shader_stages(&self, handle: i32) -> Option<&[ResolvedStage]> {
        self.ui.stages_slice(handle)
    }
    #[allow(dead_code)]
    #[inline]
    pub fn diffuse_group(&self, handle: i32) -> &wgpu::BindGroup {
        if let Some(slot) = self.ui.shader_meta(handle).cinematic_slot
            && let Some(groups) = self.ui.cinematic_groups(slot)
        {
            return &groups.world;
        }
        &self.ui.texture(handle).group.world
    }
    #[allow(dead_code)]
    pub fn remap_shader(&mut self, old: &str, new: &str, time_offset: &str) {
        let old_key = assets::shader_key_cow(old);
        if old_key.is_empty() {
            return;
        }
        let new_key = assets::shader_key_cow(new);
        let new_handle = if new_key.is_empty() || new_key.as_ref() == old_key.as_ref() {
            0
        } else if let Some(&h) = self.lookup.get(new_key.as_ref()).filter(|&&h| h > 0) {
            h
        } else {
            let ri = crate::IMPORTS.get();
            self.shader_unremapped(&ri, new, false)
        };
        apply_shader_remap(
            &old_key,
            &new_key,
            new_handle,
            time_offset,
            &self.ui.textures,
            &mut self.lookup,
            &mut self.ui.stages,
            &mut self.ui.stages_vec,
            &mut self.ui.shader_meta,
            &self.materials,
            &mut self.autosprites,
            &mut self.shader_remaps,
            &mut self.remap_backups,
        );
    }
    fn shader_unremapped(&mut self, ri: &RefImport, name: &str, force_nomip: bool) -> i32 {
        let key = assets::shader_key_cow(name);
        if let Some(&handle) = self.lookup.get(key.as_ref()) {
            return handle;
        }
        self.refresh_with(ri, name, force_nomip)
    }
    fn shader_with(&mut self, ri: &RefImport, name: &str, force_nomip: bool) -> i32 {
        let key = assets::shader_key_cow(name);
        if let Some(&handle) = self.lookup.get(key.as_ref()) {
            return handle;
        }
        if let Some(target) = self.shader_remaps.get(key.as_ref()).cloned()
            && target != key.as_ref()
        {
            let handle = self.shader_unremapped(ri, &target, force_nomip);
            if handle > 0 {
                self.lookup.insert(key.into_owned(), handle);
                return handle;
            }
        }
        self.refresh_with(ri, name, force_nomip)
    }
    pub fn shader(&mut self, ri: &RefImport, name: &str) -> i32 {
        self.shader_with(ri, name, false)
    }
    #[allow(dead_code)]
    pub fn shader_nomip(&mut self, ri: &RefImport, name: &str) -> i32 {
        self.shader_with(ri, name, true)
    }
    pub fn sprite_model(&self, shader: i32) -> Option<crate::scene::SpriteModel> {
        let tex = usize::try_from(shader)
            .ok()
            .filter(|&i| i > 0)
            .and_then(|i| self.ui.textures.get(i))
            .and_then(Option::as_ref)?;
        let material = self
            .materials
            .get(assets::shader_key_cow(tex.name.to_str().ok()?).as_ref());
        let scale = material.as_deref().map_or(1., |m| m.sprite_scale);
        let mode = material
            .as_deref()
            .map(|m| m.sprite_gen)
            .unwrap_or_default();
        Some(crate::scene::SpriteModel {
            shader,
            half_size: [tex.width, tex.height].map(|s| s as f32 * 0.5 * scale),
            mode,
        })
    }
    pub fn cached_shader(&self, name: &str) -> Option<bool> {
        let key = assets::shader_key_cow(name);
        if let Some(&h) = self.lookup.get(key.as_ref()) {
            return Some(h > 0);
        }
        self.shader_remaps
            .get(key.as_ref())
            .and_then(|target| self.lookup.get(target))
            .map(|&h| h > 0)
    }
    #[allow(dead_code)]
    pub(crate) fn image(
        &mut self,
        ri: &RefImport,
        name: &str,
        path: &str,
        clamp: bool,
        slot: Option<i32>,
    ) -> Option<i32> {
        self.image_with(ri, name, path, clamp, true, true, slot)
    }
    #[allow(clippy::too_many_arguments)]
    fn image_with(
        &mut self,
        ri: &RefImport,
        name: &str,
        path: &str,
        clamp: bool,
        mipmaps: bool,
        allow_picmip: bool,
        slot: Option<i32>,
    ) -> Option<i32> {
        if path.eq_ignore_ascii_case("*white")
            || path.eq_ignore_ascii_case("$whiteimage")
            || path.eq_ignore_ascii_case("white")
        {
            let white = self.ui.white.group.clone();
            self.ui.store_slot(name, 1, 1, white, 0, slot)
        } else {
            let path_lower = path.to_ascii_lowercase();
            let do_picmip =
                allow_picmip && self.picmip > 0 && !should_skip_picmip(name, path, false, !mipmaps);
            let tex_key: PrewarmedTexKey = (path_lower.clone(), do_picmip, mipmaps, clamp);

            if slot.is_none() {
                if let Some(pw) = self.prewarmed_textures.get_mut(&tex_key) {
                    let bytes = if pw.claimed {
                        0
                    } else {
                        pw.claimed = true;
                        pw.bytes
                    };
                    let groups = pw.groups.clone();
                    let logical_size = (pw.logical_w, pw.logical_h);
                    return self.ui.store_prewarmed_group(
                        name,
                        logical_size,
                        groups,
                        bytes,
                        None,
                    );
                }
                if self.prewarmed_missing.contains(&path_lower) {
                    return None;
                }
            }

            let Some((img, resolved_qpath)) =
                assets::decode_with_path(ri, path, self.image_options)
            else {
                if slot.is_none() && self.recording_ent_textures {
                    self.recorded_ent_missing.insert(path_lower);
                    self.recorded_ent_dirty = true;
                }
                return None;
            };
            let logical_size = img.dimensions();
            let upload_img = if do_picmip {
                apply_picmip(img, self.picmip)
            } else {
                img
            };
            let (tw, th) = upload_img.dimensions();
            if !self.ui.gpu.valid_picture(tw, th, &upload_img) {
                return None;
            }
            let chain = crate::mipgen::generate_cpu_chain(upload_img.as_raw(), tw, th, mipmaps)?;
            let handle = self.ui.upload_mip_chain(
                name,
                chain.width,
                chain.height,
                chain.mip_count,
                &chain.data,
                &chain.mip_offsets,
                clamp,
                logical_size,
                slot,
            )?;
            if slot.is_none() && self.recording_ent_textures {
                if let Some(tracker) = self.ent_loose_tracker.as_mut() {
                    tracker.record_asset(&resolved_qpath);
                }
                self.recorded_ent_textures
                    .entry(tex_key)
                    .or_insert_with(|| CachedEntTextureInput {
                        key: path_lower,
                        picmip_applied: do_picmip,
                        mipmaps,
                        clamp,
                        logical_w: logical_size.0,
                        logical_h: logical_size.1,
                        chain: Arc::new(chain),
                    });
                self.recorded_ent_dirty = true;
            }
            Some(handle)
        }
    }
    pub fn refresh(&mut self, ri: &RefImport, name: &str) -> i32 {
        self.refresh_with(ri, name, true)
    }
    fn refresh_with(&mut self, ri: &RefImport, name: &str, force_nomip: bool) -> i32 {
        let key = assets::shader_key(name);
        let existing = self
            .remap_backups
            .get(&key)
            .map(|backup| backup.handle)
            .or_else(|| self.lookup.get(&key).copied())
            .filter(|&h| h > 0);
        let Some(material) = self.materials.get(&key) else {
            let mipmaps = !force_nomip;
            let allow_picmip = !force_nomip;
            let handle = self
                .image_with(ri, name, name, false, mipmaps, allow_picmip, existing)
                .or(existing)
                .unwrap_or(0);
            self.lookup.insert(key, handle);
            if handle > 0 {
                self.sync_shader_meta(handle);
            }
            return handle;
        };
        let autosprite = material.autosprite;
        let mipmaps = !force_nomip && !material.no_mipmaps;
        let allow_picmip = !force_nomip && !material.no_picmip && !material.no_mipmaps;
        let mut defs = material.stages.clone();
        drop(material);
        // Collapse the common two-pass diffuse/filter-lightmap combination.
        let standalone = defs.iter().any(|d| d.lightmap && d.frames.is_empty());
        defs.retain(|d| !d.frames.is_empty());
        if defs.is_empty() {
            defs.push(assets::Stage {
                frames: vec!["$whiteimage".into()],
                lightmap: true,
                ..Default::default()
            });
        }
        if standalone {
            defs[0].lightmap = true;
            if defs[0].blend.is_filter() {
                defs[0].blend = assets::Blend::OPAQUE;
            }
        }
        let Some(handle) = self.image_with(
            ri,
            name,
            &defs[0].frames[0],
            defs[0].clamp,
            mipmaps,
            allow_picmip,
            existing,
        ) else {
            let h = existing.unwrap_or(0);
            self.lookup.insert(key, h);
            return h;
        };
        let mut stages = Vec::new();
        for (si, definition) in defs.into_iter().enumerate() {
            let mut handles = Vec::new();
            for (fi, path) in definition.frames.iter().enumerate() {
                let h = if path.eq_ignore_ascii_case("$whiteimage") {
                    0
                } else if (si, fi) == (0, 0) {
                    handle
                } else {
                    let extra_key = (path.to_ascii_lowercase(), definition.clamp);
                    if let Some(&h) = self
                        .extra_images
                        .get(&extra_key)
                        .filter(|_| existing.is_none())
                    {
                        h
                    } else {
                        let slot = self
                            .extra_images
                            .get(&extra_key)
                            .copied()
                            .filter(|&h| h > 0);
                        let h = self
                            .image_with(
                                ri,
                                path,
                                path,
                                definition.clamp,
                                mipmaps,
                                allow_picmip,
                                slot,
                            )
                            .or(slot)
                            .unwrap_or(0);
                        self.extra_images.insert(extra_key, h);
                        h
                    }
                };
                handles.push(h);
            }
            stages.push(ResolvedStage {
                definition,
                handles,
            });
        }
        self.ui.set_stages(handle, stages);
        if autosprite {
            self.autosprites.insert(handle);
        } else {
            self.autosprites.remove(&handle);
        }
        self.lookup.insert(key, handle);
        self.sync_shader_meta(handle);
        handle
    }
    #[inline]
    pub fn font_by_ptr(&self, ptr: *const fontheader_t) -> Option<&Font> {
        lookup_font_by_ptr(&self.fonts, &self.fonts_by_ptr, ptr)
    }
    pub fn font(&mut self, ri: &RefImport, name: &str) -> *mut fontheader_t {
        let key = name.to_ascii_lowercase();
        if let Some(&idx) = self.fonts_by_name.get(&key) {
            return ptr::from_mut(&mut *self.fonts[idx].header);
        }
        let mut handles = Vec::new();
        let Some(font) = Font::new(ri, name, |s| {
            let h = self.shader_nomip(ri, s);
            if h > 0 {
                handles.push(h);
            }
            h
        }) else {
            return ptr::null_mut();
        };
        for h in handles {
            self.font_handles.insert(h);
        }
        insert_font_entry(
            &mut self.fonts,
            &mut self.fonts_by_name,
            &mut self.fonts_by_ptr,
            key,
            font,
        )
    }
    pub fn draw_string(
        &mut self,
        ptr: *const fontheader_t,
        text: &[u8],
        x: f32,
        y: f32,
        scale: [f32; 2],
    ) {
        if !self.ui.visible || text.is_empty() || ptr.is_null() {
            return;
        }
        let Some(&idx) = self.fonts_by_ptr.get(&(ptr as usize)) else {
            return;
        };
        let font = &self.fonts[idx];
        self.ui.draw_font_string(font, text, x, y, scale);
    }
}
pub const EMPTY: *const c_char = c"".as_ptr();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_refresh_replaces_pixels_and_dimensions_in_original_slot() {
        let mut textures = vec![];
        let mut free_slots = vec![];
        let mut texture_bytes = 0usize;
        let h = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "brick",
            2,
            1,
            vec![255; 8],
            8,
            None,
        )
        .unwrap();
        assert_eq!(texture_bytes, 8);
        let name = textures[h as usize].as_ref().unwrap().name.as_ptr();
        assert_eq!(
            store_texture(
                &mut textures,
                &mut free_slots,
                &mut texture_bytes,
                "brick",
                1,
                1,
                vec![9; 4],
                4,
                Some(h),
            ),
            Some(h)
        );
        assert_eq!(textures.len(), 1);
        assert_eq!(texture_bytes, 4);
        let t = textures[h as usize].as_ref().unwrap();
        assert_eq!(t.group, vec![9; 4]);
        assert_eq!(t.bytes, 4);
        assert_eq!((t.width, t.height, t.name.as_ptr()), (1, 1, name));
    }

    #[test]
    fn reset_frees_map_textures_pins_fonts_and_reuses_slots() {
        let mut textures = vec![];
        let mut free_slots = vec![];
        let mut texture_bytes = 0usize;
        let mut stages: HashMap<i32, Vec<ResolvedStage>> = HashMap::new();
        let mut stages_vec: Vec<Option<Vec<ResolvedStage>>> = vec![];
        let mut shader_meta: Vec<ShaderMeta> = vec![];
        let materials = MaterialDb::from_map(assets::Materials::new());
        let mut extra_images: HashMap<(String, bool), i32> = HashMap::new();
        let mut lookup: HashMap<String, i32> = HashMap::new();
        let mut autosprites: HashSet<i32> = HashSet::new();
        let mut shader_remaps: HashMap<String, String> = HashMap::new();
        let mut remap_backups: HashMap<String, RemapBackup> = HashMap::new();
        let mut font_handles: HashSet<i32> = HashSet::new();

        // Slot 0: *white
        let white = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "*white",
            1,
            1,
            0usize,
            4,
            None,
        )
        .unwrap();
        assert_eq!(white, 0);
        set_meta_slot(&mut shader_meta, white, ShaderMeta::white_default());

        // Slot 1: map wall texture
        let wall1 = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "textures/map1/wall",
            64,
            64,
            1usize,
            16384,
            None,
        )
        .unwrap();
        lookup.insert("textures/map1/wall".into(), wall1);
        autosprites.insert(wall1);
        sync_shader_meta_slot(
            &textures,
            &stages_vec,
            &autosprites,
            &shader_remaps,
            &materials,
            &mut shader_meta,
            wall1,
        );

        // Slot 2: pinned font texture, referencing extra stage frame at slot 4
        let font = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "gfx/fonts/facfont-20",
            256,
            256,
            2usize,
            262144,
            None,
        )
        .unwrap();
        font_handles.insert(font);
        lookup.insert("gfx/fonts/facfont-20".into(), font);

        // Slot 3: another map texture
        let crate_tex = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "textures/map1/crate",
            128,
            128,
            3usize,
            65536,
            None,
        )
        .unwrap();
        lookup.insert("textures/map1/crate".into(), crate_tex);
        extra_images.insert(("textures/map1/crate".into(), false), crate_tex);
        set_stage_slot(
            &mut stages,
            &mut stages_vec,
            crate_tex,
            vec![ResolvedStage {
                definition: assets::Stage::default(),
                handles: vec![crate_tex],
            }],
        );

        // Slot 4: stage frame referenced by the pinned font
        let font_stage = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "gfx/fonts/facfont-20-glow",
            64,
            64,
            4usize,
            16384,
            None,
        )
        .unwrap();
        extra_images.insert(("gfx/fonts/facfont-20-glow".into(), false), font_stage);
        set_stage_slot(
            &mut stages,
            &mut stages_vec,
            font,
            vec![ResolvedStage {
                definition: assets::Stage::default(),
                handles: vec![font, font_stage],
            }],
        );
        sync_shader_meta_slot(
            &textures,
            &stages_vec,
            &autosprites,
            &shader_remaps,
            &materials,
            &mut shader_meta,
            font,
        );

        // Slot 5: trailing map texture (should be truncated on reset)
        let sky = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "textures/map1/sky",
            256,
            256,
            5usize,
            262144,
            None,
        )
        .unwrap();
        lookup.insert("textures/map1/sky".into(), sky);
        sync_shader_meta_slot(
            &textures,
            &stages_vec,
            &autosprites,
            &shader_remaps,
            &materials,
            &mut shader_meta,
            sky,
        );
        shader_remaps.insert("textures/map1/wall".into(), "textures/map1/crate".into());

        assert_eq!(texture_bytes, 4 + 16384 + 262144 + 65536 + 16384 + 262144);

        reset_shader_state(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut extra_images,
            &mut lookup,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
            &font_handles,
        );

        // Slot 0 (*white), slot 2 (font), and slot 4 (font stage frame) remain at exact handles.
        assert_eq!(textures.len(), 5);
        assert_eq!(stages_vec.len(), 5);
        assert_eq!(shader_meta.len(), 5);
        assert!(textures[0].is_some());
        assert!(textures[1].is_none());
        assert!(stages_vec[1].is_none());
        assert_eq!(shader_meta[1], ShaderMeta::white_default());
        assert_eq!(textures[font as usize].as_ref().unwrap().group, 2);
        assert!(stages_vec[font as usize].is_some());
        assert!(textures[3].is_none());
        assert!(stages_vec[3].is_none());
        assert_eq!(textures[font_stage as usize].as_ref().unwrap().group, 4);
        assert_eq!(texture_bytes, 4 + 262144 + 16384);
        assert_eq!(free_slots, vec![3, 1]);
        assert!(lookup.contains_key("gfx/fonts/facfont-20"));
        assert!(!lookup.contains_key("textures/map1/wall"));
        assert!(!lookup.contains_key("textures/map1/crate"));
        assert!(stages.contains_key(&font));
        assert!(!stages.contains_key(&crate_tex));
        assert!(extra_images.contains_key(&("gfx/fonts/facfont-20-glow".into(), false)));
        assert!(!extra_images.contains_key(&("textures/map1/crate".into(), false)));
        assert!(autosprites.is_empty());
        assert!(shader_remaps.is_empty());

        // Subsequent map transitions reuse freed slots without unbounded Vec growth.
        for map_idx in 0..5 {
            let a = store_texture(
                &mut textures,
                &mut free_slots,
                &mut texture_bytes,
                &format!("textures/map{map_idx}/a"),
                32,
                32,
                100 + map_idx,
                4096,
                None,
            )
            .unwrap();
            let b = store_texture(
                &mut textures,
                &mut free_slots,
                &mut texture_bytes,
                &format!("textures/map{map_idx}/b"),
                32,
                32,
                200 + map_idx,
                4096,
                None,
            )
            .unwrap();
            assert_eq!((a, b), (1, 3));
            assert_eq!(textures.len(), 5);
            assert_eq!(texture_bytes, 4 + 262144 + 16384 + 8192);

            reset_shader_state(
                &mut textures,
                &mut free_slots,
                &mut texture_bytes,
                &mut stages,
                &mut stages_vec,
                &mut shader_meta,
                &materials,
                &mut extra_images,
                &mut lookup,
                &mut autosprites,
                &mut shader_remaps,
                &mut remap_backups,
                &font_handles,
            );
            assert_eq!(textures.len(), 5);
            assert_eq!(stages_vec.len(), 5);
            assert_eq!(shader_meta.len(), 5);
            assert_eq!(texture_bytes, 4 + 262144 + 16384);
        }
    }

    #[test]
    fn picmip_downsamples_world_textures_and_skips_ui_and_flags() {
        assert!(!should_skip_picmip(
            "textures/mohaa/brick",
            "textures/mohaa/brick.tga",
            false,
            false
        ));
        assert!(should_skip_picmip(
            "textures/mohaa/brick",
            "textures/mohaa/brick.tga",
            true,
            false
        ));
        assert!(should_skip_picmip(
            "textures/mohaa/brick",
            "textures/mohaa/brick.tga",
            false,
            true
        ));
        for ui_path in [
            "textures/menu/main",
            "textures/hud/compass",
            "gfx/2d/crosshair",
            "gfx/fonts/facfont-20",
            "fonts/verdana-14",
            "TEXTURES\\MENU\\BUTTON",
        ] {
            assert!(should_skip_picmip(ui_path, "wall.tga", false, false));
            assert!(should_skip_picmip("custom", ui_path, false, false));
        }

        let big = image::RgbaImage::from_pixel(256, 128, image::Rgba([200, 100, 50, 255]));
        assert_eq!(apply_picmip(big.clone(), 0).dimensions(), (256, 128));
        assert_eq!(apply_picmip(big.clone(), 1).dimensions(), (128, 64));
        assert_eq!(apply_picmip(big.clone(), 2).dimensions(), (64, 32));
        assert_eq!(apply_picmip(big, 4).dimensions(), (16, 16));

        // Tiny textures are never upscaled or shrunk below 1x1.
        let tiny = image::RgbaImage::from_pixel(8, 4, image::Rgba([10, 20, 30, 255]));
        assert_eq!(apply_picmip(tiny, 3).dimensions(), (8, 4));
    }

    #[test]
    fn remap_shader_updates_lookup_and_stages_and_restores() {
        let mut textures: Vec<Option<Texture<usize>>> = (0..31).map(|_| None).collect();
        for (h, name) in [(10usize, "wall_a"), (20, "wall_b"), (30, "wall_c")] {
            textures[h] = Some(Texture {
                name: CString::new(name).unwrap(),
                width: 64,
                height: 64,
                bytes: 0,
                group: h,
            });
        }
        let mut mat_map = assets::Materials::new();
        mat_map.insert(
            "wall_a".into(),
            assets::Material {
                cull: assets::CullMode::Back,
                polygon_offset: false,
                ..Default::default()
            },
        );
        mat_map.insert(
            "wall_b".into(),
            assets::Material {
                cull: assets::CullMode::None,
                polygon_offset: true,
                autosprite: true,
                deforms: vec![assets::Deform::AutoSprite],
                ..Default::default()
            },
        );
        let materials = MaterialDb::from_map(mat_map);
        let mut lookup = HashMap::from([
            ("wall_a".to_string(), 10),
            ("wall_b".to_string(), 20),
            ("wall_c".to_string(), 30),
        ]);
        let mut stages: HashMap<i32, Vec<ResolvedStage>> = HashMap::new();
        let mut stages_vec: Vec<Option<Vec<ResolvedStage>>> = vec![None; 31];
        set_stage_slot(
            &mut stages,
            &mut stages_vec,
            10,
            vec![ResolvedStage {
                definition: assets::Stage {
                    fps: 2.,
                    phase: 0.5,
                    blend: Blend::OPAQUE,
                    ..Default::default()
                },
                handles: vec![10],
            }],
        );
        set_stage_slot(
            &mut stages,
            &mut stages_vec,
            20,
            vec![ResolvedStage {
                definition: assets::Stage {
                    fps: 4.,
                    phase: 1.0,
                    blend: Blend::ALPHA,
                    tc_gen: assets::TcGen::Environment,
                    ..Default::default()
                },
                handles: vec![20, 21],
            }],
        );
        let mut autosprites = HashSet::from([20]);
        let mut shader_remaps = HashMap::new();
        let mut remap_backups = HashMap::new();
        let mut shader_meta = vec![ShaderMeta::white_default(); 31];
        for h in [10, 20, 30] {
            sync_shader_meta_slot(
                &textures,
                &stages_vec,
                &autosprites,
                &shader_remaps,
                &materials,
                &mut shader_meta,
                h,
            );
        }

        // Remap wall_a -> wall_b with timeOffset 0.25.
        apply_shader_remap(
            "wall_a",
            "wall_b",
            20,
            "0.25",
            &textures,
            &mut lookup,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
        );
        assert_eq!(lookup["wall_a"], 20);
        assert_eq!(shader_remaps["wall_a"], "wall_b");
        assert_eq!(stages[&10][0].handles, vec![20, 21]);
        assert_eq!(stages_vec[10].as_ref().unwrap()[0].handles, vec![20, 21]);
        assert!((stages[&10][0].definition.phase - 0.75).abs() < 1e-6);
        assert!(autosprites.contains(&10));
        assert_eq!(shader_meta[10].cull, assets::CullMode::None);
        assert!(shader_meta[10].polygon_offset);
        assert!(shader_meta[10].transparent);
        assert!(shader_meta[10].is_autosprite);
        assert!(shader_meta[10].has_any_deform);
        assert!(shader_meta[10].has_cpu_deform);
        assert!(shader_meta[10].has_env_tcgen);

        // Re-remap wall_a -> plain texture wall_c (no stages entry).
        apply_shader_remap(
            "wall_a",
            "wall_c",
            30,
            "0",
            &textures,
            &mut lookup,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
        );
        assert_eq!(lookup["wall_a"], 30);
        assert_eq!(stages[&10][0].handles, vec![30]);
        assert_eq!(stages_vec[10].as_ref().unwrap()[0].handles, vec![30]);
        assert!(!autosprites.contains(&10));
        assert_eq!(shader_meta[10].cull, assets::CullMode::Back);
        assert!(!shader_meta[10].polygon_offset);
        assert!(!shader_meta[10].transparent);
        assert!(!shader_meta[10].is_autosprite);
        assert!(!shader_meta[10].has_any_deform);

        // Restore via old == new.
        apply_shader_remap(
            "wall_a",
            "wall_a",
            0,
            "0",
            &textures,
            &mut lookup,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
        );
        assert_eq!(lookup["wall_a"], 10);
        assert!(!shader_remaps.contains_key("wall_a"));
        assert_eq!(stages[&10][0].handles, vec![10]);
        assert_eq!(stages_vec[10].as_ref().unwrap()[0].handles, vec![10]);
        assert!((stages[&10][0].definition.phase - 0.5).abs() < 1e-6);
        assert_eq!(shader_meta[10].cull, assets::CullMode::Back);
        assert!(!shader_meta[10].transparent);
        assert!(!shader_meta[10].has_env_tcgen);

        // Remap again, then restore via empty new string.
        apply_shader_remap(
            "wall_a",
            "wall_b",
            20,
            "0",
            &textures,
            &mut lookup,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
        );
        assert_eq!(lookup["wall_a"], 20);
        assert!(shader_meta[10].transparent);
        apply_shader_remap(
            "wall_a",
            "",
            0,
            "",
            &textures,
            &mut lookup,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
        );
        assert_eq!(lookup["wall_a"], 10);
        assert!(!shader_remaps.contains_key("wall_a"));
        assert!(!shader_meta[10].transparent);
    }

    #[test]
    fn shader_meta_tracks_store_cinematic_deforms_and_reset() {
        let mut textures = vec![];
        let mut free_slots = vec![];
        let mut texture_bytes = 0usize;
        let mut stages: HashMap<i32, Vec<ResolvedStage>> = HashMap::new();
        let mut stages_vec: Vec<Option<Vec<ResolvedStage>>> = vec![];
        let mut shader_meta: Vec<ShaderMeta> = vec![];
        let mut lookup: HashMap<String, i32> = HashMap::new();
        let mut extra_images: HashMap<(String, bool), i32> = HashMap::new();
        let mut autosprites: HashSet<i32> = HashSet::new();
        let mut shader_remaps: HashMap<String, String> = HashMap::new();
        let mut remap_backups: HashMap<String, RemapBackup> = HashMap::new();
        let mut font_handles: HashSet<i32> = HashSet::new();

        let mut mat_map = assets::Materials::new();
        mat_map.insert(
            "textures/water_move".into(),
            assets::Material {
                cull: assets::CullMode::None,
                polygon_offset: true,
                deforms: vec![assets::Deform::Move {
                    dir: [0., 0., 1.],
                    wave: assets::Wave {
                        shape: assets::WaveShape::Sin,
                        base: 0.,
                        amplitude: 2.,
                        phase: 0.,
                        frequency: 1.,
                    },
                }],
                ..Default::default()
            },
        );
        let materials = MaterialDb::from_map(mat_map);

        // Slot 0: *white
        let white = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "*white",
            1,
            1,
            0usize,
            4,
            None,
        )
        .unwrap();
        set_meta_slot(&mut shader_meta, white, ShaderMeta::white_default());
        assert_eq!(shader_meta[0].cinematic_slot, None);

        // Slot 1: GPU-only move deform + lightmap tcGen
        let water = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "textures/water_move",
            64,
            64,
            1usize,
            16384,
            None,
        )
        .unwrap();
        lookup.insert("textures/water_move".into(), water);
        set_stage_slot(
            &mut stages,
            &mut stages_vec,
            water,
            vec![ResolvedStage {
                definition: assets::Stage {
                    blend: Blend::ALPHA,
                    tc_gen: assets::TcGen::Lightmap,
                    ..Default::default()
                },
                handles: vec![water],
            }],
        );
        sync_shader_meta_slot(
            &textures,
            &stages_vec,
            &autosprites,
            &shader_remaps,
            &materials,
            &mut shader_meta,
            water,
        );
        assert_eq!(shader_meta[water as usize].cull, assets::CullMode::None);
        assert!(shader_meta[water as usize].polygon_offset);
        assert!(shader_meta[water as usize].transparent);
        assert!(shader_meta[water as usize].has_any_deform);
        assert!(!shader_meta[water as usize].has_cpu_deform);
        assert!(!shader_meta[water as usize].is_autosprite);
        assert!(shader_meta[water as usize].has_tcgen_lightmap);
        assert!(!shader_meta[water as usize].has_env_tcgen);
        assert_eq!(shader_meta[water as usize].cinematic_slot, None);

        // Slot 2: pinned font remapped to water before reset, must restore meta on reset.
        let font = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "gfx/fonts/verdana-14",
            256,
            256,
            2usize,
            262144,
            None,
        )
        .unwrap();
        font_handles.insert(font);
        lookup.insert("gfx/fonts/verdana-14".into(), font);
        sync_shader_meta_slot(
            &textures,
            &stages_vec,
            &autosprites,
            &shader_remaps,
            &materials,
            &mut shader_meta,
            font,
        );
        apply_shader_remap(
            "gfx/fonts/verdana-14",
            "textures/water_move",
            water,
            "0",
            &textures,
            &mut lookup,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
        );
        assert!(shader_meta[font as usize].transparent);
        assert!(shader_meta[font as usize].has_any_deform);

        // Slot 3: cinematic scratch texture
        let cin = store_texture(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            "*scratch2",
            128,
            128,
            3usize,
            65536,
            None,
        )
        .unwrap();
        sync_shader_meta_slot(
            &textures,
            &stages_vec,
            &autosprites,
            &shader_remaps,
            &materials,
            &mut shader_meta,
            cin,
        );
        assert_eq!(shader_meta[cin as usize].cinematic_slot, Some(2));
        assert_eq!(parse_cinematic_slot(3, "scratchImage7"), Some(7));
        assert_eq!(parse_cinematic_slot(0, "*scratch0"), None);

        reset_shader_state(
            &mut textures,
            &mut free_slots,
            &mut texture_bytes,
            &mut stages,
            &mut stages_vec,
            &mut shader_meta,
            &materials,
            &mut extra_images,
            &mut lookup,
            &mut autosprites,
            &mut shader_remaps,
            &mut remap_backups,
            &font_handles,
        );

        // Trailing cinematic slot 3 truncated; water slot 1 cleared; font slot 2 restored.
        assert_eq!(textures.len(), 3);
        assert_eq!(stages_vec.len(), 3);
        assert_eq!(shader_meta.len(), 3);
        assert_eq!(shader_meta[water as usize], ShaderMeta::white_default());
        assert!(!shader_meta[font as usize].transparent);
        assert!(!shader_meta[font as usize].has_any_deform);
        assert_eq!(shader_meta[font as usize].cull, assets::CullMode::Back);
    }

    #[test]
    fn fonts_by_ptr_lookup_is_stable_across_vec_growth() {
        use std::sync::OnceLock;
        static FONT_FILE: OnceLock<Vec<u8>> = OnceLock::new();
        let _ = FONT_FILE.get_or_init(|| {
            let mut s = String::from("RitFont\nheight 14\naspect 1\nindirections {\n");
            for _ in 0..256 {
                s.push_str("0 ");
            }
            s.push_str("\n}\nlocations {\n");
            for _ in 0..256 {
                s.push_str("{ 0 0 8 14 } ");
            }
            s.push_str("\n}\n");
            s.into_bytes()
        });
        unsafe extern "C" fn read_font(
            _name: *const c_char,
            buf: *mut *mut std::ffi::c_void,
        ) -> std::ffi::c_long {
            let data = FONT_FILE.get().unwrap();
            if !buf.is_null() {
                unsafe { buf.write(data.as_ptr().cast_mut().cast()) };
            }
            data.len() as std::ffi::c_long
        }
        unsafe extern "C" fn free_font(_buf: *mut std::ffi::c_void) {}

        let mut ri: RefImport = unsafe { std::mem::zeroed() };
        ri.FS_ReadFile = Some(read_font);
        ri.FS_FreeFile = Some(free_font);

        let mut fonts = Vec::new();
        let mut fonts_by_name = HashMap::new();
        let mut fonts_by_ptr = HashMap::new();
        let mut ptrs = Vec::new();

        for i in 0..16 {
            let name = format!("font-{i}");
            let font = Font::new(&ri, &name, |_| i + 1).expect("valid font");
            let p =
                insert_font_entry(&mut fonts, &mut fonts_by_name, &mut fonts_by_ptr, name, font);
            ptrs.push(p);
        }

        assert!(lookup_font_by_ptr(&fonts, &fonts_by_ptr, ptr::null()).is_none());
        for (i, &p) in ptrs.iter().enumerate() {
            let found = lookup_font_by_ptr(&fonts, &fonts_by_ptr, p).expect("font ptr hit");
            assert_eq!(found.height(), 14.0);
            assert!(ptr::eq(&*found.header, p));
            assert_eq!(fonts_by_name[&format!("font-{i}")], i);
        }
    }

    #[test]
    fn line_loop_quads_emits_closed_1px_segments() {
        assert!(line_loop_quads(&[], [1., 1.]).2.is_empty());
        assert!(line_loop_quads(&[[0., 0.]], [1., 1.]).2.is_empty());

        // Two points produce a single 1px quad (4 verts, 6 indices).
        let (verts, uvs, indices) = line_loop_quads(&[[0., 0.], [10., 0.]], [1., 1.]);
        assert_eq!((verts.len(), uvs.len(), indices.len()), (4, 4, 6));
        assert!((verts[0][1] - 0.5).abs() < 1e-5);
        assert!((verts[3][1] + 0.5).abs() < 1e-5);

        // Four points form a closed 4-segment loop (16 verts, 24 indices).
        let square = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        let (verts, _, indices) = line_loop_quads(&square, [1., 1.]);
        assert_eq!((verts.len(), indices.len()), (16, 24));

        // Degenerate or non-finite segments are skipped cleanly without panicking.
        let bad = [[0., 0.], [0., 0.], [f32::NAN, 1.], [5., 0.]];
        let (_, _, indices) = line_loop_quads(&bad, [1., 1.]);
        assert_eq!(indices.len(), 6);
    }

    #[test]
    fn shader_2d_initial_time_offsets_animation() {
        assert_eq!(eval_2d_shader_time(10.5, 0.0), 10.5);
        assert!((eval_2d_shader_time(10.5, 10.0) - 0.5).abs() < 1e-9);
        assert_eq!(eval_2d_shader_time(10.0, 12.0), 0.0);
    }
    #[test]
    fn additive_and_alpha_boxes_cannot_share_a_batch() {
        let clip = [0, 0, 16, 16];
        assert!(same_batch(clip, clip, &0, &0, Blend::ALPHA, Blend::ALPHA));
        assert!(!same_batch(clip, clip, &0, &0, Blend::ADD, Blend::ALPHA));
        let blend = assets::Blend::ADD.state().unwrap();
        assert_eq!(blend.color.src_factor, wgpu::BlendFactor::One);
        assert_eq!(blend.color.dst_factor, wgpu::BlendFactor::One);
    }

    #[test]
    fn cinematic_uploads_have_distinct_slots_until_frame_release() {
        let mut pool = CinematicPool::new();
        let wide = [4, 2];
        let tall = [2, 4];
        for (id, size) in [wide, tall, wide].into_iter().enumerate() {
            let slot = pool.acquire(size, || id);
            assert_eq!(slot, id);
        }
        pool.release_frame();
        for (size, id) in [(tall, 1), (wide, 0), (wide, 2)] {
            let slot = pool.acquire(size, || panic!("matching slot was cached"));
            assert_eq!(pool.slots[slot], (size, id));
        }
    }

    #[test]
    fn cinematic_pool_evicts_excess_slots_after_the_draws_are_released() {
        let mut pool = CinematicPool::new();
        for id in 0..=CACHED_CINEMATICS {
            pool.acquire([1, 1], || id);
        }
        assert_eq!(pool.slots.len(), CACHED_CINEMATICS + 1);
        pool.release_frame();
        assert_eq!(pool.slots.len(), CACHED_CINEMATICS);
        let slot = pool.acquire([2, 1], || 100);
        pool.release_frame();
        assert_eq!(pool.slots.len(), CACHED_CINEMATICS);
        assert_eq!(pool.slots[slot], ([2, 1], 100));
    }

    #[test]
    fn format_timing_emits_escaped_json_line() {
        let line = crate::format_timing(
            "wgpu_load_world",
            std::time::Duration::from_micros(12_340),
            "maps/\"m1l1\"\\test\nline",
        );
        assert_eq!(
            line,
            "MOHAA_TIMING {\"phase\":\"wgpu_load_world\",\"duration_ms\":12.34,\"detail\":\"maps/\\\"m1l1\\\"\\\\test\\nline\"}\n"
        );
    }
}
