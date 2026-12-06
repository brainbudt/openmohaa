mod abi;
mod assets;
mod cache;
mod capture;
mod font;
mod lighting;
mod marks;
mod metal;
mod mipgen;
mod platform;
mod post;
mod renderer;
mod rt_bvh;
mod rt_screen;
mod scene;
mod sky;
mod stubs;
mod table;
mod terrain;
mod tiki;
mod world;
mod world_gpu;
use abi::*;
use renderer::{EMPTY, Renderer};
use std::{
    cell::{Cell, RefCell},
    ffi::{CString, c_char, c_int},
    ptr,
};

// SDL video and the renderer callbacks belong to the client main thread.
thread_local! {
    static IMPORTS:Cell<RefImport>=const{Cell::new(unsafe{std::mem::zeroed()})};
    static STATE:RefCell<Option<Renderer>>=const{RefCell::new(None)};
}
pub(crate) fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(fallback)
}
pub(crate) fn guard_void(f: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
}
type Print = unsafe extern "C" fn(c_int, *const c_char, ...);
unsafe extern "C" {
    fn renderer_print(f: Option<Print>, msg: *const c_char);
}
fn log(s: &str) {
    if let Ok(msg) = CString::new(s) {
        unsafe { renderer_print(IMPORTS.get().Printf, msg.as_ptr()) }
    }
}
pub(crate) fn env_enabled(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}
pub(crate) fn timing_enabled(headless: bool) -> bool {
    match std::env::var_os("MOHAA_TIMING") {
        Some(v) if v == "0" => false,
        Some(v) if !v.is_empty() => true,
        _ => headless,
    }
}
pub(crate) fn format_timing(phase: &str, duration: std::time::Duration, detail: &str) -> String {
    let ms = duration.as_secs_f64() * 1000.0;
    let mut escaped = String::with_capacity(detail.len());
    for ch in detail.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(escaped, "\\u{:04x}", c as u32);
            }
            c => escaped.push(c),
        }
    }
    format!(
        "MOHAA_TIMING {{\"phase\":\"{phase}\",\"duration_ms\":{ms:.2},\"detail\":\"{escaped}\"}}\n"
    )
}
pub(crate) fn emit_timing(phase: &str, duration: std::time::Duration, detail: &str) {
    let line = format_timing(phase, duration, detail);
    if IMPORTS.get().Printf.is_some() {
        log(&line);
    } else {
        eprint!("{line}");
    }
}
fn with<T: Default>(f: impl FnOnce(&mut Renderer) -> T) -> T {
    STATE.with(|state| {
        state
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| {
                s.as_mut().map(|r| {
                    let start = std::time::Instant::now();
                    let result = f(r);
                    r.front += start.elapsed();
                    result
                })
            })
            .unwrap_or_default()
    })
}
/// # Safety
/// For API 14, the client supplies its native refimport_t on the main thread.
/// Only the named slots below must be initialized. The returned table is read-only.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GetRefAPI(api_version: c_int, rimp: *mut RefImport) -> *mut RefExport {
    guard(ptr::null_mut(), || {
        if api_version != 14 || rimp.is_null() {
            return ptr::null_mut();
        }
        // CL_InitRef does not initialize CM_ClusterPVS. Never form a reference
        // to, or copy, the incoming aggregate. Read only initialized slots.
        let mut ri: RefImport = unsafe { std::mem::zeroed() };
        macro_rules! copy_slots {($($slot:ident),*)=>{$(ri.$slot=unsafe{(&raw const (*rimp).$slot).read()};)*}}
        copy_slots!(
            Printf,
            Error,
            Milliseconds,
            Cvar_Get,
            Cvar_Set,
            Cvar_VariableIntegerValue,
            FS_ReadFile,
            FS_ReadFileEx,
            FS_FreeFile,
            FS_ListFiles,
            FS_FreeFileList,
            CL_WriteAVIVideoFrame,
            Malloc,
            Free,
            IN_Init,
            IN_Shutdown,
            IN_Restart,
            Cmd_AddCommand,
            Cmd_RemoveCommand,
            Cmd_Argv,
            FS_WriteFile,
            FS_FileExists,
            FS_FileIsInPAK,
            CG_ProcessInitCommands,
            CG_EndTiki,
            CM_BoxTrace,
            TIKI_RegisterTikiFlags,
            TIKI_CalculateBounds,
            TIKI_GlobalRadius,
            TIKI_OrientationInternal,
            TIKI_IsOnGroundInternal,
            TIKI_SetPoseInternal,
            TIKI_GetSkeletor,
            TIKI_GetSkel,
            TIKI_GetSkelAnimFrame,
            TIKI_GetNumChannels,
            TIKI_GetLocalFromGlobal,
            GetFrameInternal,
            SKEL_GetMorphWeightFrame
        );
        IMPORTS.set(ri);
        // CL_Vid_Restart_f refreshes UI fonts and shaders before BeginRegistration.
        if !ensure_renderer(&ri) {
            return ptr::null_mut();
        }
        (&raw const table::EXPORTS).cast_mut()
    })
}

