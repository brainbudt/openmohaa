//! Persistent mmap binary caches for `renderer-wgpu`:
//! - `shader_db_v1_<key16>.bin` ("MHSHDB01"): open-addressed hash table of parsed shaders.
//! - `world_<map>_<key16>.mcache` ("MHMCACHE"): pre-tessellated world, lightmaps, static props,
//!   and full-mip-chain RGBA8 textures.
//! - `ent_<map>_<key16>.tcache` ("MHTCACHE"): companion entity/weapon/player texture cache
//!   populated asynchronously in `EndRegistration` and pre-warmed on warm `LoadWorld`.

use crate::{
    abi::{RefImport, cvar_t},
    assets::{
        self, AlphaTest, Blend, CullMode, Deform, Generator, ImageOptions, Material, Materials,
        SpriteGen, Stage, TcGen, TexMod, Wave, WaveShape,
    },
    lighting::{Directional, MapLights, Point},
    mipgen::CpuMipChain,
    sky::{Cull as SkyCull, SkyParms, SkyShader, SurfaceKind},
    world::{Bounds, Face, Leaf, LightGrid, MAP_BYTES, Matrix, Node, V3, Vertex, World},
};
use bytemuck::{Pod, Zeroable};
use memmap2::Mmap;
use rayon::prelude::*;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    ffi::CStr,
    fs::{self, File},
    io::Write,
    ops::{Deref, Range},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const SHADER_DB_MAGIC: [u8; 8] = *b"MHSHDB01";
pub const SHADER_DB_VERSION: u32 = 1;

pub const MCACHE_MAGIC: [u8; 8] = *b"MHMCACHE";
pub const MCACHE_VERSION: u32 = 1;

pub const TCACHE_MAGIC: [u8; 8] = *b"MHTCACHE";
pub const TCACHE_VERSION: u32 = 1;

const ARCH_FLAGS: u32 = (size_of::<usize>() as u32)
    | ((cfg!(target_endian = "little") as u32) << 8)
    | ((size_of::<Vertex>() as u32) << 16);

const ARCHIVE: i32 = 1;
const LATCH: i32 = 32;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Cvar & path helpers
// ---------------------------------------------------------------------------

pub fn cvar_string(ri: &RefImport, name: &CStr) -> String {
    let Some(get) = ri.Cvar_Get else {
        return String::new();
    };
    let cv = unsafe { get(name.as_ptr(), c"".as_ptr(), 0) };
    let Some(cv) = (unsafe { cv.as_ref() }) else {
        return String::new();
    };
    if cv.string.is_null() {
        return String::new();
    }
    assets::name(cv.string)
}

fn cvar_int_or_default(
    ri: &RefImport,
    name: &CStr,
    default_str: &CStr,
    default: i32,
    flags: i32,
) -> i32 {
    let Some(get) = ri.Cvar_Get else {
        return default;
    };
    let cv: *mut cvar_t = unsafe { get(name.as_ptr(), default_str.as_ptr(), flags) };
    let Some(cv) = (unsafe { cv.as_ref() }) else {
        return default;
    };
    // Test harnesses like ordered_frame return a zeroed cvar_t with null string.
    if cv.string.is_null() {
        return default;
    }
    cv.integer
}

pub fn cache_enabled(ri: &RefImport) -> bool {
    cvar_int_or_default(ri, c"r_wgpu_cache", c"1", 1, ARCHIVE) != 0
}

pub fn cache_max_bytes(ri: &RefImport) -> u64 {
    let mb = cvar_int_or_default(ri, c"r_wgpu_cache_mb", c"2048", 2048, ARCHIVE).clamp(0, 65536);
    (mb as u64) * 1024 * 1024
}

pub fn cache_dir(ri: &RefImport) -> Option<PathBuf> {
    if !cache_enabled(ri) {
        return None;
    }
    let home = cvar_string(ri, c"fs_homestatepath");
    let base = if !home.is_empty() {
        home
    } else {
        cvar_string(ri, c"fs_homedatapath")
    };
    if base.is_empty() {
        return None;
    }
    Some(PathBuf::from(base).join("cache").join("wgpu"))
}

pub fn sanitize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(64));
    for b in name.bytes() {
        if out.len() >= 64 {
            break;
        }
        let c = match b {
            b'A'..=b'Z' => (b - b'A' + b'a') as char,
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => b as char,
            _ => '_',
        };
        out.push(c);
    }
    if out.is_empty() {
        out.push_str("map");
    }
    out
}

pub fn hex16(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let n = bytes.len().min(8);
    let mut out = String::with_capacity(n * 2);
    for &b in &bytes[..n] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn parallel_crc32(data: &[u8]) -> u32 {
    const CHUNK: usize = 1024 * 1024;
    if data.len() < 2 * CHUNK {
        return crc32fast::hash(data);
    }
    let parts: Vec<(crc32fast::Hasher, usize)> = data
        .par_chunks(CHUNK)
        .map(|chunk| {
            let mut h = crc32fast::Hasher::new();
            h.update(chunk);
            (h, chunk.len())
        })
        .collect();
    let mut combined = crc32fast::Hasher::new();
    for (part, _len) in parts {
        combined.combine(&part);
    }
    combined.finalize()
}

// ---------------------------------------------------------------------------
// Background atomic writer pool + LRU eviction
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct CacheWriterPool {
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl CacheWriterPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn(&self, f: impl FnOnce() + Send + 'static) {
        if let Ok(mut guard) = self.handles.lock() {
            guard.retain(|h| !h.is_finished());
            if let Ok(handle) = std::thread::Builder::new()
                .name("wgpu-cache-write".into())
                .spawn(f)
            {
                guard.push(handle);
            }
        }
    }

    pub fn flush(&self) {
        let handles = if let Ok(mut guard) = self.handles.lock() {
            std::mem::take(&mut *guard)
        } else {
            return;
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl Drop for CacheWriterPool {
    fn drop(&mut self) {
        self.flush();
    }
}

pub fn write_atomic_and_prune(
    path: &Path,
    bytes: &[u8],
    max_cache_bytes: u64,
) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache path has no parent directory",
        ));
    };
    fs::create_dir_all(parent)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp_path = PathBuf::from(tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if max_cache_bytes > 0 {
        prune_cache_dir(parent, path, max_cache_bytes);
    }
    Ok(())
}

fn prune_cache_dir(dir: &Path, keep: &Path, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        if fname.contains(".tmp.") {
            if now.duration_since(mtime).unwrap_or_default() > Duration::from_secs(3600) {
                let _ = fs::remove_file(&p);
            }
            continue;
        }
        if !(fname.ends_with(".mcache")
            || fname.ends_with(".tcache")
            || (fname.starts_with("shader_db_") && fname.ends_with(".bin")))
        {
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        files.push((p, len, mtime));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|&(_, _, mtime)| mtime);
    for (p, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if p == keep {
            continue;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

// ---------------------------------------------------------------------------
// Search directories & loose override fingerprinting
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct SearchDirs {
    pub game_dirs: Vec<PathBuf>,
}

impl SearchDirs {
    pub fn from_engine(ri: &RefImport) -> Self {
        let root_cvars = [
            c"fs_homeconfigpath",
            c"fs_homedatapath",
            c"fs_homestatepath",
            c"fs_basepath",
            c"fs_apppath",
            c"fs_steampath",
            c"fs_gogpath",
            c"fs_microsoftstorepath",
        ];
        let mut roots: Vec<PathBuf> = Vec::new();
        for cv in root_cvars {
            let s = cvar_string(ri, cv);
            if s.is_empty() {
                continue;
            }
            let p = PathBuf::from(s);
            if !roots.iter().any(|r| r == &p) {
                roots.push(p);
            }
        }
        let mut gamedirs: Vec<String> = Vec::new();
        for cv in [c"com_basegame", c"fs_basegame", c"fs_game"] {
            let s = cvar_string(ri, cv);
            if s.is_empty() {
                continue;
            }
            if !gamedirs.iter().any(|g| g.eq_ignore_ascii_case(&s)) {
                gamedirs.push(s);
            }
        }
        if gamedirs.is_empty() && !roots.is_empty() {
            gamedirs.push("main".into());
        }
        let mut game_dirs = Vec::new();
        for root in &roots {
            for gd in &gamedirs {
                let candidate = root.join(gd);
                if candidate.is_dir() && !game_dirs.iter().any(|d| d == &candidate) {
                    game_dirs.push(candidate);
                }
            }
        }
        Self { game_dirs }
    }
}

fn meta_mtime(meta: &fs::Metadata) -> (i64, u32) {
    match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => {
                let d = e.duration();
                (-(d.as_secs() as i64), d.subsec_nanos())
            }
        },
        Err(_) => (0, 0),
    }
}

pub fn fingerprint_loose_scripts(dirs: &SearchDirs) -> [u8; 32] {
    let mut entries: Vec<(String, u64, i64, u32)> = Vec::new();
    for gd in &dirs.game_dirs {
        let scripts_dir = gd.join("scripts");
        let Ok(read_dir) = fs::read_dir(&scripts_dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            let p = item.path();
            let is_shader = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("shader"));
            if !is_shader {
                continue;
            }
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let (sec, nsec) = meta_mtime(&meta);
            entries.push((p.to_string_lossy().into_owned(), meta.len(), sec, nsec));
        }
    }
    entries.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"loose-scripts-v1");
    hasher.update(&(entries.len() as u64).to_le_bytes());
    for (path, len, sec, nsec) in entries {
        hasher.update(&(path.len() as u32).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&len.to_le_bytes());
        hasher.update(&sec.to_le_bytes());
        hasher.update(&nsec.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LooseDirStamp {
    pub path: String,
    pub exists: bool,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LooseFileStamp {
    pub path: String,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
}

#[derive(Clone, Debug, Default)]
pub struct LooseTracker {
    top_dirs: Vec<LooseDirStamp>,
    /// `(game_dir, top_subdir_lower)` pairs that currently exist on disk.
    active_roots: Vec<(PathBuf, &'static str)>,
    extra_dirs: BTreeSet<PathBuf>,
    files: HashMap<PathBuf, LooseFileStamp>,
}

const TRACKED_SUBDIRS: [&str; 6] = ["maps", "textures", "models", "env", "gfx", "sprites"];

impl LooseTracker {
    pub fn new(dirs: &SearchDirs) -> Self {
        let mut top_dirs = Vec::new();
        let mut active_roots = Vec::new();
        for gd in &dirs.game_dirs {
            for &sub in &TRACKED_SUBDIRS {
                let p = gd.join(sub);
                match fs::metadata(&p) {
                    Ok(meta) if meta.is_dir() => {
                        let (sec, nsec) = meta_mtime(&meta);
                        top_dirs.push(LooseDirStamp {
                            path: p.to_string_lossy().into_owned(),
                            exists: true,
                            mtime_sec: sec,
                            mtime_nsec: nsec,
                        });
                        active_roots.push((gd.clone(), sub));
                    }
                    _ => {
                        top_dirs.push(LooseDirStamp {
                            path: p.to_string_lossy().into_owned(),
                            exists: false,
                            mtime_sec: 0,
                            mtime_nsec: 0,
                        });
                    }
                }
            }
        }
        Self {
            top_dirs,
            active_roots,
            extra_dirs: BTreeSet::new(),
            files: HashMap::new(),
        }
    }

    pub fn record_asset(&mut self, rel_qpath: &str) {
        if self.active_roots.is_empty() {
            return;
        }
        let norm = rel_qpath.replace('\\', "/");
        let norm = norm.trim_start_matches('/');
        let first = norm.split('/').next().unwrap_or("");
        for (gd, sub) in &self.active_roots {
            if !first.eq_ignore_ascii_case(sub) {
                continue;
            }
            let full = gd.join(norm);
            if let Some(parent) = full.parent()
                && parent != gd.join(sub)
                && parent.is_dir()
            {
                self.extra_dirs.insert(parent.to_path_buf());
            }
            if !self.files.contains_key(&full)
                && let Ok(meta) = fs::metadata(&full)
                && meta.is_file()
            {
                let (sec, nsec) = meta_mtime(&meta);
                self.files.insert(
                    full.clone(),
                    LooseFileStamp {
                        path: full.to_string_lossy().into_owned(),
                        size: meta.len(),
                        mtime_sec: sec,
                        mtime_nsec: nsec,
                    },
                );
            }
        }
    }

    pub fn finalize(&self) -> (Vec<LooseDirStamp>, Vec<LooseFileStamp>) {
        let mut dirs = self.top_dirs.clone();
        for extra in &self.extra_dirs {
            if let Ok(meta) = fs::metadata(extra)
                && meta.is_dir()
            {
                let (sec, nsec) = meta_mtime(&meta);
                dirs.push(LooseDirStamp {
                    path: extra.to_string_lossy().into_owned(),
                    exists: true,
                    mtime_sec: sec,
                    mtime_nsec: nsec,
                });
            }
        }
        let mut files: Vec<LooseFileStamp> = self.files.values().cloned().collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        (dirs, files)
    }

    pub fn verify_stamps(dirs: &[LooseDirStamp], files: &[LooseFileStamp]) -> bool {
        for d in dirs {
            match fs::metadata(&d.path) {
                Ok(meta) if meta.is_dir() => {
                    if !d.exists {
                        return false;
                    }
                    let (sec, nsec) = meta_mtime(&meta);
                    if sec != d.mtime_sec || nsec != d.mtime_nsec {
                        return false;
                    }
                }
                _ => {
                    if d.exists {
                        return false;
                    }
                }
            }
        }
        for f in files {
            let Ok(meta) = fs::metadata(&f.path) else {
                return false;
            };
            if !meta.is_file() || meta.len() != f.size {
                return false;
            }
            let (sec, nsec) = meta_mtime(&meta);
            if sec != f.mtime_sec || nsec != f.mtime_nsec {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Bounds-checked little-endian binary reader / writer
// ---------------------------------------------------------------------------

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }
    fn len(&self) -> usize {
        self.buf.len()
    }
    fn align_to(&mut self, align: usize) {
        debug_assert!(align.is_power_of_two());
        let rem = self.buf.len() & (align - 1);
        if rem != 0 {
            self.buf.resize(self.buf.len() + (align - rem), 0);
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }
    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn write_f32(&mut self, v: f32) {
        self.write_u32(v.to_bits());
    }
    fn write_v3(&mut self, v: V3) {
        for c in v {
            self.write_f32(c);
        }
    }
    fn write_bounds(&mut self, b: Bounds) {
        self.write_v3(b.0);
        self.write_v3(b.1);
    }
    fn write_bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn write_str(&mut self, s: &str) {
        self.write_u32(s.len() as u32);
        self.write_bytes(s.as_bytes());
    }
    fn write_opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(v) => {
                self.write_u8(1);
                self.write_str(v);
            }
            None => self.write_u8(0),
        }
    }
    fn write_bytes_aligned(&mut self, bytes: &[u8], align: usize) -> (u64, u64) {
        self.align_to(align);
        let offset = self.buf.len() as u64;
        self.buf.extend_from_slice(bytes);
        (offset, bytes.len() as u64)
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn read_bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }
    fn read_u8(&mut self) -> Option<u8> {
        Some(self.read_bytes(1)?[0])
    }
    fn read_bool(&mut self) -> Option<bool> {
        match self.read_u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn read_u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.read_bytes(2)?.try_into().ok()?))
    }
    fn read_u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.read_bytes(4)?.try_into().ok()?))
    }
    fn read_i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.read_bytes(4)?.try_into().ok()?))
    }
    fn read_u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.read_bytes(8)?.try_into().ok()?))
    }
    fn read_i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.read_bytes(8)?.try_into().ok()?))
    }
    fn read_f32(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.read_u32()?))
    }
    fn read_v3(&mut self) -> Option<V3> {
        Some([self.read_f32()?, self.read_f32()?, self.read_f32()?])
    }
    fn read_bounds(&mut self) -> Option<Bounds> {
        Some(Bounds(self.read_v3()?, self.read_v3()?))
    }
    fn read_str(&mut self) -> Option<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    }
    fn read_opt_str(&mut self) -> Option<Option<String>> {
        match self.read_u8()? {
            0 => Some(None),
            1 => Some(Some(self.read_str()?)),
            _ => None,
        }
    }
}

