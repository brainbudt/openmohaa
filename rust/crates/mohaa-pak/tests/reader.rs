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
