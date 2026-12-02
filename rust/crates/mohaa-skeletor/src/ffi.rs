use crate::skinning::{Bone, Pose, pack_normal, skin_raw};
use std::{ffi::c_void, ptr, slice};

unsafe fn input<'a, T>(ptr: *const T, n: usize) -> Option<&'a [T]> {
    if n == 0 {
        return Some(&[]);
    }
    if ptr.is_null() || !ptr.is_aligned() || n > isize::MAX as usize / size_of::<T>() {
        return None;
    }
    // The caller supplies readable initialized storage for n elements.
    Some(unsafe { slice::from_raw_parts(ptr, n) })
}

/// # Safety
/// See skeletor.h for the layout, storage lengths and aliasing requirements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_skeletor_skin_raw(
    vertices: *const u8,
    vertex_bytes: usize,
    render_count: usize,
    bones: *const Bone,
    bone_count: usize,
    remap: *const u32,
    remap_count: usize,
    morphs: *const i32,
    morph_count: usize,
    scale: f32,
    xyz: *mut f32,
    normal: *mut c_void,
    uv: *mut f32,
    gl2: i32,
) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !matches!(gl2, 0 | 1) {
            return 0;
        }
        if render_count == 0 {
            return 1;
        }
        if render_count > isize::MAX as usize / 16
            || xyz.is_null()
            || normal.is_null()
            || uv.is_null()
            || !xyz.is_aligned()
            || !uv.is_aligned()
            || (gl2 == 1 && !normal.cast::<i16>().is_aligned())
            || (gl2 == 0 && !normal.cast::<f32>().is_aligned())
        {
            return 0;
        }
        // All nonempty input arrays must be valid for the duration of the call.
        let (Some(bytes), Some(bones)) = (unsafe { input(vertices, vertex_bytes) }, unsafe {
            input(bones, bone_count)
        }) else {
            return 0;
        };
        let map = if remap.is_null() && remap_count == 0 {
            None
        } else {
            let Some(map) = (unsafe { input(remap, remap_count) }) else {
                return 0;
            };
            Some(map)
        };
        let cache = if morphs.is_null() && morph_count == 0 {
            None
        } else {
            let Some(m) = (unsafe { input(morphs, morph_count) }) else {
                return 0;
            };
            Some(m)
        };
        let result = skin_raw(
            bytes,
            render_count,
            map,
            Pose {
                bones,
                morphs: cache,
                scale,
            },
            |i, p, n, t| {
                // Offsets follow the tess layout. Copy only components initialized by RB_SkelMesh.
                unsafe {
                    ptr::copy_nonoverlapping(p.as_ptr(), xyz.add(i * 4), 3);
                    if gl2 == 1 {
                        ptr::copy_nonoverlapping(
                            pack_normal(n).as_ptr(),
                            normal.cast::<i16>().add(i * 4),
                            4,
                        );
                        ptr::copy_nonoverlapping(t.as_ptr(), uv.add(i * 2), 2);
                    } else {
                        ptr::copy_nonoverlapping(n.as_ptr(), normal.cast::<f32>().add(i * 4), 3);
                        ptr::copy_nonoverlapping(t.as_ptr(), uv.add(i * 4), 2);
                    }
                }
            },
        );
        i32::from(result.is_ok())
    }))
    .unwrap_or(0)
}