fn slice_pod<'a, T: Pod>(buf: &'a [u8], offset: u64, count: usize) -> Option<Cow<'a, [T]>> {
    let start = usize::try_from(offset).ok()?;
    let byte_len = count.checked_mul(size_of::<T>())?;
    let end = start.checked_add(byte_len)?;
    let sub = buf.get(start..end)?;
    if (sub.as_ptr() as usize).is_multiple_of(align_of::<T>()) {
        Some(Cow::Borrowed(bytemuck::cast_slice(sub)))
    } else {
        Some(Cow::Owned(bytemuck::pod_collect_to_vec(sub)))
    }
}

fn write_loose_stamps(w: &mut BinWriter, dirs: &[LooseDirStamp], files: &[LooseFileStamp]) {
    w.write_u32(dirs.len() as u32);
    for d in dirs {
        w.write_str(&d.path);
        w.write_bool(d.exists);
        w.write_i64(d.mtime_sec);
        w.write_u32(d.mtime_nsec);
    }
    w.write_u32(files.len() as u32);
    for f in files {
        w.write_str(&f.path);
        w.write_u64(f.size);
        w.write_i64(f.mtime_sec);
        w.write_u32(f.mtime_nsec);
    }
}

fn read_loose_stamps(r: &mut BinReader<'_>) -> Option<(Vec<LooseDirStamp>, Vec<LooseFileStamp>)> {
    let dir_count = r.read_u32()? as usize;
    if dir_count > 100_000 {
        return None;
    }
    let mut dirs = Vec::with_capacity(dir_count);
    for _ in 0..dir_count {
        dirs.push(LooseDirStamp {
            path: r.read_str()?,
            exists: r.read_bool()?,
            mtime_sec: r.read_i64()?,
            mtime_nsec: r.read_u32()?,
        });
    }
    let file_count = r.read_u32()? as usize;
    if file_count > 100_000 {
        return None;
    }
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        files.push(LooseFileStamp {
            path: r.read_str()?,
            size: r.read_u64()?,
            mtime_sec: r.read_i64()?,
            mtime_nsec: r.read_u32()?,
        });
    }
    Some((dirs, files))
}

// ---------------------------------------------------------------------------
// Part 1: Persistent Mmap `shader_db.bin` (Open-addressed hash table)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShaderBucket {
    key_hash: u64,
    record_offset: u32,
    key_len: u32,
}

const SHADER_DB_HEADER_SIZE: usize = 64;

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn encode_blend_factor(f: wgpu::BlendFactor) -> u8 {
    use wgpu::BlendFactor as F;
    match f {
        F::Zero => 0,
        F::One => 1,
        F::Src => 2,
        F::OneMinusSrc => 3,
        F::SrcAlpha => 4,
        F::OneMinusSrcAlpha => 5,
        F::Dst => 6,
        F::OneMinusDst => 7,
        F::DstAlpha => 8,
        F::OneMinusDstAlpha => 9,
        F::SrcAlphaSaturated => 10,
        _ => 1,
    }
}

fn decode_blend_factor(v: u8) -> Option<wgpu::BlendFactor> {
    use wgpu::BlendFactor as F;
    Some(match v {
        0 => F::Zero,
        1 => F::One,
        2 => F::Src,
        3 => F::OneMinusSrc,
        4 => F::SrcAlpha,
        5 => F::OneMinusSrcAlpha,
        6 => F::Dst,
        7 => F::OneMinusDst,
        8 => F::DstAlpha,
        9 => F::OneMinusDstAlpha,
        10 => F::SrcAlphaSaturated,
        _ => return None,
    })
}

fn write_wave(w: &mut BinWriter, wave: Wave) {
    let tag = match wave.shape {
        WaveShape::Sin => 0,
        WaveShape::Triangle => 1,
        WaveShape::Square => 2,
        WaveShape::Sawtooth => 3,
        WaveShape::InverseSawtooth => 4,
    };
    w.write_u8(tag);
    w.write_f32(wave.base);
    w.write_f32(wave.amplitude);
    w.write_f32(wave.phase);
    w.write_f32(wave.frequency);
}

fn read_wave(r: &mut BinReader<'_>) -> Option<Wave> {
    let shape = match r.read_u8()? {
        0 => WaveShape::Sin,
        1 => WaveShape::Triangle,
        2 => WaveShape::Square,
        3 => WaveShape::Sawtooth,
        4 => WaveShape::InverseSawtooth,
        _ => return None,
    };
    Some(Wave {
        shape,
        base: r.read_f32()?,
        amplitude: r.read_f32()?,
        phase: r.read_f32()?,
        frequency: r.read_f32()?,
    })
}

fn write_generator<const N: usize>(w: &mut BinWriter, g: Generator<N>) {
    match g {
        Generator::Identity => w.write_u8(0),
        Generator::Global => w.write_u8(1),
        Generator::InverseGlobal => w.write_u8(2),
        Generator::InverseVertex => w.write_u8(3),
        Generator::Constant(vals) => {
            w.write_u8(4);
            for v in vals {
                w.write_f32(v);
            }
        }
        Generator::Wave(wave) => {
            w.write_u8(5);
            write_wave(w, wave);
        }
    }
}

fn read_generator<const N: usize>(r: &mut BinReader<'_>) -> Option<Generator<N>> {
    Some(match r.read_u8()? {
        0 => Generator::Identity,
        1 => Generator::Global,
        2 => Generator::InverseGlobal,
        3 => Generator::InverseVertex,
        4 => {
            let mut vals = [0.0f32; N];
            for v in &mut vals {
                *v = r.read_f32()?;
            }
            Generator::Constant(vals)
        }
        5 => Generator::Wave(read_wave(r)?),
        _ => return None,
    })
}

fn write_sky_parms(w: &mut BinWriter, p: &SkyParms) {
    w.write_opt_str(p.farbox.as_deref());
    w.write_f32(p.cloud_height);
    w.write_opt_str(p.nearbox.as_deref());
}

fn read_sky_parms(r: &mut BinReader<'_>) -> Option<SkyParms> {
    Some(SkyParms {
        farbox: r.read_opt_str()?,
        cloud_height: r.read_f32()?,
        nearbox: r.read_opt_str()?,
    })
}

fn write_material(w: &mut BinWriter, m: &Material) {
    w.write_bool(m.sky.portal_sky);
    w.write_u8(match m.sky.cull {
        SkyCull::Front => 0,
        SkyCull::Back => 1,
        SkyCull::TwoSided => 2,
    });
    w.write_u32(m.sky.surface_flags);
    match &m.sky.parms {
        Some(p) => {
            w.write_u8(1);
            write_sky_parms(w, p);
        }
        None => w.write_u8(0),
    }
    w.write_u8(match m.sprite_gen {
        SpriteGen::Parallel => 0,
        SpriteGen::ParallelOriented => 1,
        SpriteGen::ParallelUpright => 2,
        SpriteGen::Oriented => 3,
    });
    w.write_f32(m.sprite_scale);
    w.write_bool(m.autosprite);
    w.write_u8(match m.cull {
        CullMode::Back => 0,
        CullMode::Front => 1,
        CullMode::None => 2,
    });
    w.write_bool(m.polygon_offset);
    w.write_bool(m.no_mipmaps);
    w.write_bool(m.no_picmip);

    w.write_u32(m.deforms.len() as u32);
    for d in &m.deforms {
        match *d {
            Deform::AutoSprite => w.write_u8(0),
            Deform::AutoSprite2 => w.write_u8(1),
            Deform::Wave { div, wave } => {
                w.write_u8(2);
                w.write_f32(div);
                write_wave(w, wave);
            }
            Deform::Bulge {
                width,
                height,
                speed,
            } => {
                w.write_u8(3);
                w.write_f32(width);
                w.write_f32(height);
                w.write_f32(speed);
            }
            Deform::Move { dir, wave } => {
                w.write_u8(4);
                w.write_v3(dir);
                write_wave(w, wave);
            }
        }
    }

    w.write_u32(m.stages.len() as u32);
    for s in &m.stages {
        w.write_u32(s.frames.len() as u32);
        for f in &s.frames {
            w.write_str(f);
        }
        w.write_u32(s.texmods.len() as u32);
        for tm in &s.texmods {
            match *tm {
                TexMod::Scale([x, y]) => {
                    w.write_u8(0);
                    w.write_f32(x);
                    w.write_f32(y);
                }
                TexMod::Scroll([x, y]) => {
                    w.write_u8(1);
                    w.write_f32(x);
                    w.write_f32(y);
                }
                TexMod::Rotate(deg) => {
                    w.write_u8(2);
                    w.write_f32(deg);
                }
                TexMod::Stretch(wave) => {
                    w.write_u8(3);
                    write_wave(w, wave);
                }
                TexMod::Transform {
                    m00,
                    m01,
                    m10,
                    m11,
                    t0,
                    t1,
                } => {
                    w.write_u8(4);
                    for v in [m00, m01, m10, m11, t0, t1] {
                        w.write_f32(v);
                    }
                }
                TexMod::Offset([x, y]) => {
                    w.write_u8(5);
                    w.write_f32(x);
                    w.write_f32(y);
                }
                TexMod::Turb {
                    base,
                    amplitude,
                    phase,
                    frequency,
                } => {
                    w.write_u8(6);
                    for v in [base, amplitude, phase, frequency] {
                        w.write_f32(v);
                    }
                }
                TexMod::EntityTranslate => w.write_u8(7),
            }
        }
        w.write_u8(match s.tc_gen {
            TcGen::Base => 0,
            TcGen::Lightmap => 1,
            TcGen::Environment => 2,
        });
        w.write_f32(s.fps);
        w.write_f32(s.phase);
        w.write_bool(s.once);
        write_generator(w, s.rgb_gen);
        write_generator(w, s.alpha_gen);
        w.write_bool(s.clamp);
        w.write_bool(s.lightmap);
        let (src_f, dst_f) = s.blend.factors();
        w.write_u8(encode_blend_factor(src_f));
        w.write_u8(encode_blend_factor(dst_f));
        w.write_u8(match s.test {
            AlphaTest::None => 0,
            AlphaTest::GreaterZero => 1,
            AlphaTest::LessHalf => 2,
            AlphaTest::AtLeastHalf => 3,
            AlphaTest::LessFoliage1 => 4,
            AlphaTest::AtLeastFoliage1 => 5,
            AlphaTest::LessFoliage2 => 6,
            AlphaTest::AtLeastFoliage2 => 7,
        });
    }
}

fn read_material(r: &mut BinReader<'_>) -> Option<Material> {
    let portal_sky = r.read_bool()?;
    let sky_cull = match r.read_u8()? {
        0 => SkyCull::Front,
        1 => SkyCull::Back,
        2 => SkyCull::TwoSided,
        _ => return None,
    };
    let surface_flags = r.read_u32()?;
    let parms = match r.read_u8()? {
        0 => None,
        1 => Some(read_sky_parms(r)?),
        _ => return None,
    };
    let sky = SkyShader {
        parms,
        portal_sky,
        cull: sky_cull,
        surface_flags,
    };
    let sprite_gen = match r.read_u8()? {
        0 => SpriteGen::Parallel,
        1 => SpriteGen::ParallelOriented,
        2 => SpriteGen::ParallelUpright,
        3 => SpriteGen::Oriented,
        _ => return None,
    };
    let sprite_scale = r.read_f32()?;
    let autosprite = r.read_bool()?;
    let cull = match r.read_u8()? {
        0 => CullMode::Back,
        1 => CullMode::Front,
        2 => CullMode::None,
        _ => return None,
    };
    let polygon_offset = r.read_bool()?;
    let no_mipmaps = r.read_bool()?;
    let no_picmip = r.read_bool()?;

    let deform_count = r.read_u32()? as usize;
    if deform_count > 1024 {
        return None;
    }
    let mut deforms = Vec::with_capacity(deform_count);
    for _ in 0..deform_count {
        let d = match r.read_u8()? {
            0 => Deform::AutoSprite,
            1 => Deform::AutoSprite2,
            2 => Deform::Wave {
                div: r.read_f32()?,
                wave: read_wave(r)?,
            },
            3 => Deform::Bulge {
                width: r.read_f32()?,
                height: r.read_f32()?,
                speed: r.read_f32()?,
            },
            4 => Deform::Move {
                dir: r.read_v3()?,
                wave: read_wave(r)?,
            },
            _ => return None,
        };
        deforms.push(d);
    }

    let stage_count = r.read_u32()? as usize;
    if stage_count > 1024 {
        return None;
    }
    let mut stages = Vec::with_capacity(stage_count);
    for _ in 0..stage_count {
        let frame_count = r.read_u32()? as usize;
        if frame_count > 4096 {
            return None;
        }
        let mut frames = Vec::with_capacity(frame_count);
        for _ in 0..frame_count {
            frames.push(r.read_str()?);
        }
        let tm_count = r.read_u32()? as usize;
        if tm_count > 1024 {
            return None;
        }
        let mut texmods = Vec::with_capacity(tm_count);
        for _ in 0..tm_count {
            let tm = match r.read_u8()? {
                0 => TexMod::Scale([r.read_f32()?, r.read_f32()?]),
                1 => TexMod::Scroll([r.read_f32()?, r.read_f32()?]),
                2 => TexMod::Rotate(r.read_f32()?),
                3 => TexMod::Stretch(read_wave(r)?),
                4 => TexMod::Transform {
                    m00: r.read_f32()?,
                    m01: r.read_f32()?,
                    m10: r.read_f32()?,
                    m11: r.read_f32()?,
                    t0: r.read_f32()?,
                    t1: r.read_f32()?,
                },
                5 => TexMod::Offset([r.read_f32()?, r.read_f32()?]),
                6 => TexMod::Turb {
                    base: r.read_f32()?,
                    amplitude: r.read_f32()?,
                    phase: r.read_f32()?,
                    frequency: r.read_f32()?,
                },
                7 => TexMod::EntityTranslate,
                _ => return None,
            };
            texmods.push(tm);
        }
        let tc_gen = match r.read_u8()? {
            0 => TcGen::Base,
            1 => TcGen::Lightmap,
            2 => TcGen::Environment,
            _ => return None,
        };
        let fps = r.read_f32()?;
        let phase = r.read_f32()?;
        let once = r.read_bool()?;
        let rgb_gen = read_generator::<3>(r)?;
        let alpha_gen = read_generator::<1>(r)?;
        let clamp = r.read_bool()?;
        let lightmap = r.read_bool()?;
        let src_f = decode_blend_factor(r.read_u8()?)?;
        let dst_f = decode_blend_factor(r.read_u8()?)?;
        let blend = Blend::from_factors(src_f, dst_f);
        let test = match r.read_u8()? {
            0 => AlphaTest::None,
            1 => AlphaTest::GreaterZero,
            2 => AlphaTest::LessHalf,
            3 => AlphaTest::AtLeastHalf,
            4 => AlphaTest::LessFoliage1,
            5 => AlphaTest::AtLeastFoliage1,
            6 => AlphaTest::LessFoliage2,
            7 => AlphaTest::AtLeastFoliage2,
            _ => return None,
        };
        stages.push(Stage {
            frames,
            texmods,
            tc_gen,
            fps,
            phase,
            once,
            rgb_gen,
            alpha_gen,
            clamp,
            lightmap,
            blend,
            test,
        });
    }

    Some(Material {
        sky,
        stages,
        sprite_gen,
        sprite_scale,
        autosprite,
        cull,
        polygon_offset,
        no_mipmaps,
        no_picmip,
        deforms,
    })
}

