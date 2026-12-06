use std::{io, ops::Range};

use crate::{StorageMethod, canonical_byte, invalid};

const END_SIZE: usize = 22;
const CENTRAL_SIZE: usize = 46;
const LOCAL_SIZE: usize = 30;

// Each reader below takes words from an already bounds-checked fixed header.
fn le16(header: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(header[at..at + 2].try_into().unwrap())
}

fn le32(header: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(header[at..at + 4].try_into().unwrap())
}

pub(crate) struct CentralEntry<'a> {
    pub raw_name: &'a [u8],
    pub cd_flags: u16,
    pub method: StorageMethod,
    pub crc32: u32,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub local_offset: u32,
}

pub(crate) fn central_directory(data: &[u8]) -> io::Result<(Range<usize>, usize, usize)> {
    let end = data
        .len()
        .checked_sub(END_SIZE)
        .ok_or_else(|| invalid("truncated PK3"))?;
    let search_start = end.saturating_sub(u16::MAX as usize);
    let (offset, header) = (search_start..=end)
        .rev()
        .find_map(|offset| {
            let header = &data[offset..offset + END_SIZE];
            (header.starts_with(b"PK\x05\x06") && le16(header, 20) as usize == end - offset)
                .then_some((offset, header))
        })
        .ok_or_else(|| invalid("PK3 end of central directory not found"))?;

    let count = le16(header, 10) as usize;
    if le16(header, 4) != 0 || le16(header, 6) != 0 || le16(header, 8) as usize != count {
        return Err(invalid("multi-disk PK3 archives are unsupported"));
    }
    let size = le32(header, 12) as usize;
    let relative = le32(header, 16) as usize;
    let start = offset
        .checked_sub(size)
        .filter(|&start| start >= relative && size >= count * CENTRAL_SIZE)
        .ok_or_else(|| invalid("invalid PK3 central-directory range"))?;
    // ZIP offsets are relative to the archive start after any executable prefix.
    Ok((start..offset, count, start - relative))
}

/// Parse one central-directory record without touching local-header pages.
pub(crate) fn entry_central<'a>(
    records: &'a [u8],
    local_area_len: usize,
) -> io::Result<(CentralEntry<'a>, &'a [u8])> {
    let header = records
        .get(..CENTRAL_SIZE)
        .filter(|header| header.starts_with(b"PK\x01\x02"))
        .ok_or_else(|| invalid("invalid PK3 central-directory header"))?;
    let cd_flags = le16(header, 8);
    // Deflate tuning, data descriptor, and UTF-8 name flags.
    if cd_flags & !0x080e != 0 || le16(header, 34) != 0 {
        return Err(invalid("unsupported PK3 entry flags or disk number"));
    }
    let method = match le16(header, 10) {
        0 => StorageMethod::Stored,
        8 => StorageMethod::Deflate,
        _ => return Err(invalid("unsupported PK3 compression method")),
    };
    let compressed_size = le32(header, 20);
    let uncompressed_size = le32(header, 24);
    let local_offset = le32(header, 42);
    if [compressed_size, uncompressed_size, local_offset].contains(&u32::MAX) {
        return Err(invalid("ZIP64 PK3 entries are unsupported"));
    }
    if method == StorageMethod::Stored && compressed_size != uncompressed_size {
        return Err(invalid("inconsistent stored PK3 entry sizes"));
    }
    if (local_offset as usize) > local_area_len {
        return Err(invalid("invalid PK3 local header"));
    }

    let name_end = CENTRAL_SIZE + le16(header, 28) as usize;
    let record_end = name_end + le16(header, 30) as usize + le16(header, 32) as usize;
    let remaining = records
        .get(record_end..)
        .ok_or_else(|| invalid("truncated PK3 central-directory record"))?;
    let raw_name = &records[CENTRAL_SIZE..name_end];
    if raw_name.is_empty() || raw_name.contains(&0) {
        return Err(invalid("invalid PK3 entry name"));
    }

    let crc32 = le32(header, 16);
    Ok((
        CentralEntry {
            raw_name,
            cd_flags,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_offset,
        },
        remaining,
    ))
}

