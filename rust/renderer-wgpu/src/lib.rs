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
mod scene;
mod sky;
mod stubs;
mod table;
mod terrain;
mod tiki;
mod world;
mod world_gpu;
use abi::*;
use font::Font;
use renderer::{EMPTY, Renderer};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::{CString, c_char, c_int},
    ptr,
};

// SDL video and the renderer callbacks belong to the client main thread.
thread_local! {
    static IMPORTS: Cell<RefImport> = const { Cell::new(unsafe { std::mem::zeroed() }) };
    static COM_SPEEDS: Cell<*const cvar_t> = const { Cell::new(ptr::null()) };
    // Raw single-thread owner instead of RefCell so a C `longjmp` (Com_Error(ERR_DROP))
    // cannot permanently poison a RefCell borrow counter.
    static STATE: Cell<*mut Renderer> = const { Cell::new(ptr::null_mut()) };
    // Stack address of the active `with()` frame (0 = not borrowed).
    static BORROW_SP: Cell<usize> = const { Cell::new(0) };
    // Stable heap-backed font header pointers (Font.header is Box<fontheader_t>,
    // never moved or freed until Shutdown(1) drops Renderer). Allows re-entrant
    // LoadFont calls (e.g. TIKI -> UI_LoadResource -> SCR_UpdateScreen -> UI_Update,
    // or Com_Printf -> UI_PrintConsole -> CheckRefreshFont) to succeed without
    // aliasing `&mut Renderer`.
    static FONT_PTR_CACHE: RefCell<HashMap<String, *mut fontheader_t>> = RefCell::new(HashMap::new());
}
fn cache_com_speeds(ri: &RefImport) {
    COM_SPEEDS.set(ri.Cvar_Get.map_or(ptr::null(), |get| unsafe {
        get(c"com_speeds".as_ptr(), c"0".as_ptr(), 0)
    }));
}
#[inline]
fn com_speeds_enabled() -> bool {
    unsafe { COM_SPEEDS.get().as_ref() }.is_some_and(|cv| cv.integer != 0)
}
fn try_acquire_state_borrow(sp: usize) -> bool {
    let prev = BORROW_SP.get();
    if prev != 0 {
        // On downward-growing stacks, a live outer `with()` frame sits strictly
        // above any callee (`sp < prev`). Reaching `sp >= prev` while `prev != 0`
        // proves a C `longjmp` (Com_Error(ERR_DROP)) unwound past the outer frame
        // without running `BorrowGuard::drop()`, so the stale lock is safe to clear.
        #[cfg(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        ))]
        if sp >= prev {
            BORROW_SP.set(0);
        } else {
            return false;
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )))]
        return false;
    }
    BORROW_SP.set(sp.max(1));
    true
}
struct BorrowGuard;
impl Drop for BorrowGuard {
    fn drop(&mut self) {
        BORROW_SP.set(0);
    }
}
#[inline]
fn cached_font_ptr(key: &str) -> Option<*mut fontheader_t> {
    if STATE.get().is_null() {
        return None;
    }
    FONT_PTR_CACHE.with(|cache| cache.try_borrow().ok()?.get(key).copied())
}
fn cache_font_ptr(key: String, ptr: *mut fontheader_t) {
    if !ptr.is_null() {
        FONT_PTR_CACHE.with(|cache| {
            if let Ok(mut map) = cache.try_borrow_mut() {
                map.insert(key, ptr);
            }
        });
    }
}
fn clear_font_ptr_cache() {
    FONT_PTR_CACHE.with(|cache| {
        if let Ok(mut map) = cache.try_borrow_mut() {
            map.clear();
        }
    });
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
#[inline(never)]
fn with<T: Default>(f: impl FnOnce(&mut Renderer) -> T) -> T {
    let ptr = STATE.get();
    if ptr.is_null() {
        return T::default();
    }
    let marker = 0u8;
    let sp = std::hint::black_box(&raw const marker) as usize;
    if !try_acquire_state_borrow(sp) {
        return T::default();
    }
    let _guard = BorrowGuard;
    let start = com_speeds_enabled().then(std::time::Instant::now);
    // SAFETY: Single-threaded client main thread; `ptr` is non-null, owned by `STATE`,
    // and `BORROW_SP` guarantees no live outer `&mut Renderer` aliases this borrow.
    let r = unsafe { &mut *ptr };
    let result = f(r);
    if let Some(start) = start {
        r.front += start.elapsed();
    }
    let _ = std::hint::black_box(&raw const marker);
    result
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
    cache_com_speeds(ri);
    if !STATE.get().is_null() {
        capture::register(ri);
        return true;
    }
    match Renderer::new(ri) {
        Ok(r) => {
            let window = r.ui.gpu.window();
            clear_font_ptr_cache();
            BORROW_SP.set(0);
            STATE.set(Box::into_raw(Box::new(r)));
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
        // Top-level non-reentrant boundary (including Com_Error(ERR_DROP) recovery):
        // clear any stale BORROW_SP left behind by a C `longjmp`.
        BORROW_SP.set(0);
        if destroy == 0 {
            with(Renderer::reset);
            return;
        }
        clear_font_ptr_cache();
        COM_SPEEDS.set(ptr::null());
        let ptr = STATE.replace(ptr::null_mut());
        if !ptr.is_null() {
            if let Some(stop) = IMPORTS.get().IN_Shutdown {
                unsafe { stop() }
            }
            // SAFETY: `STATE` owned this boxed `Renderer`; it has now been taken out.
            drop(unsafe { Box::from_raw(ptr) });
        }
    });
}
extern "C" fn BeginFrame(_: stereoFrame_t) {
    guard_void(|| {
        with(|r| {
            r.front = Default::default();
            r.submission.clear();
            r.frame_entities.clear();
            r.first_3d_scene_start = None;
            r.ui.gpu.flush_upload_batch();
            r.ui.begin()
        })
    });
}
unsafe extern "C" fn EndFrame(front: *mut i32, back: *mut i32) {
    guard_void(|| {
        let timed = com_speeds_enabled();
        let (f, b, needs_input_restart) = with(|r| {
            if timed {
                let ms = |d: std::time::Duration| d.as_millis().min(i32::MAX as u128) as i32;
                let front_ms = ms(r.front);
                let start = std::time::Instant::now();
                let restart = r.end_frame(&IMPORTS.get());
                (front_ms, ms(start.elapsed()), restart)
            } else {
                let restart = r.end_frame(&IMPORTS.get());
                (0, 0, restart)
            }
        });
        if needs_input_restart
            && let Some(restart) = IMPORTS.get().IN_Restart
        {
            unsafe { restart() };
        }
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
        let name = unsafe { assets::name_cow(name) };
        with(|r| r.refresh(&IMPORTS.get(), &name))
    })
}
extern "C" fn RegisterShader(name: *const c_char) -> i32 {
    guard(0, || {
        let name = unsafe { assets::name_cow(name) };
        with(|r| r.shader(&IMPORTS.get(), &name))
    })
}
extern "C" fn RegisterShaderNoMip(name: *const c_char) -> i32 {
    guard(0, || {
        let name = unsafe { assets::name_cow(name) };
        with(|r| r.shader_nomip(&IMPORTS.get(), &name))
    })
}
unsafe extern "C" fn RemapShader(old: *const c_char, new: *const c_char, offset: *const c_char) {
    guard_void(|| {
        let old = unsafe { assets::name_cow(old) };
        let new = unsafe { assets::name_cow(new) };
        let offset = unsafe { assets::name_cow(offset) };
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
        let name = unsafe { assets::name_cow(name) };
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
        let name = unsafe { assets::name_cow(name) };
        let Some(img) = assets::decode(&ri, &name, active_image_options(&ri)) else {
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
        let name = unsafe { assets::name_cow(name) };
        let key = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(name.as_ref())
        };
        if let Some(cached) = cached_font_ptr(&key) {
            return cached;
        }
        let ptr = with(|r| r.font(&IMPORTS.get(), &name));
        if !ptr.is_null() {
            cache_font_ptr(key.into_owned(), ptr);
        }
        ptr
    })
}
extern "C" fn GetFontHeight(font: *const fontheader_t) -> f32 {
    guard(0., || {
        with(|r| r.font_by_ptr(font).map_or(0., Font::height))
    })
}
extern "C" fn GetFontStringWidth(font: *const fontheader_t, text: *const c_char) -> f32 {
    guard(0., || {
        with(|r| {
            r.font_by_ptr(font).map_or(0., |f| {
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

#[cfg(test)]
mod lib_tests {
    use super::*;

    #[test]
    fn borrow_guard_rejects_reentrancy_and_recovers_after_longjmp() {
        BORROW_SP.set(0);
        assert!(try_acquire_state_borrow(1000));
        assert_eq!(BORROW_SP.get(), 1000);
        // Deeper stack address indicates genuine re-entrancy -> rejected.
        assert!(!try_acquire_state_borrow(900));
        assert_eq!(BORROW_SP.get(), 1000);
        // Shallower or equal stack address proves a longjmp unwound past outer frame -> recovers.
        assert!(try_acquire_state_borrow(1000));
        assert_eq!(BORROW_SP.get(), 1000);
        assert!(try_acquire_state_borrow(1200));
        assert_eq!(BORROW_SP.get(), 1200);
        BORROW_SP.set(0);
    }

    #[test]
    fn com_speeds_cvar_gates_timing() {
        COM_SPEEDS.set(ptr::null());
        assert!(!com_speeds_enabled());
        let mut cv: cvar_t = unsafe { std::mem::zeroed() };
        let cv_ptr = &raw mut cv;
        COM_SPEEDS.set(cv_ptr.cast_const());
        assert!(!com_speeds_enabled());
        unsafe { (*cv_ptr).integer = 1 };
        assert!(com_speeds_enabled());
        COM_SPEEDS.set(ptr::null());
    }
}
