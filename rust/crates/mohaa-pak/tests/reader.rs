use std::io::{self, Read, Seek, SeekFrom, Write};

use flate2::{Compression, write::DeflateEncoder};
use memmap2::MmapMut;
use mohaa_pak::{MohaaPak, StorageMethod};

struct File<'a> {
    name: &'a [u8],
    plain: &'a [u8],
    method: u16,
    descriptor: bool,
    corrupt_crc: bool,
    truncate_deflate: bool,
}

fn stored<'a>(name: &'a [u8], plain: &'a [u8]) -> File<'a> {
    File {
        name,
        plain,
        method: 0,
        descriptor: false,
        corrupt_crc: false,
        truncate_deflate: false,
    }
}

fn deflated<'a>(name: &'a [u8], plain: &'a [u8]) -> File<'a> {
    File {
        method: 8,
        ..stored(name, plain)
    }
}

fn words16(buf: &mut Vec<u8>, words: &[u16]) {
    for word in words {
        buf.extend(word.to_le_bytes());
    }
}

fn words32(buf: &mut Vec<u8>, words: &[u32]) {
    for word in words {
        buf.extend(word.to_le_bytes());
    }
}

fn zip(files: &[File<'_>], comment: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    let mut directory = Vec::new();
    for f in files {
        let crc = crc32fast::hash(f.plain) ^ u32::from(f.corrupt_crc);
        let packed = if f.method == 8 {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(f.plain).unwrap();
            let mut packed = encoder.finish().unwrap();
            if f.truncate_deflate {
                packed.pop();
            }
            packed
        } else {
            f.plain.to_vec()
        };
        let start = data.len() as u32;
        let flags = if f.descriptor { 8 } else { 0 };
        let sizes = [crc, packed.len() as u32, f.plain.len() as u32];
        let name_len = f.name.len() as u16;

        data.extend(b"PK\x03\x04");
        words16(&mut data, &[20, flags, f.method, 0, 0]);
        words32(&mut data, if f.descriptor { &[0; 3] } else { &sizes });
        words16(&mut data, &[name_len, 4]);
        data.extend(f.name);
        data.extend([0xfe, 0xfe, 0, 0]); // Empty extra field.
        data.extend(packed);
        if f.descriptor {
            data.extend(b"PK\x07\x08");
            words32(&mut data, &sizes);
        }

        directory.extend(b"PK\x01\x02");
        words16(&mut directory, &[20, 20, flags, f.method, 0, 0]);
        words32(&mut directory, &sizes);
        words16(&mut directory, &[name_len, 0, 1, 0, 0]);
        words32(&mut directory, &[0, start]);
        directory.extend(f.name);
        directory.push(b'!');
    }

    let cd_offset = data.len() as u32;
    let cd_size = directory.len() as u32;
    let count = files.len() as u16;
    data.extend(directory);
    data.extend(b"PK\x05\x06");
    words16(&mut data, &[0, 0, count, count]);
    words32(&mut data, &[cd_size, cd_offset]);
    words16(&mut data, &[comment.len() as u16]);
    data.extend(comment);
    data
}

fn mount(bytes: &[u8]) -> io::Result<MohaaPak> {
    let mut mmap = MmapMut::map_anon(bytes.len())?;
    mmap.copy_from_slice(bytes);
    MohaaPak::from_mmap(mmap.make_read_only()?)
}

#[test]
fn canonical_lookup_uses_last_entry_and_preserves_central_ordinals() {
    let mut data = b"prefix".to_vec();
    data.extend(zip(
        &[
            stored(b"MAPS\\Test.BSP", b"old"),
            stored(b"maps/", b""),
            stored(b"maps:TEST.bsp", b"new"),
            stored(b"maps/\xe9", b"raw"),
        ],
        b"comment containing PK\x05\x06 and trailing bytes",
    ));
    let pak = mount(&data).unwrap();
    assert_eq!(pak.entries().len(), 4);
    assert_eq!(pak.entries()[0].name(), b"maps/test.bsp");
    assert!(pak.entries()[1].is_dir());
    assert_eq!(pak.entries()[2].method(), StorageMethod::Stored);
    assert_eq!(pak.lookup("/MAPS\\Test.BSP"), Some(2));
    assert_eq!(pak.lookup("\\MaPs:Test.BSP"), Some(2));
    assert_eq!(pak.lookup(b"maps/\xe9"), Some(3));
    assert_eq!(pak.lookup("//maps/test.bsp"), None);
    assert_eq!(pak.lookup(":maps/test.bsp"), None);
    assert_eq!(pak.lookup("maps::test.bsp"), None);
    assert_eq!(pak.read_entry_all(0).unwrap(), b"old");
    assert_eq!(pak.read_entry_all(2).unwrap(), b"new");
    assert_eq!(pak.read_entry_all(1).unwrap(), b"");
    assert_eq!(
        pak.read_entry_all(4).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn stored_and_deflated_readers_obey_seek_and_eof() {
    let plain: Vec<u8> = (0..500_000u32)
        .map(|i| (i ^ (i >> 8) ^ (i >> 17)) as u8)
        .collect();
    let pak = mount(&zip(
        &[
            stored(b"raw", &plain),
            File {
                descriptor: true,
                ..deflated(b"deflate", &plain)
            },
            deflated(b"empty", b""),
        ],
        b"",
    ))
    .unwrap();

    for ordinal in 0..2 {
        let mut reader = pak.reader(ordinal).unwrap();
        let mut buf = [0; 37];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(buf, plain[..37]);
        assert_eq!(reader.seek(SeekFrom::Current(150_000)).unwrap(), 150_037);
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(buf, plain[150_037..150_074]);
        assert_eq!(reader.seek(SeekFrom::Start(128)).unwrap(), 128);
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(buf, plain[128..165]);
        assert_eq!(reader.seek(SeekFrom::End(-2)).unwrap(), 499_998);
        assert_eq!(reader.read(&mut buf).unwrap(), 2);
        assert_eq!(buf[..2], plain[499_998..]);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        assert_eq!(reader.seek(SeekFrom::End(200)).unwrap(), 500_200);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        assert!(reader.seek(SeekFrom::Current(-500_201)).is_err());
        assert_eq!(reader.stream_position().unwrap(), 500_200);
        reader.seek(SeekFrom::Start(0)).unwrap();
        let mut copied = Vec::new();
        reader.read_to_end(&mut copied).unwrap();
        assert_eq!(copied, plain);

        assert_eq!(pak.read_entry_all(ordinal).unwrap(), plain);
        pak.read_entry_into(ordinal, &mut copied).unwrap();
        assert_eq!(copied, plain);
        assert!(pak.read_entry_into(ordinal, &mut buf).is_err());
    }
    assert!(pak.read_entry_all(2).unwrap().is_empty());
    assert_eq!(pak.reader(2).unwrap().read(&mut [0]).unwrap(), 0);
}

#[test]
fn invalid_crc_or_deflate_end_is_reported_by_each_full_read_path() {
    let input = b"compressed data to check".repeat(8000);
    let pak = mount(&zip(
        &[
            File {
                corrupt_crc: true,
                ..stored(b"stored", &input)
            },
            File {
                corrupt_crc: true,
                ..deflated(b"crc", &input)
            },
            File {
                truncate_deflate: true,
                ..deflated(b"truncated", &input)
            },
            File {
                corrupt_crc: true,
                ..deflated(b"empty", b"")
            },
        ],
        b"",
    ))
    .unwrap();

    for ordinal in 0..4 {
        assert_eq!(
            pak.read_entry_all(ordinal).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    for ordinal in 1..4 {
        let mut reader = pak.reader(ordinal).unwrap();
        assert_eq!(
            reader.read_to_end(&mut Vec::new()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            reader.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    let mut reader = pak.reader(1).unwrap();
    reader.seek(SeekFrom::Start(100)).unwrap();
    assert_eq!(
        reader.seek(SeekFrom::Start(1)).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn malformed_directory_and_local_headers_are_rejected_at_mount() {
    let valid = zip(&[stored(b"name", b"abc")], b"");
    let eocd = valid.len() - 22;
    let cd = 30 + 4 + 4 + 3;
    for offset in [
        0,
        8,
        22,
        26,
        28,
        cd,
        cd + 42,
        eocd + 4,
        eocd + 12,
        eocd + 20,
    ] {
        let mut invalid = valid.clone();
        invalid[offset] ^= 0x80;
        assert_eq!(
            mount(&invalid).err().unwrap().kind(),
            io::ErrorKind::InvalidData,
            "offset {offset}"
        );
    }
    for cutoff in [1, 30, valid.len() - 1] {
        assert_eq!(
            mount(&valid[..cutoff]).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
    }
    assert!(mount(&zip(&[], b"")).unwrap().entries().is_empty());
}

#[test]
fn bsp_cache_uses_verified_data_and_mounted_archive_identity() {
    use mohaa_pak::BspCache;
    use std::sync::Arc;
    let archive = zip(
        &[
            deflated(b"map.bsp", b"abc"),
            stored(b"loose.bsp", b"def"),
            File {
                corrupt_crc: true,
                ..deflated(b"bad.bsp", b"bad")
            },
        ],
        b"",
    );
    let pak = Arc::new(mount(&archive).unwrap());
    let other = Arc::new(mount(&archive).unwrap());
    let cache = BspCache::new();
    let mut dst = [0; 3];
    cache.load(&pak, 0, &mut dst).unwrap();
    assert_eq!(&dst, b"abc");
    assert!(cache.take(&other, 0).is_none());
    assert!(cache.take(&pak, 1).is_none());
    assert_eq!(cache.take(&pak, 0).as_deref(), Some(b"abc".as_slice()));
    assert!(cache.take(&pak, 0).is_none());
    cache.load(&pak, 0, &mut dst).unwrap();
    cache.clear();
    assert!(cache.take(&pak, 0).is_none());
    cache.load(&pak, 1, &mut dst).unwrap();
    assert_eq!(&dst, b"def");
    assert!(cache.take(&pak, 1).is_none());
    assert!(cache.load(&pak, 2, &mut dst).is_err());
    assert!(cache.take(&pak, 2).is_none());
}

#[test]
fn concurrent_bsp_consumers_have_one_cache_hit() {
    use std::sync::Arc;
    let archive = zip(&[deflated(b"map.bsp", b"map")], b"");
    let pak = Arc::new(mount(&archive).unwrap());
    let cache = mohaa_pak::BspCache::new();
    cache.load(&pak, 0, &mut [0; 3]).unwrap();
    let hits = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| cache.take(&pak, 0)))
            .collect();
        jobs.into_iter()
            .filter_map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].as_ref(), b"map");
}

#[test]
fn batch_preserves_duplicates_order_and_per_entry_failures() {
    let pak = mount(&zip(
        &[
            deflated(b"a", b"alpha"),
            stored(b"b", b"beta"),
            File {
                corrupt_crc: true,
                ..deflated(b"bad", b"x")
            },
        ],
        b"",
    ))
    .unwrap();
    for limit in [0, 1, 2, usize::MAX] {
        assert!(pak.read_entries_parallel(&[], limit).is_empty());
        let results = pak.read_entries_parallel(&[1, 2, 0, 99, 1], limit);
        assert_eq!(results.len(), 5);
        assert_eq!(results[0].as_deref().unwrap(), b"beta");
        assert_eq!(
            results[1].as_ref().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(results[2].as_deref().unwrap(), b"alpha");
        assert_eq!(
            results[3].as_ref().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(results[4].as_deref().unwrap(), b"beta");
    }
}

#[test]
fn competing_bsp_loads_and_clears_keep_each_output_intact() {
    use std::sync::{Arc, Barrier};
    let pak = Arc::new(
        mount(&zip(
            &[deflated(b"a.bsp", b"aaa"), deflated(b"b.bsp", b"bbb")],
            b"",
        ))
        .unwrap(),
    );
    let cache = mohaa_pak::BspCache::new();
    let barrier = Barrier::new(4);
    std::thread::scope(|scope| {
        for i in 0..4 {
            let (barrier, cache, pak) = (&barrier, &cache, &pak);
            scope.spawn(move || {
                barrier.wait();
                let ordinal = i % 2;
                let expected = if ordinal == 0 { b"aaa" } else { b"bbb" };
                for _ in 0..32 {
                    let mut dst = [0; 3];
                    cache.load(pak, ordinal, &mut dst).unwrap();
                    assert_eq!(&dst, expected);
                    if let Some(hit) = cache.take(pak, ordinal) {
                        cache.clear();
                        assert_eq!(hit.as_ref(), expected);
                    }
                }
            });
        }
    });
}

#[test]
fn backward_seek_from_eof_keeps_unwritten_tail_and_other_reader_position() {
    use std::mem::MaybeUninit;
    let pak = mount(&zip(&[deflated(b"sample", b"abcdef")], b"")).unwrap();
    let mut first = pak.reader(0).unwrap();
    let mut other = pak.reader(0).unwrap();
    other.seek(SeekFrom::Start(2)).unwrap();
    first.seek(SeekFrom::End(2)).unwrap();
    first.seek(SeekFrom::Current(-4)).unwrap();
    let mut out = [MaybeUninit::new(0xa5); 4];
    assert_eq!(first.read_uninit(&mut out).unwrap(), 2);
    // The last two slots contained sentinels before the read.
    assert_eq!(unsafe { out.assume_init_ref() }, &[b'e', b'f', 0xa5, 0xa5]);
    assert_eq!(other.stream_position().unwrap(), 2);
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "mohaa-pak-test-{tag}-{}-{nonce}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn pakidx_round_trip_hits_cache_and_matches_strict_mount() {
    let tmp = TempDir::new("roundtrip");
    let pk3_path = tmp.path.join("pak0.pk3");
    let cache_dir = tmp.path.join("cache");

    let mut data = b"self-extract-prefix".to_vec();
    data.extend(zip(
        &[
            stored(b"default.cfg", b"set r_mode 6\n"),
            stored(b"MAPS\\Test.BSP", b"old bsp bytes"),
            stored(b"maps/", b""),
            File {
                descriptor: true,
                ..deflated(
                    b"maps:TEST.bsp",
                    b"new deflated bsp content repeated".repeat(128).as_slice(),
                )
            },
            deflated(b"global/localization.txt", b"hello world"),
            stored(b"maps/\xe9", b"raw-non-ascii"),
            deflated(b"empty.bin", b""),
        ],
        b"zip comment",
    ));
    std::fs::write(&pk3_path, &data).unwrap();

    let strict = mount(&data).unwrap();

    // Cold open with cache_dir -> cache miss, writes .pakidx.
    let cold = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(!cold.loaded_from_cache());
    let idx_path = MohaaPak::cache_index_path(&pk3_path, &cache_dir);
    assert!(
        idx_path.is_file(),
        "expected .pakidx at {}",
        idx_path.display()
    );

    // Warm open -> cache hit from mmap'd .pakidx.
    let warm = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(warm.loaded_from_cache());

    // No-cache open -> miss, does not require cache_dir.
    let nocache = MohaaPak::open_indexed(&pk3_path, None).unwrap();
    assert!(!nocache.loaded_from_cache());

    for pak in [&cold, &warm, &nocache] {
        assert_eq!(pak.entry_count(), strict.entry_count());
        assert_eq!(pak.checksum(), strict.checksum());
        assert_eq!(pak.pure_checksum(0), strict.pure_checksum(0));
        assert_eq!(
            pak.pure_checksum(0xdead_beef),
            strict.pure_checksum(0xdead_beef)
        );
        assert_eq!(pak.lookup("/MAPS\\Test.BSP"), Some(3));
        assert_eq!(pak.lookup("maps/test.bsp"), Some(3));
        assert_eq!(pak.lookup("GLOBAL/LOCALIZATION.TXT"), Some(4));
        assert_eq!(pak.lookup(b"maps/\xe9"), Some(5));
        assert_eq!(pak.lookup("missing.txt"), None);
        assert_eq!(pak.lookup("../escape"), None);
        assert_eq!(pak.lookup("a::b"), None);

        for ord in 0..strict.entry_count() {
            let expected_entry = &strict.entries()[ord];
            let actual_entry = pak.entry(ord).unwrap();
            assert_eq!(actual_entry.name(), expected_entry.name());
            assert_eq!(actual_entry.method(), expected_entry.method());
            assert_eq!(
                actual_entry.uncompressed_size(),
                expected_entry.uncompressed_size()
            );
            assert_eq!(
                actual_entry.compressed_size(),
                expected_entry.compressed_size()
            );
            assert_eq!(actual_entry.crc32(), expected_entry.crc32());
            assert_eq!(actual_entry.is_dir(), expected_entry.is_dir());

            let expected_bytes = strict.read_entry_all(ord).unwrap();
            assert_eq!(pak.read_entry_all(ord).unwrap(), expected_bytes);
            // Second read exercises cached AtomicU64 data_offset path.
            let mut into_buf = vec![0u8; expected_bytes.len()];
            pak.read_entry_into(ord, &mut into_buf).unwrap();
            assert_eq!(into_buf, expected_bytes);

            let mut reader = pak.reader(ord).unwrap();
            let mut streamed = Vec::new();
            reader.read_to_end(&mut streamed).unwrap();
            assert_eq!(streamed, expected_bytes);
        }
    }
}

#[test]
fn lazy_local_header_validation_rejects_corrupt_entries_on_open() {
    let tmp = TempDir::new("lazy-corrupt");
    let pk3_path = tmp.path.join("corrupt_local.pk3");
    let cache_dir = tmp.path.join("cache");

    let mut bytes = zip(
        &[
            stored(b"good1.txt", b"hello"),
            stored(b"bad_sig.txt", b"sig!"),
            stored(b"BadName.txt", b"name"),
            deflated(b"bad_crc_hdr.txt", b"deflated payload"),
            deflated(b"good2.txt", b"world"),
        ],
        b"",
    );

    // Find each local header offset by scanning for PK\x03\x04 occurrences in order.
    let mut locals = Vec::new();
    for i in 0..bytes.len().saturating_sub(4) {
        if &bytes[i..i + 4] == b"PK\x03\x04" {
            locals.push(i);
        }
    }
    assert_eq!(locals.len(), 5);

    // Entry 1: corrupt local header signature.
    bytes[locals[1]] ^= 0x01;
    // Entry 2: change case of local filename ('B' -> 'b') to verify raw_name_crc32 catches it.
    bytes[locals[2] + 30] = b'b';
    // Entry 3: corrupt local header CRC32 word (offset +14).
    bytes[locals[3] + 14] ^= 0xff;

    std::fs::write(&pk3_path, &bytes).unwrap();

    // Strict from_mmap MUST reject at mount.
    assert_eq!(
        mount(&bytes).err().unwrap().kind(),
        io::ErrorKind::InvalidData
    );

    // Lazy open_indexed mounts cleanly (both miss and cache hit).
    let cold = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(!cold.loaded_from_cache());
    let warm = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(warm.loaded_from_cache());

    for pak in [&cold, &warm] {
        // Valid entries read cleanly and cache their resolved offset.
        assert_eq!(pak.read_entry_all(0).unwrap(), b"hello");
        assert_eq!(pak.read_entry_all(0).unwrap(), b"hello");
        assert_eq!(pak.read_entry_all(4).unwrap(), b"world");
        assert_eq!(pak.read_entry_all(4).unwrap(), b"world");

        // Every corrupt local-header entry MUST fail on open/read, repeatedly.
        for bad_ord in [1usize, 2, 3] {
            for _ in 0..2 {
                assert_eq!(
                    pak.reader(bad_ord).err().unwrap().kind(),
                    io::ErrorKind::InvalidData,
                    "reader should reject corrupt local header ordinal {bad_ord}"
                );
                assert_eq!(
                    pak.read_entry_all(bad_ord).unwrap_err().kind(),
                    io::ErrorKind::InvalidData,
                    "read_entry_all should reject corrupt local header ordinal {bad_ord}"
                );
                let sz = pak.entry(bad_ord).unwrap().uncompressed_size();
                let mut buf = vec![0u8; sz];
                assert_eq!(
                    pak.read_entry_into(bad_ord, &mut buf).unwrap_err().kind(),
                    io::ErrorKind::InvalidData,
                    "read_entry_into should reject corrupt local header ordinal {bad_ord}"
                );
            }
        }
    }
}

#[test]
fn pakidx_invalidates_on_size_mtime_and_corrupt_cache_bytes() {
    let tmp = TempDir::new("invalidate");
    let pk3_path = tmp.path.join("mutable.pk3");
    let cache_dir = tmp.path.join("cache");

    let v1 = zip(&[stored(b"a.txt", b"version1")], b"");
    std::fs::write(&pk3_path, &v1).unwrap();

    // 1. Initial miss -> populates cache -> next open hits cache.
    let p1 = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(!p1.loaded_from_cache());
    assert_eq!(p1.read_entry_all(0).unwrap(), b"version1");

    let p2 = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(p2.loaded_from_cache());
    assert_eq!(p2.read_entry_all(0).unwrap(), b"version1");
    drop((p1, p2));

    // 2. Size change -> invalidates cache and refreshes.
    let v2 = zip(
        &[
            stored(b"a.txt", b"version2-longer"),
            stored(b"b.txt", b"extra"),
        ],
        b"",
    );
    assert_ne!(v1.len(), v2.len());
    std::fs::write(&pk3_path, &v2).unwrap();

    let p3 = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(!p3.loaded_from_cache());
    assert_eq!(p3.entry_count(), 2);
    assert_eq!(p3.read_entry_all(0).unwrap(), b"version2-longer");
    assert_eq!(p3.read_entry_all(1).unwrap(), b"extra");

    let p4 = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(p4.loaded_from_cache());
    drop((p3, p4));

    // 3. Same-size mtime change -> invalidates cache and refreshes.
    let v3 = zip(
        &[
            stored(b"a.txt", b"version3-longer"),
            stored(b"b.txt", b"other"),
        ],
        b"",
    );
    assert_eq!(v2.len(), v3.len());
    std::fs::write(&pk3_path, &v3).unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&pk3_path)
        .unwrap();
    let shifted = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
    f.set_modified(shifted).unwrap();
    drop(f);

    let p5 = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(!p5.loaded_from_cache());
    assert_eq!(p5.read_entry_all(0).unwrap(), b"version3-longer");
    let p6 = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(p6.loaded_from_cache());
    drop((p5, p6));

    // 4. Corrupt single bytes across header/payload/crc and truncated .pakidx -> self-heals!
    let idx_path = MohaaPak::cache_index_path(&pk3_path, &cache_dir);
    let good_idx = std::fs::read(&idx_path).unwrap();
    let test_offsets = [
        0usize,
        8,
        36,
        124,
        128,
        good_idx.len() / 2,
        good_idx.len() - 1,
    ];
    for offset in test_offsets {
        let mut corrupt = good_idx.clone();
        corrupt[offset] ^= 0x55;
        std::fs::write(&idx_path, &corrupt).unwrap();

        let healed = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
        assert!(
            !healed.loaded_from_cache(),
            "corrupt pakidx at offset {offset} must not hit cache"
        );
        assert_eq!(healed.read_entry_all(0).unwrap(), b"version3-longer");

        let rehit = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
        assert!(
            rehit.loaded_from_cache(),
            "healed pakidx after offset {offset} corruption should hit cache"
        );
    }

    // Truncated .pakidx also falls back cleanly and self-heals.
    std::fs::write(&idx_path, &good_idx[..64]).unwrap();
    let healed = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(!healed.loaded_from_cache());
    assert_eq!(healed.read_entry_all(1).unwrap(), b"other");
    assert!(
        MohaaPak::open_indexed(&pk3_path, Some(&cache_dir))
            .unwrap()
            .loaded_from_cache()
    );
}

#[test]
fn dir_entries_matches_full_scan_parity_across_all_edge_cases() {
    let tmp = TempDir::new("dir-parity");
    let pk3_path = tmp.path.join("dirs.pk3");
    let cache_dir = tmp.path.join("cache");

    // Include sibling directory names that sort before AND after '/' (0x2f):
    // '-' (0x2d) < '.' (0x2e) < '/' (0x2f) < '_' (0x5f).
    let files = [
        stored(b"default.cfg", b"cfg"),
        stored(b"auto.txt", b"txt"),
        stored(b"maps/", b""),
        stored(b"maps-old/legacy.bsp", b"old"),
        stored(b"maps.bak/backup.bsp", b"bak"),
        stored(b"maps/e1l1.bsp", b"e1l1"),
        stored(b"maps/dm/", b""),
        stored(b"maps/dm/dm1.bsp", b"dm1"),
        stored(b"maps/dm/sub/", b""),
        stored(b"maps/dm/sub/deep.bsp", b"deep"),
        stored(b"MAPS\\OBJ\\Town.BSP", b"town"),
        stored(b"maps_extra/other.bsp", b"extra"),
        stored(b"global/", b""),
        stored(b"global/localization.txt", b"loc1"),
        stored(b"global/localization.txt", b"loc2"),
        stored(b"models/weapons/colt.tik", b"colt"),
        stored(b"models/weapons/us/garand.tik", b"garand"),
        stored(b"models/weapons/german/mp40.tik", b"mp40"),
    ];
    let archive = zip(&files, b"");
    std::fs::write(&pk3_path, &archive).unwrap();

    let strict = mount(&archive).unwrap();
    let cold = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    let warm = MohaaPak::open_indexed(&pk3_path, Some(&cache_dir)).unwrap();
    assert!(warm.loaded_from_cache());

    fn naive_parent_dir(name: &[u8]) -> &[u8] {
        let trimmed = name.strip_suffix(b"/").unwrap_or(name);
        match trimmed.iter().rposition(|&b| b == b'/') {
            Some(pos) => &trimmed[..pos],
            None => b"",
        }
    }

    fn naive_dir_entries(pak: &MohaaPak, query: &str, allow_subdirs: bool) -> Vec<usize> {
        let trimmed = query.trim_matches(|c| c == '/' || c == '\\');
        let canon: Vec<u8> = trimmed
            .bytes()
            .map(|b| match b {
                b':' | b'\\' => b'/',
                o => o.to_ascii_lowercase(),
            })
            .collect();
        let mut expected = Vec::new();
        for (ord, entry) in pak.entries().iter().enumerate() {
            let p = naive_parent_dir(entry.name());
            let matches = if canon.is_empty() {
                allow_subdirs || p.is_empty()
            } else if allow_subdirs {
                p == canon.as_slice()
                    || (p.len() > canon.len() && p.starts_with(&canon) && p[canon.len()] == b'/')
            } else {
                p == canon.as_slice()
            };
            if matches {
                expected.push(ord);
            }
        }
        expected
    }

    let queries = [
        "",
        "/",
        "\\",
        "maps",
        "maps/",
        "MAPS\\",
        "maps/dm",
        "maps/dm/",
        "maps/dm/sub",
        "maps/obj",
        "maps-old",
        "maps.bak",
        "maps_extra",
        "global",
        "models",
        "models/weapons",
        "models\\weapons\\us",
        "map",
        "nonexistent",
    ];

    for pak in [&strict, &cold, &warm] {
        for query in queries {
            for allow_subdirs in [false, true] {
                let iter = pak.dir_entries(query, allow_subdirs);
                let reported_total = iter.total_entries();
                let mut actual: Vec<usize> = iter.collect();
                assert_eq!(
                    actual.len(),
                    reported_total,
                    "total_entries mismatch for {query:?}"
                );
                actual.sort_unstable();
                let expected = naive_dir_entries(&strict, query, allow_subdirs);
                assert_eq!(
                    actual, expected,
                    "dir_entries mismatch for query={query:?} allow_subdirs={allow_subdirs}"
                );
            }
        }
    }
}

#[test]
fn open_indexed_batch_mounts_parallel_and_preserves_order_and_errors() {
    let tmp = TempDir::new("batch");
    let cache_dir = tmp.path.join("cache");

    let mut paths = Vec::new();
    for i in 0..6 {
        let p = tmp.path.join(format!("pak{i}.pk3"));
        let content = format!("payload-{i}");
        std::fs::write(&p, zip(&[deflated(b"info.txt", content.as_bytes())], b"")).unwrap();
        paths.push(p);
    }
    let bad_path = tmp.path.join("not_a_zip.pk3");
    std::fs::write(&bad_path, b"this is definitely not a zip archive at all").unwrap();
    let missing_path = tmp.path.join("does_not_exist.pk3");
    paths.push(bad_path);
    paths.push(missing_path);

    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();

    // First batch: cold miss.
    let cold = MohaaPak::open_indexed_batch(&refs, Some(&cache_dir));
    assert_eq!(cold.len(), 8);
    for (i, slot) in cold.iter().enumerate().take(6) {
        let pak = slot.as_ref().unwrap();
        assert!(!pak.loaded_from_cache());
        assert_eq!(
            pak.read_entry_all(0).unwrap(),
            format!("payload-{i}").as_bytes()
        );
    }
    assert_eq!(
        cold[6].as_ref().err().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        cold[7].as_ref().err().unwrap().kind(),
        io::ErrorKind::NotFound
    );

    // Second batch: warm cache hits on all valid PK3s.
    let warm = MohaaPak::open_indexed_batch(&refs, Some(&cache_dir));
    assert_eq!(warm.len(), 8);
    for (i, slot) in warm.iter().enumerate().take(6) {
        let pak = slot.as_ref().unwrap();
        assert!(pak.loaded_from_cache());
        assert_eq!(
            pak.read_entry_all(0).unwrap(),
            format!("payload-{i}").as_bytes()
        );
    }
    assert_eq!(
        warm[6].as_ref().err().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        warm[7].as_ref().err().unwrap().kind(),
        io::ErrorKind::NotFound
    );
}