/// Serialize `Materials` into an open-addressed hash table binary blob (`MHSHDB01`).
pub fn serialize_shader_db(materials: &Materials, manifest_key16: [u8; 16]) -> Option<Vec<u8>> {
    let entry_count = materials.len();
    let bucket_count = entry_count.saturating_mul(2).next_power_of_two().max(16);
    let buckets_offset = SHADER_DB_HEADER_SIZE;
    let buckets_bytes = bucket_count.checked_mul(size_of::<ShaderBucket>())?;
    let records_offset = buckets_offset.checked_add(buckets_bytes)?;

    let mut records = BinWriter::with_capacity(entry_count * 96);
    let mut buckets = vec![ShaderBucket::zeroed(); bucket_count];
    let mask = bucket_count - 1;

    // Sort keys deterministically so serialized bytes are 100% reproducible.
    let mut keys: Vec<&String> = materials.keys().collect();
    keys.sort_unstable();

    for key in keys {
        let mat = &materials[key];
        let rec_rel = records.len();
        let rec_abs = u32::try_from(records_offset.checked_add(rec_rel)?).ok()?;
        let key_len = u32::try_from(key.len()).ok()?;
        records.write_bytes(key.as_bytes());
        write_material(&mut records, mat);

        let h = fnv1a_64(key.as_bytes());
        let mut slot = (h as usize) & mask;
        while buckets[slot].record_offset != 0 {
            slot = (slot + 1) & mask;
        }
        buckets[slot] = ShaderBucket {
            key_hash: h,
            record_offset: rec_abs,
            key_len,
        };
    }

    let total_size = records_offset.checked_add(records.len())?;
    let total_u32 = u32::try_from(total_size).ok()?;

    let mut out = BinWriter::with_capacity(total_size);
    out.write_bytes(&SHADER_DB_MAGIC);
    out.write_u32(SHADER_DB_VERSION);
    out.write_u32(ARCH_FLAGS);
    out.write_bytes(&manifest_key16);
    out.write_u32(entry_count as u32);
    out.write_u32(bucket_count as u32);
    out.write_u32(buckets_offset as u32);
    out.write_u32(records_offset as u32);
    out.write_u32(total_u32);
    let crc_pos = out.len();
    out.write_u32(0); // placeholder for payload_crc32
    out.write_u64(0); // reserved
    debug_assert_eq!(out.len(), SHADER_DB_HEADER_SIZE);

    out.write_bytes(bytemuck::cast_slice(&buckets));
    out.write_bytes(&records.buf);
    debug_assert_eq!(out.len(), total_size);

    let crc = crc32fast::hash(&out.buf[56..]);
    out.buf[crc_pos..crc_pos + 4].copy_from_slice(&crc.to_le_bytes());
    Some(out.buf)
}

#[derive(Clone, Copy)]
struct ShaderDbHeader {
    entry_count: usize,
    bucket_count: usize,
    buckets_offset: usize,
    records_offset: usize,
}

fn validate_shader_db_bytes(bytes: &[u8], expected_key16: [u8; 16]) -> Option<ShaderDbHeader> {
    if bytes.len() < SHADER_DB_HEADER_SIZE {
        return None;
    }
    if bytes[..8] != SHADER_DB_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let arch = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if version != SHADER_DB_VERSION || arch != ARCH_FLAGS {
        return None;
    }
    if bytes[16..32] != expected_key16 {
        return None;
    }
    let entry_count = u32::from_le_bytes(bytes[32..36].try_into().ok()?) as usize;
    let bucket_count = u32::from_le_bytes(bytes[36..40].try_into().ok()?) as usize;
    let buckets_offset = u32::from_le_bytes(bytes[40..44].try_into().ok()?) as usize;
    let records_offset = u32::from_le_bytes(bytes[44..48].try_into().ok()?) as usize;
    let total_size = u32::from_le_bytes(bytes[48..52].try_into().ok()?) as usize;
    let stored_crc = u32::from_le_bytes(bytes[52..56].try_into().ok()?);

    if total_size != bytes.len()
        || !bucket_count.is_power_of_two()
        || buckets_offset < SHADER_DB_HEADER_SIZE
    {
        return None;
    }
    let buckets_end =
        buckets_offset.checked_add(bucket_count.checked_mul(size_of::<ShaderBucket>())?)?;
    if buckets_end > records_offset || records_offset > bytes.len() {
        return None;
    }
    let actual_crc = crc32fast::hash(&bytes[56..]);
    if actual_crc != stored_crc {
        return None;
    }
    Some(ShaderDbHeader {
        entry_count,
        bucket_count,
        buckets_offset,
        records_offset,
    })
}

fn shader_db_lookup_bytes(bytes: &[u8], hdr: ShaderDbHeader, key: &str) -> Option<Material> {
    let key_bytes = key.as_bytes();
    let h = fnv1a_64(key_bytes);
    let mask = hdr.bucket_count - 1;
    let mut slot = (h as usize) & mask;
    let bucket_bytes = &bytes
        [hdr.buckets_offset..hdr.buckets_offset + hdr.bucket_count * size_of::<ShaderBucket>()];
    let aligned = (bucket_bytes.as_ptr() as usize).is_multiple_of(align_of::<ShaderBucket>());
    let buckets_slice: Option<&[ShaderBucket]> =
        aligned.then(|| bytemuck::cast_slice(bucket_bytes));

    for _ in 0..hdr.bucket_count {
        let bucket = match buckets_slice {
            Some(s) => s[slot],
            None => {
                let off = slot * size_of::<ShaderBucket>();
                *bytemuck::from_bytes::<ShaderBucket>(
                    &bucket_bytes[off..off + size_of::<ShaderBucket>()],
                )
            }
        };
        if bucket.record_offset == 0 {
            return None;
        }
        if bucket.key_hash == h && bucket.key_len as usize == key_bytes.len() {
            let rec_off = bucket.record_offset as usize;
            let val_off = rec_off.checked_add(key_bytes.len())?;
            if rec_off >= hdr.records_offset && bytes.get(rec_off..val_off) == Some(key_bytes) {
                let mut reader = BinReader::new(bytes.get(val_off..)?);
                return read_material(&mut reader);
            }
        }
        slot = (slot + 1) & mask;
    }
    None
}

pub struct ShaderDbMmap {
    mmap: Mmap,
    hdr: ShaderDbHeader,
}

impl ShaderDbMmap {
    pub fn open(path: &Path, expected_key16: [u8; 16]) -> Option<Self> {
        let file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() < SHADER_DB_HEADER_SIZE as u64 {
            return None;
        }
        // SAFETY: Cache files are written atomically to temporary paths and renamed
        // into place; they are never mutated in place while mapped.
        let mmap = unsafe { Mmap::map(&file).ok()? };
        let hdr = validate_shader_db_bytes(&mmap, expected_key16)?;
        Some(Self { mmap, hdr })
    }

    pub fn len(&self) -> usize {
        self.hdr.entry_count
    }

    pub fn get(&self, key: &str) -> Option<Material> {
        shader_db_lookup_bytes(&self.mmap, self.hdr, key)
    }
}

pub enum MaterialRef<'a> {
    Borrowed(&'a Material),
    Cached(Rc<Material>),
}

impl Deref for MaterialRef<'_> {
    type Target = Material;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(m) => m,
            Self::Cached(m) => m,
        }
    }
}

pub enum MaterialDb {
    Parsed(Arc<Materials>),
    Mmap {
        db: ShaderDbMmap,
        cache: RefCell<HashMap<String, Option<Rc<Material>>>>,
    },
}

impl MaterialDb {
    pub fn from_map(map: Materials) -> Self {
        Self::Parsed(Arc::new(map))
    }

    pub fn from_mmap(db: ShaderDbMmap) -> Self {
        Self::Mmap {
            db,
            cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Parsed(map) => map.len(),
            Self::Mmap { db, .. } => db.len(),
        }
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, key: &str) -> Option<MaterialRef<'_>> {
        match self {
            Self::Parsed(map) => map.get(key).map(MaterialRef::Borrowed),
            Self::Mmap { db, cache } => {
                if let Some(cached) = cache.borrow().get(key) {
                    return cached.as_ref().map(|m| MaterialRef::Cached(Rc::clone(m)));
                }
                let parsed = db.get(key).map(Rc::new);
                let out = parsed.as_ref().map(|m| MaterialRef::Cached(Rc::clone(m)));
                cache.borrow_mut().insert(key.to_owned(), parsed);
                out
            }
        }
    }
}

pub fn compute_shader_db_key16(manifest_hash: &str, loose_scripts_fp: [u8; 32]) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    h.update(&SHADER_DB_MAGIC);
    h.update(&SHADER_DB_VERSION.to_le_bytes());
    h.update(&ARCH_FLAGS.to_le_bytes());
    h.update(&(manifest_hash.len() as u32).to_le_bytes());
    h.update(manifest_hash.as_bytes());
    h.update(&loose_scripts_fp);
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize().as_bytes()[..16]);
    out
}

/// Load `MaterialDb` from warm `shader_db_v1_<key16>.bin` mmap cache if valid, or parse
/// all `.shader` scripts in parallel and atomically persist the DB on a background thread.
/// Returns `(db, shader_db_key16, cache_hit)`.
pub fn load_or_build_materials(
    ri: &RefImport,
    writers: &CacheWriterPool,
) -> (MaterialDb, [u8; 16], bool) {
    let dir = cache_dir(ri);
    let max_bytes = cache_max_bytes(ri);
    let search_dirs = SearchDirs::from_engine(ri);
    let loose_fp = fingerprint_loose_scripts(&search_dirs);
    let manifest_cvar = cvar_string(ri, c"fs_pak_manifest_hash");

    // Fast path when fs_pak_manifest_hash is populated: check mmap cache without even calling FS_ListFiles.
    if !manifest_cvar.is_empty() {
        let key16 = compute_shader_db_key16(&manifest_cvar, loose_fp);
        if let Some(cache_root) = &dir {
            let db_path = cache_root.join(format!("shader_db_v1_{}.bin", hex16(&key16)));
            if let Some(mmap_db) = ShaderDbMmap::open(&db_path, key16) {
                return (MaterialDb::from_mmap(mmap_db), key16, true);
            }
            let parsed = Arc::new(assets::materials(ri));
            let bg_map = Arc::clone(&parsed);
            writers.spawn(move || {
                if let Some(blob) = serialize_shader_db(&bg_map, key16) {
                    let _ = write_atomic_and_prune(&db_path, &blob, max_bytes);
                }
            });
            return (MaterialDb::Parsed(parsed), key16, false);
        }
        return (MaterialDb::from_map(assets::materials(ri)), key16, false);
    }

    // Fallback when fs_pak_manifest_hash is empty (e.g. USE_RUST_CORE=OFF):
    // hash the script list + lengths; if cache_dir is available, still accelerate warm startup.
    let names = assets::list_shader_files(ri);
    let mut fallback_hasher = blake3::Hasher::new();
    fallback_hasher.update(b"shader-list-fallback-v1");
    fallback_hasher.update(&(names.len() as u32).to_le_bytes());
    let mut all_lengths_known = !names.is_empty();
    for file in &names {
        let qpath = format!("scripts/{file}");
        fallback_hasher.update(&(file.len() as u32).to_le_bytes());
        fallback_hasher.update(file.as_bytes());
        if let Some(len) = assets::file_len(ri, &qpath) {
            fallback_hasher.update(&len.to_le_bytes());
        } else {
            all_lengths_known = false;
        }
    }
    let fallback_manifest = hex16(fallback_hasher.finalize().as_bytes());
    let key16 = compute_shader_db_key16(&fallback_manifest, loose_fp);

    if all_lengths_known && let Some(cache_root) = &dir {
        let db_path = cache_root.join(format!("shader_db_v1_{}.bin", hex16(&key16)));
        if let Some(mmap_db) = ShaderDbMmap::open(&db_path, key16) {
            return (MaterialDb::from_mmap(mmap_db), key16, true);
        }
        let parsed = Arc::new(assets::materials_from_names(ri, &names));
        let bg_map = Arc::clone(&parsed);
        writers.spawn(move || {
            if let Some(blob) = serialize_shader_db(&bg_map, key16) {
                let _ = write_atomic_and_prune(&db_path, &blob, max_bytes);
            }
        });
        return (MaterialDb::Parsed(parsed), key16, false);
    }

    (
        MaterialDb::from_map(assets::materials_from_names(ri, &names)),
        key16,
        false,
    )
}

