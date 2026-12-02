//! Remaining unsupported renderer callbacks.
use crate::abi::*;
use std::ffi::c_char;

pub(crate) fn identity() -> orientation_t {
    orientation_t {
        origin: [0.; 3],
        axis: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
    }
}
unsafe fn clear_vec(p: *mut f32) {
    if !p.is_null() {
        unsafe { p.cast::<vec3_t>().write([0.; 3]) }
    }
}
pub unsafe extern "C" fn RegisterSkin(_: *const c_char) -> qhandle_t {
    0
}
pub unsafe extern "C" fn EndRegistration() {}
pub unsafe extern "C" fn LightForPoint(
    _: *mut vec_t,
    ambientLight: *mut vec_t,
    directedLight: *mut vec_t,
    lightDir: *mut vec_t,
) -> i32 {
    unsafe {
        clear_vec(ambientLight);
        clear_vec(directedLight);
        clear_vec(lightDir)
    };
    0
}
pub unsafe extern "C" fn UploadCinematic(
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: *const byte,
    _: i32,
    _: qboolean,
) {
}
pub unsafe extern "C" fn MarkFragments(
    _: i32,
    _: *const vec3_t,
    _: *const vec_t,
    _: i32,
    _: *mut vec_t,
    _: i32,
    _: *mut markFragment_t,
    _: f32,
) -> i32 {
    0
}
pub unsafe extern "C" fn LerpTag(
    tag: *mut orientation_t,
    _: qhandle_t,
    _: i32,
    _: i32,
    _: f32,
    _: *const c_char,
) -> i32 {
    if !tag.is_null() {
        unsafe { tag.write(identity()) }
    }
    0
}
pub unsafe extern "C" fn RegisterFont(_: *const c_char, _: i32, font: *mut fontInfo_t) {
    if !font.is_null() {
        unsafe { font.write_bytes(0, 1) }
    }
}
pub unsafe extern "C" fn RemapShader(_: *const c_char, _: *const c_char, _: *const c_char) {}
pub unsafe extern "C" fn GetEntityToken(buffer: *mut c_char, size: i32) -> qboolean {
    if size > 0 && !buffer.is_null() {
        unsafe { buffer.write(0) }
    }
    0
}
pub unsafe extern "C" fn TakeVideoFrame(_: i32, _: i32, _: *mut byte, _: *mut byte, _: qboolean) {}
pub unsafe extern "C" fn PrintBSPFileSizes() {}
pub unsafe extern "C" fn AddTerrainMarkToScene(
    _: i32,
    _: qhandle_t,
    _: i32,
    _: *const polyVert_t,
    _: i32,
) {
}
pub unsafe extern "C" fn SavePerformanceCounters() {}
pub unsafe extern "C" fn DrawBackground(_: i32, _: i32, _: i32, _: *mut u8) {}
pub unsafe extern "C" fn DebugLine(
    _: *const vec_t,
    _: *const vec_t,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) {
}
pub unsafe extern "C" fn DrawLineLoop(_: *const vec2_t, _: i32, _: i32, _: i32) {}
pub unsafe extern "C" fn MarkFragmentsForInlineModel(
    _: clipHandle_t,
    _: *const vec_t,
    _: *const vec_t,
    _: i32,
    _: *const vec3_t,
    _: *const vec_t,
    _: i32,
    _: *mut vec_t,
    _: i32,
    _: *mut markFragment_t,
    _: f32,
) -> i32 {
    0
}
pub unsafe extern "C" fn GetLightingForDecal(light: *mut vec_t, _: *const vec_t, _: *const vec_t) {
    unsafe { clear_vec(light) }
}
pub unsafe extern "C" fn GetLightingForSmoke(light: *mut vec_t, _: *const vec_t) {
    unsafe { clear_vec(light) }
}
pub unsafe extern "C" fn R_GatherLightSources(
    _: *const vec_t,
    _: *mut vec3_t,
    _: *mut vec3_t,
    _: i32,
) -> i32 {
    0
}
pub unsafe extern "C" fn SwipeBegin(_: f32, _: f32, _: qhandle_t) {}
pub unsafe extern "C" fn SwipePoint(_: *mut vec_t, _: *mut vec_t, _: f32) {}
pub unsafe extern "C" fn SwipeEnd() {}
pub unsafe extern "C" fn SetRenderTime(_: i32) {}
pub unsafe extern "C" fn Noise(_: f32, _: f32, _: f32, _: f64) -> f32 {
    0.
}
pub unsafe extern "C" fn SetMode(_: i32, _: *const glconfig_t) -> qboolean {
    0
}
pub unsafe extern "C" fn SetFullscreen(_: qboolean) {}
pub unsafe extern "C" fn GetGraphicsInfo() -> *const c_char {
    #[cfg(target_os = "macos")]
    {
        c"wgpu (Metal)".as_ptr()
    }
    #[cfg(target_os = "linux")]
    {
        c"wgpu (Vulkan)".as_ptr()
    }
    #[cfg(target_os = "windows")]
    {
        c"wgpu (DX12)".as_ptr()
    }
}
pub unsafe extern "C" fn SetFrameNumber(_: i32) {}
pub unsafe extern "C" fn CountTextureMemory() -> i32 {
    0
}
pub unsafe extern "C" fn Set2DInitialShaderTime(_: f32) {}
