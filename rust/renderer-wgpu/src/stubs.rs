//! Remaining unsupported renderer callbacks.
use crate::{abi::*, guard, guard_void};
use std::ffi::c_char;

pub(crate) fn identity() -> orientation_t {
    orientation_t {
        origin: [0.; 3],
        axis: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
    }
}
pub unsafe extern "C" fn RegisterSkin(_: *const c_char) -> qhandle_t {
    guard(0, || 0)
}
pub unsafe extern "C" fn EndRegistration() {
    guard_void(|| {});
}
pub unsafe extern "C" fn LerpTag(
    tag: *mut orientation_t,
    _: qhandle_t,
    _: i32,
    _: i32,
    _: f32,
    _: *const c_char,
) -> i32 {
    guard(0, || {
        if !tag.is_null() {
            unsafe { tag.write(identity()) }
        }
        0
    })
}
pub unsafe extern "C" fn RegisterFont(_: *const c_char, _: i32, font: *mut fontInfo_t) {
    guard_void(|| {
        if !font.is_null() {
            unsafe { font.write_bytes(0, 1) }
        }
    });
}
pub unsafe extern "C" fn GetEntityToken(buffer: *mut c_char, size: i32) -> qboolean {
    guard(0, || {
        if size > 0 && !buffer.is_null() {
            unsafe { buffer.write(0) }
        }
        0
    })
}
pub unsafe extern "C" fn PrintBSPFileSizes() {
    guard_void(|| {});
}
pub unsafe extern "C" fn SavePerformanceCounters() {
    guard_void(|| {});
}
pub unsafe extern "C" fn DrawBackground(_: i32, _: i32, _: i32, _: *mut u8) {
    guard_void(|| {});
}
pub unsafe extern "C" fn SetRenderTime(_: i32) {
    guard_void(|| {});
}
pub unsafe extern "C" fn Noise(_: f32, _: f32, _: f32, _: f64) -> f32 {
    guard(0., || 0.)
}
pub unsafe extern "C" fn SetMode(_: i32, _: *const glconfig_t) -> qboolean {
    guard(0, || 0)
}
pub unsafe extern "C" fn SetFullscreen(_: qboolean) {
    guard_void(|| {});
}
pub unsafe extern "C" fn GetGraphicsInfo() -> *const c_char {
    #[cfg(target_os = "macos")]
    const INFO: &std::ffi::CStr = c"wgpu (Metal)";
    #[cfg(target_os = "linux")]
    const INFO: &std::ffi::CStr = c"wgpu (Vulkan)";
    #[cfg(target_os = "windows")]
    const INFO: &std::ffi::CStr = c"wgpu (DX12)";
    guard(INFO.as_ptr(), || INFO.as_ptr())
}
pub unsafe extern "C" fn SetFrameNumber(_: i32) {
    guard_void(|| {});
}
