use crate::{Result, Status, check_span, ffi, ffi_value, ffi_void, input};
use mohaa_skeletor::{
    cache::CACHES,
    keyframes::payload_offset,
    skinning::{Bone, Pose, pack_normal},
};
use std::{ffi::c_void, ptr, slice};

unsafe fn array<'a, T>(p: *const T, n: usize) -> Result<&'a [T]> {
    check_span(p, n)?;
    Ok(if n == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p, n) }
    })
}

unsafe fn optional<'a, T>(p: *const T, n: usize) -> Result<Option<&'a [T]>> {
    if p.is_null() && n == 0 {
        Ok(None)
    } else {
        unsafe { array(p, n).map(Some) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_skeletor_clear_caches() {
    ffi_void(|| CACHES.clear());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_skeletor_remap_cached(
    tiki_key: *const c_void,
    mesh_key: *const c_void,
    local: *const i16,
    local_count: usize,
    first_channel: *const i16,
    stride: usize,
    mesh_count: usize,
    out: *mut u32,
) -> i32 {
    let status = ffi(|| {
        check_span(out, mesh_count)?;
        let local = unsafe { array(local, local_count)? };
        if mesh_count == 0 || stride < 2 || !stride.is_multiple_of(align_of::<i16>()) {
            return Err(Status::InvalidArg);
        }
        let span = (mesh_count - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(2))
            .ok_or(Status::InvalidArg)?;
        check_span(first_channel, 1)?;
        check_span(first_channel.cast::<u8>(), span)?;
        // Only the channel member is initialized input. Do not borrow struct padding.
        let channels =
            (0..mesh_count).map(|i| unsafe { first_channel.byte_add(i * stride).read() });
        let indices = CACHES.remap((tiki_key.addr(), mesh_key.addr()), local, channels);
        unsafe { ptr::copy_nonoverlapping(indices.as_ptr(), out, mesh_count) };
        Ok(())
    });
    i32::from(matches!(status, Status::Ok))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_skeletor_skin_cached(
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
    unsafe {
        skin_cached(
            vertices,
            vertex_bytes,
            render_count,
            bones,
            bone_count,
            remap,
            remap_count,
            morphs,
            morph_count,
            scale,
            xyz,
            normal,
            uv,
            gl2,
            None,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_skeletor_skin_cached_revision(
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
    owner: usize,
    revision: u64,
) -> i32 {
    unsafe {
        skin_cached(
            vertices,
            vertex_bytes,
            render_count,
            bones,
            bone_count,
            remap,
            remap_count,
            morphs,
            morph_count,
            scale,
            xyz,
            normal,
            uv,
            gl2,
            Some((owner, revision)),
        )
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the C skinning entry points"
)]
unsafe fn skin_cached(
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
    revision: Option<(usize, u64)>,
) -> i32 {
    let status = ffi(|| {
        if !matches!(gl2, 0 | 1) {
            return Err(Status::InvalidArg);
        }
        if render_count == 0 {
            return Ok(());
        }
        check_span(xyz.cast::<[f32; 4]>(), render_count)?;
        if gl2 == 1 {
            check_span(normal.cast::<[i16; 4]>(), render_count)?;
            check_span(uv.cast::<[f32; 2]>(), render_count)?;
        } else {
            check_span(normal.cast::<[f32; 4]>(), render_count)?;
            check_span(uv.cast::<[f32; 4]>(), render_count)?;
        }
        let bytes = unsafe { input(vertices, vertex_bytes)? };
        let map = unsafe { optional(remap, remap_count)? };
        let pose = Pose {
            bones: unsafe { array(bones, bone_count)? },
            morphs: unsafe { optional(morphs, morph_count)? },
            scale,
        };
        // Hoist `gl2` outside the per-vertex emit loop and preserve unused strided lanes.
        if gl2 == 1 {
            let emit_gl2 = |i: usize, p: [f32; 3], n: [f32; 3], tex: [f32; 2]| unsafe {
                ptr::copy_nonoverlapping(p.as_ptr(), xyz.add(4 * i), 3);
                normal.cast::<[i16; 4]>().add(i).write(pack_normal(n));
                uv.cast::<[f32; 2]>().add(i).write(tex);
            };
            match revision {
                Some((owner, generation)) => CACHES.skin_revision(
                    bytes,
                    render_count,
                    map,
                    pose,
                    owner,
                    generation,
                    emit_gl2,
                ),
                None => CACHES.skin(bytes, render_count, map, pose, emit_gl2),
            }
        } else {
            let emit_gl1 = |i: usize, p: [f32; 3], n: [f32; 3], tex: [f32; 2]| unsafe {
                ptr::copy_nonoverlapping(p.as_ptr(), xyz.add(4 * i), 3);
                ptr::copy_nonoverlapping(n.as_ptr(), normal.cast::<f32>().add(4 * i), 3);
                ptr::copy_nonoverlapping(tex.as_ptr(), uv.add(4 * i), 2);
            };
            match revision {
                Some((owner, generation)) => CACHES.skin_revision(
                    bytes,
                    render_count,
                    map,
                    pose,
                    owner,
                    generation,
                    emit_gl1,
                ),
                None => CACHES.skin(bytes, render_count, map, pose, emit_gl1),
            }
        }
        .map_err(|_| Status::InvalidData)?;
        Ok(())
    });
    i32::from(matches!(status, Status::Ok))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_skeletor_decode_frame(
    frames: *mut u8,
    count: i32,
    components: i32,
    desired: i32,
) -> *mut f32 {
    ffi_value(ptr::null_mut(), || {
        if count <= 0 || !matches!(components, 1 | 3 | 4) || !frames.cast::<f32>().is_aligned() {
            return ptr::null_mut();
        }
        let Some(len) = (count as usize).checked_mul(4 + 4 * components as usize) else {
            return ptr::null_mut();
        };
        let Ok(bytes) = (unsafe { input(frames, len) }) else {
            return ptr::null_mut();
        };
        payload_offset(bytes, components as usize, desired)
            .map_or(ptr::null_mut(), |p| unsafe { frames.add(p).cast() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_draws_preserve_unused_tess_lanes_for_both_layouts() {
        let mut bytes = Vec::new();
        for u in [0.125f32, 0.875] {
            for f in [1f32, 0., 0., u, 0.5] {
                bytes.extend(f.to_le_bytes());
            }
            bytes.extend(1i32.to_le_bytes());
            bytes.extend(0i32.to_le_bytes());
            bytes.extend(0i32.to_le_bytes());
            for f in [1f32, 1., 2., 3.] {
                bytes.extend(f.to_le_bytes());
            }
        }
        let bone = Bone {
            offset: [0.; 4],
            matrix: [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.]],
        };
        for gl2 in [0, 1] {
            for marker in [111f32, 222., 333.] {
                let mut xyz = [marker; 8];
                let mut floats = [marker; 8];
                let mut shorts = [123i16; 8];
                let mut uv = [marker; 8];
                let normals = if gl2 == 1 {
                    shorts.as_mut_ptr().cast()
                } else {
                    floats.as_mut_ptr().cast()
                };
                assert_eq!(
                    unsafe {
                        mohaa_skeletor_skin_cached(
                            bytes.as_ptr(),
                            bytes.len(),
                            2,
                            &bone,
                            1,
                            ptr::null(),
                            0,
                            ptr::null(),
                            0,
                            2.,
                            xyz.as_mut_ptr(),
                            normals,
                            uv.as_mut_ptr(),
                            gl2,
                        )
                    },
                    1
                );
                assert_eq!(xyz, [2., 4., 6., marker, 2., 4., 6., marker]);
                if gl2 == 1 {
                    assert_eq!(shorts, [32767, 0, 0, 0, 32767, 0, 0, 0]);
                    assert_eq!(uv, [0.125, 0.5, 0.875, 0.5, marker, marker, marker, marker]);
                } else {
                    assert_eq!(floats, [1., 0., 0., marker, 1., 0., 0., marker]);
                    assert_eq!(uv, [0.125, 0.5, marker, marker, 0.875, 0.5, marker, marker]);
                }
            }
        }
        mohaa_skeletor_clear_caches();
    }

    #[test]
    fn strided_mesh_channels_and_borrowed_samples_cross_the_abi() {
        let mesh = [[7i16, 88, 99], [3, 77, 22], [-1, 7, 3]];
        let local = [3i16, 7];
        let mut result = [0; 3];
        assert_eq!(
            unsafe {
                mohaa_skeletor_remap_cached(
                    local.as_ptr().cast(),
                    mesh.as_ptr().cast(),
                    local.as_ptr(),
                    2,
                    mesh.as_ptr().cast(),
                    size_of_val(&mesh[0]),
                    3,
                    result.as_mut_ptr(),
                )
            },
            1
        );
        assert_eq!(result, [1, 0, u32::MAX]);
        #[repr(C)]
        struct Frame {
            num: i16,
            prev: i16,
            data: [f32; 3],
        }
        let mut frames = [
            Frame {
                num: 0,
                prev: 0,
                data: [1., 2., 3.],
            },
            Frame {
                num: 9,
                prev: 0,
                data: [4., 5., 6.],
            },
        ];
        for (desired, expected) in [(-1, 0), (8, 0), (9, 1), (10, 1)] {
            let p =
                unsafe { mohaa_skeletor_decode_frame(frames.as_mut_ptr().cast(), 2, 3, desired) };
            assert_eq!(p, frames[expected].data.as_mut_ptr());
        }
    }
}
