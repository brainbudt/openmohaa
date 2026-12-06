use std::{
    cmp::Ordering,
    fs::{self, File},
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
    },
    time::UNIX_EPOCH,
};

use crc32fast::Hasher;
use hashbrown::HashMap;
use memmap2::Mmap;

use crate::{StorageMethod, canonical_byte, invalid, md4, zip::CentralEntry};

pub(crate) const MAGIC: [u8; 8] = *b"OMPKIDX1";
pub(crate) const VERSION: u32 = 1;
pub(crate) const HEADER_SIZE: usize = 128;
pub(crate) const ENTRY_SIZE: usize = 40;
pub(crate) const HASH_SLOT_SIZE: usize = 16;
pub(crate) const DIR_BUCKET_SIZE: usize = 16;
pub(crate) const UNRESOLVED_DATA_OFFSET: u64 = u64::MAX;
const EMPTY_ORDINAL: u32 = u32::MAX;

pub const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
pub const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV1A64_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV1A64_PRIME);
    }
    h
}

#[inline]
pub(crate) fn parent_dir(canon_name: &[u8]) -> &[u8] {
    let trimmed = canon_name.strip_suffix(b"/").unwrap_or(canon_name);
    match trimmed.iter().rposition(|&b| b == b'/') {
        Some(pos) => &trimmed[..pos],
        None => b"",
    }
}

pub(crate) fn mtime_sec_nsec(meta: &fs::Metadata) -> (i64, u32) {
    match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(err) => {
                let d = err.duration();
                if d.subsec_nanos() == 0 {
                    (-(d.as_secs() as i64), 0)
                } else {
                    (-(d.as_secs() as i64) - 1, 1_000_000_000 - d.subsec_nanos())
                }
            }
        },
        Err(_) => (0, 0),
    }
}

pub(crate) fn canonical_path_bytes(path: &Path) -> (PathBuf, Vec<u8>) {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let bytes = canon.as_os_str().as_encoded_bytes().to_vec();
    (canon, bytes)
}

pub(crate) fn cache_file_path(cache_dir: &Path, canon_path_bytes: &[u8]) -> PathBuf {
    let hash = fnv1a64(canon_path_bytes);
    cache_dir
        .join("v1")
        .join("pak")
        .join(format!("{hash:016x}.pakidx"))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RawEntry {
    pub name_off: u32,
    pub name_len: u32,
    pub crc32: u32,
    pub raw_name_crc32: u32,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub local_offset: u32,
    pub cd_flags: u16,
    pub method: StorageMethod,
    pub is_dir: bool,
    pub data_offset: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DirBucket {
    pub dir_off: u32,
    pub dir_len: u32,
    pub first_ordinal: u32,
    pub count: u32,
}

enum IndexBacking {
    Mmap(Mmap),
    Owned(Arc<[u8]>),
}

impl IndexBacking {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            IndexBacking::Mmap(m) => m,
            IndexBacking::Owned(b) => b,
        }
    }
}

pub(crate) struct PakIndex {
    backing: IndexBacking,
    checksum: u32,
    entry_count: usize,
    hash_cap: usize,
    dir_bucket_count: usize,
    crc_word_count: usize,
    zip_start: usize,
    local_area_end: usize,
    entries_off: usize,
    hash_off: usize,
    dir_buckets_off: usize,
    dir_ordinals_off: usize,
    crc_words_off: usize,
    strings_off: usize,
    strings_len: usize,
    max_name_len: u32,
    max_uncompressed_size: u32,
}

#[inline]
fn le16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}

#[inline]
fn le32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn le64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
fn i64_le(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn file_crc32(bytes: &[u8]) -> u32 {
    let mut hasher = Hasher::new();
    hasher.update(&bytes[..124]);
    hasher.update(&bytes[128..]);
    hasher.finalize()
}

pub(crate) struct BuildMeta<'a> {
    pub pak_size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub zip_start: usize,
    pub local_area_end: usize,
    pub canon_path: &'a [u8],
}

impl PakIndex {
    pub(crate) fn loaded_from_cache(&self) -> bool {
        matches!(self.backing, IndexBacking::Mmap(_))
    }

