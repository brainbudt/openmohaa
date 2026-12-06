use std::{
    collections::TryReserveError,
    ffi::c_char,
    io::{self, Read, Seek, SeekFrom},
    mem::MaybeUninit,
    path::Path,
    ptr, slice,
    sync::Arc,
};

use mohaa_pak::{MohaaPak, MohaaReader, StorageMethod};

use crate::{
    Result, Status, borrow, borrow_mut, byte_slots, check_span, drop_handle, ffi, ffi_void, input,
    output, write_handle,
};

static BSP_CACHE: mohaa_pak::BspCache = mohaa_pak::BspCache::new();

pub struct Pak(Arc<MohaaPak>);

pub struct PakReader {
    // Drop the borrowing reader before dropping the archive.
    inner: MohaaReader<'static>,
    _archive: Arc<MohaaPak>,
    len: u64,
}

#[repr(C)]
pub struct PakEntry {
    name: *const c_char,
    name_len: usize,
    uncompressed_size: usize,
    compressed_size: usize,
    crc32: u32,
    method: u32,
    is_dir: i32,
}

#[repr(C)]
pub struct PakPath {
    path: *const c_char,
    path_len: usize,
}

#[repr(C)]
pub struct PakSummary {
    entry_count: usize,
    checksum: u32,
    pure_checksum: u32,
    max_name_len: u32,
    max_uncompressed_size: u32,
}

#[repr(C)]
pub struct PakDirEntry {
    name: *const c_char,
    name_len: usize,
    ordinal: usize,
    is_dir: i32,
}

fn status(err: io::Error) -> Status {
    match err.kind() {
        io::ErrorKind::InvalidInput => Status::InvalidArg,
        io::ErrorKind::InvalidData if err.to_string() == "PK3 entry CRC32 mismatch" => Status::Crc,
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Status::InvalidData,
        io::ErrorKind::NotFound => Status::NotFound,
        io::ErrorKind::OutOfMemory => Status::Alloc,
        _ if err
            .get_ref()
            .is_some_and(|source| source.is::<TryReserveError>()) =>
        {
            Status::Alloc
        }
        _ => Status::Io,
    }
}

