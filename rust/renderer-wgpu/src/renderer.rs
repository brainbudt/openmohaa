use crate::{
    abi::*,
    assets::{self, AlphaTest, Blend},
    font::Font,
    metal::{Batch, Gpu, PictureTexture, Vertex},
};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    ptr,
};
pub struct Texture<T = crate::metal::PictureGroups> {
    pub name: CString,
    pub width: i32,
    pub height: i32,
    pub albedo: [f32; 3],
    pub group: T,
}
fn store_texture<T>(
    textures: &mut Vec<Texture<T>>,
    name: &str,
    width: u32,
    height: u32,
    group: T,
    albedo: [f32; 3],
    slot: Option<i32>,
) -> Option<i32> {
    if let Some(handle) = slot {
        let texture = textures.get_mut(handle as usize)?;
        (texture.width, texture.height, texture.group) = (width as i32, height as i32, group);
        texture.albedo = albedo;
        return Some(handle);
    }
    let handle = i32::try_from(textures.len()).ok()?;
    textures.push(Texture {
        name: CString::new(name).ok()?,
        width: width as i32,
        height: height as i32,
        group,
        albedo,
    });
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
}

#[derive(Clone, Copy)]
pub enum Picture {
    Shader(i32),
    Glyph(i32),
    Cinematic(usize),
    AddBox,
}