    pub(crate) fn try_load_cached(
        idx_path: &Path,
        pak_size: u64,
        mtime_sec: i64,
        mtime_nsec: u32,
        canon_path: &[u8],
    ) -> Option<Self> {
        let file = File::open(idx_path).ok()?;
        let meta = file.metadata().ok()?;
        if meta.len() < HEADER_SIZE as u64 {
            return None;
        }
        // SAFETY: .pakidx files are written to temporary files and atomically
        // renamed into place; existing inodes are never mutated in-place.
        let mmap = unsafe { Mmap::map(&file).ok()? };
        Self::from_validated(
            IndexBacking::Mmap(mmap),
            Some((pak_size, mtime_sec, mtime_nsec, canon_path)),
        )
        .ok()
    }

    pub(crate) fn build_from_central(
        meta: &BuildMeta<'_>,
        central_entries: &[(CentralEntry<'_>, u64)],
    ) -> io::Result<(Self, Arc<[u8]>)> {
        let entry_count = central_entries.len();
        let count_u32 = u32::try_from(entry_count)
            .map_err(|_| invalid("PK3 entry count exceeds index format limit"))?;

        let hash_cap = if entry_count == 0 {
            0usize
        } else {
            entry_count
                .checked_mul(2)
                .and_then(|n| n.checked_next_power_of_two())
                .map(|n| n.max(8))
                .ok_or_else(|| invalid("PK3 hash table capacity overflow"))?
        };
        let hash_cap_u32 = u32::try_from(hash_cap)
            .map_err(|_| invalid("PK3 hash table capacity exceeds index format limit"))?;

        // 1. Canonicalize names into a flat NUL-terminated arena, collect crc_words,
        //    and group ordinals by parent directory.
        let mut strings: Vec<u8> = Vec::with_capacity(entry_count * 40);
        let mut name_spans: Vec<(u32, u32, u32)> = Vec::with_capacity(entry_count); // (off, len, raw_crc)
        let mut crc_words: Vec<u32> = Vec::with_capacity(entry_count);
        let mut max_name_len: u32 = 0;
        let mut max_uncompressed_size: u32 = 0;

        for (ce, _) in central_entries {
            let name_off = u32::try_from(strings.len())
                .map_err(|_| invalid("PK3 string arena exceeds 4 GiB"))?;
            let name_len = u32::try_from(ce.raw_name.len())
                .map_err(|_| invalid("PK3 entry name length overflow"))?;
            max_name_len = max_name_len.max(name_len);
            max_uncompressed_size = max_uncompressed_size.max(ce.uncompressed_size);

            strings.extend(ce.raw_name.iter().copied().map(canonical_byte));
            strings.push(0);
            let raw_crc = crc32fast::hash(ce.raw_name);
            name_spans.push((name_off, name_len, raw_crc));

            if ce.uncompressed_size != 0 {
                crc_words.push(ce.crc32);
            }
        }

        let checksum = md4::block_checksum(crc_words.iter().copied());

        // 2. Build open-addressed hash table (last entry wins on duplicate canonical name).
        let mut hash_slots: Vec<(u64, u32, u32)> = vec![(0, EMPTY_ORDINAL, 0); hash_cap];
        if hash_cap != 0 {
            let mask = hash_cap - 1;
            for (ordinal, &(name_off, name_len, _)) in name_spans.iter().enumerate() {
                let name = &strings[name_off as usize..(name_off + name_len) as usize];
                let h = fnv1a64(name);
                let mut idx = (h as usize) & mask;
                loop {
                    let slot = &mut hash_slots[idx];
                    if slot.1 == EMPTY_ORDINAL {
                        *slot = (h, ordinal as u32, name_len);
                        break;
                    }
                    if slot.0 == h && slot.2 == name_len {
                        let (prev_off, prev_len, _) = name_spans[slot.1 as usize];
                        let prev_name = &strings[prev_off as usize..(prev_off + prev_len) as usize];
                        if prev_name == name {
                            slot.1 = ordinal as u32;
                            break;
                        }
                    }
                    idx = (idx + 1) & mask;
                }
            }
        }

        // 3. Group ordinals by parent directory and sort directory buckets lexicographically.
        //    Because `strings` already holds every entry's canonical name and parent_dir is a
        //    prefix of that canonical name, we map `&[u8]` -> group index.
        let mut dir_order: Vec<(u32, u32)> = Vec::new(); // (name_off, dir_len) referencing strings
        let mut dir_lookup: HashMap<&[u8], usize> = HashMap::new();
        let mut bucket_vecs: Vec<Vec<u32>> = Vec::new();
        for (ordinal, &(name_off, name_len, _)) in name_spans.iter().enumerate() {
            let name = &strings[name_off as usize..(name_off + name_len) as usize];
            let dir = parent_dir(name);
            let dir_len = dir.len() as u32;
            if let Some(&group_idx) = dir_lookup.get(dir) {
                bucket_vecs[group_idx].push(ordinal as u32);
            } else {
                let group_idx = bucket_vecs.len();
                dir_lookup.insert(dir, group_idx);
                dir_order.push((name_off, dir_len));
                bucket_vecs.push(vec![ordinal as u32]);
            }
        }
        drop(dir_lookup);

        let mut sorted_groups: Vec<usize> = (0..dir_order.len()).collect();
        sorted_groups.sort_unstable_by(|&a, &b| {
            let (ao, al) = dir_order[a];
            let (bo, bl) = dir_order[b];
            let da = &strings[ao as usize..(ao + al) as usize];
            let db = &strings[bo as usize..(bo + bl) as usize];
            da.cmp(db)
        });

        // Append unique directory strings NUL-terminated to the string arena and flatten dir_ordinals.
        let mut dir_buckets: Vec<DirBucket> = Vec::with_capacity(sorted_groups.len());
        let mut dir_ordinals: Vec<u32> = Vec::with_capacity(entry_count);
        for group_idx in sorted_groups {
            let (src_off, dir_len) = dir_order[group_idx];
            let dir_off = u32::try_from(strings.len())
                .map_err(|_| invalid("PK3 string arena exceeds 4 GiB"))?;
            let start = src_off as usize;
            let end = start + dir_len as usize;
            strings.extend_from_within(start..end);
            strings.push(0);

            let first_ordinal = dir_ordinals.len() as u32;
            let ords = &bucket_vecs[group_idx];
            dir_ordinals.extend_from_slice(ords);
            dir_buckets.push(DirBucket {
                dir_off,
                dir_len,
                first_ordinal,
                count: ords.len() as u32,
            });
        }

        // 4. Compute 8-byte aligned section offsets.
        let mut cursor = HEADER_SIZE;
        let canon_path_off = cursor;
        let canon_path_len = meta.canon_path.len();
        cursor = align8(cursor + canon_path_len);

        let entries_off = cursor;
        cursor = align8(cursor + entry_count * ENTRY_SIZE);

        let hash_off = cursor;
        cursor = align8(cursor + hash_cap * HASH_SLOT_SIZE);

        let dir_buckets_off = cursor;
        cursor = align8(cursor + dir_buckets.len() * DIR_BUCKET_SIZE);

        let dir_ordinals_off = cursor;
        cursor = align8(cursor + dir_ordinals.len() * 4);

        let crc_words_off = cursor;
        cursor = align8(cursor + crc_words.len() * 4);

        let strings_off = cursor;
        let strings_len = strings.len();
        let total_len = cursor
            .checked_add(strings_len)
            .ok_or_else(|| invalid("PK3 index size overflow"))?;
        let total_len_u32 =
            u32::try_from(total_len).map_err(|_| invalid("PK3 index exceeds 4 GiB limit"))?;

        let mut buf = vec![0u8; total_len];

        // Write header fields (except file_crc32 at [124..128]).
        buf[0..8].copy_from_slice(&MAGIC);
        buf[8..12].copy_from_slice(&VERSION.to_le_bytes());
        buf[12..16].copy_from_slice(&0u32.to_le_bytes());
        buf[16..24].copy_from_slice(&meta.pak_size.to_le_bytes());
        buf[24..32].copy_from_slice(&meta.mtime_sec.to_le_bytes());
        buf[32..36].copy_from_slice(&meta.mtime_nsec.to_le_bytes());
        buf[36..40].copy_from_slice(&checksum.to_le_bytes());
        buf[40..44].copy_from_slice(&count_u32.to_le_bytes());
        buf[44..48].copy_from_slice(&hash_cap_u32.to_le_bytes());
        buf[48..52].copy_from_slice(&(dir_buckets.len() as u32).to_le_bytes());
        buf[52..56].copy_from_slice(&(crc_words.len() as u32).to_le_bytes());
        buf[56..64].copy_from_slice(&(meta.zip_start as u64).to_le_bytes());
        buf[64..72].copy_from_slice(&(meta.local_area_end as u64).to_le_bytes());
        buf[72..76].copy_from_slice(&(canon_path_off as u32).to_le_bytes());
        buf[76..80].copy_from_slice(&(canon_path_len as u32).to_le_bytes());
        buf[80..84].copy_from_slice(&(entries_off as u32).to_le_bytes());
        buf[84..88].copy_from_slice(&(hash_off as u32).to_le_bytes());
        buf[88..92].copy_from_slice(&(dir_buckets_off as u32).to_le_bytes());
        buf[92..96].copy_from_slice(&(dir_ordinals_off as u32).to_le_bytes());
        buf[96..100].copy_from_slice(&(crc_words_off as u32).to_le_bytes());
        buf[100..104].copy_from_slice(&(strings_off as u32).to_le_bytes());
        buf[104..108].copy_from_slice(&(strings_len as u32).to_le_bytes());
        buf[108..112].copy_from_slice(&max_name_len.to_le_bytes());
        buf[112..116].copy_from_slice(&max_uncompressed_size.to_le_bytes());
        buf[116..120].copy_from_slice(&total_len_u32.to_le_bytes());
        buf[120..124].copy_from_slice(&0u32.to_le_bytes());

        // Write canonical path.
        buf[canon_path_off..canon_path_off + canon_path_len].copy_from_slice(meta.canon_path);

        // Write flat entries.
        for (i, ((ce, data_offset), &(name_off, name_len, raw_crc))) in
            central_entries.iter().zip(name_spans.iter()).enumerate()
        {
            let base = entries_off + i * ENTRY_SIZE;
            let name = &strings[name_off as usize..(name_off + name_len) as usize];
            let method_byte: u8 = match ce.method {
                StorageMethod::Stored => 0,
                StorageMethod::Deflate => 8,
            };
            let entry_flags: u8 = u8::from(name.ends_with(b"/"));
            buf[base..base + 4].copy_from_slice(&name_off.to_le_bytes());
            buf[base + 4..base + 8].copy_from_slice(&name_len.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&ce.crc32.to_le_bytes());
            buf[base + 12..base + 16].copy_from_slice(&raw_crc.to_le_bytes());
            buf[base + 16..base + 20].copy_from_slice(&ce.compressed_size.to_le_bytes());
            buf[base + 20..base + 24].copy_from_slice(&ce.uncompressed_size.to_le_bytes());
            buf[base + 24..base + 28].copy_from_slice(&ce.local_offset.to_le_bytes());
            buf[base + 28..base + 30].copy_from_slice(&ce.cd_flags.to_le_bytes());
            buf[base + 30] = method_byte;
            buf[base + 31] = entry_flags;
            buf[base + 32..base + 40].copy_from_slice(&data_offset.to_le_bytes());
        }

        // Write open-addressed hash table.
        for (i, &(hash, ordinal, name_len)) in hash_slots.iter().enumerate() {
            let base = hash_off + i * HASH_SLOT_SIZE;
            buf[base..base + 8].copy_from_slice(&hash.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&ordinal.to_le_bytes());
            buf[base + 12..base + 16].copy_from_slice(&name_len.to_le_bytes());
        }

        // Write sorted dir buckets.
        for (i, bucket) in dir_buckets.iter().enumerate() {
            let base = dir_buckets_off + i * DIR_BUCKET_SIZE;
            buf[base..base + 4].copy_from_slice(&bucket.dir_off.to_le_bytes());
            buf[base + 4..base + 8].copy_from_slice(&bucket.dir_len.to_le_bytes());
            buf[base + 8..base + 12].copy_from_slice(&bucket.first_ordinal.to_le_bytes());
            buf[base + 12..base + 16].copy_from_slice(&bucket.count.to_le_bytes());
        }

        // Write grouped dir ordinals.
        for (i, &ord) in dir_ordinals.iter().enumerate() {
            let base = dir_ordinals_off + i * 4;
            buf[base..base + 4].copy_from_slice(&ord.to_le_bytes());
        }

        // Write dense crc_words.
        for (i, &word) in crc_words.iter().enumerate() {
            let base = crc_words_off + i * 4;
            buf[base..base + 4].copy_from_slice(&word.to_le_bytes());
        }

        // Write string arena.
        buf[strings_off..strings_off + strings_len].copy_from_slice(&strings);

        // Finalize file-wide CRC32 over header[0..124] + payload[128..].
        let crc = file_crc32(&buf);
        buf[124..128].copy_from_slice(&crc.to_le_bytes());

        let arc: Arc<[u8]> = Arc::from(buf);
        let index = Self::from_validated(IndexBacking::Owned(Arc::clone(&arc)), None)?;
        Ok((index, arc))
    }

    fn from_validated(
        backing: IndexBacking,
        expected: Option<(u64, i64, u32, &[u8])>,
    ) -> io::Result<Self> {
        let bytes = backing.as_bytes();
        if bytes.len() < HEADER_SIZE {
            return Err(invalid("truncated pakidx header"));
        }
        if bytes[0..8] != MAGIC {
            return Err(invalid("bad pakidx magic"));
        }
        if le32(bytes, 8) != VERSION || le32(bytes, 12) != 0 || le32(bytes, 120) != 0 {
            return Err(invalid("unsupported pakidx version or flags"));
        }
        let total_len = le32(bytes, 116) as usize;
        if total_len != bytes.len() {
            return Err(invalid("pakidx size mismatch"));
        }

        let pak_size = le64(bytes, 16);
        let mtime_sec = i64_le(bytes, 24);
        let mtime_nsec = le32(bytes, 32);
        if let Some((exp_size, exp_sec, exp_nsec, _)) = expected
            && (pak_size != exp_size || mtime_sec != exp_sec || mtime_nsec != exp_nsec)
        {
            return Err(invalid("pakidx stat metadata mismatch"));
        }

        // Validate full file CRC32 before trusting any payload offset or table.
        if file_crc32(bytes) != le32(bytes, 124) {
            return Err(invalid("pakidx checksum mismatch"));
        }

        let checksum = le32(bytes, 36);
        let entry_count = le32(bytes, 40) as usize;
        let hash_cap = le32(bytes, 44) as usize;
        let dir_bucket_count = le32(bytes, 48) as usize;
        let crc_word_count = le32(bytes, 52) as usize;
        let zip_start = usize::try_from(le64(bytes, 56))
            .map_err(|_| invalid("pakidx zip_start out of range"))?;
        let local_area_end = usize::try_from(le64(bytes, 64))
            .map_err(|_| invalid("pakidx local_area_end out of range"))?;
        let canon_path_off = le32(bytes, 72) as usize;
        let canon_path_len = le32(bytes, 76) as usize;
        let entries_off = le32(bytes, 80) as usize;
        let hash_off = le32(bytes, 84) as usize;
        let dir_buckets_off = le32(bytes, 88) as usize;
        let dir_ordinals_off = le32(bytes, 92) as usize;
        let crc_words_off = le32(bytes, 96) as usize;
        let strings_off = le32(bytes, 100) as usize;
        let strings_len = le32(bytes, 104) as usize;
        let max_name_len = le32(bytes, 108);
        let max_uncompressed_size = le32(bytes, 112);

        if zip_start > local_area_end || (local_area_end as u64) > pak_size {
            return Err(invalid("pakidx archive range invalid"));
        }
        if entry_count == 0 {
            if hash_cap != 0 || dir_bucket_count != 0 || crc_word_count != 0 {
                return Err(invalid("pakidx non-empty tables for empty archive"));
            }
        } else if !hash_cap.is_power_of_two() || hash_cap < entry_count {
            return Err(invalid("pakidx hash capacity invalid"));
        }
        if crc_word_count > entry_count {
            return Err(invalid("pakidx crc word count exceeds entries"));
        }

        let check_range = |off: usize, count: usize, elem: usize| -> io::Result<()> {
            let size = count
                .checked_mul(elem)
                .ok_or_else(|| invalid("pakidx table size overflow"))?;
            let end = off
                .checked_add(size)
                .ok_or_else(|| invalid("pakidx table range overflow"))?;
            if off < HEADER_SIZE || end > bytes.len() {
                return Err(invalid("pakidx table out of bounds"));
            }
            Ok(())
        };

        check_range(canon_path_off, canon_path_len, 1)?;
        check_range(entries_off, entry_count, ENTRY_SIZE)?;
        check_range(hash_off, hash_cap, HASH_SLOT_SIZE)?;
        check_range(dir_buckets_off, dir_bucket_count, DIR_BUCKET_SIZE)?;
        check_range(dir_ordinals_off, entry_count, 4)?;
        check_range(crc_words_off, crc_word_count, 4)?;
        check_range(strings_off, strings_len, 1)?;

        if let Some((_, _, _, exp_canon_path)) = expected
            && &bytes[canon_path_off..canon_path_off + canon_path_len] != exp_canon_path
        {
            return Err(invalid("pakidx canonical path mismatch"));
        }

        Ok(Self {
            backing,
            checksum,
            entry_count,
            hash_cap,
            dir_bucket_count,
            crc_word_count,
            zip_start,
            local_area_end,
            entries_off,
            hash_off,
            dir_buckets_off,
            dir_ordinals_off,
            crc_words_off,
            strings_off,
            strings_len,
            max_name_len,
            max_uncompressed_size,
        })
    }

    #[inline]
    pub(crate) fn checksum(&self) -> u32 {
        self.checksum
    }

    #[inline]
    pub(crate) fn entry_count(&self) -> usize {
        self.entry_count
    }

    #[inline]
    pub(crate) fn zip_start(&self) -> usize {
        self.zip_start
    }

    #[inline]
    pub(crate) fn local_area_end(&self) -> usize {
        self.local_area_end
    }

    #[inline]
    pub(crate) fn max_name_len(&self) -> u32 {
        self.max_name_len
    }

    #[inline]
    pub(crate) fn max_uncompressed_size(&self) -> u32 {
        self.max_uncompressed_size
    }

    #[inline]
    pub(crate) fn crc_words(&self) -> impl Iterator<Item = u32> + '_ {
        let bytes = &self.backing.as_bytes()
            [self.crc_words_off..self.crc_words_off + self.crc_word_count * 4];
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
    }

    #[inline]
    pub(crate) fn entry(&self, ordinal: usize) -> Option<RawEntry> {
        if ordinal >= self.entry_count {
            return None;
        }
        let bytes = self.backing.as_bytes();
        let base = self.entries_off + ordinal * ENTRY_SIZE;
        let method = match bytes[base + 30] {
            0 => StorageMethod::Stored,
            8 => StorageMethod::Deflate,
            _ => return None,
        };
        Some(RawEntry {
            name_off: le32(bytes, base),
            name_len: le32(bytes, base + 4),
            crc32: le32(bytes, base + 8),
            raw_name_crc32: le32(bytes, base + 12),
            compressed_size: le32(bytes, base + 16),
            uncompressed_size: le32(bytes, base + 20),
            local_offset: le32(bytes, base + 24),
            cd_flags: le16(bytes, base + 28),
            method,
            is_dir: (bytes[base + 31] & 1) != 0,
            data_offset: le64(bytes, base + 32),
        })
    }

    /// Returns canonical entry name slice (without NUL). The underlying arena byte
    /// immediately following the returned slice is guaranteed to be `0u8`.
    #[inline]
    pub(crate) fn string_slice(&self, off: u32, len: u32) -> Option<&[u8]> {
        let start = off as usize;
        let end = start.checked_add(len as usize)?;
        if end >= self.strings_len {
            return None;
        }
        let arena = &self.backing.as_bytes()[self.strings_off..self.strings_off + self.strings_len];
        if arena[end] != 0 {
            return None;
        }
        Some(&arena[start..end])
    }

    #[inline]
    pub(crate) fn entry_name(&self, raw: &RawEntry) -> Option<&[u8]> {
        self.string_slice(raw.name_off, raw.name_len)
    }

    /// Lookup a pre-canonicalized path with its precomputed FNV-1a 64-bit hash.
    #[inline]
    pub(crate) fn lookup_canonical_hashed(&self, canonical: &[u8], hash: u64) -> Option<usize> {
        if self.hash_cap == 0 {
            return None;
        }
        let bytes = self.backing.as_bytes();
        let mask = self.hash_cap - 1;
        let mut idx = (hash as usize) & mask;
        let target_len = u32::try_from(canonical.len()).ok()?;
        for _ in 0..self.hash_cap {
            let base = self.hash_off + idx * HASH_SLOT_SIZE;
            let ordinal = le32(bytes, base + 8);
            if ordinal == EMPTY_ORDINAL {
                return None;
            }
            if le64(bytes, base) == hash && le32(bytes, base + 12) == target_len {
                let ord = ordinal as usize;
                if let Some(raw) = self.entry(ord)
                    && self.entry_name(&raw) == Some(canonical)
                {
                    return Some(ord);
                }
            }
            idx = (idx + 1) & mask;
        }
        None
    }

    #[inline]
    fn dir_bucket(&self, idx: usize) -> DirBucket {
        let bytes = self.backing.as_bytes();
        let base = self.dir_buckets_off + idx * DIR_BUCKET_SIZE;
        DirBucket {
            dir_off: le32(bytes, base),
            dir_len: le32(bytes, base + 4),
            first_ordinal: le32(bytes, base + 8),
            count: le32(bytes, base + 12),
        }
    }

    #[inline]
    fn dir_bucket_name(&self, idx: usize) -> &[u8] {
        let b = self.dir_bucket(idx);
        self.string_slice(b.dir_off, b.dir_len).unwrap_or(b"")
    }

    #[inline]
    pub(crate) fn dir_ordinal(&self, pos: usize) -> Option<usize> {
        if pos >= self.entry_count {
            return None;
        }
        let bytes = self.backing.as_bytes();
        let ord = le32(bytes, self.dir_ordinals_off + pos * 4) as usize;
        (ord < self.entry_count).then_some(ord)
    }

    /// Locate matching directory bucket indices in O(log D) using binary search.
    pub(crate) fn dir_entries_for_canonical(
        &self,
        dir: &[u8],
        allow_subdirs: bool,
    ) -> DirEntries<'_> {
        if self.dir_bucket_count == 0 {
            return DirEntries::empty(self);
        }
        if dir.is_empty() {
            if allow_subdirs {
                return DirEntries::new(self, None, 0..self.dir_bucket_count);
            }
            let exact = (self.dir_bucket_name(0).is_empty()).then_some(0);
            return DirEntries::new(self, exact, 0..0);
        }

        // Binary search exact match for `dir`.
        let mut lo = 0usize;
        let mut hi = self.dir_bucket_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.dir_bucket_name(mid) < dir {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let exact = (lo < self.dir_bucket_count && self.dir_bucket_name(lo) == dir).then_some(lo);

        if !allow_subdirs {
            return DirEntries::new(self, exact, 0..0);
        }

        // Binary search contiguous range of buckets starting with `dir + "/"`.
        let mut sub_lo = lo;
        let mut sub_hi = self.dir_bucket_count;
        while sub_lo < sub_hi {
            let mid = sub_lo + (sub_hi - sub_lo) / 2;
            if cmp_dir_with_slash(self.dir_bucket_name(mid), dir) == Ordering::Less {
                sub_lo = mid + 1;
            } else {
                sub_hi = mid;
            }
        }
        let mut sub_end = sub_lo;
        while sub_end < self.dir_bucket_count {
            let name = self.dir_bucket_name(sub_end);
            if name.len() > dir.len() && name.starts_with(dir) && name[dir.len()] == b'/' {
                sub_end += 1;
            } else {
                break;
            }
        }

        DirEntries::new(self, exact, sub_lo..sub_end)
    }
}

#[inline]
fn cmp_dir_with_slash(bucket: &[u8], dir: &[u8]) -> Ordering {
    let min_len = bucket.len().min(dir.len());
    match bucket[..min_len].cmp(&dir[..min_len]) {
        Ordering::Equal => {
            if bucket.len() <= dir.len() {
                Ordering::Less
            } else {
                bucket[dir.len()].cmp(&b'/')
            }
        }
        other => other,
    }
}

/// Zero-allocation iterator over matching entry ordinals in sorted `PakIdxDirBucket`s.
pub struct DirEntries<'a> {
    index: &'a PakIndex,
    exact: Option<usize>,
    sub_range: Range<usize>,
    cur_pos: usize,
    cur_end: usize,
}

