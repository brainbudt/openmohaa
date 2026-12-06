//! Memory-mapped OpenMoHAA PK3 archives and seekable entry readers.
//!
//! Supports single-disk ZIP32 archives with Stored and Deflate entries.

mod index;
mod md4;
mod reader;
mod zip;

use std::{
    fs::File,
    io,
    mem::MaybeUninit,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering},
    },
};

use memmap2::Mmap;

pub use index::{DirEntries, FNV1A64_OFFSET, FNV1A64_PRIME, fnv1a64};
pub use reader::MohaaReader;

use index::{BuildMeta, PakIndex, UNRESOLVED_DATA_OFFSET};
use reader::EntrySpec;

/// Error type returned by PK3 archive operations.
pub type PakError = io::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageMethod {
    Stored,
    Deflate,
}

/// Metadata for one central-directory record.
#[derive(Debug)]
pub struct Entry {
    name: Arc<[u8]>,
    method: StorageMethod,
    size: usize,
    crc32: u32,
    compressed_size: usize,
}

impl Entry {
    /// Lowercase archive name with path separators folded to `/`.
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn method(&self) -> StorageMethod {
        self.method
    }

    pub fn uncompressed_size(&self) -> usize {
        self.size
    }

    pub fn compressed_size(&self) -> usize {
        self.compressed_size
    }

    pub fn crc32(&self) -> u32 {
        self.crc32
    }

    pub fn is_dir(&self) -> bool {
        self.name.ends_with(b"/")
    }
}

/// Zero-copy borrowed metadata for one central-directory record.
#[derive(Clone, Copy, Debug)]
pub struct EntryRef<'a> {
    name: &'a [u8],
    method: StorageMethod,
    size: usize,
    compressed_size: usize,
    crc32: u32,
    is_dir: bool,
}

impl<'a> EntryRef<'a> {
    /// Lowercase archive name with path separators folded to `/`.
    /// The underlying arena byte immediately after this slice is NUL (`0`).
    #[inline]
    pub fn name(&self) -> &'a [u8] {
        self.name
    }

    #[inline]
    pub fn method(&self) -> StorageMethod {
        self.method
    }

    #[inline]
    pub fn uncompressed_size(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn compressed_size(&self) -> usize {
        self.compressed_size
    }

    #[inline]
    pub fn crc32(&self) -> u32 {
        self.crc32
    }

    #[inline]
    pub fn is_dir(&self) -> bool {
        self.is_dir
    }
}

pub struct MohaaPak {
    mmap: Mmap,
    index: PakIndex,
    resolved_offsets: OnceLock<Box<[AtomicU64]>>,
    legacy_entries: OnceLock<Vec<Entry>>,
}

