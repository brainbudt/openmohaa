use std::{
    fs,
    hint::black_box,
    io,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mohaa_pak::{MohaaPak, StorageMethod};

const BSP: &str = "maps/e1l4.bsp";
const BSP_PAK: &str = "maintt/pak1.pk3";
const BSP_SIZE: usize = 22_770_492;
const HEADER_SIZE: usize = 12 + 28 * 8;

// CM_LoadLump calls in CM_LoadMap (code/qcommon/cm_load.c:903–995).
const CM_ORDER: [usize; 16] = [0, 1, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 22, 23];
const FEEDS: [u32; 2] = [0, 0x89ab_cdef];

fn crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .canonicalize()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn gamedata() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("MOHAA_GAMEDATA") {
        let root = PathBuf::from(root);
        assert!(
            root.is_dir(),
            "MOHAA_GAMEDATA missing at {}",
            root.display()
        );
        return Some(root);
    }
    let root = crate_dir().join("../../../../gamedata");
    if root.is_dir() {
        Some(root)
    } else {
        eprintln!(
            "PK3 fixtures unavailable. Set MOHAA_GAMEDATA to the installation's gamedata directory."
        );
        None
    }
}

fn all_paks(root: &Path) -> Vec<PathBuf> {
    let mut paks = Vec::new();
    for game in ["main", "mainta", "maintt"] {
        paks.extend(
            fs::read_dir(root.join(game))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("pk3"))
                }),
        );
    }
    paks.sort();
    assert_eq!(paks.len(), 16);
    paks
}

fn mount(path: &Path) -> MohaaPak {
    // SAFETY: Tests use the locally installed, immutable game archives.
    unsafe { MohaaPak::open(path) }.unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

struct Oracle {
    binary: PathBuf,
}

impl Oracle {
    fn compile() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = PathBuf::from(format!(
            "/tmp/mohaa-pak-oracle-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let oracle = Self {
            binary: dir.join("oracle"),
        };
        let crate_dir = crate_dir();
        let source = crate_dir.join("../../..").canonicalize().unwrap();
        let qcommon = source.join("code/qcommon");
        let output = Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
            .args(["-O3", "-std=gnu11"])
            .arg("-I")
            .arg(&qcommon)
            .arg(crate_dir.join("tests/oracle.c"))
            .args(["md4.c", "unzip.c", "ioapi.c"].map(|file| qcommon.join(file)))
            .arg("-lz")
            .arg("-o")
            .arg(&oracle.binary)
            .output()
            .unwrap();
        successful(output);
        oracle
    }

    fn checksum(&self, path: &Path, feed: u32) -> [u32; 2] {
        let output = Command::new(&self.binary)
            .arg("checksum")
            .arg(path)
            .arg(feed.to_string())
            .output()
            .unwrap();
        let words = successful(output)
            .split_whitespace()
            .map(|word| word.parse().unwrap())
            .collect::<Vec<_>>();
        words.try_into().unwrap()
    }

    fn replay(&self, path: &Path, order: &[usize], runs: usize) -> (u32, Vec<u64>) {
        let output = Command::new(&self.binary)
            .arg("replay")
            .arg(path)
            .args([BSP, &runs.to_string()])
            .args(order.iter().map(usize::to_string))
            .output()
            .unwrap();
        let output = successful(output);
        let mut lines = output.lines();
        let crc = lines.next().unwrap().parse().unwrap();
        let timings = lines.map(|line| line.parse().unwrap()).collect::<Vec<_>>();
        assert_eq!(timings.len(), runs);
        (crc, timings)
    }
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.binary);
        let _ = fs::remove_dir(self.binary.parent().unwrap());
    }
}

