//! Engine-owned TIKIs are evaluated synchronously on the client thread. Submit
//! dynamic geometry while the entity's borrowed bone controllers are still live.
//! A Batch owns all resulting vertices, indices and material handles.
use crate::{
    abi::{RefImport, dtiki_t, orientation_t, qboolean, refEntity_t},
    world::{Bounds, V3, Vertex},
};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    ops::Range,
    ptr::{self, NonNull},
};

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Counts {
    vertices: u32,
    indices: u32,
    surfaces: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NativeSurface {
    first: u32,
    count: u32,
    shader: *const c_char,
    override_handle: i32,
}
#[repr(C)]
struct Output {
    vertices: *mut Vertex,
    indices: *mut u32,
    surfaces: *mut NativeSurface,
    capacity: Counts,
    used: Counts,
}
const _: () = assert!(size_of::<Vertex>() == 32 && std::mem::offset_of!(Vertex, color) == 28);

unsafe extern "C" {
    fn wgt_register(ri: &RefImport, name: *const c_char, used: qboolean) -> *mut dtiki_t;
    fn wgt_bounds(ri: &RefImport, t: *mut dtiki_t, mins: *mut f32, maxs: *mut f32);
    fn wgt_radius(ri: &RefImport, t: *mut dtiki_t) -> f32;
    fn wgt_pose(ri: &RefImport, e: &refEntity_t) -> i32;
    fn wgt_orientation(ri: &RefImport, e: &refEntity_t, tag: i32) -> orientation_t;
    fn wgt_on_ground(ri: &RefImport, e: &refEntity_t, tag: i32, threshold: f32) -> qboolean;
    fn wgt_measure(ri: &RefImport, t: *mut dtiki_t, out: &mut Counts) -> i32;
    fn wgt_skin(
        ri: &RefImport,
        e: &refEntity_t,
        ambient: *const crate::lighting::ModelLighting,
        out: &mut Output,
    ) -> i32;
    fn wgt_bake(
        ri: &RefImport,
        t: *mut dtiki_t,
        origin: *const f32,
        angles: *const f32,
        scale: f32,
        rgb: *const u8,
        bytes: usize,
        out: &mut Output,
    ) -> i32;
}

#[derive(Clone, Copy)]
pub struct Engine<'a>(&'a RefImport);
/// A token for a model in the engine cache. Discard cached tokens on FreeModels.
#[derive(Clone, Copy)]
pub struct Tiki(NonNull<dtiki_t>);
impl Tiki {
    pub fn as_ptr(self) -> *mut dtiki_t {
        self.0.as_ptr()
    }
}
impl<'a> Engine<'a> {
    /// # Safety
    /// Use the live client's initialized imports on its renderer thread. All
    /// tokens supplied to this instance must belong to the current cache
    /// generation and remain valid across calls, including material resolution.
    pub unsafe fn new(ri: &'a RefImport) -> Self {
        Self(ri)
    }

    pub fn register(self, path: &CStr, used: bool) -> Option<Tiki> {
        if path.to_bytes().len() >= 1024 {
            return None;
        }
        NonNull::new(unsafe { wgt_register(self.0, path.as_ptr(), used.into()) }).map(Tiki)
    }
    pub fn end(self, t: Tiki) {
        if let Some(end) = self.0.CG_EndTiki {
            unsafe { end(t.as_ptr()) }
        }
    }
    pub fn bounds(self, t: Tiki) -> Bounds {
        let mut b = Bounds([0.; 3], [0.; 3]);
        unsafe { wgt_bounds(self.0, t.as_ptr(), b.0.as_mut_ptr(), b.1.as_mut_ptr()) };
        b
    }
    pub fn radius(self, t: Tiki) -> f32 {
        unsafe { wgt_radius(self.0, t.as_ptr()) }
    }