#[cfg(unix)]
fn archive_path(bytes: &[u8]) -> Result<&Path> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    Ok(Path::new(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn archive_path(bytes: &[u8]) -> Result<&Path> {
    std::str::from_utf8(bytes)
        .map(Path::new)
        .map_err(|_| Status::InvalidArg)
}

unsafe fn optional_cache_dir<'a>(
    cache_dir: *const c_char,
    cache_dir_len: usize,
) -> Result<Option<&'a Path>> {
    if cache_dir_len == 0 {
        return Ok(None);
    }
    let bytes = unsafe { input(cache_dir.cast(), cache_dir_len)? };
    if bytes.contains(&0) {
        return Err(Status::InvalidArg);
    }
    Ok(Some(archive_path(bytes)?))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_open(
    path: *const c_char,
    path_len: usize,
    out_pak: *mut *mut Pak,
) -> Status {
    ffi(|| {
        let out = unsafe { output(out_pak)? };
        let path = unsafe { input(path.cast(), path_len)? };
        if path.is_empty() || path.contains(&0) {
            return Err(Status::InvalidArg);
        }
        // The C caller keeps the mapped file unchanged until all handles close.
        let pak = unsafe { MohaaPak::open(archive_path(path)?) }.map_err(status)?;
        write_handle(out, Pak(Arc::new(pak)))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_open_indexed(
    path: *const c_char,
    path_len: usize,
    cache_dir: *const c_char,
    cache_dir_len: usize,
    out_pak: *mut *mut Pak,
) -> Status {
    ffi(|| {
        let out = unsafe { output(out_pak)? };
        let path = unsafe { input(path.cast(), path_len)? };
        if path.is_empty() || path.contains(&0) {
            return Err(Status::InvalidArg);
        }
        let cache = unsafe { optional_cache_dir(cache_dir, cache_dir_len)? };
        let pak = MohaaPak::open_indexed(archive_path(path)?, cache).map_err(status)?;
        write_handle(out, Pak(Arc::new(pak)))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_open_indexed_batch(
    paths: *const PakPath,
    count: usize,
    cache_dir: *const c_char,
    cache_dir_len: usize,
    out_paks: *mut *mut Pak,
    out_statuses: *mut Status,
) -> Status {
    ffi(|| {
        check_span(paths, count)?;
        check_span(out_paks, count)?;
        if !out_statuses.is_null() {
            check_span(out_statuses, count)?;
        }
        let cache = unsafe { optional_cache_dir(cache_dir, cache_dir_len)? };
        if count == 0 {
            return Ok(());
        }

        let path_specs = unsafe { slice::from_raw_parts(paths, count) };
        let mut parsed_paths = Vec::with_capacity(count);
        for spec in path_specs {
            let bytes = unsafe { input(spec.path.cast(), spec.path_len)? };
            if bytes.is_empty() || bytes.contains(&0) {
                return Err(Status::InvalidArg);
            }
            parsed_paths.push(archive_path(bytes)?);
        }

        let results = MohaaPak::open_indexed_batch(&parsed_paths, cache);
        let out_pak_slots =
            unsafe { slice::from_raw_parts_mut(out_paks.cast::<MaybeUninit<*mut Pak>>(), count) };
        let mut out_status_slots = if out_statuses.is_null() {
            None
        } else {
            Some(unsafe {
                slice::from_raw_parts_mut(out_statuses.cast::<MaybeUninit<Status>>(), count)
            })
        };

        let mut allocated: Vec<*mut Pak> = Vec::with_capacity(count);
        for (i, res) in results.into_iter().enumerate() {
            match res {
                Ok(pak) => {
                    let mut handle_slot = MaybeUninit::uninit();
                    if let Err(err) = write_handle(&mut handle_slot, Pak(Arc::new(pak))) {
                        for ptr in allocated {
                            let _ = unsafe { drop_handle(ptr) };
                        }
                        return Err(err);
                    }
                    let ptr = unsafe { handle_slot.assume_init() };
                    allocated.push(ptr);
                    out_pak_slots[i].write(ptr);
                    if let Some(statuses) = out_status_slots.as_deref_mut() {
                        statuses[i].write(Status::Ok);
                    }
                }
                Err(err) => {
                    out_pak_slots[i].write(ptr::null_mut());
                    if let Some(statuses) = out_status_slots.as_deref_mut() {
                        statuses[i].write(status(err));
                    }
                }
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_free(pak: *mut Pak) -> Status {
    ffi(|| unsafe { drop_handle(pak) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_summary(
    pak: *const Pak,
    feed: u32,
    out_summary: *mut PakSummary,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out = unsafe { output(out_summary)? };
        out.write(PakSummary {
            entry_count: pak.0.entry_count(),
            checksum: pak.0.checksum(),
            pure_checksum: pak.0.pure_checksum(feed),
            max_name_len: pak.0.max_name_len() as u32,
            max_uncompressed_size: pak.0.max_uncompressed_size() as u32,
        });
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_entry_count(pak: *const Pak, out_count: *mut usize) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        unsafe { output(out_count)? }.write(pak.0.entry_count());
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_entry_info(
    pak: *const Pak,
    ordinal: usize,
    out_entry: *mut PakEntry,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out = unsafe { output(out_entry)? };
        let entry = pak.0.entry(ordinal).ok_or(Status::NotFound)?;
        out.write(PakEntry {
            name: entry.name().as_ptr().cast(),
            name_len: entry.name().len(),
            uncompressed_size: entry.uncompressed_size(),
            compressed_size: entry.compressed_size(),
            crc32: entry.crc32(),
            method: match entry.method() {
                StorageMethod::Stored => 0,
                StorageMethod::Deflate => 8,
            },
            is_dir: i32::from(entry.is_dir()),
        });
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_find(
    pak: *const Pak,
    qpath: *const c_char,
    qpath_len: usize,
    out_ordinal: *mut usize,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out = unsafe { output(out_ordinal)? };
        let qpath = unsafe { input(qpath.cast(), qpath_len)? };
        out.write(pak.0.lookup(qpath).ok_or(Status::NotFound)?);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_find_hashed(
    pak: *const Pak,
    canon_qpath: *const c_char,
    canon_len: usize,
    fnv1a64_hash: u64,
    out_ordinal: *mut usize,
    out_uncompressed_size: *mut usize,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out_ord = unsafe { output(out_ordinal)? };
        let out_size = if out_uncompressed_size.is_null() {
            None
        } else {
            Some(unsafe { output(out_uncompressed_size)? })
        };
        let canon = unsafe { input(canon_qpath.cast(), canon_len)? };
        let ordinal = pak
            .0
            .lookup_canonical_hashed(canon, fnv1a64_hash)
            .ok_or(Status::NotFound)?;
        if let Some(size_slot) = out_size {
            let entry = pak.0.entry(ordinal).ok_or(Status::NotFound)?;
            size_slot.write(entry.uncompressed_size());
        }
        out_ord.write(ordinal);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_list_dir(
    pak: *const Pak,
    dir: *const c_char,
    dir_len: usize,
    allow_subdirs: i32,
    out_entries: *mut PakDirEntry,
    capacity: usize,
    out_count: *mut usize,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out_count = unsafe { output(out_count)? };
        check_span(out_entries, capacity)?;
        let dir_bytes = unsafe { input(dir.cast(), dir_len)? };
        let iter = pak.0.dir_entries_bytes(dir_bytes, allow_subdirs != 0);
        let total = iter.total_entries();
        out_count.write(total);

        if capacity > 0 && total > 0 {
            let slots = unsafe {
                slice::from_raw_parts_mut(out_entries.cast::<MaybeUninit<PakDirEntry>>(), capacity)
            };
            let mut written = 0usize;
            for ordinal in iter {
                if written >= capacity {
                    break;
                }
                if let Some(entry) = pak.0.entry(ordinal) {
                    slots[written].write(PakDirEntry {
                        name: entry.name().as_ptr().cast(),
                        name_len: entry.name().len(),
                        ordinal,
                        is_dir: i32::from(entry.is_dir()),
                    });
                    written += 1;
                }
            }
        }

        if total > capacity {
            return Err(Status::Capacity);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_checksum(pak: *const Pak, out_checksum: *mut u32) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        unsafe { output(out_checksum)? }.write(pak.0.checksum());
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_pure_checksum(
    pak: *const Pak,
    feed: u32,
    out_checksum: *mut u32,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        unsafe { output(out_checksum)? }.write(pak.0.pure_checksum(feed));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_read_all(
    pak: *const Pak,
    ordinal: usize,
    dst: *mut u8,
    dst_capacity: usize,
    out_written: *mut usize,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out = unsafe { output(out_written)? };
        check_span(dst, dst_capacity)?;
        let entry = pak.0.entry(ordinal).ok_or(Status::NotFound)?;
        let len = entry.uncompressed_size();
        if dst_capacity < len {
            return Err(Status::Capacity);
        }
        if entry.name().ends_with(b".bsp")
            && let Some(bytes) = BSP_CACHE.take(&pak.0, ordinal)
        {
            if len != 0 {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, len) };
            }
        } else {
            let dst = unsafe { byte_slots(dst, len)? };
            pak.0.read_entry_uninit(ordinal, dst).map_err(status)?;
        }
        out.write(len);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_reader_open(
    pak: *const Pak,
    ordinal: usize,
    out_reader: *mut *mut PakReader,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let out = unsafe { output(out_reader)? };
        let entry = pak.0.entry(ordinal).ok_or(Status::NotFound)?;
        let len = entry.uncompressed_size() as u64;
        let archive = Arc::clone(&pak.0);
        // An Arc keeps this allocation stable. The lifetime is erased only
        // inside PakReader, which owns the Arc and never exposes the borrow.
        let retained: &'static MohaaPak = unsafe { &*Arc::as_ptr(&archive) };
        let inner = retained.reader(ordinal).map_err(status)?;
        write_handle(
            out,
            PakReader {
                inner,
                _archive: archive,
                len,
            },
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_reader_read(
    reader: *mut PakReader,
    dst: *mut u8,
    dst_capacity: usize,
    out_read: *mut usize,
) -> Status {
    ffi(|| {
        let reader = unsafe { borrow_mut(reader)? };
        let out = unsafe { output(out_read)? };
        check_span(dst, dst_capacity)?;
        let at = reader.inner.stream_position().map_err(status)?;
        let remaining = reader.len.saturating_sub(at) as usize;
        let count = if remaining == 0 && dst_capacity != 0 {
            // A nonempty read also checks the trailer of an empty Deflate entry.
            reader.inner.read(&mut [0]).map_err(status)?
        } else {
            let dst = unsafe { byte_slots(dst, dst_capacity.min(remaining))? };
            reader.inner.read_uninit(dst).map_err(status)?
        };
        out.write(count);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_reader_seek_abs(reader: *mut PakReader, offset: u64) -> Status {
    ffi(|| {
        let reader = unsafe { borrow_mut(reader)? };
        reader.inner.seek(SeekFrom::Start(offset)).map_err(status)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_reader_tell(
    reader: *mut PakReader,
    out_offset: *mut u64,
) -> Status {
    ffi(|| {
        let reader = unsafe { borrow_mut(reader)? };
        let out = unsafe { output(out_offset)? };
        out.write(reader.inner.stream_position().map_err(status)?);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_reader_len(
    reader: *const PakReader,
    out_len: *mut u64,
) -> Status {
    ffi(|| {
        let reader = unsafe { borrow(reader)? };
        unsafe { output(out_len)? }.write(reader.len);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_reader_close(reader: *mut PakReader) -> Status {
    ffi(|| unsafe { drop_handle(reader) })
}

/// Read the collision loader's entry and retain verified deflated bytes for
/// the next whole-file read of that same mounted entry (the renderer).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_bsp_cache_store(
    pak: *const Pak,
    ordinal: usize,
    dst: *mut u8,
    len: usize,
    written: *mut usize,
) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        let written = unsafe { output(written)? };
        let dst = unsafe { byte_slots(dst, len)? };
        BSP_CACHE
            .load_uninit(&pak.0, ordinal, dst)
            .map_err(status)?;
        written.write(len);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_pak_bsp_cache_clear() {
    ffi_void(|| BSP_CACHE.clear());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        mem::MaybeUninit,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn crc32_ieee(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn make_stored_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut cd = Vec::new();
        for &(name, body) in entries {
            let crc = crc32_ieee(body);
            let start = data.len() as u32;
            let len = body.len() as u32;
            let nlen = name.len() as u16;

            data.extend_from_slice(b"PK\x03\x04");
            for w in [20u16, 0, 0, 0, 0] {
                data.extend_from_slice(&w.to_le_bytes());
            }
            for w in [crc, len, len] {
                data.extend_from_slice(&w.to_le_bytes());
            }
            for w in [nlen, 0u16] {
                data.extend_from_slice(&w.to_le_bytes());
            }
            data.extend_from_slice(name);
            data.extend_from_slice(body);

            cd.extend_from_slice(b"PK\x01\x02");
            for w in [20u16, 20, 0, 0, 0, 0] {
                cd.extend_from_slice(&w.to_le_bytes());
            }
            for w in [crc, len, len] {
                cd.extend_from_slice(&w.to_le_bytes());
            }
            for w in [nlen, 0u16, 0, 0, 0] {
                cd.extend_from_slice(&w.to_le_bytes());
            }
            for w in [0u32, start] {
                cd.extend_from_slice(&w.to_le_bytes());
            }
            cd.extend_from_slice(name);
        }
        let cd_off = data.len() as u32;
        let cd_size = cd.len() as u32;
        let count = entries.len() as u16;
        data.extend_from_slice(&cd);
        data.extend_from_slice(b"PK\x05\x06");
        for w in [0u16, 0, count, count] {
            data.extend_from_slice(&w.to_le_bytes());
        }
        for w in [cd_size, cd_off] {
            data.extend_from_slice(&w.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes());
        data
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "mohaa-ffi-pak-{name}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pak_indexed_batch_summary_hashed_and_list_dir_ffi() {
        let dir = temp_dir("ffi");
        let cache_dir = dir.join("cache");
        let p0 = dir.join("pak0.pk3");
        let p1 = dir.join("pak1.pk3");
        let bad = dir.join("bad.pk3");

        fs::write(
            &p0,
            make_stored_zip(&[
                (b"global/loc.txt", b"hello"),
                (b"maps/e1l1.bsp", b"bspdata123"),
                (b"maps/dm/dm1.bsp", b"dmdata"),
                (b"maps/dm/", b""),
            ]),
        )
        .unwrap();
        fs::write(&p1, make_stored_zip(&[(b"default.cfg", b"cfg")])).unwrap();
        fs::write(&bad, b"corrupt not a zip").unwrap();

        let p0_s = p0.to_str().unwrap();
        let p1_s = p1.to_str().unwrap();
        let bad_s = bad.to_str().unwrap();
        let cache_s = cache_dir.to_str().unwrap();

        unsafe {
            // Single indexed open + summary + find_hashed + list_dir.
            let mut pak: *mut Pak = ptr::null_mut();
            assert_eq!(
                mohaa_pak_open_indexed(
                    p0_s.as_ptr().cast(),
                    p0_s.len(),
                    cache_s.as_ptr().cast(),
                    cache_s.len(),
                    &mut pak,
                ) as i32,
                Status::Ok as i32
            );
            assert!(!pak.is_null());

            let mut summary = MaybeUninit::<PakSummary>::uninit();
            assert_eq!(
                mohaa_pak_summary(pak, 0x1234, summary.as_mut_ptr()) as i32,
                Status::Ok as i32
            );
            let summary = summary.assume_init();
            assert_eq!(summary.entry_count, 4);
            assert_eq!(summary.max_name_len, "maps/dm/dm1.bsp".len() as u32);
            assert_eq!(summary.max_uncompressed_size, 10);

            let mut pure = 0u32;
            assert_eq!(
                mohaa_pak_pure_checksum(pak, 0x1234, &mut pure) as i32,
                Status::Ok as i32
            );
            assert_eq!(pure, summary.pure_checksum);

            // Hashed lookup matches fnv1a64 and returns uncompressed size.
            let q = b"maps/e1l1.bsp";
            let h = mohaa_pak::fnv1a64(q);
            let mut ord = usize::MAX;
            let mut size = usize::MAX;
            assert_eq!(
                mohaa_pak_find_hashed(pak, q.as_ptr().cast(), q.len(), h, &mut ord, &mut size,)
                    as i32,
                Status::Ok as i32
            );
            assert_eq!(ord, 1);
            assert_eq!(size, 10);

            // Verify whole-file read and streaming reader work on indexed archive via FFI.
            let mut dst = [0u8; 16];
            let mut written = 0usize;
            assert_eq!(
                mohaa_pak_read_all(pak, ord, dst.as_mut_ptr(), dst.len(), &mut written) as i32,
                Status::Ok as i32
            );
            assert_eq!(written, 10);
            assert_eq!(&dst[..written], b"bspdata123");

            let mut reader: *mut PakReader = ptr::null_mut();
            assert_eq!(
                mohaa_pak_reader_open(pak, 0, &mut reader) as i32,
                Status::Ok as i32
            );
            let mut rbuf = [0u8; 8];
            let mut rlen = 0usize;
            assert_eq!(
                mohaa_pak_reader_read(reader, rbuf.as_mut_ptr(), rbuf.len(), &mut rlen) as i32,
                Status::Ok as i32
            );
            assert_eq!(&rbuf[..rlen], b"hello");
            assert_eq!(mohaa_pak_reader_close(reader) as i32, Status::Ok as i32);

            // list_dir capacity probe + full read + NUL termination check.
            let mut total = 0usize;
            let mut one = [const { MaybeUninit::<PakDirEntry>::uninit() }; 1];
            assert_eq!(
                mohaa_pak_list_dir(
                    pak,
                    b"maps".as_ptr().cast(),
                    4,
                    1,
                    one[0].as_mut_ptr(),
                    1,
                    &mut total,
                ) as i32,
                Status::Capacity as i32
            );
            assert_eq!(total, 3);

            let mut all = [const { MaybeUninit::<PakDirEntry>::uninit() }; 4];
            assert_eq!(
                mohaa_pak_list_dir(
                    pak,
                    b"maps".as_ptr().cast(),
                    4,
                    1,
                    all[0].as_mut_ptr(),
                    4,
                    &mut total,
                ) as i32,
                Status::Ok as i32
            );
            assert_eq!(total, 3);
            for slot in &all[..total] {
                let entry = slot.assume_init_read();
                // Verify NUL termination immediately past name_len!
                assert_eq!(*entry.name.add(entry.name_len), 0);
            }

            assert_eq!(mohaa_pak_free(pak) as i32, Status::Ok as i32);

            // Batch open with valid + corrupt paths.
            let specs = [
                PakPath {
                    path: p0_s.as_ptr().cast(),
                    path_len: p0_s.len(),
                },
                PakPath {
                    path: bad_s.as_ptr().cast(),
                    path_len: bad_s.len(),
                },
                PakPath {
                    path: p1_s.as_ptr().cast(),
                    path_len: p1_s.len(),
                },
            ];
            let mut out_paks = [ptr::null_mut::<Pak>(); 3];
            let mut out_statuses = [Status::Internal; 3];
            assert_eq!(
                mohaa_pak_open_indexed_batch(
                    specs.as_ptr(),
                    specs.len(),
                    cache_s.as_ptr().cast(),
                    cache_s.len(),
                    out_paks.as_mut_ptr(),
                    out_statuses.as_mut_ptr(),
                ) as i32,
                Status::Ok as i32
            );
            assert!(!out_paks[0].is_null());
            assert_eq!(out_statuses[0] as i32, Status::Ok as i32);
            assert!(out_paks[1].is_null());
            assert_eq!(out_statuses[1] as i32, Status::InvalidData as i32);
            assert!(!out_paks[2].is_null());
            assert_eq!(out_statuses[2] as i32, Status::Ok as i32);

            assert_eq!(mohaa_pak_free(out_paks[0]) as i32, Status::Ok as i32);
            assert_eq!(mohaa_pak_free(out_paks[2]) as i32, Status::Ok as i32);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
