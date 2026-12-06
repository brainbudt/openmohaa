use std::ptr;

use mohaa_cm::{Capsule, CollisionMap, FenceMask, TraceResult, Vec3};

use crate::{Result, Status, borrow, drop_handle, ffi, ffi_value, input, output, write_handle};

#[repr(C)]
pub struct CmPlane {
    normal: Vec3,
    dist: f32,
    plane_type: u8,
    signbits: u8,
    reserved: [u8; 2],
}

#[repr(C)]
pub struct CmTrace {
    fraction: f32,
    endpos: Vec3,
    plane: CmPlane,
    surface_flags: i32,
    shader_num: i32,
    contents: i32,
    startsolid: i32,
    allsolid: i32,
}

impl From<TraceResult> for CmTrace {
    fn from(trace: TraceResult) -> Self {
        Self {
            fraction: trace.fraction,
            endpos: trace.endpos,
            plane: CmPlane {
                normal: trace.plane.normal,
                dist: trace.plane.dist,
                plane_type: trace.plane.plane_type,
                signbits: trace.plane.signbits,
                reserved: [0; 2],
            },
            surface_flags: trace.surface_flags,
            shader_num: trace.shader_num,
            contents: trace.contents,
            startsolid: i32::from(trace.startsolid),
            allsolid: i32::from(trace.allsolid),
        }
    }
}

unsafe fn vector(data: *const Vec3) -> Result<Vec3> {
    let vec = *unsafe { borrow(data)? };
    if vec.into_iter().all(f32::is_finite) {
        Ok(vec)
    } else {
        Err(Status::InvalidArg)
    }
}