/// Strictly validate a ZIP local file header against its central-directory entry
/// and return the entry's compressed byte range relative to `local_area`.
pub(crate) fn validate_local_header_strict(
    local_area: &[u8],
    ce: &CentralEntry<'_>,
) -> io::Result<Range<usize>> {
    let local_offset = ce.local_offset as usize;
    let local = local_area
        .get(local_offset..)
        .and_then(|bytes| bytes.get(..LOCAL_SIZE))
        .filter(|header| header.starts_with(b"PK\x03\x04"))
        .ok_or_else(|| invalid("invalid PK3 local header"))?;
    let method_u16: u16 = match ce.method {
        StorageMethod::Stored => 0,
        StorageMethod::Deflate => 8,
    };
    if ce.cd_flags != le16(local, 6)
        || method_u16 != le16(local, 8)
        || (ce.cd_flags & 8 == 0
            && (le32(local, 14) != ce.crc32
                || le32(local, 18) != ce.compressed_size
                || le32(local, 22) != ce.uncompressed_size))
    {
        return Err(invalid("inconsistent PK3 local header"));
    }

    let name_start = local_offset + LOCAL_SIZE;
    let name_end = name_start + le16(local, 26) as usize;
    if local_area.get(name_start..name_end) != Some(ce.raw_name) {
        return Err(invalid("inconsistent PK3 local filename"));
    }
    let data_start = name_end + le16(local, 28) as usize;
    let data_end = data_start
        .checked_add(ce.compressed_size as usize)
        .filter(|&end| end <= local_area.len())
        .ok_or_else(|| invalid("invalid PK3 entry data range"))?;
    Ok(data_start..data_end)
}

/// Lazily validate a ZIP local file header on first open/read using indexed metadata,
/// returning the entry's compressed byte range relative to `local_area`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_local_header_lazy(
    local_area: &[u8],
    local_offset: usize,
    cd_flags: u16,
    method: StorageMethod,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    canon_name: &[u8],
    raw_name_crc32: u32,
) -> io::Result<Range<usize>> {
    let local = local_area
        .get(local_offset..)
        .and_then(|bytes| bytes.get(..LOCAL_SIZE))
        .filter(|header| header.starts_with(b"PK\x03\x04"))
        .ok_or_else(|| invalid("invalid PK3 local header"))?;
    let method_u16: u16 = match method {
        StorageMethod::Stored => 0,
        StorageMethod::Deflate => 8,
    };
    if cd_flags != le16(local, 6)
        || method_u16 != le16(local, 8)
        || (cd_flags & 8 == 0
            && (le32(local, 14) != crc32
                || le32(local, 18) != compressed_size
                || le32(local, 22) != uncompressed_size))
    {
        return Err(invalid("inconsistent PK3 local header"));
    }

    let name_start = local_offset + LOCAL_SIZE;
    let local_name_len = le16(local, 26) as usize;
    if local_name_len != canon_name.len() {
        return Err(invalid("inconsistent PK3 local filename"));
    }
    let name_end = name_start + local_name_len;
    let local_name = local_area
        .get(name_start..name_end)
        .ok_or_else(|| invalid("inconsistent PK3 local filename"))?;
    if !local_name
        .iter()
        .copied()
        .map(canonical_byte)
        .eq(canon_name.iter().copied())
        || crc32fast::hash(local_name) != raw_name_crc32
    {
        return Err(invalid("inconsistent PK3 local filename"));
    }
    let data_start = name_end + le16(local, 28) as usize;
    let data_end = data_start
        .checked_add(compressed_size as usize)
        .filter(|&end| end <= local_area.len())
        .ok_or_else(|| invalid("invalid PK3 entry data range"))?;
    Ok(data_start..data_end)
}