pub struct Ui {
    pub gpu: Gpu,
    pub textures: Vec<Texture>,
    pub stages: HashMap<i32, Vec<ResolvedStage>>,
    clock: std::time::Instant,
    frame_seconds: f64,
    pub color: [f32; 4],
    viewport: [i32; 4],
    bounds: [f32; 4],
    clip: [i32; 4],
    vertices: Vec<Vertex>,
    batches: Vec<Batch>,
    cinematics: CinematicPool<PictureTexture>,
    cinematic_rgba: Vec<u8>,
    effect_cvars: [*const cvar_t; 3],
    foliage_cvars: [*const cvar_t; 2],
    pub foliage_thresholds: [f32; 2],
    pub visible: bool,
    pub captures: Vec<crate::capture::Request>,
    scenes: Vec<(usize, crate::world_gpu::Scene)>,
}
impl Ui {
    fn new(gpu: Gpu, ri: &RefImport, effect_cvars: [*const cvar_t; 3]) -> Self {
        let mut ui = Self {
            gpu,
            textures: Vec::new(),
            stages: HashMap::new(),
            clock: std::time::Instant::now(),
            frame_seconds: 0.,
            color: [1.; 4],
            viewport: [0; 4],
            bounds: [0.; 4],
            clip: [0; 4],
            vertices: Vec::new(),
            batches: Vec::new(),
            cinematics: CinematicPool::new(),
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
            scenes: Vec::new(),
        };
        ui.upload(
            "*white",
            &image::RgbaImage::from_pixel(1, 1, image::Rgba([255; 4])),
            false,
            None,
        );
        ui.begin();
        ui
    }
    pub(crate) fn upload(
        &mut self,
        name: &str,
        data: &image::RgbaImage,
        clamp: bool,
        replace: Option<i32>,
    ) -> Option<i32> {
        let (w, h) = data.dimensions();
        if !self.gpu.valid_picture(w, h, data) {
            return None;
        }
        let picture = self.gpu.material_picture(w, h, clamp);
        self.gpu.write_picture(&picture, data);
        store_texture(
            &mut self.textures,
            name,
            w,
            h,
            picture.groups,
            crate::rt_bvh::average_rgb(data),
            replace,
        )
    }
    pub fn texture(&self, h: i32) -> &Texture {
        self.textures.get(h as usize).unwrap_or(&self.textures[0])
    }
    fn clear_frame(&mut self) {
        self.scenes.clear();
        self.batches.clear();
        self.vertices.clear();
        // Previous draws have been submitted on the upload queue or discarded.
        self.cinematics.release_frame();
    }
    pub fn begin(&mut self) {
        self.begin_at(self.clock.elapsed().as_secs_f64());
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
    pub fn push_scene(&mut self, scene: crate::world_gpu::Scene) {
        self.scenes.push((self.batches.len(), scene));
    }
    pub fn window(&mut self, viewport: [i32; 4], bounds: [f32; 4]) {
        self.viewport = viewport;
        self.clip = viewport;
        self.bounds = bounds
    }
    pub fn scissor(&mut self, clip: [i32; 4]) {
        self.clip = clip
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
        let Some(clip) = self.drawable_clip() else {
            return;
        };
        let [w, h] = self.gpu.logical.map(|i| i as f32);
        let [x, y, vw, vh] = self.viewport.map(|i| i as f32);
        let [l, r, b, t] = self.bounds;
        if r == l || t == b {
            return;
        }
        let textures = &self.textures;
        let fallback = &textures[0].group.ui;
        let boundary = self.scenes.last().map_or(0, |(end, _)| *end);
        let mut emit = |group: &wgpu::BindGroup, blend, test: AlphaTest, color| {
            let start = self.vertices.len() as u32;
            for &i in indices {
                let [vx, vy] = points[i];
                self.vertices.push(Vertex {
                    xy: [
                        2. * (x + vw * (vx - l) / (r - l)) / w - 1.,
                        2. * (y + vh * (vy - b) / (t - b)) / h - 1.,
                    ],
                    uv: uv[i],
                    color,
                    alpha_test: test as u32,
                    foliage: self.foliage_thresholds,
                });
            }
            let end = self.vertices.len() as u32;
            if let Some(last) = self.batches[boundary..].last_mut()
                && same_batch(last.clip, clip, &last.group, group, last.blend, blend)
            {
                last.range.end = end;
                return;
            }
            self.batches.push(Batch {
                group: group.clone(),
                blend,
                clip,
                range: start..end,
            });
        };
        match picture {
            Picture::Shader(handle) | Picture::Glyph(handle) => {
                if let Some(stages) = self.stages.get(&handle) {
                    for (index, stage) in stages.iter().enumerate() {
                        let def = &stage.definition;
                        let frame = def.frame(self.frame_seconds, stage.handles.len());
                        let group = &textures[stage.handles[frame] as usize].group.ui;
                        emit(
                            group,
                            def.blend,
                            def.test,
                            if index == 0 && matches!(picture, Picture::Glyph(_)) {
                                self.color
                            } else {
                                def.color(self.color, self.frame_seconds)
                            },
                        );
                    }
                } else {
                    let group = textures
                        .get(handle as usize)
                        .map_or(fallback, |t| &t.group.ui);
                    emit(group, Blend::ALPHA, AlphaTest::None, self.color);
                }
            }
            Picture::AddBox => emit(fallback, Blend::ADD, AlphaTest::None, self.color),
            Picture::Cinematic(slot) => emit(
                &self.cinematics.slots[slot].1.groups.ui,
                Blend::ALPHA,
                AlphaTest::None,
                self.color,
            ),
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
        // The original cinematic upload uses RGB storage, discarding source alpha.
        self.cinematic_rgba.clear();
        self.cinematic_rgba.extend_from_slice(data);
        for pixel in self.cinematic_rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        self.gpu
            .write_picture(&self.cinematics.slots[slot].1, &self.cinematic_rgba);
        if rect[2] <= 0. {
            rect[2] = cols as f32;
            rect[3] = rows as f32;
        }
        let color = self.color;
        self.color = [1.; 4];
        self.quad_sized(rect, [0., 0., 1., 1.], Picture::Cinematic(slot), [1., 0.]);
        self.color = color;
    }
    pub fn draw_to(&mut self, view: &wgpu::TextureView) -> Result<(), wgpu::SurfaceError> {
        let [gamma, bloom, sharpen] = self.effect_cvars;
        let value = |p: *const cvar_t, default, min, max| {
            unsafe { p.as_ref() }
                .map(|cv| cv.value)
                .filter(|v| v.is_finite())
                .unwrap_or(default)
                .clamp(min, max)
        };
        let effects = crate::post::Effects {
            gamma: value(gamma, 1., 0.5, 3.),
            bloom: value(bloom, 0.25, 0., 1.),
            sharpen: value(sharpen, 0.35, 0., 1.),
        };
        self.gpu
            .draw_to(view, &self.vertices, &self.batches, &self.scenes, effects)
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
pub struct ResolvedStage {
    pub definition: assets::Stage,
    pub handles: Vec<i32>,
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
                .and_then(|v| crate::sky::parse_farplane_color(&assets::name(v.string)))
            {
                rd.farplane_color = rgb;
            }
        } else if rd.farplane_bias == 0. {
            rd.farplane_bias = rd.farplane_distance * 0.18;
        }
        value(self.nofog) == 0.
    }
}
pub struct Renderer {
    pub image_options: assets::ImageOptions,
    rt_cvars: [*const cvar_t; 6],
    pub shadows: *const cvar_t,
    pub stencil_bits: i32,
    pub entity_light_scale: *const cvar_t,
    pub fog: FogSettings,
    pub ui: Ui,
    lookup: HashMap<String, i32>,
    pub materials: assets::Materials,
    pub autosprites: std::collections::HashSet<i32>,
    pub models: crate::tiki::ModelRegistry,
    extra_images: HashMap<(String, bool), i32>,
    pub sprites: HashMap<i32, crate::scene::SpriteModel>,
    pub map: Option<crate::scene::Map>,
    // This allocation stays fixed until shutdown because GetRenderEntity lends pointers to the client.
    pub frame_entities: Vec<refEntity_t>,
    pub submission: crate::scene::Submission,
    pub pending_vis: *const u8,
    pub front: std::time::Duration,
    pub fonts: HashMap<String, Font>,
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

fn requested_fullscreen(ri: &RefImport) -> bool {
    let requested = cvar(ri, c"r_fullscreen", c"1", ARCHIVE) != 0;
    if requested
        && ri
            .Cvar_VariableIntegerValue
            .is_some_and(|read| unsafe { read(c"in_nograb".as_ptr()) != 0 })
    {
        crate::log("Fullscreen not allowed with in_nograb 1\n");
        record_fullscreen(ri, false);
        return false;
    }
    requested
}

impl Renderer {
    pub fn new(ri: &RefImport) -> Result<Self, String> {
        let picmip = cvar(ri, c"r_picmip", c"0", ARCHIVE | LATCH);
        let cap = cvar(ri, c"r_picmip_cap", c"0", ARCHIVE | LATCH);
        if cap > picmip
            && let Some(set) = ri.Cvar_Set
        {
            let value = CString::new(cap.to_string()).unwrap();
            unsafe {
                set(c"r_picmip".as_ptr(), value.as_ptr());
            }
        }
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
        let fullscreen = requested_fullscreen(ri);
        let resizable = cvar(ri, c"r_allowResize", c"0", ARCHIVE | LATCH) != 0;
        let vsync = cvar(ri, c"r_swapInterval", c"0", ARCHIVE) != 0;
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
        let m = Gpu::new(w, h, fullscreen, resizable, vsync, samples, anisotropy)?;
        if m.fullscreen() != fullscreen {
            record_fullscreen(ri, m.fullscreen());
        }
        Ok(Self {
            image_options: image_options(ri),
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
            rt_cvars: [
                (c"r_wgpu_rt", c"0"),
                (c"r_wgpu_rt_shadows", c"0.75"),
                (c"r_wgpu_rt_ao", c"0.65"),
                (c"r_wgpu_rt_reflections", c"0.95"),
                (c"r_wgpu_rt_gi", c"0.65"),
                (c"r_wgpu_rt_bump", c"0.65"),
            ]
            .map(|(name, default)| {
                ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                    get(name.as_ptr(), default.as_ptr(), ARCHIVE)
                })
            }),
            shadows: ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                get(c"cg_shadows".as_ptr(), c"1".as_ptr(), 0)
            }),
            entity_light_scale: ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
                get(c"r_entlight_scale".as_ptr(), c"1.3".as_ptr(), 512)
            }),
            fog: FogSettings::new(ri),
            ui: Ui::new(m, ri, effect_cvars),
            lookup: HashMap::new(),
            materials: assets::materials(ri),
            autosprites: Default::default(),
            models: Default::default(),
            extra_images: HashMap::new(),
            sprites: HashMap::new(),
            map: None,
            submission: Default::default(),
            frame_entities: Vec::with_capacity(crate::scene::ENTITY_LIMIT),
            pending_vis: ptr::null(),
            front: Default::default(),
            fonts: HashMap::new(),
        })
    }
    pub fn rt_settings(&self) -> (u32, [f32; 5]) {
        let [enable, shadows, ao, reflections, gi, bump] = self.rt_cvars;
        let strength = |p: *const cvar_t, default| {
            unsafe { p.as_ref() }
                .map(|cv| cv.value)
                .filter(|v| v.is_finite())
                .unwrap_or(default)
                .clamp(0., 1.)
        };
        (
            unsafe { enable.as_ref() }.map_or(0, |cv| cv.integer.clamp(0, 2) as u32),
            [
                strength(shadows, 0.75),
                strength(ao, 0.65),
                strength(reflections, 0.95),
                strength(gi, 0.65),
                strength(bump, 0.65),
            ],
        )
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
    pub fn end_frame(&mut self, ri: &RefImport) {
        // Cvar_Get also applies pending values if a previous renderer registered
        // these cvars with CVAR_LATCH. Those flags survive a renderer switch.
        if self.ui.visible {
            self.ui
                .gpu
                .set_vsync(cvar(ri, c"r_swapInterval", c"0", ARCHIVE) != 0);
        }
        self.ui.end();
        let fullscreen = requested_fullscreen(ri);
        if fullscreen != self.ui.gpu.fullscreen() {
            if let Err(e) = self.ui.gpu.set_fullscreen(fullscreen) {
                crate::log(&format!("SDL fullscreen switch failed: {e}\n"));
            }
            let actual = self.ui.gpu.fullscreen();
            if actual != fullscreen {
                record_fullscreen(ri, actual);
            }
            if let Some(restart) = ri.IN_Restart {
                unsafe { restart() }
            }
        }
    }
    pub fn reset(&mut self) {
        // UIFont can retain a page pointer until CL_InitRef bumps the client
        // sequence. A soft restart keeps those pages and their shader handles.
        self.sprites.clear();
        self.map = None;
        self.submission = Default::default();
        self.frame_entities.clear();
        self.pending_vis = ptr::null();
        self.lookup.retain(|_, handle| *handle > 0);
        self.ui.visible = false;
        self.ui.clear_frame();
        self.ui.color = [1.; 4];
    }
    pub fn shader(&mut self, ri: &RefImport, name: &str) -> i32 {
        let key = assets::shader_key(name);
        if let Some(&handle) = self.lookup.get(&key) {
            return handle;
        }
        self.refresh(ri, name)
    }
    pub fn sprite_model(&self, shader: i32) -> Option<crate::scene::SpriteModel> {
        let tex = self
            .ui
            .textures
            .get(shader as usize)
            .filter(|_| shader > 0)?;
        let material = self
            .materials
            .get(&assets::shader_key(tex.name.to_str().ok()?));
        Some(crate::scene::SpriteModel {
            shader,
            half_size: [tex.width, tex.height]
                .map(|s| s as f32 * 0.5 * material.map_or(1., |m| m.sprite_scale)),
            mode: material.map(|m| m.sprite_gen).unwrap_or_default(),
        })
    }
    pub fn cached_shader(&self, name: &str) -> Option<bool> {
        self.lookup.get(&assets::shader_key(name)).map(|&h| h > 0)
    }
    pub(crate) fn image(
        &mut self,
        ri: &RefImport,
        name: &str,
        path: &str,
        clamp: bool,
        slot: Option<i32>,
    ) -> Option<i32> {
        if matches!(
            path.to_ascii_lowercase().as_str(),
            "*white" | "$whiteimage" | "white"
        ) {
            let white = self.ui.textures[0].group.clone();
            store_texture(&mut self.ui.textures, name, 1, 1, white, [1.; 3], slot)
        } else {
            let img = assets::decode(ri, path, self.image_options)?;
            self.ui.upload(name, &img, clamp, slot)
        }
    }
    pub fn refresh(&mut self, ri: &RefImport, name: &str) -> i32 {
        let key = assets::shader_key(name);
        let existing = self.lookup.get(&key).copied().filter(|&h| h > 0);
        let Some(material) = self.materials.get(&key) else {
            let handle = self
                .image(ri, name, name, false, existing)
                .or(existing)
                .unwrap_or(0);
            self.lookup.insert(key, handle);
            return handle;
        };
        let autosprite = material.autosprite;
        let mut defs = material.stages.clone();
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
        let Some(handle) = self.image(ri, name, &defs[0].frames[0], defs[0].clamp, existing) else {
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
                    let key = (path.to_ascii_lowercase(), definition.clamp);
                    if let Some(&h) = self.extra_images.get(&key).filter(|_| existing.is_none()) {
                        h
                    } else {
                        let slot = self.extra_images.get(&key).copied().filter(|&h| h > 0);
                        let h = self
                            .image(ri, path, path, definition.clamp, slot)
                            .or(slot)
                            .unwrap_or(0);
                        self.extra_images.insert(key, h);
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
        self.ui.stages.insert(handle, stages);
        if autosprite {
            self.autosprites.insert(handle);
        }
        self.lookup.insert(key, handle);
        handle
    }
    pub fn font(&mut self, ri: &RefImport, name: &str) -> *mut fontheader_t {
        let key = name.to_ascii_lowercase();
        if !self.fonts.contains_key(&key) {
            let Some(font) = Font::new(ri, name, |s| self.shader(ri, s)) else {
                return ptr::null_mut();
            };
            self.fonts.insert(key.clone(), font);
        }
        &mut *self.fonts.get_mut(&key).unwrap().header
    }
    pub fn draw_string(
        &mut self,
        ptr: *const fontheader_t,
        text: &[u8],
        x: f32,
        y: f32,
        scale: [f32; 2],
    ) {
        let Some(font) = self.fonts.values().find(|f| std::ptr::eq(&*f.header, ptr)) else {
            return;
        };
        font.layout(text, |[dx, dy, w, h], uv, handle| {
            self.ui.quad_sized(
                [
                    (x + dx) * scale[0],
                    (y + dy) * scale[1],
                    w * scale[0],
                    h * scale[1],
                ],
                uv,
                Picture::Glyph(handle),
                [1., 0.],
            );
        });
    }
}
pub const EMPTY: *const c_char = c"".as_ptr();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_refresh_replaces_pixels_and_dimensions_in_original_slot() {
        let mut textures = vec![];
        let h = store_texture(&mut textures, "brick", 2, 1, vec![255; 8], [1.; 3], None).unwrap();
        let name = textures[h as usize].name.as_ptr();
        assert_eq!(
            store_texture(&mut textures, "brick", 1, 1, vec![9; 4], [0.2; 3], Some(h)),
            Some(h)
        );
        assert_eq!(textures.len(), 1);
        let t = &textures[h as usize];
        assert_eq!(t.group, vec![9; 4]);
        assert_eq!(t.albedo, [0.2; 3]);
        assert_eq!((t.width, t.height, t.name.as_ptr()), (1, 1, name));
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
}