    pub fn pose(self, entity: Entity<'_>) -> bool {
        unsafe { wgt_pose(self.0, entity.0) != 0 }
    }
    pub fn orientation(self, entity: Entity<'_>, tag: i32) -> orientation_t {
        unsafe { wgt_orientation(self.0, entity.0, tag) }
    }
    pub fn on_ground(self, entity: Entity<'_>, tag: i32, threshold: f32) -> bool {
        unsafe { wgt_on_ground(self.0, entity.0, tag, threshold) != 0 }
    }
    pub fn skin(
        self,
        entity: Entity<'_>,
        ambient: &crate::lighting::ModelLighting,
        shader: impl FnMut(&str) -> i32,
    ) -> Result<Batch, &'static str> {
        let t = NonNull::new(entity.0.tiki).ok_or("entity has no TIKI")?;
        self.geometry(
            Tiki(t),
            |out| unsafe { wgt_skin(self.0, entity.0, ambient, out) },
            shader,
        )
    }
    pub fn bake(
        self,
        t: Tiki,
        p: &Placement<'_>,
        shader: impl FnMut(&str) -> i32,
    ) -> Result<Batch, &'static str> {
        let rgb = p.colors.map_or(ptr::null(), |c| c.as_ptr());
        self.geometry(
            t,
            |out| unsafe {
                wgt_bake(
                    self.0,
                    t.as_ptr(),
                    p.origin.as_ptr(),
                    p.angles.as_ptr(),
                    p.scale,
                    rgb,
                    p.colors.map_or(0, |c| c.len()),
                    out,
                )
            },
            shader,
        )
    }
    fn geometry(
        self,
        t: Tiki,
        fill: impl FnOnce(&mut Output) -> i32,
        mut shader: impl FnMut(&str) -> i32,
    ) -> Result<Batch, &'static str> {
        let mut cap = Counts::default();
        if unsafe { wgt_measure(self.0, t.as_ptr(), &mut cap) } == 0 {
            return Err("invalid TIKI mesh");
        }
        fn buffer<T: Clone + Default>(n: u32) -> Result<Vec<T>, &'static str> {
            let mut v = Vec::new();
            v.try_reserve_exact(n as usize)
                .map_err(|_| "TIKI allocation failed")?;
            v.resize(n as usize, T::default());
            Ok(v)
        }
        let mut vertices: Vec<Vertex> = buffer(cap.vertices)?;
        let mut indices: Vec<u32> = buffer(cap.indices)?;
        let mut passes: Vec<NativeSurface> = buffer(cap.surfaces)?;
        let mut out = Output {
            vertices: vertices.as_mut_ptr(),
            indices: indices.as_mut_ptr(),
            surfaces: passes.as_mut_ptr(),
            capacity: cap,
            used: Counts::default(),
        };
        if fill(&mut out) == 0 {
            return Err("invalid TIKI pose, colors or surface data");
        }
        vertices.truncate(out.used.vertices as usize);
        indices.truncate(out.used.indices as usize);
        let mut surfaces = Vec::new();
        for pass in passes.into_iter().take(out.used.surfaces as usize) {
            let range = pass.first
                ..pass
                    .first
                    .checked_add(pass.count)
                    .ok_or("TIKI surface range overflow")?;
            let mut bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for &index in indices
                .get(range.start as usize..range.end as usize)
                .ok_or("invalid TIKI surface range")?
            {
                let xyz = vertices
                    .get(index as usize)
                    .ok_or("invalid TIKI surface index")?
                    .xyz;
                for (i, x) in xyz.into_iter().enumerate() {
                    bounds.0[i] = bounds.0[i].min(x);
                    bounds.1[i] = bounds.1[i].max(x);
                }
            }
            let handle = if pass.shader.is_null() {
                pass.override_handle
            } else {
                shader(&unsafe { CStr::from_ptr(pass.shader) }.to_string_lossy())
            };
            surfaces.push(Surface {
                indices: range,
                shader: handle,
                bounds,
                placement: None,
            });
        }
        Ok(Batch {
            vertices,
            indices,
            surfaces,
        })
    }
}

/// Live refEntity_t passed by the game. The C pose API borrows its controller
/// arrays until the pose is consumed, so draw-queue entries should own Batch.
#[derive(Clone, Copy)]
pub struct Entity<'a>(&'a refEntity_t);
impl<'a> Entity<'a> {
    /// # Safety
    /// tiki and any non-null bone_tag / bone_quat arrays must be live engine
    /// objects for the duration of evaluation. Never wrap a deferred shallow copy.
    pub unsafe fn from_engine(e: &'a refEntity_t) -> Self {
        Self(e)
    }
}