// ---------------------------------------------------------------------------
// Part 2: World `.mcache` (MHMCACHE)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct WorldCacheConfig {
    pub map_qpath: String,
    pub bsp_len: u64,
    pub bsp_blake3: Option<[u8; 32]>,
    pub pak_manifest_hash: String,
    pub shader_db_key16: [u8; 16],
    pub picmip: u32,
    pub picmip_cap: i32,
    pub load_jpg: bool,
    pub compressed: bool,
    pub overbright_bits: i32,
    pub map_overbright_bits: i32,
    pub max_texture_size: u32,
}

impl WorldCacheConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn from_engine(
        ri: &RefImport,
        map_qpath: &str,
        bsp_len: u64,
        bsp_blake3: Option<[u8; 32]>,
        shader_db_key16: [u8; 16],
        picmip: u32,
        image_options: ImageOptions,
        max_texture_size: u32,
    ) -> Self {
        let pak_manifest_hash = cvar_string(ri, c"fs_pak_manifest_hash");
        let picmip_cap = cvar_int_or_default(ri, c"r_picmip_cap", c"0", 0, ARCHIVE | LATCH);
        let overbright_bits =
            cvar_int_or_default(ri, c"r_overBrightBits", c"0", 0, ARCHIVE | LATCH);
        let map_overbright_bits = cvar_int_or_default(ri, c"r_mapOverBrightBits", c"1", 1, LATCH);
        Self {
            map_qpath: map_qpath.replace('\\', "/").to_ascii_lowercase(),
            bsp_len,
            bsp_blake3,
            pak_manifest_hash,
            shader_db_key16,
            picmip,
            picmip_cap,
            load_jpg: image_options.load_jpg,
            compressed: image_options.compressed,
            overbright_bits,
            map_overbright_bits,
            max_texture_size,
        }
    }

    pub fn config_hash(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&MCACHE_MAGIC);
        h.update(&MCACHE_VERSION.to_le_bytes());
        h.update(&ARCH_FLAGS.to_le_bytes());
        h.update(&(self.map_qpath.len() as u32).to_le_bytes());
        h.update(self.map_qpath.as_bytes());
        h.update(&self.bsp_len.to_le_bytes());
        match self.bsp_blake3 {
            Some(b) => {
                h.update(&[1]);
                h.update(&b);
            }
            None => {
                h.update(&[0]);
            }
        }
        h.update(&(self.pak_manifest_hash.len() as u32).to_le_bytes());
        h.update(self.pak_manifest_hash.as_bytes());
        h.update(&self.shader_db_key16);
        h.update(&self.picmip.to_le_bytes());
        h.update(&self.picmip_cap.to_le_bytes());
        h.update(&[u8::from(self.load_jpg), u8::from(self.compressed)]);
        h.update(&self.overbright_bits.to_le_bytes());
        h.update(&self.map_overbright_bits.to_le_bytes());
        h.update(&self.max_texture_size.to_le_bytes());
        *h.finalize().as_bytes()
    }

    pub fn paths(&self, cache_root: &Path) -> WorldCacheKey {
        let config_hash = self.config_hash();
        let key16_hex = hex16(&config_hash);
        let sanitized_map = sanitize_name(&self.map_qpath);
        WorldCacheKey {
            mcache_path: cache_root.join(format!("world_{sanitized_map}_{key16_hex}.mcache")),
            tcache_path: cache_root.join(format!("ent_{sanitized_map}_{key16_hex}.tcache")),
            config_hash,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorldCacheKey {
    pub config_hash: [u8; 32],
    pub mcache_path: PathBuf,
    pub tcache_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct CachedTextureInput {
    pub key: String,
    pub picmip_applied: bool,
    pub mipmaps: bool,
    pub logical_w: u32,
    pub logical_h: u32,
    pub chain: Arc<CpuMipChain>,
}

#[derive(Clone, Debug)]
pub struct CachedTextureMeta {
    pub key: String,
    pub picmip_applied: bool,
    pub mipmaps: bool,
    pub logical_w: u32,
    pub logical_h: u32,
    pub tex_w: u32,
    pub tex_h: u32,
    pub mip_count: u32,
    pub has_transparency: bool,
    pub average_rgb: [f32; 3],
    pub mip_offsets: Vec<u32>,
    pub bulk_offset: u64,
    pub bulk_len: u64,
}

#[derive(Clone, Debug)]
pub struct CachedStaticSurface {
    pub indices: Range<u32>,
    pub bounds: Bounds,
    pub shader_name: Option<String>,
    pub override_handle: i32,
}

#[derive(Clone, Debug)]
pub struct CachedStaticMeshInput {
    pub model_key: String,
    pub vertex_count: u32,
    pub bounds: Bounds,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub surfaces: Vec<CachedStaticSurface>,
}

#[derive(Clone, Debug)]
pub struct CachedStaticMeshMeta {
    pub model_key: String,
    pub vertex_count: u32,
    pub bounds: Bounds,
    pub verts_offset: u64,
    pub verts_count: u32,
    pub indices_offset: u64,
    pub indices_count: u32,
    pub surfaces: Vec<CachedStaticSurface>,
}

#[derive(Clone, Copy, Debug)]
pub struct CachedStaticPropPlacement {
    pub mesh_id: u32,
    pub matrix: Matrix,
    pub world_bounds: Bounds,
    pub color_offset: u32,
}

#[derive(Clone, Debug)]
pub struct CachedDeformedPropInput {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub bounds: Bounds,
    pub shader_name: String,
}

#[derive(Clone, Debug)]
pub struct CachedDeformedPropMeta {
    pub verts_offset: u64,
    pub verts_count: u32,
    pub indices_offset: u64,
    pub indices_count: u32,
    pub bounds: Bounds,
    pub shader_name: String,
}

#[derive(Clone, Debug)]
pub struct CachedSky {
    pub bsp_shader_idx: u32,
    pub farbox_paths: [Option<String>; 6],
    pub clouds: Option<(SkyParms, String)>,
}

/// Complete snapshot of a cold-loaded world handed to the background `.mcache` writer.
pub struct WorldCacheBuild {
    pub config_hash: [u8; 32],
    pub loose_dirs: Vec<LooseDirStamp>,
    pub loose_files: Vec<LooseFileStamp>,
    pub version: i32,
    pub shaders: Vec<String>,
    pub shader_flags: Vec<u32>,
    pub shader_contents: Vec<u32>,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub faces: Vec<Face>,
    pub terrain: Vec<Face>,
    pub models: Vec<Range<usize>>,
    pub model_bounds: Vec<Bounds>,
    pub planes: Vec<[f32; 4]>,
    pub nodes: Vec<Node>,
    pub leaves: Vec<Leaf>,
    pub marks: Vec<usize>,
    pub vis: Vec<u8>,
    pub row_bytes: usize,
    pub lighting: MapLights,
    pub grid: Option<LightGrid>,
    pub lm_count: u32,
    pub lm_rgba_pages: Vec<u8>,
    pub kinds: Vec<SurfaceKind>,
    pub portals: Vec<bool>,
    pub rt_materials: Vec<[[f32; 4]; 2]>,
    pub skies: Vec<CachedSky>,
    pub probe_face_keys: [Option<String>; 6],
    pub static_meshes: Vec<CachedStaticMeshInput>,
    pub static_props: Vec<CachedStaticPropPlacement>,
    pub deformed_props: Vec<CachedDeformedPropInput>,
    pub prop_colors: Vec<u32>,
    pub textures: Vec<CachedTextureInput>,
    pub missing_images: Vec<String>,
}

const MCACHE_HEADER_SIZE: usize = 96;

fn write_faces(w: &mut BinWriter, faces: &[Face]) {
    w.write_u32(faces.len() as u32);
    for f in faces {
        w.write_u32(f.indices.start);
        w.write_u32(f.indices.end);
        w.write_u32(f.shader as u32);
        match f.lightmap {
            Some(lm) => w.write_u32(lm as u32),
            None => w.write_u32(u32::MAX),
        }
        w.write_bounds(f.bounds);
    }
}

fn read_faces(r: &mut BinReader<'_>) -> Option<Vec<Face>> {
    let count = r.read_u32()? as usize;
    if count > 4_000_000 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let start = r.read_u32()?;
        let end = r.read_u32()?;
        let shader = r.read_u32()? as usize;
        let lm_raw = r.read_u32()?;
        let lightmap = (lm_raw != u32::MAX).then_some(lm_raw as usize);
        let bounds = r.read_bounds()?;
        out.push(Face {
            indices: start..end,
            shader,
            lightmap,
            bounds,
        });
    }
    Some(out)
}

fn write_matrix(w: &mut BinWriter, m: Matrix) {
    for col in m {
        for v in col {
            w.write_f32(v);
        }
    }
}

fn read_matrix(r: &mut BinReader<'_>) -> Option<Matrix> {
    let mut m = [[0.0f32; 4]; 4];
    for col in &mut m {
        for v in col {
            *v = r.read_f32()?;
        }
    }
    Some(m)
}

pub fn serialize_mcache(build: &WorldCacheBuild) -> Option<Vec<u8>> {
    let bulk_est = build.vertices.len() * size_of::<Vertex>()
        + build.indices.len() * 4
        + build.lm_rgba_pages.len()
        + build.prop_colors.len() * 4
        + build
            .textures
            .iter()
            .map(|t| t.chain.data.len() + 16)
            .sum::<usize>()
        + 1024 * 64;

    let mut out = BinWriter::with_capacity(MCACHE_HEADER_SIZE + bulk_est);
    // Reserve 96-byte header.
    out.buf.resize(MCACHE_HEADER_SIZE, 0);
    let bulk_offset = out.len() as u64;

    // Bulk aligned blobs.
    let (world_verts_off, _) = out.write_bytes_aligned(bytemuck::cast_slice(&build.vertices), 16);
    let (world_indices_off, _) = out.write_bytes_aligned(bytemuck::cast_slice(&build.indices), 16);
    let (lm_rgba_off, _) = out.write_bytes_aligned(&build.lm_rgba_pages, 16);
    let (prop_colors_off, _) =
        out.write_bytes_aligned(bytemuck::cast_slice(&build.prop_colors), 16);

    let mut mesh_metas = Vec::with_capacity(build.static_meshes.len());
    for m in &build.static_meshes {
        let (vo, _) = out.write_bytes_aligned(bytemuck::cast_slice(&m.vertices), 16);
        let (io, _) = out.write_bytes_aligned(bytemuck::cast_slice(&m.indices), 16);
        mesh_metas.push(CachedStaticMeshMeta {
            model_key: m.model_key.clone(),
            vertex_count: m.vertex_count,
            bounds: m.bounds,
            verts_offset: vo,
            verts_count: m.vertices.len() as u32,
            indices_offset: io,
            indices_count: m.indices.len() as u32,
            surfaces: m.surfaces.clone(),
        });
    }

    let mut deformed_metas = Vec::with_capacity(build.deformed_props.len());
    for dp in &build.deformed_props {
        let (vo, _) = out.write_bytes_aligned(bytemuck::cast_slice(&dp.vertices), 16);
        let (io, _) = out.write_bytes_aligned(bytemuck::cast_slice(&dp.indices), 16);
        deformed_metas.push(CachedDeformedPropMeta {
            verts_offset: vo,
            verts_count: dp.vertices.len() as u32,
            indices_offset: io,
            indices_count: dp.indices.len() as u32,
            bounds: dp.bounds,
            shader_name: dp.shader_name.clone(),
        });
    }

    let mut tex_metas = Vec::with_capacity(build.textures.len());
    for t in &build.textures {
        let (bo, bl) = out.write_bytes_aligned(&t.chain.data, 16);
        tex_metas.push(CachedTextureMeta {
            key: t.key.clone(),
            picmip_applied: t.picmip_applied,
            mipmaps: t.mipmaps,
            logical_w: t.logical_w,
            logical_h: t.logical_h,
            tex_w: t.chain.width,
            tex_h: t.chain.height,
            mip_count: t.chain.mip_count,
            has_transparency: t.chain.has_transparency,
            average_rgb: t.chain.average_rgb,
            mip_offsets: t.chain.mip_offsets.clone(),
            bulk_offset: bo,
            bulk_len: bl,
        });
    }

    out.align_to(16);
    let bulk_end = out.len();
    let meta_offset = bulk_end as u64;

    // Metadata section.
    write_loose_stamps(&mut out, &build.loose_dirs, &build.loose_files);

    out.write_i32(build.version);
    out.write_u64(world_verts_off);
    out.write_u32(build.vertices.len() as u32);
    out.write_u64(world_indices_off);
    out.write_u32(build.indices.len() as u32);
    out.write_u64(lm_rgba_off);
    out.write_u32(build.lm_count);
    out.write_u64(prop_colors_off);
    out.write_u32(build.prop_colors.len() as u32);

    out.write_u32(build.shaders.len() as u32);
    for (i, name) in build.shaders.iter().enumerate() {
        out.write_str(name);
        out.write_u32(build.shader_flags[i]);
        out.write_u32(build.shader_contents[i]);
    }
    write_faces(&mut out, &build.faces);
    write_faces(&mut out, &build.terrain);

    out.write_u32(build.models.len() as u32);
    for (r, &b) in build.models.iter().zip(&build.model_bounds) {
        out.write_u32(r.start as u32);
        out.write_u32(r.end as u32);
        out.write_bounds(b);
    }

    out.write_u32(build.planes.len() as u32);
    for p in &build.planes {
        for v in *p {
            out.write_f32(v);
        }
    }

    out.write_u32(build.nodes.len() as u32);
    for n in &build.nodes {
        out.write_u32(n.plane as u32);
        out.write_i32(n.children[0]);
        out.write_i32(n.children[1]);
    }

    out.write_u32(build.leaves.len() as u32);
    for l in &build.leaves {
        out.write_i32(l.cluster);
        out.write_u32(l.area as u32);
        out.write_bounds(l.bounds);
        out.write_u32(l.marks.start as u32);
        out.write_u32(l.marks.end as u32);
    }

    out.write_u32(build.marks.len() as u32);
    for &m in &build.marks {
        out.write_u32(m as u32);
    }

    out.write_u32(build.row_bytes as u32);
    out.write_u32(build.vis.len() as u32);
    out.write_bytes(&build.vis);

    // MapLights
    out.write_v3(build.lighting.fog_color);
    out.write_v3(build.lighting.ambient);
    match build.lighting.sun {
        Some(sun) => {
            out.write_u8(1);
            out.write_v3(sun.axis);
            out.write_v3(sun.color);
        }
        None => out.write_u8(0),
    }
    out.write_u32(build.lighting.points.len() as u32);
    for pt in &build.lighting.points {
        out.write_v3(pt.origin);
        out.write_v3(pt.color);
        out.write_f32(pt.intensity);
        out.write_bool(pt.trace);
        match pt.cone {
            Some((dir, slope)) => {
                out.write_u8(1);
                out.write_v3(dir);
                out.write_f32(slope);
            }
            None => out.write_u8(0),
        }
    }

    // LightGrid
    match &build.grid {
        Some(g) => {
            out.write_u8(1);
            out.write_v3(g.first);
            out.write_v3(g.step);
            for d in g.dimensions {
                out.write_u32(d as u32);
            }
            out.write_u32(g.palette.len() as u32);
            out.write_bytes(&g.palette);
            out.write_u32(g.offsets.len() as u32);
            for &o in &g.offsets {
                out.write_u16(o);
            }
            out.write_u32(g.data.len() as u32);
            out.write_bytes(&g.data);
        }
        None => out.write_u8(0),
    }

    // kinds, portals, rt_materials
    out.write_u32(build.kinds.len() as u32);
    for &k in &build.kinds {
        out.write_u8(match k {
            SurfaceKind::OpaqueCandidate => 0,
            SurfaceKind::Sky => 1,
            SurfaceKind::Hidden => 2,
        });
    }
    out.write_u32(build.portals.len() as u32);
    for &p in &build.portals {
        out.write_bool(p);
    }
    out.write_u32(build.rt_materials.len() as u32);
    for pair in &build.rt_materials {
        for arr in pair {
            for v in arr {
                out.write_f32(*v);
            }
        }
    }

    // skies & probe_face_keys
    out.write_u32(build.skies.len() as u32);
    for sky in &build.skies {
        out.write_u32(sky.bsp_shader_idx);
        for fp in &sky.farbox_paths {
            out.write_opt_str(fp.as_deref());
        }
        match &sky.clouds {
            Some((parms, sh)) => {
                out.write_u8(1);
                write_sky_parms(&mut out, parms);
                out.write_str(sh);
            }
            None => out.write_u8(0),
        }
    }
    for pk in &build.probe_face_keys {
        out.write_opt_str(pk.as_deref());
    }

    // static meshes
    out.write_u32(mesh_metas.len() as u32);
    for m in &mesh_metas {
        out.write_str(&m.model_key);
        out.write_u32(m.vertex_count);
        out.write_bounds(m.bounds);
        out.write_u64(m.verts_offset);
        out.write_u32(m.verts_count);
        out.write_u64(m.indices_offset);
        out.write_u32(m.indices_count);
        out.write_u32(m.surfaces.len() as u32);
        for s in &m.surfaces {
            out.write_u32(s.indices.start);
            out.write_u32(s.indices.end);
            out.write_bounds(s.bounds);
            out.write_opt_str(s.shader_name.as_deref());
            out.write_i32(s.override_handle);
        }
    }

    // static prop placements
    out.write_u32(build.static_props.len() as u32);
    for p in &build.static_props {
        out.write_u32(p.mesh_id);
        write_matrix(&mut out, p.matrix);
        out.write_bounds(p.world_bounds);
        out.write_u32(p.color_offset);
    }

    // deformed props
    out.write_u32(deformed_metas.len() as u32);
    for dp in &deformed_metas {
        out.write_u64(dp.verts_offset);
        out.write_u32(dp.verts_count);
        out.write_u64(dp.indices_offset);
        out.write_u32(dp.indices_count);
        out.write_bounds(dp.bounds);
        out.write_str(&dp.shader_name);
    }

    // textures
    out.write_u32(tex_metas.len() as u32);
    for t in &tex_metas {
        out.write_str(&t.key);
        out.write_bool(t.picmip_applied);
        out.write_bool(t.mipmaps);
        out.write_u32(t.logical_w);
        out.write_u32(t.logical_h);
        out.write_u32(t.tex_w);
        out.write_u32(t.tex_h);
        out.write_u32(t.mip_count);
        out.write_bool(t.has_transparency);
        out.write_v3(t.average_rgb);
        out.write_u64(t.bulk_offset);
        out.write_u64(t.bulk_len);
        out.write_u32(t.mip_offsets.len() as u32);
        for &o in &t.mip_offsets {
            out.write_u32(o);
        }
    }

    // missing_images
    out.write_u32(build.missing_images.len() as u32);
    for m in &build.missing_images {
        out.write_str(m);
    }

    let total_size = out.len() as u64;
    let meta_len = total_size - meta_offset;
    let bulk_crc = parallel_crc32(&out.buf[bulk_offset as usize..bulk_end]);
    let meta_crc = crc32fast::hash(&out.buf[meta_offset as usize..]);

    // Fill header.
    out.buf[0..8].copy_from_slice(&MCACHE_MAGIC);
    out.buf[8..12].copy_from_slice(&MCACHE_VERSION.to_le_bytes());
    out.buf[12..16].copy_from_slice(&ARCH_FLAGS.to_le_bytes());
    out.buf[16..48].copy_from_slice(&build.config_hash);
    out.buf[48..56].copy_from_slice(&total_size.to_le_bytes());
    out.buf[56..64].copy_from_slice(&meta_offset.to_le_bytes());
    out.buf[64..72].copy_from_slice(&meta_len.to_le_bytes());
    out.buf[72..80].copy_from_slice(&bulk_offset.to_le_bytes());
    out.buf[80..84].copy_from_slice(&meta_crc.to_le_bytes());
    out.buf[84..88].copy_from_slice(&bulk_crc.to_le_bytes());
    out.buf[88..96].copy_from_slice(&0u64.to_le_bytes());

    Some(out.buf)
}

pub struct McacheParsedMeta {
    pub version: i32,
    pub world_verts_off: u64,
    pub world_verts_count: u32,
    pub world_indices_off: u64,
    pub world_indices_count: u32,
    pub lm_rgba_off: u64,
    pub lm_count: u32,
    pub prop_colors_off: u64,
    pub prop_colors_count: u32,
    pub shaders: Vec<String>,
    pub shader_flags: Vec<u32>,
    pub shader_contents: Vec<u32>,
    pub faces: Vec<Face>,
    pub terrain: Vec<Face>,
    pub models: Vec<Range<usize>>,
    pub model_bounds: Vec<Bounds>,
    pub planes: Vec<[f32; 4]>,
    pub nodes: Vec<Node>,
    pub leaves: Vec<Leaf>,
    pub marks: Vec<usize>,
    pub vis: Vec<u8>,
    pub row_bytes: usize,
    pub lighting: MapLights,
    pub grid: Option<LightGrid>,
    pub kinds: Vec<SurfaceKind>,
    pub portals: Vec<bool>,
    pub rt_materials: Vec<[[f32; 4]; 2]>,
    pub skies: Vec<CachedSky>,
    pub probe_face_keys: [Option<String>; 6],
    pub static_meshes: Vec<CachedStaticMeshMeta>,
    pub static_props: Vec<CachedStaticPropPlacement>,
    pub deformed_props: Vec<CachedDeformedPropMeta>,
    pub textures: Vec<CachedTextureMeta>,
    pub missing_images: Vec<String>,
}

pub fn parse_mcache_bytes(
    bytes: &[u8],
    expected_config_hash: [u8; 32],
    verify_loose: bool,
) -> Option<McacheParsedMeta> {
    if bytes.len() < MCACHE_HEADER_SIZE || bytes[..8] != MCACHE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let arch = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if version != MCACHE_VERSION || arch != ARCH_FLAGS {
        return None;
    }
    if bytes[16..48] != expected_config_hash {
        return None;
    }
    let total_size = u64::from_le_bytes(bytes[48..56].try_into().ok()?) as usize;
    let meta_offset = u64::from_le_bytes(bytes[56..64].try_into().ok()?) as usize;
    let meta_len = u64::from_le_bytes(bytes[64..72].try_into().ok()?) as usize;
    let bulk_offset = u64::from_le_bytes(bytes[72..80].try_into().ok()?) as usize;
    let meta_crc = u32::from_le_bytes(bytes[80..84].try_into().ok()?);
    let bulk_crc = u32::from_le_bytes(bytes[84..88].try_into().ok()?);

    if total_size != bytes.len()
        || bulk_offset < MCACHE_HEADER_SIZE
        || bulk_offset > meta_offset
        || meta_offset.checked_add(meta_len) != Some(bytes.len())
    {
        return None;
    }
    let meta_slice = &bytes[meta_offset..];
    if crc32fast::hash(meta_slice) != meta_crc {
        return None;
    }

    let mut r = BinReader::new(meta_slice);
    let (loose_dirs, loose_files) = read_loose_stamps(&mut r)?;
    if verify_loose && !LooseTracker::verify_stamps(&loose_dirs, &loose_files) {
        return None;
    }
    // Verify bulk payload CRC32 in parallel across CPU cores.
    if parallel_crc32(&bytes[bulk_offset..meta_offset]) != bulk_crc {
        return None;
    }

    let bsp_version = r.read_i32()?;
    let check_bulk = |off: u64, count: u32, elem_size: usize| -> Option<()> {
        let start = usize::try_from(off).ok()?;
        let len = (count as usize).checked_mul(elem_size)?;
        let end = start.checked_add(len)?;
        if start < bulk_offset || end > meta_offset {
            return None;
        }
        Some(())
    };
    let world_verts_off = r.read_u64()?;
    let world_verts_count = r.read_u32()?;
    check_bulk(world_verts_off, world_verts_count, size_of::<Vertex>())?;
    let world_indices_off = r.read_u64()?;
    let world_indices_count = r.read_u32()?;
    check_bulk(world_indices_off, world_indices_count, size_of::<u32>())?;
    let lm_rgba_off = r.read_u64()?;
    let lm_count = r.read_u32()?;
    check_bulk(lm_rgba_off, lm_count, 128 * 128 * 4)?;
    let prop_colors_off = r.read_u64()?;
    let prop_colors_count = r.read_u32()?;
    check_bulk(prop_colors_off, prop_colors_count, size_of::<u32>())?;

    let shader_count = r.read_u32()? as usize;
    if shader_count > 1_000_000 {
        return None;
    }
    let mut shaders = Vec::with_capacity(shader_count);
    let mut shader_flags = Vec::with_capacity(shader_count);
    let mut shader_contents = Vec::with_capacity(shader_count);
    for _ in 0..shader_count {
        shaders.push(r.read_str()?);
        shader_flags.push(r.read_u32()?);
        shader_contents.push(r.read_u32()?);
    }
    let faces = read_faces(&mut r)?;
    let terrain = read_faces(&mut r)?;

    let model_count = r.read_u32()? as usize;
    if model_count > 1_000_000 {
        return None;
    }
    let mut models = Vec::with_capacity(model_count);
    let mut model_bounds = Vec::with_capacity(model_count);
    for _ in 0..model_count {
        let start = r.read_u32()? as usize;
        let end = r.read_u32()? as usize;
        models.push(start..end);
        model_bounds.push(r.read_bounds()?);
    }

    let plane_count = r.read_u32()? as usize;
    if plane_count > 4_000_000 {
        return None;
    }
    let mut planes = Vec::with_capacity(plane_count);
    for _ in 0..plane_count {
        planes.push([r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?]);
    }

    let node_count = r.read_u32()? as usize;
    if node_count > 4_000_000 {
        return None;
    }
    let mut nodes = Vec::with_capacity(node_count);
    for _ in 0..node_count {
        nodes.push(Node {
            plane: r.read_u32()? as usize,
            children: [r.read_i32()?, r.read_i32()?],
        });
    }

    let leaf_count = r.read_u32()? as usize;
    if leaf_count > 4_000_000 {
        return None;
    }
    let mut leaves = Vec::with_capacity(leaf_count);
    for _ in 0..leaf_count {
        leaves.push(Leaf {
            cluster: r.read_i32()?,
            area: r.read_u32()? as usize,
            bounds: r.read_bounds()?,
            marks: r.read_u32()? as usize..r.read_u32()? as usize,
        });
    }

    let mark_count = r.read_u32()? as usize;
    if mark_count > 16_000_000 {
        return None;
    }
    let mut marks = Vec::with_capacity(mark_count);
    for _ in 0..mark_count {
        marks.push(r.read_u32()? as usize);
    }

    let row_bytes = r.read_u32()? as usize;
    let vis_len = r.read_u32()? as usize;
    let vis = r.read_bytes(vis_len)?.to_vec();

    // MapLights
    let fog_color = r.read_v3()?;
    let ambient = r.read_v3()?;
    let sun = match r.read_u8()? {
        0 => None,
        1 => Some(Directional {
            axis: r.read_v3()?,
            color: r.read_v3()?,
        }),
        _ => return None,
    };
    let pt_count = r.read_u32()? as usize;
    if pt_count > 1_000_000 {
        return None;
    }
    let mut points = Vec::with_capacity(pt_count);
    for _ in 0..pt_count {
        let origin = r.read_v3()?;
        let color = r.read_v3()?;
        let intensity = r.read_f32()?;
        let trace = r.read_bool()?;
        let cone = match r.read_u8()? {
            0 => None,
            1 => Some((r.read_v3()?, r.read_f32()?)),
            _ => return None,
        };
        points.push(Point {
            origin,
            color,
            intensity,
            trace,
            cone,
        });
    }
    let lighting = MapLights {
        fog_color,
        ambient,
        sun,
        points,
    };

    // LightGrid
    let grid = match r.read_u8()? {
        0 => None,
        1 => {
            let first = r.read_v3()?;
            let step = r.read_v3()?;
            let dimensions = [
                r.read_u32()? as usize,
                r.read_u32()? as usize,
                r.read_u32()? as usize,
            ];
            let pal_len = r.read_u32()? as usize;
            let palette = r.read_bytes(pal_len)?.to_vec();
            let off_len = r.read_u32()? as usize;
            if off_len > 16_000_000 {
                return None;
            }
            let mut offsets = Vec::with_capacity(off_len);
            for _ in 0..off_len {
                offsets.push(r.read_u16()?);
            }
            let data_len = r.read_u32()? as usize;
            let data = r.read_bytes(data_len)?.to_vec();
            Some(LightGrid {
                first,
                step,
                dimensions,
                palette,
                offsets,
                data,
            })
        }
        _ => return None,
    };

    // kinds, portals, rt_materials
    let kind_count = r.read_u32()? as usize;
    if kind_count != shader_count {
        return None;
    }
    let mut kinds = Vec::with_capacity(kind_count);
    for _ in 0..kind_count {
        kinds.push(match r.read_u8()? {
            0 => SurfaceKind::OpaqueCandidate,
            1 => SurfaceKind::Sky,
            2 => SurfaceKind::Hidden,
            _ => return None,
        });
    }
    let portal_count = r.read_u32()? as usize;
    if portal_count != shader_count {
        return None;
    }
    let mut portals = Vec::with_capacity(portal_count);
    for _ in 0..portal_count {
        portals.push(r.read_bool()?);
    }
    let rt_mat_count = r.read_u32()? as usize;
    if rt_mat_count != shader_count {
        return None;
    }
    let mut rt_materials = Vec::with_capacity(rt_mat_count);
    for _ in 0..rt_mat_count {
        let a = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let b = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
        rt_materials.push([a, b]);
    }

    // skies & probe_face_keys
    let sky_count = r.read_u32()? as usize;
    if sky_count > 10_000 {
        return None;
    }
    let mut skies = Vec::with_capacity(sky_count);
    for _ in 0..sky_count {
        let bsp_shader_idx = r.read_u32()?;
        let mut farbox_paths: [Option<String>; 6] = Default::default();
        for fp in &mut farbox_paths {
            *fp = r.read_opt_str()?;
        }
        let clouds = match r.read_u8()? {
            0 => None,
            1 => Some((read_sky_parms(&mut r)?, r.read_str()?)),
            _ => return None,
        };
        skies.push(CachedSky {
            bsp_shader_idx,
            farbox_paths,
            clouds,
        });
    }
    let mut probe_face_keys: [Option<String>; 6] = Default::default();
    for pk in &mut probe_face_keys {
        *pk = r.read_opt_str()?;
    }

    // static meshes
    let mesh_count = r.read_u32()? as usize;
    if mesh_count > 100_000 {
        return None;
    }
    let mut static_meshes = Vec::with_capacity(mesh_count);
    for _ in 0..mesh_count {
        let model_key = r.read_str()?;
        let vertex_count = r.read_u32()?;
        let bounds = r.read_bounds()?;
        let verts_offset = r.read_u64()?;
        let verts_count = r.read_u32()?;
        check_bulk(verts_offset, verts_count, size_of::<Vertex>())?;
        let indices_offset = r.read_u64()?;
        let indices_count = r.read_u32()?;
        check_bulk(indices_offset, indices_count, size_of::<u32>())?;
        let surf_count = r.read_u32()? as usize;
        if surf_count > 10_000 {
            return None;
        }
        let mut surfaces = Vec::with_capacity(surf_count);
        for _ in 0..surf_count {
            surfaces.push(CachedStaticSurface {
                indices: r.read_u32()?..r.read_u32()?,
                bounds: r.read_bounds()?,
                shader_name: r.read_opt_str()?,
                override_handle: r.read_i32()?,
            });
        }
        static_meshes.push(CachedStaticMeshMeta {
            model_key,
            vertex_count,
            bounds,
            verts_offset,
            verts_count,
            indices_offset,
            indices_count,
            surfaces,
        });
    }

    // static prop placements
    let prop_count = r.read_u32()? as usize;
    if prop_count > 1_000_000 {
        return None;
    }
    let mut static_props = Vec::with_capacity(prop_count);
    for _ in 0..prop_count {
        let mesh_id = r.read_u32()?;
        if mesh_id as usize >= static_meshes.len() {
            return None;
        }
        static_props.push(CachedStaticPropPlacement {
            mesh_id,
            matrix: read_matrix(&mut r)?,
            world_bounds: r.read_bounds()?,
            color_offset: r.read_u32()?,
        });
    }

    // deformed props
    let def_count = r.read_u32()? as usize;
    if def_count > 100_000 {
        return None;
    }
    let mut deformed_props = Vec::with_capacity(def_count);
    for _ in 0..def_count {
        let verts_offset = r.read_u64()?;
        let verts_count = r.read_u32()?;
        check_bulk(verts_offset, verts_count, size_of::<Vertex>())?;
        let indices_offset = r.read_u64()?;
        let indices_count = r.read_u32()?;
        check_bulk(indices_offset, indices_count, size_of::<u32>())?;
        deformed_props.push(CachedDeformedPropMeta {
            verts_offset,
            verts_count,
            indices_offset,
            indices_count,
            bounds: r.read_bounds()?,
            shader_name: r.read_str()?,
        });
    }

    // textures
    let tex_count = r.read_u32()? as usize;
    if tex_count > 100_000 {
        return None;
    }
    let mut textures = Vec::with_capacity(tex_count);
    for _ in 0..tex_count {
        let key = r.read_str()?;
        let picmip_applied = r.read_bool()?;
        let mipmaps = r.read_bool()?;
        let logical_w = r.read_u32()?;
        let logical_h = r.read_u32()?;
        let tex_w = r.read_u32()?;
        let tex_h = r.read_u32()?;
        let mip_count = r.read_u32()?;
        let has_transparency = r.read_bool()?;
        let average_rgb = r.read_v3()?;
        let tex_bulk_offset = r.read_u64()?;
        let bulk_len = r.read_u64()?;
        let off_count = r.read_u32()? as usize;
        if off_count != mip_count as usize + 1 {
            return None;
        }
        let mut mip_offsets = Vec::with_capacity(off_count);
        let mut prev_off = 0u32;
        for idx in 0..off_count {
            let off = r.read_u32()?;
            if (idx == 0 && off != 0) || off < prev_off || u64::from(off) > bulk_len {
                return None;
            }
            prev_off = off;
            mip_offsets.push(off);
        }
        if u64::from(prev_off) != bulk_len {
            return None;
        }
        let b_start = usize::try_from(tex_bulk_offset).ok()?;
        let b_end = b_start.checked_add(usize::try_from(bulk_len).ok()?)?;
        if b_start < bulk_offset || b_end > meta_offset {
            return None;
        }
        textures.push(CachedTextureMeta {
            key,
            picmip_applied,
            mipmaps,
            logical_w,
            logical_h,
            tex_w,
            tex_h,
            mip_count,
            has_transparency,
            average_rgb,
            mip_offsets,
            bulk_offset: tex_bulk_offset,
            bulk_len,
        });
    }

    let missing_count = r.read_u32()? as usize;
    if missing_count > 100_000 {
        return None;
    }
    let mut missing_images = Vec::with_capacity(missing_count);
    for _ in 0..missing_count {
        missing_images.push(r.read_str()?);
    }

    Some(McacheParsedMeta {
        version: bsp_version,
        world_verts_off,
        world_verts_count,
        world_indices_off,
        world_indices_count,
        lm_rgba_off,
        lm_count,
        prop_colors_off,
        prop_colors_count,
        shaders,
        shader_flags,
        shader_contents,
        faces,
        terrain,
        models,
        model_bounds,
        planes,
        nodes,
        leaves,
        marks,
        vis,
        row_bytes,
        lighting,
        grid,
        kinds,
        portals,
        rt_materials,
        skies,
        probe_face_keys,
        static_meshes,
        static_props,
        deformed_props,
        textures,
        missing_images,
    })
}

pub struct McacheMmap {
    mmap: Mmap,
    pub meta: McacheParsedMeta,
}

impl McacheMmap {
    pub fn open(path: &Path, expected_config_hash: [u8; 32]) -> Option<Self> {
        let file = File::open(path).ok()?;
        let fs_meta = file.metadata().ok()?;
        if !fs_meta.is_file() || fs_meta.len() < MCACHE_HEADER_SIZE as u64 {
            return None;
        }
        // SAFETY: `.mcache` files are written atomically via temp file + rename.
        let mmap = unsafe { Mmap::map(&file).ok()? };
        let meta = parse_mcache_bytes(&mmap, expected_config_hash, true)?;
        Some(Self { mmap, meta })
    }

    pub fn world_vertices(&self) -> Option<Cow<'_, [Vertex]>> {
        slice_pod(
            &self.mmap,
            self.meta.world_verts_off,
            self.meta.world_verts_count as usize,
        )
    }

    pub fn world_indices(&self) -> Option<Cow<'_, [u32]>> {
        slice_pod(
            &self.mmap,
            self.meta.world_indices_off,
            self.meta.world_indices_count as usize,
        )
    }

    pub fn lightmap_rgba_page(&self, page: usize) -> Option<&[u8]> {
        if page >= self.meta.lm_count as usize {
            return None;
        }
        const PAGE_BYTES: usize = 128 * 128 * 4;
        let start = (self.meta.lm_rgba_off as usize).checked_add(page.checked_mul(PAGE_BYTES)?)?;
        let end = start.checked_add(PAGE_BYTES)?;
        self.mmap.get(start..end)
    }

    pub fn prop_colors(&self) -> Option<Cow<'_, [u32]>> {
        slice_pod(
            &self.mmap,
            self.meta.prop_colors_off,
            self.meta.prop_colors_count as usize,
        )
    }

    pub fn static_mesh_vertices(&self, mesh: &CachedStaticMeshMeta) -> Option<Cow<'_, [Vertex]>> {
        slice_pod(&self.mmap, mesh.verts_offset, mesh.verts_count as usize)
    }

    pub fn static_mesh_indices(&self, mesh: &CachedStaticMeshMeta) -> Option<Cow<'_, [u32]>> {
        slice_pod(&self.mmap, mesh.indices_offset, mesh.indices_count as usize)
    }

    pub fn deformed_prop_vertices(&self, dp: &CachedDeformedPropMeta) -> Option<Cow<'_, [Vertex]>> {
        slice_pod(&self.mmap, dp.verts_offset, dp.verts_count as usize)
    }

    pub fn deformed_prop_indices(&self, dp: &CachedDeformedPropMeta) -> Option<Cow<'_, [u32]>> {
        slice_pod(&self.mmap, dp.indices_offset, dp.indices_count as usize)
    }

    pub fn texture_mip_bytes(&self, tex: &CachedTextureMeta) -> Option<&[u8]> {
        let start = usize::try_from(tex.bulk_offset).ok()?;
        let end = start.checked_add(usize::try_from(tex.bulk_len).ok()?)?;
        self.mmap.get(start..end)
    }

    /// Reconstruct RGB lightmaps (for RT BVH) from cached RGBA8 lightmap pages.
    pub fn extract_lightmaps_rgb(&self) -> Vec<u8> {
        let count = self.meta.lm_count as usize;
        let mut rgb = vec![0u8; count * MAP_BYTES];
        for page in 0..count {
            if let Some(rgba) = self.lightmap_rgba_page(page) {
                let dst_page = &mut rgb[page * MAP_BYTES..(page + 1) * MAP_BYTES];
                for (dst, src) in dst_page
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(rgba.as_chunks::<4>().0)
                {
                    dst.copy_from_slice(&src[..3]);
                }
            }
        }
        rgb
    }

    /// Reconstruct skybox `probe_faces` level-0 `RgbaImage`s for RT sky environment.
    pub fn extract_probe_faces(&self) -> [Option<image::RgbaImage>; 6] {
        let mut faces: [Option<image::RgbaImage>; 6] = Default::default();
        for (slot, key_opt) in faces.iter_mut().zip(&self.meta.probe_face_keys) {
            let Some(key) = key_opt else { continue };
            let Some(tex) = self
                .meta
                .textures
                .iter()
                .find(|t| t.key == *key && !t.picmip_applied && t.mipmaps)
            else {
                continue;
            };
            let Some(bytes) = self.texture_mip_bytes(tex) else {
                continue;
            };
            let l0_end = tex.mip_offsets.get(1).copied().unwrap_or(0) as usize;
            if let Some(l0) = bytes.get(..l0_end) {
                *slot = image::RgbaImage::from_raw(tex.tex_w, tex.tex_h, l0.to_vec());
            }
        }
        faces
    }

    /// Assemble a `World` struct directly from the mmap metadata & geometry.
    /// Leaves `maps` empty unless `include_lightmaps_rgb` is true (lazy RT reload).
    pub fn build_world(&self, include_lightmaps_rgb: bool) -> Option<World> {
        let vertices = self.world_vertices()?.into_owned();
        let indices = self.world_indices()?.into_owned();
        let maps = if include_lightmaps_rgb {
            self.extract_lightmaps_rgb()
        } else {
            Vec::new()
        };
        Some(World {
            version: self.meta.version,
            shaders: self.meta.shaders.clone(),
            shader_flags: self.meta.shader_flags.clone(),
            shader_contents: self.meta.shader_contents.clone(),
            terrain: self.meta.terrain.clone(),
            vertices,
            indices,
            faces: self.meta.faces.clone(),
            maps,
            models: self.meta.models.clone(),
            model_bounds: self.meta.model_bounds.clone(),
            planes: self.meta.planes.clone(),
            nodes: self.meta.nodes.clone(),
            leaves: self.meta.leaves.clone(),
            marks: self.meta.marks.clone(),
            vis: self.meta.vis.clone(),
            row_bytes: self.meta.row_bytes,
            lighting: self.meta.lighting.clone(),
            grid: self.meta.grid.clone(),
        })
    }
}

