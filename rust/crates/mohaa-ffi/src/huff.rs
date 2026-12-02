use mohaa_huff::{self as huff, HuffError};

use crate::{
    Result, Status, borrow_mut, byte_sink, bytes_mut, check_span, ffi, ffi_value, input, output,
};

fn offset(value: i32, capacity: usize) -> Result<usize> {
    let at = usize::try_from(value).map_err(|_| Status::InvalidArg)?;
    // Every possible final offset must fit in the engine's int32_t cursor.
    if capacity > i32::MAX as usize / 8 || at > capacity * 8 {
        return Err(Status::InvalidArg);
    }
    Ok(at)
}

fn status(err: HuffError) -> Status {
    match err {
        HuffError::InvalidOffset => Status::InvalidArg,
        HuffError::OutputTooSmall => Status::Capacity,
        HuffError::TruncatedInput | HuffError::InvalidCode => Status::InvalidData,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_huff_encode_byte_at(
    buffer: *mut u8,
    capacity: usize,
    bit_offset: *mut i32,
    value: u8,
) -> Status {
    unsafe { mohaa_huff_encode_bytes_at(buffer, capacity, bit_offset, &value, 1) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_huff_decode_byte_at(
    buffer: *const u8,
    capacity: usize,
    bit_offset: *mut i32,
    out_value: *mut u8,
) -> Status {
    ffi(|| {
        let cursor = unsafe { borrow_mut(bit_offset)? };
        let at = offset(*cursor, capacity)?;
        let out = unsafe { output(out_value)? };
        let buffer = unsafe { input(buffer, capacity)? };
        let (value, next) = huff::decode_byte_at(buffer, at).map_err(status)?;
        out.write(value);
        *cursor = next as i32;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_huff_encode_bytes_at(
    buffer: *mut u8,
    capacity: usize,
    bit_offset: *mut i32,
    src: *const u8,
    src_len: usize,
) -> Status {
    ffi(|| {
        let cursor = unsafe { borrow_mut(bit_offset)? };
        let at = offset(*cursor, capacity)?;
        let src = unsafe { input(src, src_len)? };
        check_span(buffer, capacity)?;
        let partial = if at % 8 != 0 && !src.is_empty() {
            unsafe { buffer.add(at / 8).read() }
        } else {
            0
        };
        *cursor = huff::encode_to(capacity, at, partial, src, |i, b| unsafe {
            buffer.add(i).write(b)
        })
        .map_err(status)? as i32;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_huff_decode_bytes_at(
    buffer: *const u8,
    capacity: usize,
    bit_offset: *mut i32,
    dst: *mut u8,
    dst_len: usize,
) -> Status {
    ffi(|| {
        let cursor = unsafe { borrow_mut(bit_offset)? };
        let at = offset(*cursor, capacity)?;
        let buffer = unsafe { input(buffer, capacity)? };
        let dst = unsafe { byte_sink(dst, dst_len)? };
        *cursor = huff::decode_bytes_at(buffer, at, dst).map_err(status)? as i32;
        Ok(())
    })
}

/// Replace the initialized prefix only after the complete adaptive operation succeeds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_huff_adaptive_packet(
    packet: *mut u8,
    capacity: usize,
    size: *mut usize,
    compress: i32,
) -> Status {
    ffi(|| {
        let size = unsafe { borrow_mut(size)? };
        if *size > capacity || capacity > i32::MAX as usize / 8 {
            return Err(Status::InvalidArg);
        }
        check_span(packet, capacity)?;
        let data = unsafe { input(packet, *size)? };
        let result = match compress {
            1 => huff::adaptive::encode(data),
            0 => huff::adaptive::decode(data, capacity),
            _ => return Err(Status::InvalidArg),
        }
        .map_err(status)?;
        if result.len() > capacity || result.len() > 65536 {
            return Err(Status::Capacity);
        }
        if !result.is_empty() {
            unsafe { result.as_ptr().copy_to_nonoverlapping(packet, result.len()) };
        }
        *size = result.len();
        Ok(())
    })
}

// A span aliasing packet storage must use the engine's sequential byte semantics.
fn overlaps(a: *const u8, n: usize, b: *const u8, m: usize) -> bool {
    a.addr() < b.addr().saturating_add(m) && b.addr() < a.addr().saturating_add(n)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_msg_try_write_span(
    packet: *mut u8,
    capacity: usize,
    size: *mut usize,
    cursor: *mut i32,
    oob: i32,
    src: *const u8,
    len: usize,
    signed_chars: i32,
    histogram: *mut i32,
) -> i32 {
    ffi_value(0, || {
        if len == 0
            || packet.is_null()
            || size.is_null()
            || cursor.is_null()
            || src.is_null()
            || check_span(packet, capacity).is_err()
            || check_span(src, len).is_err()
        {
            return 0;
        }
        let at = unsafe { *cursor };
        if offset(at, capacity).is_err() || overlaps(packet, capacity, src, len) {
            return 0;
        }
        // Legacy signed string writes have per-byte range diagnostics on high bytes.
        if signed_chars != 0
            && unsafe { std::slice::from_raw_parts(src, len) }
                .iter()
                .any(|&b| b >= 128)
        {
            return 0;
        }
        if oob != 0 {
            let used = unsafe { *size };
            let Some((end, bit)) = huff::oob_end(capacity, used, at, len) else {
                return 0;
            };
            unsafe {
                src.copy_to_nonoverlapping(packet.add(used), len);
                *size = end;
                *cursor = bit;
            }
        } else {
            if at % 8 != 0 {
                // Only the already-started byte is initialized by the caller.
                let Ok(partial) = (unsafe { bytes_mut(packet.add(at as usize / 8), 1) }) else {
                    return 0;
                };
                partial[0] &= (1 << (at % 8)) - 1;
            }
            let mut end = at;
            let status =
                unsafe { mohaa_huff_encode_bytes_at(packet, capacity, &mut end, src, len) };
            // Exact fit sets overflow on the final scalar write, retaining its
            // predecessor's cursize. Replay those rare boundary cases in the caller.
            if !matches!(status, Status::Ok) || end as usize == capacity * 8 {
                return 0;
            }
            unsafe {
                if end % 8 == 0 {
                    packet.add(end as usize / 8).write(0);
                }
                *size = end as usize / 8 + 1;
                *cursor = end;
                if !histogram.is_null() {
                    for &symbol in std::slice::from_raw_parts(src, len) {
                        let count = &mut *histogram.add(usize::from(symbol));
                        *count = count.wrapping_add(1);
                    }
                }
            }
        }
        1
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_msg_try_read_span(
    packet: *const u8,
    size: usize,
    readcount: *mut i32,
    cursor: *mut i32,
    oob: i32,
    dst: *mut u8,
    len: usize,
) -> i32 {
    ffi_value(0, || {
        if len == 0
            || packet.is_null()
            || readcount.is_null()
            || cursor.is_null()
            || dst.is_null()
            || check_span(packet, size).is_err()
            || check_span(dst, len).is_err()
        {
            return 0;
        }
        let Ok(count) = usize::try_from(unsafe { *readcount }) else {
            return 0;
        };
        let at = unsafe { *cursor };
        if count > size || offset(at, size).is_err() || overlaps(packet, size, dst, len) {
            return 0;
        }
        if oob != 0 {
            let Some((end, bit)) = huff::oob_end(size, count, at, len) else {
                return 0;
            };
            unsafe {
                packet.add(count).copy_to_nonoverlapping(dst, len);
                *readcount = end as i32;
                *cursor = bit;
            }
        } else {
            let mut end = at;
            let status = unsafe { mohaa_huff_decode_bytes_at(packet, size, &mut end, dst, len) };
            if !matches!(status, Status::Ok) || end as usize == size * 8 {
                return 0;
            }
            unsafe {
                *cursor = end;
                *readcount = end / 8 + 1;
            }
        }
        1
    })
}