unsafe fn bounds(mins: *const Vec3, maxs: *const Vec3) -> Result<(Vec3, Vec3)> {
    let mins = unsafe { vector(mins)? };
    let maxs = unsafe { vector(maxs)? };
    if mins.into_iter().zip(maxs).any(|(min, max)| min > max) {
        return Err(Status::InvalidArg);
    }
    Ok((mins, maxs))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_load_bsp(
    bytes: *const u8,
    len: usize,
    out_map: *mut *mut CollisionMap,
) -> Status {
    ffi(|| {
        let out = unsafe { output(out_map)? };
        let bytes = unsafe { input(bytes, len)? };
        let map = CollisionMap::from_bsp_bytes(bytes).map_err(|_| Status::InvalidData)?;
        write_handle(out, map)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_set_fence_mask(
    map: *mut CollisionMap,
    shader: usize,
    width: usize,
    height: usize,
    bits: *const u8,
    len: usize,
) -> Status {
    ffi(|| {
        let map = unsafe { crate::borrow_mut(map)? };
        if shader >= map.shaders().len()
            || width == 0
            || height == 0
            || width.checked_mul(height).map(|n| n.div_ceil(8)) != Some(len)
        {
            return Err(Status::InvalidArg);
        }
        let mask = FenceMask::new(width, height, unsafe { input(bits, len)? }.to_vec())
            .ok_or(Status::InvalidArg)?;
        map.set_fence_mask(shader, mask);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_free(map: *mut CollisionMap) -> Status {
    ffi(|| unsafe { drop_handle(map) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_point_contents(
    map: *const CollisionMap,
    point: *const Vec3,
    model: usize,
    out_contents: *mut i32,
) -> Status {
    ffi(|| {
        let map = unsafe { borrow(map)? };
        let out = unsafe { output(out_contents)? };
        let point = unsafe { vector(point)? };
        out.write(map.point_contents(point, model));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_box_trace(
    map: *const CollisionMap,
    start: *const Vec3,
    end: *const Vec3,
    mins: *const Vec3,
    maxs: *const Vec3,
    model: usize,
    brushmask: i32,
    capsule: i32,
    out_trace: *mut CmTrace,
) -> Status {
    ffi(|| {
        let map = unsafe { borrow(map)? };
        let out = unsafe { output(out_trace)? };
        let start = unsafe { vector(start)? };
        let end = unsafe { vector(end)? };
        let (mins, maxs) = unsafe { bounds(mins, maxs)? };
        if !matches!(capsule, 0 | 1) {
            return Err(Status::InvalidArg);
        }
        out.write(
            map.box_trace(start, end, mins, maxs, model, brushmask, capsule == 1)
                .into(),
        );
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_sight_trace(
    map: *const CollisionMap,
    start: *const Vec3,
    end: *const Vec3,
    mins: *const Vec3,
    maxs: *const Vec3,
    model: usize,
    brushmask: i32,
    out_visible: *mut i32,
) -> Status {
    ffi(|| {
        let map = unsafe { borrow(map)? };
        let out = unsafe { output(out_visible)? };
        let start = unsafe { vector(start)? };
        let end = unsafe { vector(end)? };
        let (mins, maxs) = unsafe { bounds(mins, maxs)? };
        out.write(i32::from(
            map.sight_trace(start, end, mins, maxs, model, brushmask),
        ));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_oriented_capsule_trace(
    map: *const CollisionMap,
    start: *const Vec3,
    end: *const Vec3,
    mins: *const Vec3,
    maxs: *const Vec3,
    model: usize,
    brushmask: i32,
    radius: f32,
    capsule_offset: *const Vec3,
    out_trace: *mut CmTrace,
) -> Status {
    ffi(|| {
        let map = unsafe { borrow(map)? };
        let out = unsafe { output(out_trace)? };
        let start = unsafe { vector(start)? };
        let end = unsafe { vector(end)? };
        let (mins, maxs) = unsafe { bounds(mins, maxs)? };
        if !radius.is_finite() || radius < 0.0 {
            return Err(Status::InvalidArg);
        }
        let offset = unsafe { vector(capsule_offset)? };
        out.write(
            map.oriented_capsule_trace(
                start,
                end,
                mins,
                maxs,
                model,
                brushmask,
                Capsule { radius, offset },
            )
            .into(),
        );
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_oriented_capsule_sight_trace(
    map: *const CollisionMap,
    start: *const Vec3,
    end: *const Vec3,
    mins: *const Vec3,
    maxs: *const Vec3,
    model: usize,
    brushmask: i32,
    radius: f32,
    capsule_offset: *const Vec3,
    out_visible: *mut i32,
) -> Status {
    ffi(|| {
        let map = unsafe { borrow(map)? };
        let out = unsafe { output(out_visible)? };
        let start = unsafe { vector(start)? };
        let end = unsafe { vector(end)? };
        let (mins, maxs) = unsafe { bounds(mins, maxs)? };
        if !radius.is_finite() || radius < 0.0 {
            return Err(Status::InvalidArg);
        }
        let offset = unsafe { vector(capsule_offset)? };
        out.write(i32::from(map.oriented_capsule_sight_trace(
            start,
            end,
            mins,
            maxs,
            model,
            brushmask,
            Capsule { radius, offset },
        )));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_cluster_pvs(
    map: *const CollisionMap,
    cluster: i32,
    out_data: *mut *const u8,
    out_len: *mut usize,
) -> Status {
    ffi(|| {
        let map = unsafe { borrow(map)? };
        let out_data = unsafe { output(out_data)? };
        let out_len = unsafe { output(out_len)? };
        let (data, len) = map
            .cluster_pvs(cluster)
            .map_or((ptr::null(), 0), |pvs| (pvs.as_ptr(), pvs.len()));
        out_data.write(data);
        out_len.write(len);
        Ok(())
    })
}

/// Internal hot-path ABI. Vectors are engine-owned, aligned and readable.
/// A null capsule_offset denotes an ordinary box trace.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_plane_offset(
    map: *const CollisionMap,
    node: usize,
    start: *const Vec3,
    end: *const Vec3,
    extents: *const Vec3,
    radius: f32,
    capsule_offset: *const Vec3,
) -> f32 {
    ffi_value(2048.0, || {
        let Some(map) = (unsafe { map.as_ref() }) else {
            return 2048.0;
        };
        if node >= map.nodes().len() || start.is_null() || end.is_null() || extents.is_null() {
            return 2048.0;
        }
        let capsule = unsafe { capsule_offset.as_ref() }.map(|offset| (radius, *offset));
        map.traversal_offset(
            node,
            unsafe { *extents },
            capsule,
            unsafe { *start },
            unsafe { *end },
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_cm_patch_bounds_reject(
    sweep: *const [Vec3; 2],
    patch: *const [Vec3; 2],
) -> i32 {
    ffi_value(0, || {
        if sweep.is_null() || patch.is_null() {
            return 0;
        }
        i32::from(mohaa_cm::patch_bounds_reject(unsafe { *sweep }, unsafe {
            *patch
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bsp() -> Vec<u8> {
        let ints = |values: &[i32]| -> Vec<u8> {
            values.iter().flat_map(|v| v.to_le_bytes()).collect()
        };
        let floats = |values: &[f32]| -> Vec<u8> {
            values.iter().flat_map(|v| v.to_le_bytes()).collect()
        };
        let mut lumps = [const { Vec::new() }; 16];
        lumps[0] = vec![0; 140];
        lumps[0][64..72].copy_from_slice(&ints(&[1024, 1]));
        for axis in 0..3 {
            for sign in [-1.0, 1.0] {
                let mut plane = [0.0, 0.0, 0.0, 10.0];
                plane[axis] = sign;
                lumps[1].extend(floats(&plane));
            }
        }
        lumps[1].extend(floats(&[1.0, 0.0, 0.0, 0.0]));
        lumps[6] = ints(&[0, 0]);
        let mut leaf = vec![0; 16];
        leaf[11] = 1;
        lumps[8].extend(ints(&leaf));
        leaf[0] = 1;
        leaf[1] = 1;
        leaf[10] = 1;
        lumps[8].extend(ints(&leaf));
        lumps[9] = ints(&[6, -1, -2, -10, -10, -10, 10, 10, 10]);
        for plane in 0..6 {
            lumps[11].extend(ints(&[plane, 0, 0]));
        }
        lumps[12] = ints(&[0, 6, 0]);
        for _ in 0..2 {
            lumps[13].extend(floats(&[-10.0, -10.0, -10.0, 10.0, 10.0, 10.0]));
            lumps[13].extend(ints(&[0, 0, 0, 1]));
        }
        lumps[14] = b"{\n\"classname\" \"worldspawn\"\n}\n\0".to_vec();
        lumps[15] = [ints(&[2, 1]), vec![1, 3]].concat();

        let mut bsp = vec![0; 12 + 28 * 8];
        bsp[..4].copy_from_slice(b"2015");
        bsp[4..8].copy_from_slice(&19_i32.to_le_bytes());
        for index in 0..16 {
            let offset = bsp.len();
            let length = lumps[index].len();
            bsp[12 + index * 8..20 + index * 8]
                .copy_from_slice(&ints(&[offset as i32, length as i32]));
            bsp.extend_from_slice(&lumps[index]);
        }
        bsp
    }

    #[test]
    fn oriented_capsule_ffi_matches_rust_and_validates_args() {
        let bytes = test_bsp();
        let mut map = ptr::null_mut();
        assert!(matches!(
            unsafe { mohaa_cm_load_bsp(bytes.as_ptr(), bytes.len(), &mut map) },
            Status::Ok
        ));
        let start = [30.0_f32, 0.0, 0.0];
        let end = [0.0_f32; 3];
        let mins = [-1.0_f32, -1.0, -6.0];
        let maxs = [1.0_f32, 1.0, 6.0];
        let offset = [-5.0_f32, 0.0, 0.0];
        let mut trace = std::mem::MaybeUninit::<CmTrace>::uninit();
        assert!(matches!(
            unsafe {
                mohaa_cm_oriented_capsule_trace(
                    map,
                    &start,
                    &end,
                    &mins,
                    &maxs,
                    1,
                    1,
                    1.0,
                    &offset,
                    trace.as_mut_ptr(),
                )
            },
            Status::Ok
        ));
        let trace = unsafe { trace.assume_init() };
        assert_eq!(trace.fraction, 13.875 / 30.0);

        let inside = [15.0_f32, 0.0, 0.0];
        let mut visible = -1;
        assert!(matches!(
            unsafe {
                mohaa_cm_oriented_capsule_sight_trace(
                    map,
                    &inside,
                    &start,
                    &mins,
                    &maxs,
                    1,
                    1,
                    1.0,
                    &offset,
                    &mut visible,
                )
            },
            Status::Ok
        ));
        assert_eq!(visible, 0);

        assert!(matches!(
            unsafe {
                mohaa_cm_oriented_capsule_trace(
                    map,
                    &start,
                    &end,
                    &mins,
                    &maxs,
                    1,
                    1,
                    -1.0,
                    &offset,
                    &mut CmTrace::from(TraceResult::default()),
                )
            },
            Status::InvalidArg
        ));
        assert!(matches!(
            unsafe {
                mohaa_cm_oriented_capsule_sight_trace(
                    map,
                    &start,
                    &end,
                    &mins,
                    &maxs,
                    1,
                    1,
                    f32::NAN,
                    &offset,
                    &mut visible,
                )
            },
            Status::InvalidArg
        ));
        assert!(matches!(unsafe { mohaa_cm_free(map) }, Status::Ok));
    }
}