/// Reload CPU-side RT geometry/lightmaps/probe_faces from `.mcache` if `r_wgpu_rt` is
/// toggled on at runtime after a warm load that skipped CPU copies.
pub struct RtCacheSupplement {
    pub lightmaps_rgb: Vec<u8>,
    pub probe_faces: [Option<image::RgbaImage>; 6],
    pub prop_color_cpu: Vec<u32>,
    pub static_mesh_cpu: Vec<(Vec<Vertex>, Vec<u32>)>,
}

pub fn load_rt_supplement(
    path: &Path,
    expected_config_hash: [u8; 32],
) -> Option<RtCacheSupplement> {
    let mcache = McacheMmap::open(path, expected_config_hash)?;
    let lightmaps_rgb = mcache.extract_lightmaps_rgb();
    let probe_faces = mcache.extract_probe_faces();
    let prop_color_cpu = mcache.prop_colors()?.into_owned();
    let mut static_mesh_cpu = Vec::with_capacity(mcache.meta.static_meshes.len());
    for mesh in &mcache.meta.static_meshes {
        let vs = mcache.static_mesh_vertices(mesh)?.into_owned();
        let idxs = mcache.static_mesh_indices(mesh)?.into_owned();
        static_mesh_cpu.push((vs, idxs));
    }
    Some(RtCacheSupplement {
        lightmaps_rgb,
        probe_faces,
        prop_color_cpu,
        static_mesh_cpu,
    })
}