fn ensure_renderer(ri: &RefImport) -> bool {
    if STATE.with_borrow(Option::is_some) {
        capture::register(ri);
        return true;
    }
    match Renderer::new(ri) {
        Ok(r) => {
            let window = r.ui.gpu.window();
            STATE.with(|s| *s.borrow_mut() = Some(r));
            if let Some(init) = ri.IN_Init {
                unsafe { init(window) }
            }
            capture::register(ri);
            log("wgpu initialized\n");
            true
        }
        Err(e) => {
            log(&format!("wgpu initialization failed: {e}\n"));
            if let Some(error) = ri.Error {
                unsafe {
                    error(
                        0,
                        c"wgpu renderer initialization failed; see console".as_ptr(),
                    )
                }
            }
            false
        }
    }
}
unsafe extern "C" fn BeginRegistration(config: *mut glconfig_t) {
    guard_void(|| {
        if config.is_null() {
            return;
        }
        if !ensure_renderer(&IMPORTS.get()) {
            unsafe { config.write_bytes(0, 1) };
            return;
        }
        with(|r| {
            r.ui.gpu.begin_upload_batch();
            unsafe { config.write(r.config()) }
        });
    });
}
extern "C" fn EndRegistration() {
    guard_void(|| {
        with(|r| {
            r.ui.gpu.end_upload_batch();
            r.on_end_registration();
        });
    });
}
extern "C" fn Shutdown(destroy: qboolean) {
    guard_void(|| {
        capture::unregister(&IMPORTS.get());
        scene::FreeModels();
        if destroy == 0 {
            with(Renderer::reset);
            return;
        }
        let renderer = STATE.with(|s| s.borrow_mut().take());
        if renderer.is_some()
            && let Some(stop) = IMPORTS.get().IN_Shutdown
        {
            unsafe { stop() }
        }
        drop(renderer);
    });
}
extern "C" fn BeginFrame(_: stereoFrame_t) {
    guard_void(|| {
        with(|r| {
            r.front = Default::default();
            r.submission = Default::default();
            r.frame_entities.clear();
            r.first_3d_scene_start = None;
            r.ui.gpu.flush_upload_batch();
            r.ui.begin()
        })
    });
}
unsafe extern "C" fn EndFrame(front: *mut i32, back: *mut i32) {
    guard_void(|| {
        let (f, b) = with(|r| {
            let ms = |d: std::time::Duration| d.as_millis().min(i32::MAX as u128) as i32;
            let front = ms(r.front);
            let start = std::time::Instant::now();
            r.end_frame(&IMPORTS.get());
            (front, ms(start.elapsed()))
        });
        unsafe {
            if !front.is_null() {
                front.write(f)
            }
            if !back.is_null() {
                back.write(b)
            }
        }
    });
}
unsafe extern "C" fn SetColor(color: *const f32) {
    guard_void(|| {
        with(|r| {
            r.ui.color = unsafe { color.cast::<[f32; 4]>().as_ref() }
                .copied()
                .unwrap_or([1.; 4])
        })
    });
}
extern "C" fn Set2DWindow(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    l: f32,
    r: f32,
    b: f32,
    t: f32,
    _: f32,
    _: f32,
) {
    guard_void(|| with(|s| s.ui.window([x, y, w, h], [l, r, b, t])));
}
extern "C" fn Scissor(x: i32, y: i32, w: i32, h: i32) {
    guard_void(|| with(|r| r.ui.scissor([x, y, w, h])));
}
extern "C" fn AddBox(x: f32, y: f32, w: f32, h: f32) {
    guard_void(|| {
        with(|r| {
            r.ui.quad_sized(
                [x, y, w, h],
                [0., 0., 1., 1.],
                renderer::Picture::AddBox,
                [1., 0.],
            )
        });
    });
}
extern "C" fn DrawBox(x: f32, y: f32, w: f32, h: f32) {
    DrawStretchPic(x, y, w, h, 0., 0., 1., 1., 0)
}
extern "C" fn DrawStretchPic(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    s: f32,
    t: f32,
    u: f32,
    v: f32,
    id: i32,
) {
    guard_void(|| with(|r| r.ui.quad([x, y, w, h], [s, t, u, v], id, [1., 0.])));
}
extern "C" fn DrawStretchPic2(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    s: f32,
    t: f32,
    u: f32,
    v: f32,
    sx: f32,
    sy: f32,
    id: i32,
) {
    guard_void(|| with(|r| r.ui.quad([x, y, w, h], [s, t, u, v], id, [sx, sy])));
}
extern "C" fn DrawTilePic(x: f32, y: f32, w: f32, h: f32, id: i32) {
    DrawTilePicOffset(x, y, w, h, id, 0, 0)
}
extern "C" fn DrawTilePicOffset(x: f32, y: f32, w: f32, h: f32, id: i32, dx: i32, dy: i32) {
    guard_void(|| with(|r| r.ui.tile([x, y, w, h], id, dx, dy)));
}
unsafe extern "C" fn DrawTrianglePic(points: *const vec2_t, uv: *const vec2_t, id: i32) {
    guard_void(|| {
        if !points.is_null() && !uv.is_null() {
            with(|r| unsafe {
                r.ui.draw(
                    std::slice::from_raw_parts(points, 3),
                    std::slice::from_raw_parts(uv, 3),
                    &[0, 1, 2],
                    renderer::Picture::Shader(id),
                )
            })
        }
    });
}
unsafe extern "C" fn DrawStretchRaw(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    cols: i32,
    rows: i32,
    _components: i32,
    data: *const u8,
) {
    guard_void(|| {
        // CL_DrawCinematic always passes packed RGBA and components=0.
        if data.is_null() || cols <= 0 || rows <= 0 {
            return;
        }
        with(|r| {
            let limit = r.ui.gpu.max_texture() as i32;
            if cols <= limit
                && rows <= limit
                && let Some(len) = (cols as usize)
                    .checked_mul(rows as usize)
                    .and_then(|n| n.checked_mul(4))
            {
                let raw = unsafe { std::slice::from_raw_parts(data, len) };
                r.ui.raw(
                    [x, y, w, h].map(|v| v as f32),
                    cols as u32,
                    rows as u32,
                    raw,
                )
            }
        });
    });
}
unsafe extern "C" fn UploadCinematic(
    _w: i32,
    _h: i32,
    cols: i32,
    rows: i32,
    data: *const byte,
    client: i32,
    dirty: qboolean,
) {
    guard_void(|| {
        if data.is_null() || cols <= 0 || rows <= 0 || client < 0 {
            return;
        }
        with(|r| {
            let limit = r.ui.gpu.max_texture() as i32;
            if cols <= limit
                && rows <= limit
                && let Some(len) = (cols as usize)
                    .checked_mul(rows as usize)
                    .and_then(|n| n.checked_mul(4))
            {
                let raw = unsafe { std::slice::from_raw_parts(data, len) };
                r.ui.upload_cinematic(client, cols as u32, rows as u32, raw, dirty != 0);
            }
        });
    });
}
extern "C" fn RefreshShaderNoMip(name: *const c_char) -> i32 {
    guard(0, || {
        with(|r| r.refresh(&IMPORTS.get(), &assets::name(name)))
    })
}
extern "C" fn RegisterShader(name: *const c_char) -> i32 {
    guard(0, || {
        with(|r| r.shader(&IMPORTS.get(), &assets::name(name)))
    })
}
extern "C" fn RegisterShaderNoMip(name: *const c_char) -> i32 {
    guard(0, || {
        with(|r| r.shader_nomip(&IMPORTS.get(), &assets::name(name)))
    })
}
unsafe extern "C" fn RemapShader(old: *const c_char, new: *const c_char, offset: *const c_char) {
    guard_void(|| {
        let old = assets::name(old);
        let new = assets::name(new);
        let offset = assets::name(offset);
        with(|r| r.remap_shader(&old, &new, &offset));
    });
}
unsafe extern "C" fn TakeVideoFrame(
    width: i32,
    height: i32,
    capture_buffer: *mut byte,
    encode_buffer: *mut byte,
    motion_jpeg: qboolean,
) {
    guard_void(|| {
        if width <= 0
            || height <= 0
            || width > 16384
            || height > 16384
            || capture_buffer.is_null()
            || encode_buffer.is_null()
        {
            return;
        }
        let Some(buf_len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            return;
        };
        let overlapping = (capture_buffer as usize).abs_diff(encode_buffer as usize) < buf_len;
        let written = with(|r| {
            let enc = unsafe { std::slice::from_raw_parts_mut(encode_buffer, buf_len) };
            let mut empty = [];
            let cap = if overlapping {
                &mut empty[..]
            } else {
                unsafe { std::slice::from_raw_parts_mut(capture_buffer, buf_len) }
            };
            r.take_video_frame(width, height, cap, enc, motion_jpeg != 0)
        });
        if let Some(size) = written
            && let Ok(size) = i32::try_from(size)
            && let Some(write) = IMPORTS.get().CL_WriteAVIVideoFrame
        {
            unsafe { write(encode_buffer, size) };
        }
    });
}
unsafe extern "C" fn DebugLine(
    start: *const vec_t,
    end: *const vec_t,
    r: f32,
    g: f32,
    b: f32,
    alpha: f32,
) {
    guard_void(|| {
        let (Some(start), Some(end)) = (unsafe { start.cast::<[f32; 3]>().as_ref() }, unsafe {
            end.cast::<[f32; 3]>().as_ref()
        }) else {
            return;
        };
        with(|state| state.add_debug_line(*start, *end, [r, g, b, alpha]));
    });
}
unsafe extern "C" fn DrawLineLoop(
    points: *const vec2_t,
    count: i32,
    _stipple_factor: i32,
    _stipple_mask: i32,
) {
    guard_void(|| {
        if points.is_null() || !(2..=65536).contains(&count) {
            return;
        }
        let pts = unsafe { std::slice::from_raw_parts(points, count as usize) };
        with(|r| r.ui.draw_line_loop(pts));
    });
}
extern "C" fn CountTextureMemory() -> i32 {
    guard(0, || with(|r| r.count_texture_memory()))
}
extern "C" fn Set2DInitialShaderTime(time: f32) {
    guard_void(|| with(|r| r.ui.set_2d_initial_shader_time(time)));
}
extern "C" fn GetShaderWidth(h: i32) -> i32 {
    guard(0, || with(|r| r.ui.texture(h).width))
}
extern "C" fn GetShaderHeight(h: i32) -> i32 {
    guard(0, || with(|r| r.ui.texture(h).height))
}
extern "C" fn GetShaderName(h: i32) -> *const c_char {
    guard(EMPTY, || {
        with(|r| Some(r.ui.texture(h).name.as_ptr())).unwrap_or(EMPTY)
    })
}
fn active_image_options(ri: &RefImport) -> assets::ImageOptions {
    with(|r| Some(r.image_options)).unwrap_or_else(|| renderer::image_options(ri))
}
extern "C" fn ImageExists(name: *const c_char) -> i32 {
    guard(0, || {
        let name = assets::name(name);
        with(|r| r.cached_shader(&name)).unwrap_or(false).into()
    })
}
unsafe extern "C" fn LoadRawImage(
    name: *const c_char,
    pic: *mut *mut u8,
    width: *mut i32,
    height: *mut i32,
) -> i32 {
    guard(0, || {
        unsafe {
            if !pic.is_null() {
                pic.write(ptr::null_mut())
            }
            if !width.is_null() {
                width.write(0)
            }
            if !height.is_null() {
                height.write(0)
            }
        }
        if pic.is_null() || width.is_null() || height.is_null() {
            return 0;
        }
        let ri = IMPORTS.get();
        let (Some(alloc), Some(_)) = (ri.Malloc, ri.Free) else {
            return 0;
        };
        let Some(img) = assets::decode(&ri, &assets::name(name), active_image_options(&ri)) else {
            return 0;
        };
        let Ok(size) = i32::try_from(img.len()) else {
            return 0;
        };
        unsafe {
            let buf = alloc(size).cast::<u8>();
            if buf.is_null() {
                return 0;
            }
            buf.copy_from_nonoverlapping(img.as_ptr(), img.len());
            pic.write(buf);
            width.write(img.width() as i32);
            height.write(img.height() as i32);
        }
        1
    })
}
unsafe extern "C" fn FreeRawImage(pic: *mut u8) {
    guard_void(|| {
        if !pic.is_null()
            && let Some(free) = IMPORTS.get().Free
        {
            unsafe { free(pic.cast()) }
        }
    });
}
extern "C" fn LoadFont(name: *const c_char) -> *mut fontheader_t {
    guard(ptr::null_mut(), || {
        with(|r| r.font(&IMPORTS.get(), &assets::name(name)))
    })
}
extern "C" fn GetFontHeight(font: *const fontheader_t) -> f32 {
    guard(0., || {
        with(|r| {
            r.fonts
                .values()
                .find(|f| ptr::eq(&*f.header, font))
                .map_or(0., |f| f.height())
        })
    })
}
extern "C" fn GetFontStringWidth(font: *const fontheader_t, text: *const c_char) -> f32 {
    guard(0., || {
        with(|r| {
            r.fonts
                .values()
                .find(|f| ptr::eq(&*f.header, font))
                .map_or(0., |f| {
                    f.layout(unsafe { assets::bytes(text) }, |_, _, _| {})
                })
        })
    })
}
unsafe extern "C" fn DrawString(
    font: *mut fontheader_t,
    text: *const c_char,
    x: f32,
    y: f32,
    max: i32,
    screen: *const f32,
) {
    guard_void(|| {
        let mut text = unsafe { assets::bytes(text) };
        if max >= 0 {
            text = &text[..text.len().min(max as usize)]
        }
        with(|r| {
            let mut scale = [1.; 2];
            if let Some(s) = unsafe { screen.cast::<[f32; 2]>().as_ref() } {
                scale = *s;
                for i in 0..2 {
                    if scale[i] == 0. {
                        scale[i] = r.ui.gpu.logical[i] as f32 / [640., 480.][i]
                    }
                }
            }
            r.draw_string(font, text, x, y, scale);
        });
    });
}