impl MohaaPak {
    /// Mount a PK3 as a read-only memory map with strict upfront local-header validation.
    ///
    /// # Safety
    ///
    /// The underlying file must not be modified or truncated by any process
    /// for the lifetime of the archive and its readers.
    pub unsafe fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = File::open(path)?;
        // SAFETY: The caller guarantees that the underlying file stays immutable.
        Self::from_mmap(unsafe { Mmap::map(&file)? })
    }

    /// Mount a map whose backing has already been made safe to read.
    ///
    /// Validates EOCD, central directory, and every local file header at mount.
    pub fn from_mmap(mmap: Mmap) -> io::Result<Self> {
        let (directory, count, zip_start) = zip::central_directory(&mmap)?;
        let local_area = &mmap[zip_start..directory.start];
        let mut records = &mmap[directory.clone()];
        let mut parsed = Vec::with_capacity(count);
        for _ in 0..count {
            let (ce, remaining) = zip::entry_central(records, local_area.len())?;
            let data_range = zip::validate_local_header_strict(local_area, &ce)?;
            let abs_start = (zip_start + data_range.start) as u64;
            parsed.push((ce, abs_start));
            records = remaining;
        }
        if !records.is_empty() {
            return Err(invalid(
                "unexpected data after PK3 central directory entries",
            ));
        }
        let meta = BuildMeta {
            pak_size: mmap.len() as u64,
            mtime_sec: 0,
            mtime_nsec: 0,
            zip_start,
            local_area_end: directory.start,
            canon_path: b"",
        };
        let (index, _) = PakIndex::build_from_central(&meta, &parsed)?;
        Ok(Self {
            mmap,
            index,
            resolved_offsets: OnceLock::new(),
            legacy_entries: OnceLock::new(),
        })
    }

    /// Mount a PK3 using a persistent mmap'd `.pakidx` binary cache and lazy
    /// per-entry local-header validation.
    ///
    /// On cache hit: zero ZIP parsing, zero local-header page faults, and zero
    /// per-entry heap allocations. On cache miss: parses only EOCD + Central
    /// Directory sequentially and atomically writes the `.pakidx` cache file.
    pub fn open_indexed(path: &Path, cache_dir: Option<&Path>) -> Result<Self, PakError> {
        let file = File::open(path)?;
        let file_meta = file.metadata()?;
        let pak_size = file_meta.len();
        if pak_size < 22 {
            return Err(invalid("truncated PK3"));
        }
        let (mtime_sec, mtime_nsec) = index::mtime_sec_nsec(&file_meta);

        // SAFETY: PK3 archives are immutable game data for the lifetime of the handle.
        let mmap = unsafe { Mmap::map(&file)? };
        let actual_size = mmap.len() as u64;

        let cache_info = cache_dir.map(|dir| {
            let (_, canon_bytes) = index::canonical_path_bytes(path);
            let idx_path = index::cache_file_path(dir, &canon_bytes);
            (canon_bytes, idx_path)
        });

        if let Some((ref canon_bytes, ref idx_path)) = cache_info
            && let Some(index) =
                PakIndex::try_load_cached(idx_path, actual_size, mtime_sec, mtime_nsec, canon_bytes)
        {
            return Ok(Self {
                mmap,
                index,
                resolved_offsets: OnceLock::new(),
                legacy_entries: OnceLock::new(),
            });
        }

        // Cache miss: parse ONLY EOCD + Central Directory sequentially.
        let (directory, count, zip_start) = zip::central_directory(&mmap)?;
        let local_area_len = directory.start - zip_start;
        let mut records = &mmap[directory.clone()];
        let mut parsed = Vec::with_capacity(count);
        for _ in 0..count {
            let (ce, remaining) = zip::entry_central(records, local_area_len)?;
            parsed.push((ce, UNRESOLVED_DATA_OFFSET));
            records = remaining;
        }
        if !records.is_empty() {
            return Err(invalid(
                "unexpected data after PK3 central directory entries",
            ));
        }

        let canon_slice = cache_info
            .as_ref()
            .map(|(b, _)| b.as_slice())
            .unwrap_or(b"");
        let meta = BuildMeta {
            pak_size: actual_size,
            mtime_sec,
            mtime_nsec,
            zip_start,
            local_area_end: directory.start,
            canon_path: canon_slice,
        };
        let (index, raw_bytes) = PakIndex::build_from_central(&meta, &parsed)?;

        if let Some((_, ref idx_path)) = cache_info {
            index::persist_atomic(idx_path, &raw_bytes);
        }

        Ok(Self {
            mmap,
            index,
            resolved_offsets: OnceLock::new(),
            legacy_entries: OnceLock::new(),
        })
    }

    /// Mount multiple PK3 archives in parallel using scoped worker threads.
    /// Output order matches `paths` order.
    pub fn open_indexed_batch(
        paths: &[&Path],
        cache_dir: Option<&Path>,
    ) -> Vec<Result<Self, PakError>> {
        if paths.is_empty() {
            return Vec::new();
        }
        if paths.len() == 1 {
            return vec![Self::open_indexed(paths[0], cache_dir)];
        }
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(paths.len());
        if workers <= 1 {
            return paths
                .iter()
                .map(|&p| Self::open_indexed(p, cache_dir))
                .collect();
        }
        let next = AtomicUsize::new(0);
        let mut slots: Vec<Option<Result<Self, PakError>>> =
            (0..paths.len()).map(|_| None).collect();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let next = &next;
                    scope.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let i = next.fetch_add(1, AtomicOrdering::Relaxed);
                            if i >= paths.len() {
                                break;
                            }
                            local.push((i, Self::open_indexed(paths[i], cache_dir)));
                        }
                        local
                    })
                })
                .collect();
            for handle in handles {
                for (i, res) in handle.join().unwrap() {
                    slots[i] = Some(res);
                }
            }
        });
        slots.into_iter().map(Option::unwrap).collect()
    }

    /// Compute the deterministic `.pakidx` cache file path for `path` under `cache_dir`.
    pub fn cache_index_path(path: &Path, cache_dir: &Path) -> PathBuf {
        let (_, canon_bytes) = index::canonical_path_bytes(path);
        index::cache_file_path(cache_dir, &canon_bytes)
    }

    /// Returns true if this archive was mounted directly from a validated mmap `.pakidx` cache hit.
    pub fn loaded_from_cache(&self) -> bool {
        self.index.loaded_from_cache()
    }

    /// Total number of central-directory records (including directories).
    #[inline]
    pub fn entry_count(&self) -> usize {
        self.index.entry_count()
    }

    /// Maximum canonical entry name length in bytes across all entries.
    #[inline]
    pub fn max_name_len(&self) -> usize {
        self.index.max_name_len() as usize
    }

    /// Maximum uncompressed entry size in bytes across all entries.
    #[inline]
    pub fn max_uncompressed_size(&self) -> usize {
        self.index.max_uncompressed_size() as usize
    }

    /// Zero-copy borrowed metadata for one entry by ordinal.
    #[inline]
    pub fn entry(&self, ordinal: usize) -> Option<EntryRef<'_>> {
        let raw = self.index.entry(ordinal)?;
        let name = self.index.entry_name(&raw)?;
        Some(EntryRef {
            name,
            method: raw.method,
            size: raw.uncompressed_size as usize,
            compressed_size: raw.compressed_size as usize,
            crc32: raw.crc32,
            is_dir: raw.is_dir,
        })
    }

    /// All central-directory records in on-disk order, including directories.
    /// Indices in this slice are the ordinals used by the reader methods.
    ///
    /// Lazily materialized on first call; hot paths should prefer `entry_count()` / `entry()`.
    pub fn entries(&self) -> &[Entry] {
        self.legacy_entries.get_or_init(|| {
            let count = self.index.entry_count();
            let mut out = Vec::with_capacity(count);
            for ordinal in 0..count {
                if let Some(e) = self.entry(ordinal) {
                    out.push(Entry {
                        name: Arc::from(e.name),
                        method: e.method,
                        size: e.size,
                        crc32: e.crc32,
                        compressed_size: e.compressed_size,
                    });
                }
            }
            out
        })
    }

    /// Find the last record with this qpath. The caller's search-path order
    /// determines precedence between separate PK3s.
    pub fn lookup(&self, path: impl AsRef<[u8]>) -> Option<usize> {
        let path = path.as_ref();
        let path = match path {
            [b'/' | b'\\', rest @ ..] => rest,
            _ => path,
        };
        if path.contains(&0) || path.windows(2).any(|w| matches!(w, b".." | b"::")) {
            return None;
        }
        if path.iter().all(|&byte| canonical_byte(byte) == byte) {
            let hash = fnv1a64(path);
            self.index.lookup_canonical_hashed(path, hash)
        } else if path.len() <= 256 {
            let mut buf = [0u8; 256];
            for (out, &byte) in buf.iter_mut().zip(path) {
                *out = canonical_byte(byte);
            }
            let slice = &buf[..path.len()];
            self.index.lookup_canonical_hashed(slice, fnv1a64(slice))
        } else {
            let canonical: Vec<u8> = path.iter().copied().map(canonical_byte).collect();
            self.index
                .lookup_canonical_hashed(&canonical, fnv1a64(&canonical))
        }
    }

    /// Lookup a caller-canonicalized qpath (lowercase, `/` separators, no leading `/`,
    /// no `..` / `::` / NUL) with its precomputed FNV-1a 64-bit hash.
    #[inline]
    pub fn lookup_canonical_hashed(&self, canonical: &[u8], hash: u64) -> Option<usize> {
        self.index.lookup_canonical_hashed(canonical, hash)
    }

    /// Iterate matching entry ordinals under `dir` in O(log D + K) using the sorted
    /// `PakIdxDirBucket` table. Leading/trailing slashes are trimmed and case/separators
    /// are canonicalized.
    pub fn dir_entries(&self, dir: &str, allow_subdirs: bool) -> DirEntries<'_> {
        self.dir_entries_bytes(dir.as_bytes(), allow_subdirs)
    }

    /// Byte-slice variant of `dir_entries`.
    pub fn dir_entries_bytes(&self, dir: &[u8], allow_subdirs: bool) -> DirEntries<'_> {
        let mut trimmed = dir;
        while let [b'/' | b'\\', rest @ ..] = trimmed {
            trimmed = rest;
        }
        while let [rest @ .., b'/' | b'\\'] = trimmed {
            trimmed = rest;
        }
        if trimmed.iter().all(|&b| canonical_byte(b) == b) {
            self.index.dir_entries_for_canonical(trimmed, allow_subdirs)
        } else if trimmed.len() <= 256 {
            let mut buf = [0u8; 256];
            for (out, &b) in buf.iter_mut().zip(trimmed) {
                *out = canonical_byte(b);
            }
            self.index
                .dir_entries_for_canonical(&buf[..trimmed.len()], allow_subdirs)
        } else {
            let canonical: Vec<u8> = trimmed.iter().copied().map(canonical_byte).collect();
            self.index
                .dir_entries_for_canonical(&canonical, allow_subdirs)
        }
    }

    #[inline]
    pub fn checksum(&self) -> u32 {
        self.index.checksum()
    }

    /// Compute the pure-server checksum for `feed` directly over pre-cached `crc_words`.
    pub fn pure_checksum(&self, feed: u32) -> u32 {
        md4::block_checksum(std::iter::once(feed).chain(self.index.crc_words()))
    }

    pub fn reader(&self, ordinal: usize) -> io::Result<MohaaReader<'_>> {
        let (spec, data) = self.entry_data(ordinal)?;
        Ok(MohaaReader::new(spec, data))
    }

    /// Read and CRC-check an entire entry.
    pub fn read_entry_all(&self, ordinal: usize) -> io::Result<Vec<u8>> {
        let (spec, data) = self.entry_data(ordinal)?;
        reader::read_all(spec, data, &mut None)
    }

    /// Decode independent entries with at most the requested number of workers
    /// and the available hardware parallelism. Zero selects one worker. Each
    /// result (including individual errors) corresponds to its input ordinal.
    pub fn read_entries_parallel(
        &self,
        ordinals: &[usize],
        max_workers: usize,
    ) -> Vec<io::Result<Vec<u8>>> {
        if ordinals.is_empty() {
            return Vec::new();
        }
        let workers = max_workers
            .max(1)
            .min(std::thread::available_parallelism().map_or(1, usize::from))
            .min(ordinals.len());
        let decode = |chunk: &[usize]| {
            let mut inflater = None;
            chunk
                .iter()
                .map(|&i| {
                    let (spec, data) = self.entry_data(i)?;
                    reader::read_all(spec, data, &mut inflater)
                })
                .collect::<Vec<_>>()
        };
        if workers == 1 {
            return decode(ordinals);
        }
        std::thread::scope(|scope| {
            let jobs: Vec<_> = ordinals
                .chunks(ordinals.len().div_ceil(workers))
                .map(|chunk| scope.spawn(move || decode(chunk)))
                .collect();
            jobs.into_iter()
                .flat_map(|job| job.join().unwrap())
                .collect()
        })
    }

    /// Read and CRC-check an entire entry directly into an exactly sized buffer.
    pub fn read_entry_into(&self, ordinal: usize, output: &mut [u8]) -> io::Result<()> {
        self.read_entry_uninit(ordinal, reader::output_slots(output))
    }

    /// On success the entire exactly sized output is initialized and CRC-verified.
    pub fn read_entry_uninit(
        &self,
        ordinal: usize,
        output: &mut [MaybeUninit<u8>],
    ) -> io::Result<()> {
        let (spec, data) = self.entry_data(ordinal)?;
        reader::read_into(spec, data, output)
    }

    fn entry_data(&self, ordinal: usize) -> io::Result<(EntrySpec, &[u8])> {
        let raw = self.index.entry(ordinal).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "PK3 entry ordinal out of range")
        })?;
        let spec = EntrySpec {
            method: raw.method,
            size: raw.uncompressed_size as usize,
            crc32: raw.crc32,
        };
        let compressed_size = raw.compressed_size as usize;
        let abs_start = if raw.data_offset != UNRESOLVED_DATA_OFFSET {
            raw.data_offset as usize
        } else {
            let offsets = self.resolved_offsets.get_or_init(|| {
                (0..self.index.entry_count())
                    .map(|_| AtomicU64::new(UNRESOLVED_DATA_OFFSET))
                    .collect()
            });
            let cached = offsets[ordinal].load(AtomicOrdering::Acquire);
            if cached != UNRESOLVED_DATA_OFFSET {
                cached as usize
            } else {
                let zip_start = self.index.zip_start();
                let local_area_end = self.index.local_area_end();
                let local_area = self
                    .mmap
                    .get(zip_start..local_area_end)
                    .ok_or_else(|| invalid("invalid PK3 local area range"))?;
                let canon_name = self
                    .index
                    .entry_name(&raw)
                    .ok_or_else(|| invalid("invalid PK3 entry name"))?;
                let range = zip::validate_local_header_lazy(
                    local_area,
                    raw.local_offset as usize,
                    raw.cd_flags,
                    raw.method,
                    raw.crc32,
                    raw.compressed_size,
                    raw.uncompressed_size,
                    canon_name,
                    raw.raw_name_crc32,
                )?;
                let resolved = zip_start
                    .checked_add(range.start)
                    .ok_or_else(|| invalid("invalid PK3 entry data range"))?;
                offsets[ordinal].store(resolved as u64, AtomicOrdering::Release);
                resolved
            }
        };
        let abs_end = abs_start
            .checked_add(compressed_size)
            .filter(|&end| end <= self.mmap.len())
            .ok_or_else(|| invalid("invalid PK3 entry data range"))?;
        Ok((spec, &self.mmap[abs_start..abs_end]))
    }
}

