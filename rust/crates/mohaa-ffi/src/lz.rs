use mohaa_lz77::{Lz77, Lz77Error};

use crate::{
    Result, Status, borrow_mut, check_span, drop_handle, ffi, input, output, write_handle,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_lz_create(out_lz: *mut *mut Lz77) -> Status {
    ffi(|| {
        let out = unsafe { output(out_lz)? };
        write_handle(out, Lz77::new())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_lz_free(lz: *mut Lz77) -> Status {
    ffi(|| unsafe { drop_handle(lz) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_lz_reset(lz: *mut Lz77) -> Status {
    ffi(|| {
        unsafe { borrow_mut(lz)? }.reset();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_lz_compress(
    lz: *mut Lz77,
    src: *const u8,
    src_len: usize,
    dst: *mut u8,
    dst_capacity: usize,
    out_written: *mut usize,
) -> Status {
    ffi(|| {
        let lz = unsafe { borrow_mut(lz)? };
        let out = unsafe { output(out_written)? };
        if src_len > u32::MAX as usize {
            return Err(Status::InvalidArg);
        }
        let src = unsafe { input(src, src_len)? };
        let dst = unsafe { output_slots(dst, dst_capacity)? };
        out.write(codec_result(lz.compress_uninit(src, dst))?);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_lz_decompress(
    src: *const u8,
    src_len: usize,
    dst: *mut u8,
    dst_capacity: usize,
    out_written: *mut usize,
) -> Status {
    ffi(|| {
        let out = unsafe { output(out_written)? };
        let src = unsafe { input(src, src_len)? };
        let dst = unsafe { output_slots(dst, dst_capacity)? };
        out.write(codec_result(mohaa_lz77::decompress_uninit(src, dst))?);
        Ok(())
    })
}

unsafe fn output_slots<'a>(
    dst: *mut u8,
    len: usize,
) -> Result<&'a mut [std::mem::MaybeUninit<u8>]> {
    check_span(dst, len)?;
    if len == 0 {
        return Ok(&mut []);
    }
    Ok(unsafe { std::slice::from_raw_parts_mut(dst.cast(), len) })
}

fn codec_result(result: std::result::Result<usize, Lz77Error>) -> Result<usize> {
    result.map_err(|err| match err {
        Lz77Error::OutputTooSmall => Status::Capacity,
        _ => Status::InvalidData,
    })
}
