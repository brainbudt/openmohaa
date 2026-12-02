//! Differential oracle and opt-in timing against the engine (C++17 compiler required).
//! Run the benchmark with cargo test --release -p mohaa-huff --test reference -- --ignored --nocapture.
use mohaa_huff::{decode_byte_at, decode_bytes_at, encode_byte_at, encode_bytes_at};
use std::fs::{self, File};
use std::hint::black_box;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Reference(PathBuf);

impl Reference {
    fn compile() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp = std::env::temp_dir().join(format!(
            "mohaa-huff-{}-{:?}-{stamp}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&temp).unwrap();
        let this = Self(temp);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let qcommon = root.join("../../../code/qcommon");
        let mut compiler = Command::new(std::env::var_os("CXX").unwrap_or_else(|| "c++".into()));
        compiler
            .args([
                "-std=c++17",
                "-O3",
                "-ffunction-sections",
                "-fdata-sections",
            ])
            .arg(if cfg!(target_vendor = "apple") {
                "-Wl,-dead_strip"
            } else {
                "-Wl,--gc-sections"
            })
            .arg("-I")
            .arg(&qcommon)
            .arg(root.join("tests/reference.cpp"))
            .arg(qcommon.join("huffman.cpp"))
            .arg(qcommon.join("msg.cpp"))
            .arg("-o")
            .arg(this.0.join("oracle"));
        let output = compiler.output().expect("launch C++17 compiler");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        this
    }

    fn run(&self, mode: &str, input: &[u8]) -> Vec<u8> {
        let path = self.0.join("requests");
        fs::write(&path, input).unwrap();
        let output = Command::new(self.0.join("oracle"))
            .arg(mode)
            .stdin(Stdio::from(File::open(path).unwrap()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn corpora(n: usize) -> [(&'static str, Vec<u8>); 3] {
    let mut state = 0x69d2_705b_u32;
    let random: Vec<u8> = (0..n)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let skewed = random
        .iter()
        .map(|&b| if b < 224 { 0 } else { b })
        .collect();
    // Synthetic entity records: little-endian time and entity id, flags, small
    // coordinate deltas, repeated angles and a NUL-terminated model name.
    let mut snapshot = Vec::new();
    for (id, &b) in random.iter().enumerate() {
        snapshot.extend_from_slice(&(1000 + (id as u32 / 64) * 50).to_le_bytes());
        snapshot.extend_from_slice(&((id % 64) as u16).to_le_bytes());
        snapshot.extend_from_slice(&[3, b & 15, b >> 6, 0, 0, 64]);
        snapshot.extend_from_slice(b"player/allied_rifleman.tik\0");
        if snapshot.len() >= n {
            break;
        }
    }
    snapshot.truncate(n);
    [
        ("uniform", random),
        ("skewed", skewed),
        ("snapshot-like", snapshot),
    ]
}

fn request(out: &mut Vec<u8>, plain: &[u8], at: usize, initial: u8) {
    for word in [plain.len() as u32, at as u32, initial as u32] {
        out.extend_from_slice(&word.to_ne_bytes());
    }
    out.extend_from_slice(plain);
}

fn offset(reply: &mut Cursor<Vec<u8>>) -> usize {
    let mut bytes = [0; 4];
    reply.read_exact(&mut bytes).unwrap();
    u32::from_ne_bytes(bytes) as usize
}

#[test]
fn differential() {
    let oracle = Reference::compile();
    assert_eq!(
        oracle.run("codebook", &[]),
        include_bytes!("../src/codebook.rs")
    );
    let bodies = corpora(8192);
    let mut cases = Vec::new();
    let symbols: Vec<_> = (0..=255).collect();
    for alignment in 0..8 {
        let at = 8 + alignment;
        // A legal partial byte plus a deliberately dirty one for OR compatibility.
        for first in [((1u16 << alignment) - 1) as u8, 0xa5] {
            for symbol in &symbols {
                cases.push((std::slice::from_ref(symbol), at, first));
            }
        }
        for (_, body) in &bodies {
            cases.push((body.as_slice(), at, ((1u16 << alignment) - 1) as u8));
        }
    }
    let mut input = Vec::new();
    for &(plain, at, first) in &cases {
        request(&mut input, plain, at, first);
    }
    let mut reply = Cursor::new(oracle.run("diff", &input));
    for (plain, at, first) in cases {
        let cpp_end = offset(&mut reply);
        let cpp_read = offset(&mut reply);
        let mut expected = vec![0; plain.len() * 2 + 8];
        reply.read_exact(&mut expected).unwrap();
        let mut cpp_plain = vec![0; plain.len()];
        reply.read_exact(&mut cpp_plain).unwrap();

        let mut wire = vec![0xa5; expected.len()];
        wire[at / 8] = first;
        let mut single = wire.clone();
        let end = encode_bytes_at(&mut wire, at, plain).unwrap();
        assert_eq!(end, cpp_end);
        assert_eq!(wire, expected);
        let mut cursor = at;
        for &sym in plain {
            cursor = encode_byte_at(&mut single, cursor, sym).unwrap();
        }
        assert_eq!((cursor, &single), (cpp_end, &expected));

        if first != 0xa5 {
            assert_eq!(cpp_plain, plain);
            assert_eq!(cpp_read, cpp_end);
            // Discard all the harness guard bytes to exercise the decoder tail.
            let encoded = &expected[..cpp_end.div_ceil(8)];
            let mut decoded = vec![0xff; plain.len()];
            assert_eq!(decode_bytes_at(encoded, at, &mut decoded), Ok(cpp_read));
            assert_eq!(decoded, cpp_plain);
            cursor = at;
            for &sym in &cpp_plain {
                let (got, next) = decode_byte_at(encoded, cursor).unwrap();
                assert_eq!(got, sym);
                cursor = next;
            }
            assert_eq!(cursor, cpp_read);
        }
    }
    assert_eq!(reply.position() as usize, reply.get_ref().len());
}

#[test]
#[ignore = "release benchmark"]
fn benchmark() {
    if cfg!(debug_assertions) {
        eprintln!("Debug build: use --release for throughput measurements");
    }
    let oracle = Reference::compile();
    for (name, plain) in corpora(65536) {
        let mut req = Vec::new();
        request(&mut req, &plain, 5, 0x1f);
        let mut wire = vec![0xa5; plain.len() * 2 + 8];
        wire[0] = 0x1f;
        let end = encode_bytes_at(&mut wire, 5, &plain).unwrap();
        let mut decoded = vec![0; plain.len()];
        assert_eq!(decode_bytes_at(&wire, 5, &mut decoded), Ok(end));
        assert_eq!(decoded, plain);
        // Per-implementation medians of five samples, 4 MiB/sample. Oracle
        // timings cover only its inner loops, excluding IPC and tree training.
        let mut times = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for _ in 0..5 {
            let cpp = String::from_utf8(oracle.run("bench", &req)).unwrap();
            let cpp: Vec<f64> = cpp.split_whitespace().map(|s| s.parse().unwrap()).collect();
            times[0].push(cpp[0]);
            times[1].push(cpp[1]);
            let start = Instant::now();
            for _ in 0..64 {
                black_box(encode_bytes_at(black_box(&mut wire), 5, black_box(&plain)).unwrap());
            }
            let encode = start.elapsed();
            let start = Instant::now();
            for _ in 0..64 {
                black_box(decode_bytes_at(black_box(&wire), 5, black_box(&mut decoded)).unwrap());
            }
            let decode = start.elapsed();
            let n = (64 * plain.len()) as f64;
            times[2].push(encode.as_secs_f64() * 1e9 / n);
            times[3].push(decode.as_secs_f64() * 1e9 / n);
        }
        let [ce, cd, re, rd] = times.map(|mut v| {
            v.sort_by(f64::total_cmp);
            v[2]
        });
        for (op, cpp, rust) in [("encode", ce, re), ("decode", cd, rd)] {
            println!(
                "{name} {op}: C++ {:.1} MiB/s ({cpp:.2} ns/B), Rust {:.1} MiB/s ({rust:.2} ns/B), {:.2}x",
                1e9 / (1048576. * cpp),
                1e9 / (1048576. * rust),
                cpp / rust
            );
        }
    }
}

#[test]
fn adaptive_matches_engine_wire_and_round_trips() {
    use mohaa_huff::adaptive;
    let oracle = Reference::compile();
    oracle.run("bounds", &[]);
    let mut cases = vec![vec![], vec![0xff], vec![42; 300], (0..=255).collect()];
    cases.extend(corpora(16384).into_iter().map(|(_, v)| v));
    let mut requests = Vec::new();
    for plain in &cases {
        request(&mut requests, plain, 0, 0);
    }
    let mut reply = Cursor::new(oracle.run("adaptive", &requests));
    for plain in cases {
        let mut wire = vec![0; offset(&mut reply)];
        reply.read_exact(&mut wire).unwrap();
        assert_eq!(adaptive::encode(&plain).unwrap(), wire);
        assert_eq!(adaptive::decode(&wire, plain.len()).unwrap(), plain);
    }
    assert_eq!(reply.position() as usize, reply.get_ref().len());
}
