//! FFI exports for `mohaa-net`.
use mohaa_net::{
    fragment::{FragmentError, FragmentHeader, assemble_packet},
    snapshot::{FieldMask, Protocol, field_matches, native_field_mask},
};
use std::{mem::MaybeUninit, slice};

use crate::{Status, borrow_mut, check_span, ffi, ffi_value, output};

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_net_entity_field_matches(
    version: i32,
    index: usize,
    offset: usize,
    width: usize,
    bits: i32,
    kind: i32,
) -> i32 {
    ffi_value(0, || {
        field_matches(
            Protocol::from_version(version),
            index,
            offset,
            width,
            bits,
            kind,
        ) as i32
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_net_entity_delta(
    old: *const u8,
    new: *const u8,
    version: i32,
    mask: *mut FieldMask,
    lc: *mut i32,
) -> Status {
    ffi(|| {
        check_span(old, 612)?;
        check_span(new, 612)?;
        let mask_out = unsafe { output(mask)? };
        let lc = unsafe { output(lc)? };
        let mask = unsafe { native_field_mask(old, new, Protocol::from_version(version)) };
        lc.write(mask.last_changed_field() as i32);
        mask_out.write(mask);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_net_assemble_fragment(
    saved: *mut MaybeUninit<u8>,
    saved_capacity: usize,
    prefix: *mut i32,
    packet: *mut MaybeUninit<u8>,
    capacity: usize,
    received: usize,
    readcount: i32,
    sequence: i32,
    offset: i32,
    length: i32,
    fragment_size: usize,
    complete: *mut usize,
) -> Status {
    ffi(|| {
        let prefix = unsafe { borrow_mut(prefix)? };
        let mut kept = usize::try_from(*prefix).map_err(|_| Status::InvalidArg)?;
        let start = usize::try_from(readcount).map_err(|_| Status::InvalidArg)?;
        let header = FragmentHeader {
            sequence: sequence as u32,
            offset,
            length: i16::try_from(length).map_err(|_| Status::InvalidData)?,
        };
        if saved.is_null() || packet.is_null() || saved_capacity > i32::MAX as usize {
            return Err(Status::InvalidArg);
        }
        check_span(saved, saved_capacity)?;
        check_span(packet, capacity)?;
        let complete = unsafe { output(complete)? };
        let result = assemble_packet(
            header,
            fragment_size,
            &mut kept,
            unsafe { slice::from_raw_parts_mut(saved, saved_capacity) },
            unsafe { slice::from_raw_parts_mut(packet, capacity) },
            start,
            received,
        )
        .map_err(|e| match e {
            FragmentError::WrongOffset => Status::InvalidArg,
            FragmentError::MessageTooLarge => Status::Capacity,
            _ => Status::InvalidData,
        })?;
        *prefix = kept as i32;
        complete.write(result.unwrap_or(0));
        Ok(())
    })
}