impl<'a> DirEntries<'a> {
    fn empty(index: &'a PakIndex) -> Self {
        Self {
            index,
            exact: None,
            sub_range: 0..0,
            cur_pos: 0,
            cur_end: 0,
        }
    }

    fn new(index: &'a PakIndex, exact: Option<usize>, sub_range: Range<usize>) -> Self {
        let mut iter = Self {
            index,
            exact,
            sub_range,
            cur_pos: 0,
            cur_end: 0,
        };
        iter.advance_bucket();
        iter
    }

    /// Total number of matching entries across all selected buckets.
    pub fn total_entries(&self) -> usize {
        let mut total = self.cur_end.saturating_sub(self.cur_pos);
        if let Some(b_idx) = self.exact {
            total += self.index.dir_bucket(b_idx).count as usize;
        }
        for b_idx in self.sub_range.clone() {
            total += self.index.dir_bucket(b_idx).count as usize;
        }
        total
    }

    fn advance_bucket(&mut self) -> bool {
        let next_bucket = if let Some(b_idx) = self.exact.take() {
            Some(b_idx)
        } else if self.sub_range.start < self.sub_range.end {
            let b_idx = self.sub_range.start;
            self.sub_range.start += 1;
            Some(b_idx)
        } else {
            None
        };
        if let Some(b_idx) = next_bucket {
            let bucket = self.index.dir_bucket(b_idx);
            let start = bucket.first_ordinal as usize;
            let end = start
                .saturating_add(bucket.count as usize)
                .min(self.index.entry_count);
            self.cur_pos = start;
            self.cur_end = end;
            true
        } else {
            self.cur_pos = 0;
            self.cur_end = 0;
            false
        }
    }
}

impl Iterator for DirEntries<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.cur_pos < self.cur_end {
                let pos = self.cur_pos;
                self.cur_pos += 1;
                if let Some(ord) = self.index.dir_ordinal(pos) {
                    return Some(ord);
                }
                continue;
            }
            if !self.advance_bucket() {
                return None;
            }
        }
    }
}

/// Atomically persist `.pakidx` bytes via `<file>.tmp.<pid>.<seq>` -> `rename`.
/// Best-effort: I/O failures never fail archive mounting.
pub(crate) fn persist_atomic(idx_path: &Path, data: &[u8]) {
    let Some(parent) = idx_path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let seq = TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let pid = std::process::id();
    let Some(file_name) = idx_path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let tmp_path = parent.join(format!("{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(data)?;
        f.flush()?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return;
    }

    if fs::rename(&tmp_path, idx_path).is_err() {
        #[cfg(windows)]
        {
            let _ = fs::remove_file(idx_path);
            if fs::rename(&tmp_path, idx_path).is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = fs::remove_file(&tmp_path);
        }
    }
}
