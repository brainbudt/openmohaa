//! Audio names are NUL-terminated byte strings. Cache entries own their keys.
use crate::{Status, borrow, borrow_mut, check_span, ffi, input, output};
use mohaa_audio::{
    MP3_CACHE, REGISTRY,
    mp3::{self, Metadata},
    wav,
};
use std::{
    ffi::{CStr, c_char},
    mem::MaybeUninit,
    slice,
    sync::{Mutex, MutexGuard},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn wav_status(err: wav::Error) -> Status {
    match err {
        wav::Error::Invalid | wav::Error::Unsupported => Status::InvalidData,
        wav::Error::Capacity => Status::Capacity,
    }
}

unsafe fn name<'a>(p: *const c_char) -> crate::Result<&'a [u8]> {
    if p.is_null() {
        return Err(Status::InvalidArg);
    }
    Ok(unsafe { CStr::from_ptr(p) }.to_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_audio_reset() {
    let _ = ffi(|| {
        *lock(&REGISTRY) = Default::default();
        *lock(&MP3_CACHE) = Default::default();
        Ok(())
    });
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
        lock(&REGISTRY)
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
        let (index, new) = lock(&REGISTRY)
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
        lock(&REGISTRY)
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
        let m = lock(&MP3_CACHE)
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
        let (state, data) = unsafe { (borrow_mut(state)?, input(data, size)?) };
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
        lock(&MP3_CACHE)
            .store(unsafe { name(key)? }, len, fingerprint, *unsafe {
                borrow(metadata)?
            })
            .then_some(())
            .ok_or(Status::InvalidData)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_wav_scanner_init(
    state: *mut wav::HeaderScanner,
    file_length: i32,
    next_read: *mut u32,
    next_skip: *mut u32,
) -> Status {
    ffi(|| {
        let (state, next_read, next_skip) =
            unsafe { (output(state)?, output(next_read)?, output(next_skip)?) };
        let (scanner, read_len, skip_len) =
            wav::HeaderScanner::init(file_length).map_err(wav_status)?;
        state.write(scanner);
        next_read.write(read_len);
        next_skip.write(skip_len);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_wav_scanner_step(
    state: *mut wav::HeaderScanner,
    data: *const u8,
    size: usize,
    next_read: *mut u32,
    next_skip: *mut u32,
) -> Status {
    ffi(|| {
        let (state, data, next_read, next_skip) = unsafe {
            (
                borrow_mut(state)?,
                input(data, size)?,
                output(next_read)?,
                output(next_skip)?,
            )
        };
        let (read_len, skip_len) = state.step(data).map_err(wav_status)?;
        next_read.write(read_len);
        next_skip.write(skip_len);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_wav_parse_header(
    data: *const u8,
    size: usize,
    out: *mut wav::WavInfo,
) -> Status {
    ffi(|| {
        let (data, out) = unsafe { (input(data, size)?, output(out)?) };
        let info = wav::parse_header(data).map_err(wav_status)?;
        out.write(info);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_audio_wav_decode_ima_block(
    block: *const u8,
    block_size: usize,
    channels: i32,
    out: *mut i16,
    out_capacity: usize,
    out_written: *mut usize,
) -> Status {
    ffi(|| {
        let block = unsafe { input(block, block_size)? };
        let ch = u16::try_from(channels).map_err(|_| Status::InvalidArg)?;
        let out_written = unsafe { output(out_written)? };
        check_span(out, out_capacity)?;
        let needed = wav::ima_block_samples(block.len(), ch).map_err(wav_status)?;
        if out_capacity < needed {
            return Err(Status::Capacity);
        }
        // Foreign output buffers may be uninitialized; initialize only the written prefix.
        let slots = unsafe { slice::from_raw_parts_mut(out.cast::<MaybeUninit<i16>>(), needed) };
        slots.fill(MaybeUninit::new(0));
        let dst = unsafe { slots.assume_init_mut() };
        let written = wav::decode_ima_block_i16(block, ch, dst).map_err(wav_status)?;
        out_written.write(written);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend((data.len() as u32).to_le_bytes());
        v.extend(data);
        if data.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    fn fmt_body(tag: u16, bits: u16, ch: u16, rate: u32, align: u16) -> Vec<u8> {
        let mut f = Vec::new();
        for n in [tag, ch] {
            f.extend(n.to_le_bytes());
        }
        f.extend(rate.to_le_bytes());
        f.extend((rate * u32::from(align)).to_le_bytes());
        f.extend(align.to_le_bytes());
        f.extend(bits.to_le_bytes());
        if tag == 17 {
            f.extend(2_u16.to_le_bytes());
            f.extend((1 + (align / ch - 4) * 2).to_le_bytes());
        }
        f
    }

    fn smpl_chunk(start: u32, end: u32) -> Vec<u8> {
        let mut body = vec![0_u8; 36];
        body[28..32].copy_from_slice(&1_u32.to_le_bytes());
        let mut rec = [0_u8; 24];
        rec[8..12].copy_from_slice(&start.to_le_bytes());
        rec[12..16].copy_from_slice(&end.to_le_bytes());
        body.extend(rec);
        chunk(b"smpl", &body)
    }

    fn scan_via_ffi(file: &[u8]) -> Result<(wav::WavInfo, usize), i32> {
        let mut scanner = MaybeUninit::<wav::HeaderScanner>::uninit();
        let mut read_len = 0_u32;
        let mut skip_len = 0_u32;
        let st = unsafe {
            mohaa_audio_wav_scanner_init(
                scanner.as_mut_ptr(),
                file.len() as i32,
                &mut read_len,
                &mut skip_len,
            )
        } as i32;
        if st != Status::Ok as i32 {
            return Err(st);
        }
        let mut scanner = unsafe { scanner.assume_init() };
        let mut cursor = 0_usize;
        while read_len > 0 {
            cursor += skip_len as usize;
            let end = cursor + read_len as usize;
            if end > file.len() {
                return Err(Status::InvalidData as i32);
            }
            let slice = &file[cursor..end];
            cursor = end;
            let st = unsafe {
                mohaa_audio_wav_scanner_step(
                    &mut scanner,
                    slice.as_ptr(),
                    slice.len(),
                    &mut read_len,
                    &mut skip_len,
                )
            } as i32;
            if st != Status::Ok as i32 {
                return Err(st);
            }
        }
        assert_eq!(skip_len, 0);
        Ok((scanner.info, cursor))
    }

    #[test]
    fn wav_scanner_and_parse_header_ffi_cover_pcm_ima_smpl_and_errors() {
        // 16-bit PCM with smpl before data and oversized RIFF length (clamped).
        let mut body = b"WAVE".to_vec();
        body.extend(chunk(b"JUNK", &[7]));
        body.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 22050, 2)));
        body.extend(smpl_chunk(4, 20));
        body.extend(chunk(b"data", &[0_u8; 64]));
        let mut pcm = chunk(b"RIFF", &body);
        pcm[4..8].copy_from_slice(&0x00ff_ffff_u32.to_le_bytes());

        let (scan_info, cursor) = scan_via_ffi(&pcm).unwrap();
        let mut parsed = MaybeUninit::<wav::WavInfo>::uninit();
        let st =
            unsafe { mohaa_audio_wav_parse_header(pcm.as_ptr(), pcm.len(), parsed.as_mut_ptr()) };
        assert_eq!(st as i32, Status::Ok as i32);
        let parsed = unsafe { parsed.assume_init() };
        assert_eq!(scan_info, parsed);
        assert_eq!(cursor, scan_info.data_offset as usize);
        assert_eq!(
            (
                scan_info.rate,
                scan_info.channels,
                scan_info.bits,
                scan_info.samples,
                scan_info.loop_start,
                scan_info.loop_end,
            ),
            (22050, 1, 16, 32, 4, 20)
        );

        // 4-bit stereo IMA ADPCM with smpl after data.
        let mut ima_body = b"WAVE".to_vec();
        ima_body.extend(chunk(b"fmt ", &fmt_body(17, 4, 2, 11025, 16)));
        ima_body.extend(chunk(b"data", &[0_u8; 32]));
        ima_body.extend(smpl_chunk(0, 18));
        let ima = chunk(b"RIFF", &ima_body);
        let (ima_scan, ima_cur) = scan_via_ffi(&ima).unwrap();
        assert_eq!(ima_cur, ima_scan.data_offset as usize);
        assert_eq!(
            (
                ima_scan.format,
                ima_scan.bits,
                ima_scan.dataalign,
                ima_scan.samples,
                ima_scan.loop_start,
                ima_scan.loop_end,
            ),
            (17, 4, 9, 18, -1, -1)
        );
        let mut ima_parsed = MaybeUninit::<wav::WavInfo>::uninit();
        assert_eq!(
            unsafe {
                mohaa_audio_wav_parse_header(ima.as_ptr(), ima.len(), ima_parsed.as_mut_ptr())
            } as i32,
            Status::Ok as i32
        );
        let ima_parsed = unsafe { ima_parsed.assume_init() };
        assert_eq!((ima_parsed.loop_start, ima_parsed.loop_end), (0, 18));

        // Truncated and null arguments.
        assert_eq!(scan_via_ffi(&pcm[..10]), Err(Status::InvalidData as i32));
        let mut dummy = MaybeUninit::<wav::WavInfo>::uninit();
        assert_eq!(
            unsafe { mohaa_audio_wav_parse_header(pcm.as_ptr(), 16, dummy.as_mut_ptr()) } as i32,
            Status::InvalidData as i32
        );
        assert_eq!(
            unsafe { mohaa_audio_wav_parse_header(ptr::null(), 16, dummy.as_mut_ptr()) } as i32,
            Status::InvalidArg as i32
        );
        assert_eq!(
            unsafe { mohaa_audio_wav_parse_header(pcm.as_ptr(), pcm.len(), ptr::null_mut()) }
                as i32,
            Status::InvalidArg as i32
        );
        let mut r = 0_u32;
        let mut s = 0_u32;
        assert_eq!(
            unsafe { mohaa_audio_wav_scanner_init(ptr::null_mut(), 64, &mut r, &mut s) } as i32,
            Status::InvalidArg as i32
        );
    }

    #[test]
    fn wav_decode_ima_block_ffi_decodes_and_checks_bounds() {
        let block = [0_u8, 0, 0, 0, 0, 0, 0, 0, 0x17, 0, 0, 0, 0x9f, 0, 0, 0];
        let mut out = [MaybeUninit::<i16>::uninit(); 18];
        let mut written = 0_usize;
        let st = unsafe {
            mohaa_audio_wav_decode_ima_block(
                block.as_ptr(),
                block.len(),
                2,
                out.as_mut_ptr().cast(),
                out.len(),
                &mut written,
            )
        };
        assert_eq!(st as i32, Status::Ok as i32);
        assert_eq!(written, 18);
        let decoded: Vec<i16> = out[..written]
            .iter()
            .map(|s| unsafe { s.assume_init() })
            .collect();
        assert_eq!(&decoded[..6], &[0, 0, 11, -11, 17, -17]);

        // Capacity error when output buffer is too short.
        let mut short = [0_i16; 17];
        assert_eq!(
            unsafe {
                mohaa_audio_wav_decode_ima_block(
                    block.as_ptr(),
                    block.len(),
                    2,
                    short.as_mut_ptr(),
                    short.len(),
                    &mut written,
                )
            } as i32,
            Status::Capacity as i32
        );

        // Invalid args and corrupt IMA header.
        assert_eq!(
            unsafe {
                mohaa_audio_wav_decode_ima_block(
                    block.as_ptr(),
                    block.len(),
                    -1,
                    short.as_mut_ptr(),
                    short.len(),
                    &mut written,
                )
            } as i32,
            Status::InvalidArg as i32
        );
        let mut bad = block;
        bad[2] = 99; // invalid step index
        assert_eq!(
            unsafe {
                mohaa_audio_wav_decode_ima_block(
                    bad.as_ptr(),
                    bad.len(),
                    2,
                    out.as_mut_ptr().cast(),
                    out.len(),
                    &mut written,
                )
            } as i32,
            Status::InvalidData as i32
        );
    }

    #[test]
    fn audio_reset_and_registry_recover_from_poisoned_mutex() {
        let _ = std::panic::catch_unwind(|| {
            let _guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            panic!("poison registry mutex");
        });
        assert!(REGISTRY.is_poisoned());
        mohaa_audio_reset();
        let key = c"sound/test.wav";
        let mut slot = -1_i32;
        let mut fresh = -1_i32;
        assert_eq!(
            unsafe { mohaa_audio_acquire(key.as_ptr(), 8, &mut slot, &mut fresh) } as i32,
            Status::Ok as i32
        );
        assert_eq!((slot, fresh), (0, 1));
        assert_eq!(
            unsafe { mohaa_audio_contains(key.as_ptr()) } as i32,
            Status::Ok as i32
        );
        mohaa_audio_reset();
    }
}