fn successful(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn all_installed_entries_and_checksums_match() {
    let Some(root) = gamedata() else { return };
    let oracle = Oracle::compile();
    let mut count = 0;
    for path in all_paks(&root) {
        let pak = mount(&path);
        for feed in FEEDS {
            assert_eq!(
                [pak.checksum(), pak.pure_checksum(feed)],
                oracle.checksum(&path, feed),
                "{} feed {feed:#x}",
                path.display()
            );
        }
        for (ordinal, entry) in pak.entries().iter().enumerate() {
            if entry.is_dir() {
                continue;
            }
            let contents = pak.read_entry_all(ordinal).unwrap_or_else(|error| {
                panic!(
                    "{} entry {:?}: {error}",
                    path.display(),
                    String::from_utf8_lossy(entry.name())
                )
            });
            assert_eq!(contents.len(), entry.uncompressed_size());
            count += 1;
        }
    }
    assert_eq!(count, 31_434);
}

#[test]
fn spearhead_precedence_and_breakthrough_case_insensitive_lookup() {
    let Some(root) = gamedata() else { return };
    let base = mount(&root.join("mainta/pak1.pk3"));
    let patch = mount(&root.join("mainta/pak3.pk3"));
    let name = "maps/t1l3.bsp";
    let base_id = base.lookup(name).unwrap();
    let patch_id = patch.lookup(name).unwrap();
    assert_eq!(base.entries()[base_id].crc32(), 0x6933_1cab);
    assert_eq!(patch.entries()[patch_id].crc32(), 0x5116_52c1);

    // FS_AddGameDirectory pushes later sorted archives to the search-list head.
    let (selected, ordinal) = [&patch, &base]
        .into_iter()
        .find_map(|pak| pak.lookup(name).map(|id| (pak, id)))
        .unwrap();
    assert_eq!(selected.read_entry_all(ordinal).unwrap().len(), 20_762_724);

    let pak = mount(&root.join(BSP_PAK));
    let mixed = pak.lookup("MAPS\\OBJ\\mp_ardennes_tow.BSP").unwrap();
    assert_eq!(pak.lookup("maps/obj/mp_ardennes_tow.bsp"), Some(mixed));
    assert_eq!(pak.entries()[mixed].crc32(), 0x4d6c_be4b);
    pak.read_entry_all(mixed).unwrap();
}

fn full_order() -> Vec<usize> {
    // cm_load.c loads 16 slots. Exercise the remaining header slots in index
    // order after the actual collision load sequence.
    CM_ORDER
        .into_iter()
        .chain((0..28).filter(|index| !CM_ORDER.contains(index)))
        .collect()
}

fn replay(
    pak: &MohaaPak,
    ordinal: usize,
    order: &[usize],
    buffer: &mut [u8],
    expected: Option<&[u8]>,
) -> io::Result<u32> {
    let mut reader = pak.reader(ordinal)?;
    let mut header = [0; HEADER_SIZE];
    reader.read_exact(&mut header)?;
    assert_eq!(&header[..8], b"EALA\x15\0\0\0");
    let mut crc = crc32fast::Hasher::new();
    for &index in order {
        let word = |at| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        let offset = word(12 + index * 8) as usize;
        let size = word(16 + index * 8) as usize;
        if size == 0 {
            continue;
        }
        reader.seek(SeekFrom::Start(offset as u64))?;
        reader.read_exact(&mut buffer[..size])?;
        if let Some(expected) = expected {
            assert_eq!(
                &buffer[..size],
                &expected[offset..offset + size],
                "lump {index}"
            );
            crc.update(&buffer[..size]);
        } else {
            black_box(&buffer[..size]);
        }
    }
    Ok(crc.finalize())
}

#[test]
fn bsp_lump_replays_match_the_engine() {
    let Some(root) = gamedata() else { return };
    let path = root.join(BSP_PAK);
    let pak = mount(&path);
    let ordinal = pak.lookup(BSP).unwrap();
    assert_eq!(pak.entries()[ordinal].method(), StorageMethod::Deflate);
    let expected = pak.read_entry_all(ordinal).unwrap();
    assert_eq!(expected.len(), BSP_SIZE);
    let mut buffer = vec![0; BSP_SIZE];
    let oracle = Oracle::compile();
    for order in [&CM_ORDER[..], &full_order()] {
        let actual = replay(&pak, ordinal, order, &mut buffer, Some(&expected)).unwrap();
        assert_eq!(actual, oracle.replay(&path, order, 0).0);
    }
}

#[test]
fn indexed_cache_and_dir_entries_match_all_installed_paks() {
    let Some(root) = gamedata() else { return };
    let paths = all_paks(&root);
    let path_refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let cache_dir = std::env::temp_dir().join(format!(
        "mohaa-pak-installed-idx-{}-{nonce}",
        std::process::id()
    ));

    let t0 = Instant::now();
    let cold: Vec<_> = MohaaPak::open_indexed_batch(&path_refs, Some(&cache_dir))
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let warm: Vec<_> = MohaaPak::open_indexed_batch(&path_refs, Some(&cache_dir))
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let warm_ms = t1.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "open_indexed_batch 16 installed PK3s: cold={cold_ms:.2} ms, warm(.pakidx hit)={warm_ms:.2} ms"
    );

    for (idx, path) in paths.iter().enumerate() {
        assert!(!cold[idx].loaded_from_cache());
        assert!(warm[idx].loaded_from_cache());
        let strict = mount(path);
        assert_eq!(warm[idx].entry_count(), strict.entry_count());
        assert_eq!(warm[idx].checksum(), strict.checksum());
        for feed in FEEDS {
            assert_eq!(warm[idx].pure_checksum(feed), strict.pure_checksum(feed));
        }
        for dir in ["global", "maps", "scripts", "models/weapons"] {
            for subs in [false, true] {
                let mut w_ords: Vec<usize> = warm[idx].dir_entries(dir, subs).collect();
                let mut s_ords: Vec<usize> = strict.dir_entries(dir, subs).collect();
                w_ords.sort_unstable();
                s_ords.sort_unstable();
                assert_eq!(w_ords, s_ords, "{} dir={dir} subs={subs}", path.display());
            }
        }
    }

    let _ = fs::remove_dir_all(&cache_dir);
}