pub enum ModelName<'a> {
    Tiki,
    Sprite(&'a str),
    Inline(usize),
}
impl<'a> ModelName<'a> {
    pub fn parse(name: &'a str) -> Option<Self> {
        if name.len() >= 128 || name.contains('\0') {
            return None;
        }
        if let Some(s) = name.strip_prefix('*') {
            return s.parse().ok().filter(|i| *i > 0).map(Self::Inline);
        }
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        if ext.eq_ignore_ascii_case("tik") {
            Some(Self::Tiki)
        } else if ext.eq_ignore_ascii_case("spr") {
            Some(Self::Sprite(stem))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    Client,
    Server,
    Effect,
}
struct Entry {
    name: CString,
    tiki: Option<Tiki>,
    server_only: bool,
}
#[derive(Default)]
pub struct ModelRegistry {
    entries: HashMap<i32, Entry>,
    by_name: HashMap<String, i32>,
    next_tiki: i32,
}
/// Invoke after releasing renderer state: client init commands may reenter registration.
pub struct Registered {
    pub handle: i32,
    pub init: Option<Tiki>,
}
impl Registered {
    pub fn initialize(&self, engine: Engine<'_>) {
        if let (Some(t), Some(init)) = (self.init, engine.0.CG_ProcessInitCommands) {
            unsafe { init(t.as_ptr(), ptr::null_mut()) };
        }
    }
    pub fn spawn_effect(&self, engine: Engine<'_>, origin: V3, axis: Option<[V3; 3]>) {
        if let (Some(t), Some(init)) = (self.init, engine.0.CG_ProcessInitCommands) {
            let mut e: refEntity_t = unsafe { std::mem::zeroed() };
            e.hModel = self.handle;
            e.tiki = t.as_ptr();
            e.scale = 1.;
            e.origin = origin;
            e.shaderRGBA = [255; 4];
            e.axis = axis.unwrap_or([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
            unsafe { init(t.as_ptr(), &mut e) };
        }
    }
}

impl ModelRegistry {
    /// The existing scene resolver supplies sprite shader handles and validates
    /// inline BSP indices. Their current handle namespaces are preserved.
    pub fn register(
        &mut self,
        engine: Engine<'_>,
        name: &str,
        how: Registration,
        other: impl FnOnce(ModelName<'_>) -> Option<i32>,
    ) -> Option<Registered> {
        let kind = ModelName::parse(name)?;
        let key = name.to_ascii_lowercase();
        if let Some(e) = self
            .by_name
            .get(&key)
            .and_then(|h| self.entries.get_mut(h).map(|e| (*h, e)))
        {
            let (handle, entry) = e;
            entry.server_only &= how == Registration::Server;
            return Some(Registered {
                handle,
                init: entry.tiki.filter(|_| how == Registration::Effect),
            });
        }
        let name = CString::new(name).ok()?;
        let (handle, tiki) = match kind {
            ModelName::Tiki => {
                // Low handles are inline BSP models. Sprites use bit 30.
                if self.next_tiki >= (1 << 29) {
                    return None;
                }
                let t = engine.register(&name, how != Registration::Server)?;
                let h = (1 << 29) + self.next_tiki;
                self.next_tiki += 1;
                (h, Some(t))
            }
            kind => (other(kind).filter(|&h| h > 0)?, None),
        };
        self.entries.entry(handle).or_insert(Entry {
            name,
            tiki,
            server_only: how == Registration::Server,
        });
        self.by_name.insert(key, handle);
        Some(Registered { handle, init: tiki })
    }
    pub fn tiki(&self, handle: i32) -> Option<Tiki> {
        self.entries.get(&handle)?.tiki
    }
    pub fn name(&self, handle: i32) -> &CStr {
        self.entries.get(&handle).map_or(c"", |e| e.name.as_c_str())
    }
    /// Run CG_EndTiki on returned tokens outside renderer state borrowing.
    pub fn unregister_server(&mut self, handle: i32) -> Option<Tiki> {
        if !self.entries.get(&handle)?.server_only {
            return None;
        }
        self.by_name.retain(|_, h| *h != handle);
        self.entries.remove(&handle)?.tiki
    }
    pub fn clear(&mut self) -> Vec<Tiki> {
        std::mem::take(self)
            .entries
            .into_values()
            .filter_map(|e| e.tiki)
            .collect()
    }
}

pub struct Placement<'a> {
    pub model: CString,
    pub origin: V3,
    pub angles: V3,
    pub scale: f32,
    pub colors: Option<&'a [u8]>,
}
pub struct StaticModels<'a> {
    pub placements: Vec<Placement<'a>>,
    /// BSP leaf firstStaticModel / numStaticModels index into this list.
    pub references: Vec<u16>,
}
impl<'a> StaticModels<'a> {
    pub fn parse(bsp: &'a [u8]) -> Result<Self, &'static str> {
        const HEADER: usize = 12 + 28 * 8;
        const STRIDE: usize = 164; // qfiles.h cStaticModel_t
        if bsp.len() < HEADER || !matches!(&bsp[..4], b"2015" | b"EALA") {
            return Err("invalid BSP header");
        }
        let word = |b: &[u8], at| i32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let version = word(bsp, 4);
        if !(17..=21).contains(&version) {
            return Err("unsupported BSP version");
        }
        // R_LoadWorldMapFile skips static lumps altogether for the beta format.
        if version == 17 {
            return Ok(Self {
                placements: vec![],
                references: vec![],
            });
        }
        let lump = |slot: usize, stride: usize| -> Result<&'a [u8], &'static str> {
            let at = 12 + 8 * (slot + usize::from(version <= 18 && slot > 12));
            let len =
                usize::try_from(word(bsp, at + 4)).map_err(|_| "negative static lump length")?;
            if len == 0 {
                return Ok(&[]);
            }
            let start =
                usize::try_from(word(bsp, at)).map_err(|_| "negative static lump offset")?;
            if start < HEADER || !len.is_multiple_of(stride) {
                return Err("invalid static lump layout");
            }
            bsp.get(start..start.checked_add(len).ok_or("static lump overflow")?)
                .ok_or("truncated static lump")
        };
        let colors = lump(24, 3)?;
        let mut placements = Vec::new();
        for record in lump(25, STRIDE)?.as_chunks::<STRIDE>().0 {
            let name = record[..128].split(|&c| c == 0).next().unwrap();
            let path = std::str::from_utf8(name).map_err(|_| "invalid static model name")?;
            let path = path.replace('\\', "/");
            let parts: Vec<_> = path.split('/').filter(|s| !s.is_empty()).collect();
            if parts.is_empty() {
                return Err("empty static model name");
            }
            let mut path = parts.join("/");
            if !parts[0].eq_ignore_ascii_case("models") {
                path.insert_str(0, "models/");
            }
            let model = CString::new(path).map_err(|_| "invalid static model path")?;
            let f = |i: usize| f32::from_bits(word(record, 128 + 4 * i) as u32);
            let origin = [f(0), f(1), f(2)];
            let angles = [f(3), f(4), f(5)];
            let scale = f(6);
            if !origin
                .iter()
                .chain(&angles)
                .chain([&scale])
                .all(|v| v.is_finite())
            {
                return Err("nonfinite static placement");
            }
            let start =
                usize::try_from(word(record, 156)).map_err(|_| "negative prop color offset")?;
            let count =
                usize::try_from(word(record, 160)).map_err(|_| "negative prop color count")?;
            let slice = if colors.is_empty() {
                None
            } else {
                let end = count
                    .checked_mul(3)
                    .and_then(|n| start.checked_add(n))
                    .ok_or("prop color overflow")?;
                if start % 3 != 0 {
                    return Err("unaligned prop color offset");
                }
                Some(colors.get(start..end).ok_or("prop colors outside lump")?)
            };
            placements.push(Placement {
                model,
                origin,
                angles,
                scale,
                colors: slice,
            });
        }
        let mut references = Vec::new();
        for bytes in lump(26, 2)?.as_chunks::<2>().0 {
            let i = u16::from_le_bytes(*bytes);
            if usize::from(i) >= placements.len() {
                return Err("invalid static model reference");
            }
            references.push(i);
        }
        Ok(Self {
            placements,
            references,
        })
    }

    /// A missing TIKI skips only that placement. Surface placement IDs always
    /// refer to the original definition array, even after skips.
    pub fn bake(
        &self,
        engine: Engine<'_>,
        mut shader: impl FnMut(&str) -> i32,
        mut skipped: impl FnMut(usize, &CStr, &'static str),
    ) -> Result<Batch, &'static str> {
        let mut cache = HashMap::new();
        let mut batch = Batch::default();
        for (i, p) in self.placements.iter().enumerate() {
            let tiki = *cache
                .entry(p.model.as_c_str())
                .or_insert_with(|| engine.register(&p.model, false));
            match tiki
                .ok_or("missing static TIKI")
                .and_then(|t| engine.bake(t, p, &mut shader))
            {
                Ok(mut prop) => {
                    for s in &mut prop.surfaces {
                        s.placement = Some(i);
                    }
                    batch
                        .surfaces
                        .extend(prop.append_to(&mut batch.vertices, &mut batch.indices)?);
                }
                Err(reason) => skipped(i, &p.model, reason),
            }
        }
        Ok(batch)
    }
}

pub struct Surface {
    pub indices: Range<u32>,
    pub bounds: Bounds,
    pub shader: i32,
    pub placement: Option<usize>,
}
#[derive(Default)]
pub struct Batch {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub surfaces: Vec<Surface>,
}
impl Batch {
    /// Append to world or per-view geometry. Returned ranges address the shared Mesh.
    pub fn append_to(
        mut self,
        vertices: &mut Vec<Vertex>,
        indices: &mut Vec<u32>,
    ) -> Result<Vec<Surface>, &'static str> {
        fn offset(existing: usize, extra: usize) -> Result<u32, &'static str> {
            existing
                .checked_add(extra)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or("TIKI batch exceeds u32")?;
            Ok(existing as u32)
        }
        let base = offset(vertices.len(), self.vertices.len())?;
        let first = offset(indices.len(), self.indices.len())?;
        vertices.append(&mut self.vertices);
        indices.extend(self.indices.into_iter().map(|i| i + base));
        for s in &mut self.surfaces {
            s.indices = first + s.indices.start..first + s.indices.end;
        }
        Ok(self.surfaces)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(version: i32) -> Vec<u8> {
        let mut bsp = vec![0; 12 + 28 * 8];
        bsp[..4].copy_from_slice(if version == 21 { b"EALA" } else { b"2015" });
        bsp[4..8].copy_from_slice(&version.to_le_bytes());
        let mut lump = |slot: usize, data: &[u8]| {
            let loc = 12 + 8 * (slot + usize::from(version <= 18 && slot > 12));
            let start = bsp.len() as i32;
            bsp[loc..loc + 4].copy_from_slice(&start.to_le_bytes());
            bsp[loc + 4..loc + 8].copy_from_slice(&(data.len() as i32).to_le_bytes());
            bsp.extend(data);
        };
        lump(24, &[3, 4, 5, 6, 7, 8]);
        let mut def = [0; 164];
        let name = b"static//test.tik";
        def[..name.len()].copy_from_slice(name);
        def[152..156].copy_from_slice(&2f32.to_le_bytes());
        def[156..160].copy_from_slice(&3i32.to_le_bytes());
        def[160..].copy_from_slice(&1i32.to_le_bytes());
        lump(25, &def);
        lump(26, &0u16.to_le_bytes());
        bsp
    }

    #[test]
    fn prop_color_byte_offsets_and_versioned_slots() {
        assert!(
            StaticModels::parse(&fixture(17))
                .unwrap()
                .placements
                .is_empty()
        );
        for version in [18, 19, 21] {
            let bsp = fixture(version);
            let s = StaticModels::parse(&bsp).unwrap();
            assert_eq!(s.references, [0]);
            let p = &s.placements[0];
            assert_eq!(p.model.as_c_str(), c"models/static/test.tik");
            assert_eq!(p.scale, 2.);
            assert_eq!(p.colors.unwrap(), [6, 7, 8]);
        }
    }

    #[test]
    fn rejects_truncated_or_misaligned_placement_colors_and_bad_leaf_references() {
        let bsp = fixture(19);
        let def = 12 + 28 * 8 + 6;
        for (first, count) in [(1i32, 1i32), (3, 2), (-3, 1), (3, -1)] {
            let mut bad = bsp.clone();
            bad[def + 156..def + 160].copy_from_slice(&first.to_le_bytes());
            bad[def + 160..def + 164].copy_from_slice(&count.to_le_bytes());
            assert!(StaticModels::parse(&bad).is_err());
        }
        let mut bad = bsp;
        bad[def + 164] = 1;
        assert!(StaticModels::parse(&bad).is_err());
    }
}