// ---------------------------------------------------------------------------
// Part 3: Companion Entity Texture Cache `.tcache` (MHTCACHE)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CachedEntTextureInput {
    pub key: String,
    pub picmip_applied: bool,
    pub mipmaps: bool,
    pub clamp: bool,
    pub logical_w: u32,
    pub logical_h: u32,
    pub chain: Arc<CpuMipChain>,
}

#[derive(Clone, Debug)]
pub struct CachedEntTextureMeta {
    pub key: String,
    pub picmip_applied: bool,
    pub mipmaps: bool,
    pub clamp: bool,
    pub logical_w: u32,
    pub logical_h: u32,
    pub tex_w: u32,
    pub tex_h: u32,
    pub mip_count: u32,
    pub has_transparency: bool,
    pub average_rgb: [f32; 3],
    pub mip_offsets: Vec<u32>,
    pub bulk_offset: u64,
    pub bulk_len: u64,
}

pub struct TcacheBuild {
    pub config_hash: [u8; 32],
    pub loose_dirs: Vec<LooseDirStamp>,
    pub loose_files: Vec<LooseFileStamp>,
    pub textures: Vec<CachedEntTextureInput>,
    pub missing_images: Vec<String>,
}

pub struct TcacheMmap {
    mmap: Mmap,
    pub textures: Vec<CachedEntTextureMeta>,
    pub missing_images: Vec<String>,
}

