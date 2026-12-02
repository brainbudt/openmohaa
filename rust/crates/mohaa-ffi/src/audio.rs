//! Audio names are NUL-terminated byte strings. Cache entries own their keys.
use crate::{Status, borrow, ffi, output};
use mohaa_audio::{
    MP3_CACHE, REGISTRY,
    mp3::{self, Metadata},
};
use std::ffi::{CStr, c_char};

unsafe fn name<'a>(p: *const c_char) -> crate::Result<&'a [u8]> {
    if p.is_null() {
        return Err(Status::InvalidArg);
    }
    Ok(unsafe { CStr::from_ptr(p) }.to_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_audio_reset() {
    *REGISTRY.lock().unwrap() = Default::default();
    *MP3_CACHE.lock().unwrap() = Default::default();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_normalize(
    src: *const c_char,
    dst: *mut c_char,
    cap: usize,
) -> Status {
    ffi(|| {
        let src = unsafe { name(src)? };
        if src.len() >= cap {
            return Err(Status::Capacity);
        }
        let dst = unsafe { crate::byte_sink(dst.cast(), src.len() + 1)? };
        mohaa_audio::normalize(src, dst);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_contains(key: *const c_char) -> Status {
    ffi(|| {
        REGISTRY
            .lock()
            .unwrap()
            .contains(unsafe { name(key)? })
            .then_some(())
            .ok_or(Status::NotFound)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_acquire(
    key: *const c_char,
    limit: i32,
    slot: *mut i32,
    fresh: *mut i32,
) -> Status {
    ffi(|| {
        let (slot, fresh) = unsafe { (output(slot)?, output(fresh)?) };
        let (index, new) = REGISTRY
            .lock()
            .unwrap()
            .acquire(unsafe { name(key)? }, limit)
            .ok_or(Status::Capacity)?;
        slot.write(index);
        fresh.write(i32::from(new));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_evict(key: *const c_char, seq: i32, current: i32) -> Status {
    ffi(|| {
        REGISTRY
            .lock()
            .unwrap()
            .evict(unsafe { name(key)? }, seq, current)
            .then_some(())
            .ok_or(Status::NotFound)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_mp3_lookup(
    key: *const c_char,
    len: i32,
    fingerprint: u64,
    dst: *mut Metadata,
) -> Status {
    ffi(|| {
        let m = MP3_CACHE
            .lock()
            .unwrap()
            .get(unsafe { name(key)? }, len, fingerprint)
            .ok_or(Status::NotFound)?;
        unsafe { output(dst)? }.write(m);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_mp3_scan_block(
    state: *mut mp3::Scanner,
    data: *const u8,
    size: usize,
    start: i32,
    length: i32,
) -> Status {
    ffi(|| {
        let (state, data) = unsafe { (crate::borrow_mut(state)?, crate::input(data, size)?) };
        state.block(data, start, length).ok_or(Status::InvalidData)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_mp3_store(
    key: *const c_char,
    len: i32,
    fingerprint: u64,
    metadata: *const Metadata,
) -> Status {
    ffi(|| {
        MP3_CACHE
            .lock()
            .unwrap()
            .store(unsafe { name(key)? }, len, fingerprint, *unsafe {
                borrow(metadata)?
            })
            .then_some(())
            .ok_or(Status::InvalidData)
    })
}
