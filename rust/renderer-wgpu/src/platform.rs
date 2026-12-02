use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
};
use wgpu as w;
unsafe extern "C" {
    fn renderer_video_init() -> i32;
    fn renderer_video_quit();
    fn renderer_window(width: i32, height: i32, fullscreen: i32, resizable: i32) -> *mut c_void;
    pub fn renderer_fullscreen(window: *mut c_void) -> i32;
    pub fn renderer_set_fullscreen(window: *mut c_void, fullscreen: i32) -> i32;
    #[cfg(target_os = "macos")]
    fn metal_view(window: *mut c_void) -> *mut c_void;
    #[cfg(target_os = "macos")]
    fn metal_layer(view: *mut c_void) -> *mut c_void;
    fn renderer_sizes(window: *mut c_void, lw: *mut i32, lh: *mut i32, dw: *mut i32, dh: *mut i32);
    #[cfg(target_os = "macos")]
    fn metal_drop_view(view: *mut c_void);
    fn renderer_drop_window(window: *mut c_void);
    pub fn renderer_error() -> *const c_char;
}
pub struct Window {
    pub window: *mut c_void,
    #[cfg(target_os = "macos")]
    view: *mut c_void,
}
impl Window {
    pub fn new(width: i32, height: i32, fullscreen: bool, resizable: bool) -> Result<Self, String> {
        let error = || unsafe {
            CStr::from_ptr(renderer_error())
                .to_string_lossy()
                .into_owned()
        };
        unsafe {
            if renderer_video_init() != 0 {
                return Err(error());
            }
            #[allow(unused_mut)]
            let mut native = Self {
                window: renderer_window(width, height, fullscreen.into(), resizable.into()),
                #[cfg(target_os = "macos")]
                view: ptr::null_mut(),
            };
            if native.window.is_null() {
                return Err(error());
            }
            #[cfg(target_os = "macos")]
            {
                native.view = metal_view(native.window);
                if native.view.is_null() {
                    return Err(error());
                }
            }
            Ok(native)
        }
    }
    pub fn sizes(&self) -> ([i32; 2], [u32; 2]) {
        let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
        unsafe { renderer_sizes(self.window, &mut x, &mut y, &mut w, &mut h) }
        ([x, y], [w.max(0) as u32, h.max(0) as u32])
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            #[cfg(target_os = "macos")]
            if !self.view.is_null() {
                metal_drop_view(self.view)
            }
            if !self.window.is_null() {
                renderer_drop_window(self.window)
            }
            renderer_video_quit();
        }
    }
}
#[cfg(target_os = "macos")]
pub const BACKEND: w::Backends = w::Backends::METAL;
#[cfg(target_os = "linux")]
pub const BACKEND: w::Backends = w::Backends::VULKAN;
#[cfg(target_os = "windows")]
pub const BACKEND: w::Backends = w::Backends::DX12;
impl Window {
    pub fn surface(&self, instance: &w::Instance) -> Result<w::Surface<'static>, String> {
        #[cfg(target_os = "macos")]
        let target = {
            let layer = unsafe { metal_layer(self.view) };
            if layer.is_null() {
                return Err("SDL returned no CAMetalLayer".into());
            }
            w::SurfaceTargetUnsafe::CoreAnimationLayer(layer)
        };
        #[cfg(not(target_os = "macos"))]
        let target = {
            use std::{num::NonZeroIsize, ptr::NonNull};
            use w::rwh::*;
            unsafe extern "C" {
                fn native_handles(
                    w: *mut c_void,
                    d: *mut *mut c_void,
                    win: *mut usize,
                    screen: *mut i32,
                ) -> i32;
            }
            let (mut d, mut win, mut screen) = (ptr::null_mut(), 0, 0);
            let kind = unsafe { native_handles(self.window, &mut d, &mut win, &mut screen) };
            let (raw_display_handle, raw_window_handle) = match kind {
                1 => {
                    let mut h =
                        Win32WindowHandle::new(NonZeroIsize::new(win as isize).ok_or("no HWND")?);
                    h.hinstance = NonZeroIsize::new(d as isize);
                    (WindowsDisplayHandle::new().into(), h.into())
                }
                2 => (
                    XlibDisplayHandle::new(NonNull::new(d), screen).into(),
                    XlibWindowHandle::new(win as _).into(),
                ),
                3 => (
                    WaylandDisplayHandle::new(NonNull::new(d).ok_or("no Wayland display")?).into(),
                    WaylandWindowHandle::new(
                        NonNull::new(win as *mut c_void).ok_or("no Wayland surface")?,
                    )
                    .into(),
                ),
                _ => return Err("unsupported SDL window subsystem".into()),
            };
            w::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle,
                raw_window_handle,
            }
        };
        unsafe { instance.create_surface_unsafe(target) }.map_err(|e| e.to_string())
    }
}