const TCACHE_HEADER_SIZE: usize = 96;

pub fn serialize_tcache(build: &TcacheBuild) -> Option<Vec<u8>> {
    let est: usize = build
        .textures
        .iter()
        .map(|t| t.chain.data.len() + 64)
        .sum::<usize>()
        + 4096;
    let mut out = BinWriter::with_capacity(TCACHE_HEADER_SIZE + est);
    out.buf.resize(TCACHE_HEADER_SIZE, 0);
    let bulk_offset = out.len() as u64;

    let mut metas = Vec::with_capacity(build.textures.len());
    for t in &build.textures {
        let (bo, bl) = out.write_bytes_aligned(&t.chain.data, 16);
        metas.push(CachedEntTextureMeta {
            key: t.key.clone(),
            picmip_applied: t.picmip_applied,
            mipmaps: t.mipmaps,
            clamp: t.clamp,
            logical_w: t.logical_w,
            logical_h: t.logical_h,
            tex_w: t.chain.width,
            tex_h: t.chain.height,
            mip_count: t.chain.mip_count,
            has_transparency: t.chain.has_transparency,
            average_rgb: t.chain.average_rgb,
            mip_offsets: t.chain.mip_offsets.clone(),
            bulk_offset: bo,
            bulk_len: bl,
        });
    }

    out.align_to(16);
    let bulk_end = out.len();
    let meta_offset = bulk_end as u64;

    write_loose_stamps(&mut out, &build.loose_dirs, &build.loose_files);
    out.write_u32(metas.len() as u32);
    for t in &metas {
        out.write_str(&t.key);
        out.write_bool(t.picmip_applied);
        out.write_bool(t.mipmaps);
        out.write_bool(t.clamp);
        out.write_u32(t.logical_w);
        out.write_u32(t.logical_h);
        out.write_u32(t.tex_w);
        out.write_u32(t.tex_h);
        out.write_u32(t.mip_count);
        out.write_bool(t.has_transparency);
        out.write_v3(t.average_rgb);
        out.write_u64(t.bulk_offset);
        out.write_u64(t.bulk_len);
        out.write_u32(t.mip_offsets.len() as u32);
        for &o in &t.mip_offsets {
            out.write_u32(o);
        }
    }
    out.write_u32(build.missing_images.len() as u32);
    for m in &build.missing_images {
        out.write_str(m);
    }

    let total_size = out.len() as u64;
    let meta_len = total_size - meta_offset;
    let bulk_crc = parallel_crc32(&out.buf[bulk_offset as usize..bulk_end]);
    let meta_crc = crc32fast::hash(&out.buf[meta_offset as usize..]);

    out.buf[0..8].copy_from_slice(&TCACHE_MAGIC);
    out.buf[8..12].copy_from_slice(&TCACHE_VERSION.to_le_bytes());
    out.buf[12..16].copy_from_slice(&ARCH_FLAGS.to_le_bytes());
    out.buf[16..48].copy_from_slice(&build.config_hash);
    out.buf[48..56].copy_from_slice(&total_size.to_le_bytes());
    out.buf[56..64].copy_from_slice(&meta_offset.to_le_bytes());
    out.buf[64..72].copy_from_slice(&meta_len.to_le_bytes());
    out.buf[72..80].copy_from_slice(&bulk_offset.to_le_bytes());
    out.buf[80..84].copy_from_slice(&meta_crc.to_le_bytes());
    out.buf[84..88].copy_from_slice(&bulk_crc.to_le_bytes());
    out.buf[88..96].copy_from_slice(&0u64.to_le_bytes());

    Some(out.buf)
}

fn parse_tcache_bytes(
    bytes: &[u8],
    expected_config_hash: [u8; 32],
    verify_loose: bool,
) -> Option<(Vec<CachedEntTextureMeta>, Vec<String>)> {
    if bytes.len() < TCACHE_HEADER_SIZE || bytes[..8] != TCACHE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let arch = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if version != TCACHE_VERSION || arch != ARCH_FLAGS {
        return None;
    }
    if bytes[16..48] != expected_config_hash {
        return None;
    }
    let total_size = u64::from_le_bytes(bytes[48..56].try_into().ok()?) as usize;
    let meta_offset = u64::from_le_bytes(bytes[56..64].try_into().ok()?) as usize;
    let meta_len = u64::from_le_bytes(bytes[64..72].try_into().ok()?) as usize;
    let bulk_offset = u64::from_le_bytes(bytes[72..80].try_into().ok()?) as usize;
    let meta_crc = u32::from_le_bytes(bytes[80..84].try_into().ok()?);
    let bulk_crc = u32::from_le_bytes(bytes[84..88].try_into().ok()?);

    if total_size != bytes.len()
        || bulk_offset < TCACHE_HEADER_SIZE
        || bulk_offset > meta_offset
        || meta_offset.checked_add(meta_len) != Some(bytes.len())
    {
        return None;
    }
    let meta_slice = &bytes[meta_offset..];
    if crc32fast::hash(meta_slice) != meta_crc {
        return None;
    }
    let mut r = BinReader::new(meta_slice);
    let (loose_dirs, loose_files) = read_loose_stamps(&mut r)?;
    if verify_loose && !LooseTracker::verify_stamps(&loose_dirs, &loose_files) {
        return None;
    }
    if parallel_crc32(&bytes[bulk_offset..meta_offset]) != bulk_crc {
        return None;
    }

    let tex_count = r.read_u32()? as usize;
    if tex_count > 100_000 {
        return None;
    }
    let mut textures = Vec::with_capacity(tex_count);
    for _ in 0..tex_count {
        let key = r.read_str()?;
        let picmip_applied = r.read_bool()?;
        let mipmaps = r.read_bool()?;
        let clamp = r.read_bool()?;
        let logical_w = r.read_u32()?;
        let logical_h = r.read_u32()?;
        let tex_w = r.read_u32()?;
        let tex_h = r.read_u32()?;
        let mip_count = r.read_u32()?;
        let has_transparency = r.read_bool()?;
        let average_rgb = r.read_v3()?;
        let b_off = r.read_u64()?;
        let b_len = r.read_u64()?;
        let off_count = r.read_u32()? as usize;
        if off_count != mip_count as usize + 1 {
            return None;
        }
        let mut mip_offsets = Vec::with_capacity(off_count);
        let mut prev_off = 0u32;
        for idx in 0..off_count {
            let off = r.read_u32()?;
            if (idx == 0 && off != 0) || off < prev_off || u64::from(off) > b_len {
                return None;
            }
            prev_off = off;
            mip_offsets.push(off);
        }
        if u64::from(prev_off) != b_len {
            return None;
        }
        let b_start = usize::try_from(b_off).ok()?;
        let b_end = b_start.checked_add(usize::try_from(b_len).ok()?)?;
        if b_start < bulk_offset || b_end > meta_offset {
            return None;
        }
        textures.push(CachedEntTextureMeta {
            key,
            picmip_applied,
            mipmaps,
            clamp,
            logical_w,
            logical_h,
            tex_w,
            tex_h,
            mip_count,
            has_transparency,
            average_rgb,
            mip_offsets,
            bulk_offset: b_off,
            bulk_len: b_len,
        });
    }
    let missing_count = r.read_u32()? as usize;
    if missing_count > 100_000 {
        return None;
    }
    let mut missing_images = Vec::with_capacity(missing_count);
    for _ in 0..missing_count {
        missing_images.push(r.read_str()?);
    }
    Some((textures, missing_images))
}

impl TcacheMmap {
    pub fn open(path: &Path, expected_config_hash: [u8; 32]) -> Option<Self> {
        let file = File::open(path).ok()?;
        let fs_meta = file.metadata().ok()?;
        if !fs_meta.is_file() || fs_meta.len() < TCACHE_HEADER_SIZE as u64 {
            return None;
        }
        // SAFETY: `.tcache` files are written atomically via temp file + rename.
        let mmap = unsafe { Mmap::map(&file).ok()? };
        let (textures, missing_images) = parse_tcache_bytes(&mmap, expected_config_hash, true)?;
        Some(Self {
            mmap,
            textures,
            missing_images,
        })
    }

