use mohaa_huff::{self as huff, HuffError};

use crate::{
    Result, Status, borrow_mut, byte_slots, bytes_mut, check_span, ffi, ffi_value, input, output,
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

unsafe fn encode_bytes_inner(
    buffer: *mut u8,
    capacity: usize,
    at: usize,
    src: &[u8],
) -> Result<usize> {
    check_span(buffer, capacity)?;
    let partial = if !at.is_multiple_of(8) && !src.is_empty() {
        unsafe { buffer.add(at / 8).read() }
    } else {
        0
    };
    huff::encode_to(capacity, at, partial, src, |i, b| unsafe {
        buffer.add(i).write(b)
    })
    .map_err(status)
}

unsafe fn decode_bytes_inner(
    buffer: &[u8],
    at: usize,
    dst: *mut u8,
    dst_len: usize,
) -> Result<usize> {
    let dst = unsafe { byte_slots(dst, dst_len)? };
    huff::decode_bytes_uninit(buffer, at, dst).map_err(status)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_huff_encode_byte_at(
    buffer: *mut u8,
    capacity: usize,
    bit_offset: *mut i32,
    value: u8,
) -> Status {
    ffi(|| {
        let cursor = unsafe { borrow_mut(bit_offset)? };
        let at = offset(*cursor, capacity)?;
        let buffer = unsafe { bytes_mut(buffer, capacity)? };
        *cursor = huff::encode_byte_at(buffer, at, value).map_err(status)? as i32;
        Ok(())
    })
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
        *cursor = unsafe { encode_bytes_inner(buffer, capacity, at, src)? } as i32;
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
        *cursor = unsafe { decode_bytes_inner(buffer, at, dst, dst_len)? } as i32;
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
        let Ok(at_usize) = offset(at, capacity) else {
            return 0;
        };
        if overlaps(packet, capacity, src, len) {
            return 0;
        }
        let src_slice = unsafe { std::slice::from_raw_parts(src, len) };
        // Legacy signed string writes have per-byte range diagnostics on high bytes.
        if signed_chars != 0 && src_slice.iter().any(|&b| b >= 128) {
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
            if !at_usize.is_multiple_of(8) {
                // Only the already-started byte is initialized by the caller.
                let Ok(partial) = (unsafe { bytes_mut(packet.add(at_usize / 8), 1) }) else {
                    return 0;
                };
                partial[0] &= (1 << (at_usize % 8)) - 1;
            }
            let Ok(end_usize) = (unsafe { encode_bytes_inner(packet, capacity, at_usize, src_slice) })
            else {
                return 0;
            };
            // Exact fit sets overflow on the final scalar write, retaining its
            // predecessor's cursize. Replay those rare boundary cases in the caller.
            if end_usize == capacity * 8 {
                return 0;
            }
            let end = end_usize as i32;
            unsafe {
                if end_usize.is_multiple_of(8) {
                    packet.add(end_usize / 8).write(0);
                }
                *size = end_usize / 8 + 1;
                *cursor = end;
                if !histogram.is_null() {
                    for &symbol in src_slice {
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
        let Ok(at_usize) = offset(at, size) else {
            return 0;
        };
        if count > size || overlaps(packet, size, dst, len) {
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
            let Ok(packet_slice) = (unsafe { input(packet, size) }) else {
                return 0;
            };
            let Ok(end_usize) = (unsafe { decode_bytes_inner(packet_slice, at_usize, dst, len) })
            else {
                return 0;
            };
            if end_usize == size * 8 {
                return 0;
            }
            let end = end_usize as i32;
            unsafe {
                *cursor = end;
                *readcount = end / 8 + 1;
            }
        }
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::MaybeUninit;

    #[test]
    fn huff_byte_and_span_ffi_round_trip_into_uninit_dst() {
        let plain = [0u8, 1, 42, 127, 3, 19, 0, 88, 7, 11, 55, 12];
        let mut packet = [0u8; 64];
        let mut bit = 3_i32;
        for &b in &plain {
            assert!(matches!(
                unsafe { mohaa_huff_encode_byte_at(packet.as_mut_ptr(), packet.len(), &mut bit, b) },
                Status::Ok
            ));
        }

        let mut dst = [MaybeUninit::<u8>::uninit(); 12];
        let mut read_bit = 3_i32;
        assert!(matches!(
            unsafe {
                mohaa_huff_decode_bytes_at(
                    packet.as_ptr(),
                    packet.len(),
                    &mut read_bit,
                    dst.as_mut_ptr().cast(),
                    plain.len(),
                )
            },
            Status::Ok
        ));
        assert_eq!(read_bit, bit);
        let decoded = unsafe { std::slice::from_raw_parts(dst.as_ptr().cast::<u8>(), plain.len()) };
        assert_eq!(decoded, plain);

        let mut span_pkt = [0u8; 64];
        let mut size = 0_usize;
        let mut write_cursor = 5_i32;
        let mut hist = [0_i32; 256];
        assert_eq!(
            unsafe {
                mohaa_msg_try_write_span(
                    span_pkt.as_mut_ptr(),
                    span_pkt.len(),
                    &mut size,
                    &mut write_cursor,
                    0,
                    plain.as_ptr(),
                    plain.len(),
                    1,
                    hist.as_mut_ptr(),
                )
            },
            1
        );
        assert_eq!(hist[0], 2);
        assert_eq!(hist[42], 1);

        let mut read_dst = [MaybeUninit::<u8>::uninit(); 12];
        let mut readcount = 0_i32;
        let mut read_cursor = 5_i32;
        assert_eq!(
            unsafe {
                mohaa_msg_try_read_span(
                    span_pkt.as_ptr(),
                    size,
                    &mut readcount,
                    &mut read_cursor,
                    0,
                    read_dst.as_mut_ptr().cast(),
                    plain.len(),
                )
            },
            1
        );
        assert_eq!(read_cursor, write_cursor);
        assert_eq!(readcount as usize, size);
        let span_decoded =
            unsafe { std::slice::from_raw_parts(read_dst.as_ptr().cast::<u8>(), plain.len()) };
        assert_eq!(span_decoded, plain);
    }
}
