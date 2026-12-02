use std::{
    collections::TryReserveError,
    ffi::c_char,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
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
pub unsafe extern "C" fn mohaa_pak_free(pak: *mut Pak) -> Status {
    ffi(|| unsafe { drop_handle(pak) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_pak_entry_count(pak: *const Pak, out_count: *mut usize) -> Status {
    ffi(|| {
        let pak = unsafe { borrow(pak)? };
        unsafe { output(out_count)? }.write(pak.0.entries().len());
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
        let entry = pak.0.entries().get(ordinal).ok_or(Status::NotFound)?;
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
        let entry = pak.0.entries().get(ordinal).ok_or(Status::NotFound)?;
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
        let entry = pak.0.entries().get(ordinal).ok_or(Status::NotFound)?;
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
