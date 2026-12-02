//! Memory-mapped OpenMoHAA PK3 archives and seekable entry readers.
//!
//! Supports single-disk ZIP32 archives with Stored and Deflate entries.

mod md4;
mod reader;
mod zip;

use std::{fs::File, io, mem::MaybeUninit, ops::Range, path::Path, sync::Arc};

use hashbrown::HashMap;
use memmap2::Mmap;

pub use reader::MohaaReader;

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
    data: Range<usize>,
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
        self.data.len()
    }

    pub fn crc32(&self) -> u32 {
        self.crc32
    }

    pub fn is_dir(&self) -> bool {
        self.name.ends_with(b"/")
    }
}

pub struct MohaaPak {
    mmap: Mmap,
    entries: Vec<Entry>,
    names: HashMap<Arc<[u8]>, usize>,
    checksum: u32,
}

impl MohaaPak {
    /// Mount a PK3 as a read-only memory map.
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
    pub fn from_mmap(mmap: Mmap) -> io::Result<Self> {
        let (directory, count, zip_start) = zip::central_directory(&mmap)?;
        let mut entries = Vec::with_capacity(count);
        let mut names = HashMap::with_capacity(count);
        let local_area = &mmap[zip_start..directory.start];
        let mut records = &mmap[directory];
        for ordinal in 0..count {
            let (mut entry, remaining) = zip::entry(records, local_area)?;
            entry.data.start += zip_start;
            entry.data.end += zip_start;
            names.insert(Arc::clone(&entry.name), ordinal);
            entries.push(entry);
            records = remaining;
        }
        if !records.is_empty() {
            return Err(invalid(
                "unexpected data after PK3 central directory entries",
            ));
        }
        let checksum = md4::block_checksum(crc_words(&entries));
        Ok(Self {
            mmap,
            entries,
            names,
            checksum,
        })
    }

    /// All central-directory records in on-disk order, including directories.
    /// Indices in this slice are the ordinals used by the reader methods.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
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
        let ordinal = if path.iter().all(|&byte| canonical_byte(byte) == byte) {
            self.names.get(path)
        } else if path.len() <= 256 {
            let mut buf = [0; 256];
            for (out, &byte) in buf.iter_mut().zip(path) {
                *out = canonical_byte(byte);
            }
            self.names.get(&buf[..path.len()])
        } else {
            let canonical: Vec<u8> = path.iter().copied().map(canonical_byte).collect();
            self.names.get(canonical.as_slice())
        };
        ordinal.copied()
    }

    pub fn checksum(&self) -> u32 {
        self.checksum
    }

    pub fn pure_checksum(&self, feed: u32) -> u32 {
        md4::block_checksum(std::iter::once(feed).chain(crc_words(&self.entries)))
    }

    pub fn reader(&self, ordinal: usize) -> io::Result<MohaaReader<'_>> {
        let (entry, data) = self.entry_data(ordinal)?;
        Ok(MohaaReader::new(entry, data))
    }

    /// Read and CRC-check an entire entry.
    pub fn read_entry_all(&self, ordinal: usize) -> io::Result<Vec<u8>> {
        let (entry, data) = self.entry_data(ordinal)?;
        reader::read_all(entry, data, &mut None)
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
                    let (entry, data) = self.entry_data(i)?;
                    reader::read_all(entry, data, &mut inflater)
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
        let (entry, data) = self.entry_data(ordinal)?;
        reader::read_into(entry, data, output)
    }

    fn entry_data(&self, ordinal: usize) -> io::Result<(&Entry, &[u8])> {
        let entry = self.entries.get(ordinal).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "PK3 entry ordinal out of range")
        })?;
        Ok((entry, &self.mmap[entry.data.clone()]))
    }
}

fn canonical_byte(byte: u8) -> u8 {
    match byte {
        b':' | b'\\' => b'/',
        other => other.to_ascii_lowercase(),
    }
}

fn crc_words(entries: &[Entry]) -> impl Iterator<Item = u32> + '_ {
    entries
        .iter()
        .filter(|entry| entry.size != 0)
        .map(|entry| entry.crc32)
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
        let entry = pak.entries().get(ordinal).ok_or(io::ErrorKind::NotFound)?;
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