    pub fn texture_mip_bytes(&self, tex: &CachedEntTextureMeta) -> Option<&[u8]> {
        let start = usize::try_from(tex.bulk_offset).ok()?;
        let end = start.checked_add(usize::try_from(tex.bulk_len).ok()?)?;
        self.mmap.get(start..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn temp_test_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(1);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "renderer_wgpu_cache_test_{}_{}_{}",
            tag,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn f32_bits_eq(a: f32, b: f32) -> bool {
        a.to_bits() == b.to_bits()
    }

    fn wave_bits_eq(a: Wave, b: Wave) -> bool {
        a.shape == b.shape
            && f32_bits_eq(a.base, b.base)
            && f32_bits_eq(a.amplitude, b.amplitude)
            && f32_bits_eq(a.phase, b.phase)
            && f32_bits_eq(a.frequency, b.frequency)
    }

    fn material_bits_eq(a: &Material, b: &Material) -> bool {
        if a != b {
            return false;
        }
        if !f32_bits_eq(a.sprite_scale, b.sprite_scale) {
            return false;
        }
        if let (Some(pa), Some(pb)) = (&a.sky.parms, &b.sky.parms)
            && !f32_bits_eq(pa.cloud_height, pb.cloud_height)
        {
            return false;
        }
        for (sa, sb) in a.stages.iter().zip(&b.stages) {
            if !f32_bits_eq(sa.fps, sb.fps) || !f32_bits_eq(sa.phase, sb.phase) {
                return false;
            }
            if let (Generator::Wave(wa), Generator::Wave(wb)) = (sa.rgb_gen, sb.rgb_gen)
                && !wave_bits_eq(wa, wb)
            {
                return false;
            }
            if let (Generator::Wave(wa), Generator::Wave(wb)) = (sa.alpha_gen, sb.alpha_gen)
                && !wave_bits_eq(wa, wb)
            {
                return false;
            }
        }
        true
    }

    #[test]
    fn shader_db_cold_parse_matches_mmap_round_trip_bit_for_bit() {
        let script_first = br#"
            // First-listed file takes precedence; last definition inside it wins.
            textures/wall.tga {
                { map textures/wall_old.tga }
            }
            TEXTURES/WALL {
                cull twosided
                polygonOffset
                nomipmaps
                nopicmip
                deformVertexes autoSprite
                deformVertexes autoSprite2
                deformVertexes wave 64 sin 0.1 2.5 0.25 1.5
                deformVertexes bulge 3.0 4.5 2.0
                deformVertexes move 1.0 -2.0 3.5 inversesawtooth 0.5 1.25 0.0 2.0
                spriteGen parallel_upright
                spriteScale 0.75
                {
                    map textures/wall_final.tga
                    tcGen environment
                    tcMod scale 2.0 3.0
                    tcMod scroll 0.5 -0.25
                    tcMod rotate 45.0
                    tcMod stretch triangle 1.0 0.2 0.1 0.5
                    tcMod transform 1 0.5 -0.5 2 0.1 0.2
                    tcMod offset 0.25 -0.75
                    tcMod turb 0.0 0.15 0.25 0.5
                    tcMod entityTranslate
                    rgbGen wave square 0.5 0.5 0.1 2.0
                    alphaGen constant 0.8
                    blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                    alphaFunc GE_FOLIAGE2
                }
                {
                    map $lightmap
                    tcGen lightmap
                    blendFunc filter
                }
            }
            shadowed_empty { }
            skies/omaha {
                skyParms env/omaha 256 env/near
                portalSky
                surfaceparm sky
                cull back
                {
                    animMapPhase 6.0 0.5 textures/c1.tga textures/c2.tga
                    rgbGen constant ( 0.2 0.4 0.6 )
                    alphaGen wave sawtooth 0.5 0.5 0.0 1.0
                    blendFunc alphaadd
                    alphaFunc LT_FOLIAGE1
                }
            }
        "#;
        let script_second = br#"
            textures/wall {
                { map textures/wall_from_second.tga }
            }
            shadowed_empty {
                { map textures/should_be_removed.tga }
            }
            effects/spark {
                spriteGen oriented
                {
                    clampAnimMap 12.0 fx/s0.tga fx/s1.tga fx/s2.tga
                    rgbGen vertex
                    alphaGen oneminusentity
                    blendFunc add
                    alphaFunc GT0
                }
                {
                    animMapOnce 4.0 fx/end0.tga fx/end1.tga
                    rgbGen oneminusvertex
                    alphaFunc LT128
                }
            }
            common/nodraw_brush {
                surfaceparm nodraw
            }
        "#;

        let cold =
            assets::material_index([script_first.to_vec(), script_second.to_vec()].into_iter());
        assert!(cold.contains_key("textures/wall"));
        assert!(cold.contains_key("skies/omaha"));
        assert!(cold.contains_key("effects/spark"));
        assert!(cold.contains_key("common/nodraw_brush"));
        assert!(!cold.contains_key("shadowed_empty"));

        let key16 = compute_shader_db_key16("abc123manifest", [0x5au8; 32]);
        let blob = serialize_shader_db(&cold, key16).expect("serialize shader_db");

        let dir = temp_test_dir("shader_db");
        let path = dir.join("shader_db_v1_test.bin");
        write_atomic_and_prune(&path, &blob, 64 * 1024 * 1024).unwrap();

        let mmap_db = ShaderDbMmap::open(&path, key16).expect("open valid shader_db");
        assert_eq!(mmap_db.len(), cold.len());
        let db = MaterialDb::from_mmap(mmap_db);
        for (name, expected) in &cold {
            let actual = db.get(name).expect("key must exist in mmap shader_db");
            assert!(
                material_bits_eq(expected, &actual),
                "material mismatch for {name}:\nexpected={expected:?}\nactual={:?}",
                *actual
            );
            // Second lookup hits in-memory lazy cache and matches identically.
            let actual2 = db.get(name).unwrap();
            assert!(material_bits_eq(expected, &actual2));
        }
        assert!(db.get("nonexistent/shader").is_none());
        assert!(db.get("shadowed_empty").is_none());

        // Changed manifest key must invalidate cleanly.
        let wrong_key = compute_shader_db_key16("different_manifest", [0x5au8; 32]);
        assert!(ShaderDbMmap::open(&path, wrong_key).is_none());

        // Single corrupted byte in payload must fail CRC32 validation.
        let mut corrupt = blob.clone();
        let mid = corrupt.len() - 7;
        corrupt[mid] ^= 0x01;
        let bad_path = dir.join("shader_db_v1_corrupt.bin");
        fs::write(&bad_path, &corrupt).unwrap();
        assert!(ShaderDbMmap::open(&bad_path, key16).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcache_round_trip_and_strict_invalidation() {
        let dir = temp_test_dir("mcache");
        let loose_root = dir.join("game_root").join("main");
        fs::create_dir_all(loose_root.join("textures").join("custom")).unwrap();
        let loose_tex = loose_root.join("textures").join("custom").join("wall.tga");
        fs::write(&loose_tex, b"initial-loose-texture").unwrap();

        let search_dirs = SearchDirs {
            game_dirs: vec![loose_root.clone()],
        };
        let mut tracker = LooseTracker::new(&search_dirs);
        tracker.record_asset("textures/custom/wall.tga");
        let (loose_dirs, loose_files) = tracker.finalize();
        assert_eq!(loose_files.len(), 1);

        let cfg = WorldCacheConfig {
            map_qpath: "maps/dm/mohdm1.bsp".into(),
            bsp_len: 123_456,
            bsp_blake3: Some([0x11u8; 32]),
            pak_manifest_hash: "deadbeef01234567".into(),
            shader_db_key16: [0x22u8; 16],
            picmip: 0,
            picmip_cap: 0,
            load_jpg: true,
            compressed: false,
            overbright_bits: 0,
            map_overbright_bits: 1,
            max_texture_size: 8192,
        };
        let key = cfg.paths(&dir);

        // Build synthetic mip chains (opaque 8x8 and transparent 4x4).
        let opaque_px: Vec<u8> = (0..8 * 8)
            .flat_map(|i| [(i * 3) as u8, (i * 5) as u8, (i * 7) as u8, 255])
            .collect();
        let alpha_px: Vec<u8> = (0..4 * 4)
            .flat_map(|i| [200, 100, 50, if i % 2 == 0 { 0 } else { 255 }])
            .collect();
        let opaque_chain =
            Arc::new(crate::mipgen::generate_cpu_chain(&opaque_px, 8, 8, true).unwrap());
        let alpha_chain =
            Arc::new(crate::mipgen::generate_cpu_chain(&alpha_px, 4, 4, true).unwrap());

        let lm_count = 2u32;
        let mut lm_rgba_pages = vec![255u8; lm_count as usize * 128 * 128 * 4];
        for (i, px) in lm_rgba_pages.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i & 0xff) as u8;
            px[1] = ((i >> 4) & 0xff) as u8;
            px[2] = ((i >> 8) & 0xff) as u8;
            px[3] = 255;
        }

        let world_verts = vec![
            Vertex {
                xyz: [0., 0., 0.],
                uv: [0., 0.],
                lm: [0.1, 0.2],
                color: [255, 255, 255, 255],
            },
            Vertex {
                xyz: [64., 0., 0.],
                uv: [1., 0.],
                lm: [0.5, 0.2],
                color: [200, 180, 160, 255],
            },
            Vertex {
                xyz: [64., 64., 32.],
                uv: [1., 1.],
                lm: [0.5, 0.8],
                color: [128, 128, 128, 255],
            },
        ];
        let world_indices = vec![0u32, 1, 2];

        let build = WorldCacheBuild {
            config_hash: key.config_hash,
            loose_dirs,
            loose_files,
            version: 19,
            shaders: vec!["textures/wall".into(), "skies/omaha".into()],
            shader_flags: vec![0, 4],
            shader_contents: vec![1, 0],
            vertices: world_verts.clone(),
            indices: world_indices.clone(),
            faces: vec![Face {
                indices: 0..3,
                shader: 0,
                lightmap: Some(0),
                bounds: Bounds([0., 0., 0.], [64., 64., 32.]),
            }],
            terrain: vec![],
            models: std::iter::once(0..1).collect(),
            model_bounds: vec![Bounds([0., 0., 0.], [64., 64., 32.])],
            planes: vec![[0., 0., 1., 16.]],
            nodes: vec![Node {
                plane: 0,
                children: [-1, -1],
            }],
            leaves: vec![Leaf {
                cluster: 0,
                area: 0,
                bounds: Bounds([0., 0., 0.], [64., 64., 32.]),
                marks: 0..1,
            }],
            marks: vec![0],
            vis: vec![0xff],
            row_bytes: 1,
            lighting: MapLights {
                fog_color: [0.5, 0.6, 0.7],
                ambient: [20., 25., 30.],
                sun: Some(Directional {
                    axis: [0., 0., 1.],
                    color: [100., 90., 80.],
                }),
                points: vec![Point {
                    origin: [10., 20., 30.],
                    color: [1., 0.8, 0.6],
                    intensity: 300.,
                    trace: true,
                    cone: Some(([0., 0., -1.], 0.5)),
                }],
            },
            grid: Some(LightGrid {
                first: [0., 0., 0.],
                step: [32., 32., 32.],
                dimensions: [2, 2, 2],
                palette: vec![128; 768],
                offsets: vec![0; 6],
                data: vec![0, 1],
            }),
            lm_count,
            lm_rgba_pages: lm_rgba_pages.clone(),
            kinds: vec![SurfaceKind::OpaqueCandidate, SurfaceKind::Sky],
            portals: vec![false, true],
            rt_materials: vec![[[0., 0.04, 0., 0.], [0., 0.04, 0., 1.]], [[0.; 4], [0.; 4]]],
            skies: vec![CachedSky {
                bsp_shader_idx: 1,
                farbox_paths: [
                    Some("env/omaha_rt.tga".into()),
                    None,
                    None,
                    None,
                    None,
                    None,
                ],
                clouds: Some((
                    SkyParms {
                        farbox: Some("env/omaha".into()),
                        cloud_height: 256.,
                        nearbox: None,
                    },
                    "skies/omaha".into(),
                )),
            }],
            probe_face_keys: [
                Some("env/omaha_rt.tga".into()),
                None,
                None,
                None,
                None,
                None,
            ],
            static_meshes: vec![CachedStaticMeshInput {
                model_key: "models/static/crate.tik".into(),
                vertex_count: 3,
                bounds: Bounds([-8., -8., 0.], [8., 8., 16.]),
                vertices: world_verts.clone(),
                indices: vec![0, 1, 2],
                surfaces: vec![CachedStaticSurface {
                    indices: 0..3,
                    bounds: Bounds([-8., -8., 0.], [8., 8., 16.]),
                    shader_name: Some("textures/wall".into()),
                    override_handle: 0,
                }],
            }],
            static_props: vec![CachedStaticPropPlacement {
                mesh_id: 0,
                matrix: [
                    [1., 0., 0., 0.],
                    [0., 1., 0., 0.],
                    [0., 0., 1., 0.],
                    [10., 20., 30., 1.],
                ],
                world_bounds: Bounds([2., 12., 30.], [18., 28., 46.]),
                color_offset: 0,
            }],
            deformed_props: vec![CachedDeformedPropInput {
                vertices: world_verts.clone(),
                indices: vec![0, 1, 2],
                bounds: Bounds([0., 0., 0.], [64., 64., 32.]),
                shader_name: "textures/wall".into(),
            }],
            prop_colors: vec![0xff11_2233, 0xff44_5566, 0xff77_8899],
            textures: vec![
                CachedTextureInput {
                    key: "env/omaha_rt.tga".into(),
                    picmip_applied: false,
                    mipmaps: true,
                    logical_w: 8,
                    logical_h: 8,
                    chain: Arc::clone(&opaque_chain),
                },
                CachedTextureInput {
                    key: "textures/wall.tga".into(),
                    picmip_applied: false,
                    mipmaps: true,
                    logical_w: 4,
                    logical_h: 4,
                    chain: Arc::clone(&alpha_chain),
                },
            ],
            missing_images: vec!["textures/missing.tga".into()],
        };

        let blob = serialize_mcache(&build).expect("serialize mcache");
        write_atomic_and_prune(&key.mcache_path, &blob, 64 * 1024 * 1024).unwrap();

        // 1. Valid mmap round-trip matches every field and bulk slice identically.
        let mcache = McacheMmap::open(&key.mcache_path, key.config_hash).expect("open mcache");
        assert_eq!(
            mcache.world_vertices().unwrap().as_ref(),
            world_verts.as_slice()
        );
        assert_eq!(
            mcache.world_indices().unwrap().as_ref(),
            world_indices.as_slice()
        );
        assert_eq!(
            mcache.lightmap_rgba_page(0).unwrap(),
            &lm_rgba_pages[..128 * 128 * 4]
        );
        assert_eq!(
            mcache.lightmap_rgba_page(1).unwrap(),
            &lm_rgba_pages[128 * 128 * 4..]
        );
        assert_eq!(
            mcache.prop_colors().unwrap().as_ref(),
            &[0xff11_2233, 0xff44_5566, 0xff77_8899]
        );
        assert_eq!(mcache.meta.textures.len(), 2);
        assert_eq!(
            mcache.texture_mip_bytes(&mcache.meta.textures[0]).unwrap(),
            opaque_chain.data.as_slice()
        );
        assert_eq!(
            mcache.texture_mip_bytes(&mcache.meta.textures[1]).unwrap(),
            alpha_chain.data.as_slice()
        );
        assert_eq!(mcache.meta.missing_images, vec!["textures/missing.tga"]);

        let world = mcache.build_world(true).unwrap();
        assert_eq!(world.version, 19);
        assert_eq!(world.shaders, build.shaders);
        assert_eq!(world.faces, build.faces);
        assert_eq!(world.lighting, build.lighting);
        assert_eq!(world.grid, build.grid);
        assert_eq!(world.maps.len(), 2 * MAP_BYTES);
        assert_eq!(world.maps[0..3], lm_rgba_pages[0..3]);

        // RT supplement reload works cleanly.
        let supp = load_rt_supplement(&key.mcache_path, key.config_hash).unwrap();
        assert_eq!(supp.lightmaps_rgb, world.maps);
        assert_eq!(
            supp.probe_faces[0].as_ref().unwrap().as_raw().as_slice(),
            opaque_chain.level0()
        );
        assert_eq!(supp.static_mesh_cpu.len(), 1);
        assert_eq!(supp.static_mesh_cpu[0].0, world_verts);
        drop(mcache);

        // 2. Changed picmip or manifest invalidates key & rejects existing file.
        let mut changed_picmip = cfg.clone();
        changed_picmip.picmip = 2;
        assert_ne!(changed_picmip.config_hash(), key.config_hash);
        assert!(McacheMmap::open(&key.mcache_path, changed_picmip.config_hash()).is_none());

        let mut changed_manifest = cfg.clone();
        changed_manifest.pak_manifest_hash = "9999999999999999".into();
        assert_ne!(changed_manifest.config_hash(), key.config_hash);
        assert!(McacheMmap::open(&key.mcache_path, changed_manifest.config_hash()).is_none());

        // 3. Corrupted byte in bulk payload fails bulk CRC32.
        let mut corrupt_bulk = blob.clone();
        corrupt_bulk[MCACHE_HEADER_SIZE + 17] ^= 0x80;
        let corrupt_bulk_path = dir.join("corrupt_bulk.mcache");
        fs::write(&corrupt_bulk_path, &corrupt_bulk).unwrap();
        assert!(McacheMmap::open(&corrupt_bulk_path, key.config_hash).is_none());

        // 4. Corrupted byte in metadata fails meta CRC32.
        let mut corrupt_meta = blob.clone();
        let last = corrupt_meta.len() - 3;
        corrupt_meta[last] ^= 0x04;
        let corrupt_meta_path = dir.join("corrupt_meta.mcache");
        fs::write(&corrupt_meta_path, &corrupt_meta).unwrap();
        assert!(McacheMmap::open(&corrupt_meta_path, key.config_hash).is_none());

        // 5. Modified loose override file invalidates cache automatically!
        fs::write(&loose_tex, b"modified-loose-texture-longer-payload").unwrap();
        assert!(McacheMmap::open(&key.mcache_path, key.config_hash).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tcache_round_trip_corruption_and_lru_pruning() {
        let dir = temp_test_dir("tcache");
        let config_hash = [0x42u8; 32];
        let px: Vec<u8> = (0..4 * 4)
            .flat_map(|i| [i as u8 * 10, 128, 64, 255])
            .collect();
        let chain = Arc::new(crate::mipgen::generate_cpu_chain(&px, 4, 4, true).unwrap());

        let build = TcacheBuild {
            config_hash,
            loose_dirs: Vec::new(),
            loose_files: Vec::new(),
            textures: vec![CachedEntTextureInput {
                key: "models/weapons/colt45.tga".into(),
                picmip_applied: false,
                mipmaps: true,
                clamp: true,
                logical_w: 4,
                logical_h: 4,
                chain: Arc::clone(&chain),
            }],
            missing_images: vec!["models/weapons/missing.tga".into()],
        };
        let blob = serialize_tcache(&build).expect("serialize tcache");
        let path = dir.join("ent_test_0123456789abcdef.tcache");
        write_atomic_and_prune(&path, &blob, 64 * 1024 * 1024).unwrap();

        let tc = TcacheMmap::open(&path, config_hash).expect("open valid tcache");
        assert_eq!(tc.textures.len(), 1);
        assert_eq!(tc.textures[0].key, "models/weapons/colt45.tga");
        assert!(tc.textures[0].clamp);
        assert_eq!(
            tc.texture_mip_bytes(&tc.textures[0]).unwrap(),
            chain.data.as_slice()
        );
        assert_eq!(tc.missing_images, vec!["models/weapons/missing.tga"]);
        drop(tc);

        // Corrupted byte rejected.
        let mut corrupt = blob.clone();
        corrupt[TCACHE_HEADER_SIZE + 3] ^= 0xff;
        let bad = dir.join("ent_bad.tcache");
        fs::write(&bad, &corrupt).unwrap();
        assert!(TcacheMmap::open(&bad, config_hash).is_none());

        // LRU pruning evicts older cache files when exceeding max_cache_bytes,
        // while keeping the newly written file intact.
        let old1 = dir.join("world_old1_0000000000000001.mcache");
        let old2 = dir.join("world_old2_0000000000000002.mcache");
        fs::write(&old1, vec![1u8; 4096]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&old2, vec![2u8; 4096]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        let newest = dir.join("world_new_0000000000000003.mcache");
        write_atomic_and_prune(&newest, &vec![3u8; 4096], 5000).unwrap();
        assert!(newest.exists(), "newest written cache file must be kept");
        assert!(
            !old1.exists() || !old2.exists(),
            "older cache files should be evicted under tight byte budget"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