fn median<T: Ord + Copy>(mut samples: Vec<T>) -> T {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn time<T>(work: impl FnOnce() -> T) -> Duration {
    let start = Instant::now();
    let result = work();
    let elapsed = start.elapsed();
    drop(black_box(result));
    elapsed
}

#[test]
#[ignore = "run with --release -- --ignored --nocapture"]
fn benchmark_installed_pk3() {
    let root = gamedata().expect("benchmark needs the installed PK3s");
    let paths = all_paks(&root);
    let path = root.join(BSP_PAK);
    let pak = mount(&path);
    let ordinal = pak.lookup(BSP).unwrap();

    let mount_all = || paths.iter().map(|path| mount(path)).collect::<Vec<_>>();
    black_box(mount_all());
    let all = median((0..11).map(|_| time(mount_all)).collect());
    let one = median((0..11).map(|_| time(|| mount(&path))).collect());
    println!(
        "mount 16 PK3s: {:.3} ms; mount {BSP_PAK}: {:.3} ms (11 warm samples, medians)",
        all.as_secs_f64() * 1000.0,
        one.as_secs_f64() * 1000.0
    );

    for name in [BSP, "MAPS\\E1L4.BSP"] {
        let iterations = 1_000_000;
        let lookup = || {
            for _ in 0..iterations {
                black_box(black_box(&pak).lookup(black_box(name)));
            }
        };
        lookup();
        let duration = median((0..7).map(|_| time(lookup)).collect());
        println!(
            "lookup {name}: {:.2} ns/op (7 samples x {iterations}, median)",
            duration.as_nanos() as f64 / iterations as f64
        );
    }

    let oracle = Oracle::compile();
    let mut buffer = vec![0; BSP_SIZE];
    let runs = 15;
    for order in [&CM_ORDER[..], &full_order()] {
        let (_, engine_times) = oracle.replay(&path, order, runs);
        replay(&pak, ordinal, order, &mut buffer, None).unwrap();
        let rust_times = (0..runs)
            .map(|_| {
                time(|| {
                    replay(&pak, ordinal, order, black_box(&mut buffer), None).unwrap();
                })
                .as_nanos() as u64
            })
            .collect();
        let engine = median(engine_times) as f64;
        let rust = median(rust_times) as f64;
        println!(
            "BSP {} slots: {:.3} ms Rust, {:.3} ms engine seek, {:.2}x ({} warm samples, medians)",
            order.len(),
            rust / 1e6,
            engine / 1e6,
            engine / rust,
            runs
        );
    }
}