pub(crate) fn canonical_byte(byte: u8) -> u8 {
    match byte {
        b':' | b'\\' => b'/',
        other => other.to_ascii_lowercase(),
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// One load-scoped handoff from collision to rendering. A weak archive identity
/// distinguishes remounts and identical qpaths at different search priorities.
#[derive(Default)]
pub struct BspCache(std::sync::Mutex<CacheState>);

#[derive(Default)]
struct CacheState {
    generation: u64,
    slot: Option<CachedBsp>,
}

struct CachedBsp {
    pak: std::sync::Weak<MohaaPak>,
    ordinal: usize,
    bytes: Arc<[u8]>,
}

impl BspCache {
    pub const fn new() -> Self {
        Self(std::sync::Mutex::new(CacheState {
            generation: 0,
            slot: None,
        }))
    }

    /// Only CRC-verified deflated BSPs are retained.
    pub fn load(&self, pak: &Arc<MohaaPak>, ordinal: usize, output: &mut [u8]) -> io::Result<()> {
        self.load_uninit(pak, ordinal, reader::output_slots(output))
    }

    /// Same cache handoff for uninitialized caller-owned output.
    pub fn load_uninit(
        &self,
        pak: &Arc<MohaaPak>,
        ordinal: usize,
        output: &mut [MaybeUninit<u8>],
    ) -> io::Result<()> {
        let entry = pak.entry(ordinal).ok_or(io::ErrorKind::NotFound)?;
        if entry.method() != StorageMethod::Deflate || !entry.name().ends_with(b".bsp") {
            return pak.read_entry_uninit(ordinal, output);
        }
        if entry.uncompressed_size() != output.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (generation, shared) = {
            let state = self.0.lock().unwrap_or_else(|err| err.into_inner());
            let hit = state.slot.as_ref().filter(|s| s.matches(pak, ordinal));
            (state.generation, hit.map(|s| Arc::clone(&s.bytes)))
        };
        if let Some(bytes) = shared {
            output.write_copy_of_slice(&bytes);
            return Ok(());
        }

        pak.read_entry_uninit(ordinal, output)?;
        // A successful read initialized the complete slice and verified its CRC.
        let bytes = Arc::from(unsafe { output.assume_init_ref() });
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if state.generation == generation {
            state.slot = Some(CachedBsp {
                pak: Arc::downgrade(pak),
                ordinal,
                bytes,
            });
        }
        Ok(())
    }

    pub fn take(&self, pak: &Arc<MohaaPak>, ordinal: usize) -> Option<Arc<[u8]>> {
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        state
            .slot
            .take_if(|s| s.matches(pak, ordinal))
            .map(|s| s.bytes)
    }

    pub fn clear(&self) {
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.slot = None;
    }
}

impl CachedBsp {
    fn matches(&self, pak: &Arc<MohaaPak>, ordinal: usize) -> bool {
        self.ordinal == ordinal && self.pak.as_ptr() == Arc::as_ptr(pak)
    }
}
