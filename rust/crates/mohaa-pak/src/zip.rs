use std::{io, ops::Range};

use crate::{Entry, StorageMethod, canonical_byte, invalid};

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

pub(crate) fn entry<'a>(records: &'a [u8], local_area: &[u8]) -> io::Result<(Entry, &'a [u8])> {
    let header = records
        .get(..CENTRAL_SIZE)
        .filter(|header| header.starts_with(b"PK\x01\x02"))
        .ok_or_else(|| invalid("invalid PK3 central-directory header"))?;
    let flags = le16(header, 8);
    // Deflate tuning, data descriptor, and UTF-8 name flags.
    if flags & !0x080e != 0 || le16(header, 34) != 0 {
        return Err(invalid("unsupported PK3 entry flags or disk number"));
    }
    let method = match le16(header, 10) {
        0 => StorageMethod::Stored,
        8 => StorageMethod::Deflate,
        _ => return Err(invalid("unsupported PK3 compression method")),
    };
    let compressed_size = le32(header, 20) as usize;
    let size = le32(header, 24) as usize;
    let local_offset = le32(header, 42) as usize;
    if [compressed_size, size, local_offset].contains(&(u32::MAX as usize)) {
        return Err(invalid("ZIP64 PK3 entries are unsupported"));
    }
    if method == StorageMethod::Stored && compressed_size != size {
        return Err(invalid("inconsistent stored PK3 entry sizes"));
    }

    let name_end = CENTRAL_SIZE + le16(header, 28) as usize;
    let record_end = name_end + le16(header, 30) as usize + le16(header, 32) as usize;
    let remaining = records
        .get(record_end..)
        .ok_or_else(|| invalid("truncated PK3 central-directory record"))?;
    let name = &records[CENTRAL_SIZE..name_end];
    if name.is_empty() || name.contains(&0) {
        return Err(invalid("invalid PK3 entry name"));
    }

    let crc32 = le32(header, 16);
    let local = local_area
        .get(local_offset..)
        .and_then(|bytes| bytes.get(..LOCAL_SIZE))
        .filter(|header| header.starts_with(b"PK\x03\x04"))
        .ok_or_else(|| invalid("invalid PK3 local header"))?;
    if flags != le16(local, 6)
        || le16(header, 10) != le16(local, 8)
        || (flags & 8 == 0 && local[14..26] != header[16..28])
    {
        return Err(invalid("inconsistent PK3 local header"));
    }

    let name_start = local_offset + LOCAL_SIZE;
    let name_end = name_start + le16(local, 26) as usize;
    if local_area.get(name_start..name_end) != Some(name) {
        return Err(invalid("inconsistent PK3 local filename"));
    }
    let data_start = name_end + le16(local, 28) as usize;
    let data_end = data_start
        .checked_add(compressed_size)
        .filter(|&end| end <= local_area.len())
        .ok_or_else(|| invalid("invalid PK3 entry data range"))?;

    Ok((
        Entry {
            name: name.iter().copied().map(canonical_byte).collect(),
            method,
            size,
            crc32,
            data: data_start..data_end,
        },
        remaining,
    ))
}
