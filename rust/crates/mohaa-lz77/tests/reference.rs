use mohaa_lz77::{Lz77, decompress};
use std::{
    env, fs,
    hint::black_box,
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

struct Oracle {
    dir: PathBuf,
    exe: PathBuf,
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run(cmd: &mut Command) -> Vec<u8> {
    let out = cmd.output().expect("start test command");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn crate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .canonicalize()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}

impl Oracle {
    fn build() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            env::temp_dir()
        };
        let dir = tmp.join(format!("mohaa-lz77-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("oracle");
        let code = crate_root().join("../../../code");
        let mut objects = Vec::new();
        for file in [
            "qcommon/q_shared.c",
            "qcommon/common_light.c",
            "corepp/lz77.cpp",
        ] {
            let compiler = if file.ends_with(".c") { "cc" } else { "c++" };
            let mut cmd = Command::new(compiler);
            if compiler == "c++" {
                cmd.arg("-std=c++17");
            }
            if cfg!(all(target_os = "macos", target_endian = "little")) {
                cmd.arg("-DQ3_LITTLE_ENDIAN");
            }
            let object = dir
                .join(Path::new(file).file_name().unwrap())
                .with_extension("o");
            run(cmd
                .args(["-O3", "-c"])
                .arg(code.join(file))
                .arg("-o")
                .arg(&object));
            objects.push(object);
        }
        run(Command::new("c++")
            .args(["-O3", "-std=c++11", "-I"])
            .arg(code.join("corepp"))
            .arg(crate_root().join("tests/oracle.cpp"))
            .args(objects)
            .arg("-o")
            .arg(&exe));
        Self { dir, exe }
    }

    fn input(&self, name: &str, bytes: &[u8], codec: &mut Lz77) -> PathBuf {
        let path = self.dir.join(name);
        fs::write(&path, bytes).unwrap();
        let mut dst = vec![0; 2 * bytes.len() + 64];
        let size = codec.compress(bytes, &mut dst).unwrap();
        fs::write(path.with_extension("rust"), &dst[..size]).unwrap();
        path
    }
}

fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x12345678u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

#[test]
fn cpp_byte_equality_and_cross_decode() {
    let oracle = Oracle::build();
    let mut corpora = vec![
        ("empty".into(), vec![]),
        ("zeros".into(), vec![0; 256 * 1024]),
        ("random".into(), noise(145_001)),
        ("text".into(), include_bytes!("reference.rs").to_vec()),
        ("repetitive".into(), b"abccdabcde".repeat(1234)),
        ("overlap".into(), b"xy".repeat(8192)),
    ];
    for n in [
        1, 3, 4, 13, 17, 18, 19, 33, 34, 238, 239, 255, 273, 274, 528,
    ] {
        corpora.push((format!("length-{n}"), noise(n)));
    }
    for distance in [0x800, 0x801, 0x4000, 0x4001, 0x8000, 0xbfff, 0xc000] {
        let mut bytes = b"distinct header ".to_vec();
        bytes.resize(distance, 0);
        bytes.extend(b"distinct header ending with a different tail");
        corpora.push((format!("distance-{distance}"), bytes));
    }
    for i in 0..50 {
        let mut bytes = noise(900 + (i % 4) * 343);
        for (j, b) in bytes.iter_mut().enumerate() {
            if j % 59 < 40 {
                *b = (j % (i % 7 + 1)) as u8;
            }
        }
        corpora.push((format!("state-{i}"), bytes));
    }
    // Each process starts with a fresh C++ table. Check every block again in
    // reverse order to change the dictionary history.
    for _ in 0..2 {
        let mut codec = Lz77::new();
        let paths: Vec<_> = corpora
            .iter()
            .map(|(name, bytes)| oracle.input(name, bytes, &mut codec))
            .collect();
        run(Command::new(&oracle.exe).arg("verify").args(&paths));
        for (path, (_, bytes)) in paths.iter().zip(&corpora) {
            let packed = fs::read(path.with_extension("cpp")).unwrap();
            let mut out = vec![0; bytes.len()];
            assert_eq!(decompress(&packed, &mut out), Ok(bytes.len()), "{path:?}");
            assert_eq!(&out, bytes, "{path:?}");
        }
        corpora.reverse();
    }
}

#[test]
#[ignore = "release benchmark, requires unzip and the original Pak0.pk3"]
fn release_benchmark() {
    if cfg!(debug_assertions) {
        panic!("benchmark requires --release");
    }
    let oracle = Oracle::build();
    let pak = crate_root().join("../../../../gamedata/main/Pak0.pk3");
    let model = run(Command::new("unzip")
        .arg("-p")
        .arg(pak)
        .arg("models/vehicles/shermantank/shermantank.skd"));
    for (name, bytes) in [("zeros", vec![0; 256 * 1024]), ("shermantank", model)] {
        println!("{name} ({} bytes)", bytes.len());
        let mut codec = Lz77::new();
        let path = oracle.input(name, &bytes, &mut codec);
        let result = run(Command::new(&oracle.exe).arg("bench").arg(&path));
        print!("{}", String::from_utf8(result).unwrap());
        let packed = fs::read(path.with_extension("cpp")).unwrap();
        let mut dst = vec![0; 2 * bytes.len() + 64];
        let mut out = vec![0; bytes.len()];
        let mut enc = [0.0; 5];
        let mut dec = [0.0; 5];
        let mib = 128.0 * bytes.len() as f64 / 1048576.0;
        for round in 0..5 {
            let start = Instant::now();
            for _ in 0..128 {
                black_box(
                    codec
                        .compress(black_box(&bytes), black_box(&mut dst))
                        .unwrap(),
                );
            }
            enc[round] = mib / start.elapsed().as_secs_f64();
            let start = Instant::now();
            for _ in 0..128 {
                black_box(decompress(black_box(&packed), black_box(&mut out)).unwrap());
            }
            dec[round] = mib / start.elapsed().as_secs_f64();
        }
        enc.sort_by(f64::total_cmp);
        dec.sort_by(f64::total_cmp);
        assert_eq!(bytes, out);
        println!("Rust compress {:.2} decompress {:.2} MiB/s", enc[2], dec[2]);
    }
}
