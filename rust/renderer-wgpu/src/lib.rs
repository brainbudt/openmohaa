mod abi;
mod assets;
mod capture;
mod font;
mod lighting;
mod metal;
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
type Print = unsafe extern "C" fn(c_int, *const c_char, ...);
unsafe extern "C" {
    fn renderer_print(f: Option<Print>, msg: *const c_char);
}
fn log(s: &str) {
    if let Ok(msg) = CString::new(s) {
        unsafe { renderer_print(IMPORTS.get().Printf, msg.as_ptr()) }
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
        Cvar_Get,
        Cvar_Set,
        Cvar_VariableIntegerValue,
        FS_ReadFile,
        FS_ReadFileEx,
        FS_FreeFile,
        FS_ListFiles,
        FS_FreeFileList,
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
    if config.is_null() {
        return;
    }
    if !ensure_renderer(&IMPORTS.get()) {
        unsafe { config.write_bytes(0, 1) };
        return;
    }
    with(|r| unsafe { config.write(r.config()) });
}
extern "C" fn Shutdown(destroy: qboolean) {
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
}
extern "C" fn BeginFrame(_: stereoFrame_t) {
    with(|r| {
        r.front = Default::default();
        r.submission = Default::default();
        r.frame_entities.clear();
        r.ui.begin()
    })
}
unsafe extern "C" fn EndFrame(front: *mut i32, back: *mut i32) {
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
}
unsafe extern "C" fn SetColor(color: *const f32) {
    with(|r| {
        r.ui.color = unsafe { color.cast::<[f32; 4]>().as_ref() }
            .copied()
            .unwrap_or([1.; 4])
    })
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
    with(|s| s.ui.window([x, y, w, h], [l, r, b, t]))
}
extern "C" fn Scissor(x: i32, y: i32, w: i32, h: i32) {
    with(|r| r.ui.scissor([x, y, w, h]))
}
extern "C" fn AddBox(x: f32, y: f32, w: f32, h: f32) {
    with(|r| {
        r.ui.quad_sized(
            [x, y, w, h],
            [0., 0., 1., 1.],
            renderer::Picture::AddBox,
            [1., 0.],
        )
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
    with(|r| r.ui.quad([x, y, w, h], [s, t, u, v], id, [1., 0.]))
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
    with(|r| r.ui.quad([x, y, w, h], [s, t, u, v], id, [sx, sy]))
}
extern "C" fn DrawTilePic(x: f32, y: f32, w: f32, h: f32, id: i32) {
    DrawTilePicOffset(x, y, w, h, id, 0, 0)
}
extern "C" fn DrawTilePicOffset(x: f32, y: f32, w: f32, h: f32, id: i32, dx: i32, dy: i32) {
    with(|r| r.ui.tile([x, y, w, h], id, dx, dy))
}
unsafe extern "C" fn DrawTrianglePic(points: *const vec2_t, uv: *const vec2_t, id: i32) {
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
    // CL_DrawCinematic always passes packed RGBA and components=0.
    if data.is_null() || cols <= 0 || rows <= 0 {
        return;
    }
    with(|r| {
        let limit = r.ui.gpu.max_texture() as i32;
        if cols <= limit && rows <= limit {
            let raw =
                unsafe { std::slice::from_raw_parts(data, cols as usize * rows as usize * 4) };
            r.ui.raw(
                [x, y, w, h].map(|v| v as f32),
                cols as u32,
                rows as u32,
                raw,
            )
        }
    });
}
extern "C" fn RefreshShaderNoMip(name: *const c_char) -> i32 {
    with(|r| r.refresh(&IMPORTS.get(), &assets::name(name)))
}
extern "C" fn RegisterShader(name: *const c_char) -> i32 {
    with(|r| r.shader(&IMPORTS.get(), &assets::name(name)))
}
extern "C" fn GetShaderWidth(h: i32) -> i32 {
    with(|r| r.ui.texture(h).width)
}
extern "C" fn GetShaderHeight(h: i32) -> i32 {
    with(|r| r.ui.texture(h).height)
}
extern "C" fn GetShaderName(h: i32) -> *const c_char {
    with(|r| Some(r.ui.texture(h).name.as_ptr())).unwrap_or(EMPTY)
}
fn active_image_options(ri: &RefImport) -> assets::ImageOptions {
    with(|r| Some(r.image_options)).unwrap_or_else(|| renderer::image_options(ri))
}
extern "C" fn ImageExists(name: *const c_char) -> i32 {
    let name = assets::name(name);
    let ri = IMPORTS.get();
    with(|r| r.cached_shader(&name))
        .unwrap_or_else(|| assets::image_exists(&ri, &name, active_image_options(&ri)))
        .into()
}
unsafe extern "C" fn LoadRawImage(
    name: *const c_char,
    pic: *mut *mut u8,
    width: *mut i32,
    height: *mut i32,
) -> i32 {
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
}
unsafe extern "C" fn FreeRawImage(pic: *mut u8) {
    if !pic.is_null()
        && let Some(free) = IMPORTS.get().Free
    {
        unsafe { free(pic.cast()) }
    }
}
extern "C" fn LoadFont(name: *const c_char) -> *mut fontheader_t {
    with(|r| r.font(&IMPORTS.get(), &assets::name(name)))
}
extern "C" fn GetFontHeight(font: *const fontheader_t) -> f32 {
    with(|r| {
        r.fonts
            .values()
            .find(|f| ptr::eq(&*f.header, font))
            .map_or(0., |f| f.height())
    })
}
extern "C" fn GetFontStringWidth(font: *const fontheader_t, text: *const c_char) -> f32 {
    with(|r| {
        r.fonts
            .values()
            .find(|f| ptr::eq(&*f.header, font))
            .map_or(0., |f| {
                f.layout(unsafe { assets::bytes(text) }, |_, _, _| {})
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
}
