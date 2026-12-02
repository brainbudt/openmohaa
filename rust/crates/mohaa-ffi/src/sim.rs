//! Simulation ABI. Handle and array lifetime requirements are in mohaa_rust_sim.h.
use crate::{check_span, ffi_value, ffi_void};
use mohaa_sim::*;
use std::ptr;

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_index_new() -> *mut Index {
    ffi_value(ptr::null_mut(), || {
        Box::into_raw(Box::new(Index::default()))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_index_free(p: *mut Index) {
    ffi_void(|| {
        if !p.is_null() {
            drop(unsafe { Box::from_raw(p) });
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_frontier_new() -> *mut Frontier {
    ffi_value(ptr::null_mut(), || {
        Box::into_raw(Box::new(Frontier::default()))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_frontier_free(p: *mut Frontier) {
    ffi_void(|| {
        if !p.is_null() {
            drop(unsafe { Box::from_raw(p) });
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_emitters_new() -> *mut Emitters {
    ffi_value(ptr::null_mut(), || {
        Box::into_raw(Box::new(Emitters::default()))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_emitters_free(p: *mut Emitters) {
    ffi_void(|| {
        if !p.is_null() {
            drop(unsafe { Box::from_raw(p) });
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_effects_new() -> *mut Effects {
    ffi_value(ptr::null_mut(), || {
        Box::into_raw(Box::new(Effects::default()))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_effects_free(p: *mut Effects) {
    ffi_void(|| {
        if !p.is_null() {
            drop(unsafe { Box::from_raw(p) });
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_index_get(p: *const Index, key: usize) -> i32 {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &*p }.get(key)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_index_intern(p: *mut Index, key: usize, slot: i32) -> i32 {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &mut *p }.intern(key, slot)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_index_set(p: *mut Index, key: usize, slot: i32) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.set(key, slot);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_index_remove_slot(
    p: *mut Index,
    slot: i32,
    last: i32,
    swap: i32,
) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.remove_slot(slot, last, swap != 0);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_frontier_put(p: *mut Frontier, key: usize, cost: f32) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.put(key, cost);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_frontier_pop(p: *mut Frontier) -> usize {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &mut *p }.pop()
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_frontier_remove(p: *mut Frontier, key: usize) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.remove(key);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_frontier_clear(p: *mut Frontier) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.clear();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_emitters_register(p: *mut Emitters, model: usize, slot: i32) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.register(model, slot);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_emitters_clear(p: *mut Emitters) {
    ffi_void(|| {
        if !p.is_null() {
            unsafe { &mut *p }.clear();
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_emitters_next(
    p: *const Emitters,
    model: usize,
    after: i32,
) -> i32 {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &*p }.next(model, after)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_effects_post(
    p: *mut Effects,
    entity: i32,
    time: i32,
    node: usize,
) -> usize {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &mut *p }.post(entity, time, node)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_effects_pop(p: *mut Effects, entity: i32, time: i32) -> usize {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &mut *p }.pop(entity, time)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_effects_due(p: *const Effects, entity: i32, time: i32) -> i32 {
    ffi_value(0, || {
        if p.is_null() {
            return 0;
        }
        unsafe { &*p }.due(entity, time) as i32
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_archive_intern(owner: usize, key: usize, slot: i32) -> i32 {
    ffi_value(0, || archive_intern(owner, key, slot))
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_archive_get(owner: usize, key: usize) -> i32 {
    ffi_value(0, || archive_get(owner, key))
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_archive_close(owner: usize) {
    ffi_void(|| archive_close(owner));
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_sim_listener_after_tail(time: i32, tail: i32) -> i32 {
    ffi_value(0, || listener_after_tail(time, tail) as i32)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_visible(
    row: *const u8,
    bytes: usize,
    clusters: *const i32,
    count: usize,
    last: i32,
) -> i32 {
    ffi_value(0, || {
        if row.is_null()
            || clusters.is_null()
            || check_span(row, bytes).is_err()
            || check_span(clusters, count).is_err()
        {
            return 0;
        }
        let pvs = if bytes == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(row, bytes) }
        };
        let clusters = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(clusters, count) }
        };
        visible(pvs, clusters, last) as i32
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_sim_trace_bounds(
    start: *const [f32; 3],
    end: *const [f32; 3],
    mins: *const [f32; 3],
    maxs: *const [f32; 3],
    impact: *const [f32; 3],
    fraction: f32,
    startsolid: i32,
    allsolid: i32,
    deep: i32,
    lo: *mut [f32; 3],
    hi: *mut [f32; 3],
) {
    ffi_void(|| {
        if start.is_null()
            || end.is_null()
            || mins.is_null()
            || maxs.is_null()
            || impact.is_null()
            || lo.is_null()
            || hi.is_null()
        {
            return;
        }
        unsafe {
            let clamp = can_clamp_world_hit(fraction, startsolid != 0, allsolid != 0, deep != 0);
            let (lower, upper) = trace_bounds(*start, *end, *mins, *maxs, *impact, clamp);
            lo.write(lower);
            hi.write(upper);
        }
    });
}
