use crate::abi::*;
use rayon::prelude::*;
use std::{
    borrow::Cow,
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    ptr,
};
/// The caller must keep a non-null C string valid and immutable for the borrow.
pub unsafe fn bytes<'a>(s: *const c_char) -> &'a [u8] {
    if s.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(s) }.to_bytes()
    }
}
/// Borrow a UTF-8 C string without allocating, falling back to lossy owned conversion.
///
/// # Safety
/// The caller must keep a non-null C string valid and immutable for `'a`.
pub unsafe fn name_cow<'a>(s: *const c_char) -> Cow<'a, str> {
    String::from_utf8_lossy(unsafe { bytes(s) })
}
pub fn name(s: *const c_char) -> String {
    unsafe { name_cow(s) }.into_owned()
}
pub fn field(dst: &mut [c_char], s: &str) {
    if dst.is_empty() {
        return;
    }
    let len = dst.len() - 1;
    let mut written = 0;
    for (d, b) in dst[..len].iter_mut().zip(s.bytes()) {
        *d = b as c_char;
        written += 1;
    }
    dst[written] = 0;
}
struct FileGuard {
    free: unsafe extern "C" fn(*mut c_void),
    buf: *mut c_void,
}
impl Drop for FileGuard {
    fn drop(&mut self) {
        unsafe { (self.free)(self.buf) };
    }
}

/// Borrow a VFS file directly from the engine's temporary buffer without copying,
/// freeing it via `FS_FreeFile` in an RAII drop guard.
pub fn with_file<R>(ri: &RefImport, path: &str, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    let free = ri.FS_FreeFile?;
    let path = CString::new(path).ok()?;
    let mut buf = ptr::null_mut();
    let size = unsafe {
        if let Some(read_ex) = ri.FS_ReadFileEx {
            read_ex(path.as_ptr(), &mut buf, 1)
        } else {
            ri.FS_ReadFile?(path.as_ptr(), &mut buf)
        }
    };
    if buf.is_null() {
        return None;
    }
    let _guard = FileGuard { free, buf };
    if !(0..=256 * 1024 * 1024).contains(&size) {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), size as usize) };
    Some(f(slice))
}

/// Query a VFS file's byte length without allocating or decompressing it.
pub fn file_len(ri: &RefImport, path: &str) -> Option<u64> {
    let path = CString::new(path).ok()?;
    let size = unsafe {
        if let Some(read_ex) = ri.FS_ReadFileEx {
            read_ex(path.as_ptr(), ptr::null_mut(), 1)
        } else {
            ri.FS_ReadFile?(path.as_ptr(), ptr::null_mut())
        }
    };
    (0..=256 * 1024 * 1024)
        .contains(&size)
        .then_some(size as u64)
}

pub fn read(ri: &RefImport, path: &str) -> Option<Vec<u8>> {
    with_file(ri, path, <[u8]>::to_vec)
}

#[inline]
fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
}

/// Zero-copy byte-slice lexer over Quake/MOHAA scripts.
pub(crate) fn lex_bytes(data: &[u8], lines: bool) -> Vec<&[u8]> {
    let mut out = Vec::with_capacity(data.len() / 8);
    let len = data.len();
    let mut i = 0;
    while i < len {
        match data[i] {
            b'\n' => {
                if lines {
                    out.push(&data[i..i + 1]);
                }
                i += 1;
            }
            b' ' | b'\t' | b'\r' | 0x0b | 0x0c => {
                i += 1;
            }
            b'/' if i + 1 < len && data[i + 1] == b'/' => {
                i += 2;
                while i < len && data[i] != b'\n' {
                    i += 1;
                }
                if i < len && data[i] == b'\n' {
                    i += 1;
                }
                if lines {
                    out.push(b"\n");
                }
            }
            b'/' if i + 1 < len && data[i + 1] == b'*' => {
                i += 2;
                while i < len {
                    if data[i] == b'*' && i + 1 < len && data[i + 1] == b'/' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            b'{' | b'}' => {
                out.push(&data[i..i + 1]);
                i += 1;
            }
            b'"' => {
                i += 1;
                let start = i;
                while i < len && data[i] != b'"' {
                    i += 1;
                }
                out.push(&data[start..i]);
                if i < len {
                    i += 1;
                }
            }
            _ => {
                let start = i;
                i += 1;
                while i < len && !is_ws(data[i]) && data[i] != b'{' && data[i] != b'}' {
                    i += 1;
                }
                out.push(&data[start..i]);
            }
        }
    }
    out
}

pub fn tokens(data: &[u8]) -> Vec<String> {
    lex_bytes(data, false)
        .into_iter()
        .map(|tok| String::from_utf8_lossy(tok).into_owned())
        .collect()
}

#[inline]
fn parse_f32_bytes(b: &[u8]) -> Option<f32> {
    std::str::from_utf8(b)
        .ok()?
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}
use wgpu::BlendFactor as F;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Blend(F, F);

impl Default for Blend {
    fn default() -> Self {
        Self::OPAQUE
    }
}

impl Blend {
    pub const OPAQUE: Self = Self(F::One, F::Zero);
    pub const ALPHA: Self = Self(F::SrcAlpha, F::OneMinusSrcAlpha);
    pub const ADD: Self = Self(F::One, F::One);
    pub const FILTER: Self = Self(F::Dst, F::Zero);
    pub const SRC_ALPHA_ADD: Self = Self(F::SrcAlpha, F::One);

    pub(crate) fn factors(self) -> (F, F) {
        (self.0, self.1)
    }

    pub(crate) fn from_factors(src: F, dst: F) -> Self {
        Self(src, dst)
    }

    fn parse_bytes(src: &[u8], dst: &[u8]) -> Self {
        // GL1 substitutes ONE independently for each unknown or invalid factor.
        let factor = |name: &[u8], source| {
            if name.eq_ignore_ascii_case(b"gl_zero") {
                F::Zero
            } else if source && name.eq_ignore_ascii_case(b"gl_dst_color") {
                F::Dst
            } else if source && name.eq_ignore_ascii_case(b"gl_one_minus_dst_color") {
                F::OneMinusDst
            } else if source && name.eq_ignore_ascii_case(b"gl_src_alpha_saturate") {
                F::SrcAlphaSaturated
            } else if !source && name.eq_ignore_ascii_case(b"gl_src_color") {
                F::Src
            } else if !source && name.eq_ignore_ascii_case(b"gl_one_minus_src_color") {
                F::OneMinusSrc
            } else if name.eq_ignore_ascii_case(b"gl_src_alpha") {
                F::SrcAlpha
            } else if name.eq_ignore_ascii_case(b"gl_one_minus_src_alpha") {
                F::OneMinusSrcAlpha
            } else if name.eq_ignore_ascii_case(b"gl_dst_alpha") {
                F::DstAlpha
            } else if name.eq_ignore_ascii_case(b"gl_one_minus_dst_alpha") {
                F::OneMinusDstAlpha
            } else {
                F::One
            }
        };
        Self(factor(src, true), factor(dst, false))
    }

    pub fn is_filter(self) -> bool {
        matches!(self, Self::FILTER | Self(F::Zero, F::Src))
    }

    // FinishShader selects scene, black or white fog, or leaves fog disabled.
    pub fn fog_mode(self) -> u32 {
        match self {
            Self::OPAQUE | Self::ALPHA | Self(F::OneMinusSrcAlpha, F::SrcAlpha) => 0,
            Self(F::One | F::SrcAlpha | F::Dst | F::OneMinusDst, F::One)
            | Self(F::Zero, F::OneMinusSrc) => 1,
            blend if blend.is_filter() => 2,
            _ => 3,
        }
    }

    pub fn state(self) -> Option<wgpu::BlendState> {
        if self == Self::OPAQUE {
            return None;
        }
        let color = wgpu::BlendComponent {
            src_factor: self.0,
            dst_factor: self.1,
            operation: wgpu::BlendOperation::Add,
        };
        let alpha_factor = |factor| match factor {
            F::Src => F::SrcAlpha,
            F::Dst => F::DstAlpha,
            F::OneMinusSrc => F::OneMinusSrcAlpha,
            F::OneMinusDst => F::OneMinusDstAlpha,
            F::SrcAlphaSaturated => F::One,
            f => f,
        };
        Some(wgpu::BlendState {
            color,
            alpha: wgpu::BlendComponent {
                src_factor: alpha_factor(self.0),
                dst_factor: alpha_factor(self.1),
                ..color
            },
        })
    }
}
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlphaTest {
    #[default]
    None,
    GreaterZero,
    LessHalf,
    AtLeastHalf,
    LessFoliage1,
    AtLeastFoliage1,
    LessFoliage2,
    AtLeastFoliage2,
}
/// Semantic polygon face culling mode (where front faces point along the
/// outward geometric surface normal):
/// - `Back` (default, GL1 `CT_FRONT_SIDED`, `cull front`/`frontsided`): cull back faces, show front side.
/// - `Front` (GL1 `CT_BACK_SIDED`, `cull back`/`backsided`): cull front faces, show back side.
/// - `None` (GL1 `CT_TWO_SIDED`, `cull none`/`twosided`/`disable`): disable culling, show both sides.
///
/// Note: Quake 3 / OpenMoHAA BSP front faces use clockwise winding in WebGPU screen space (`FrontFace::Cw`).
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CullMode {
    #[default]
    Back,
    Front,
    None,
}
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TcGen {
    #[default]
    Base,
    Lightmap,
    Environment,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaveShape {
    Sin,
    Triangle,
    Square,
    Sawtooth,
    InverseSawtooth,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wave {
    pub shape: WaveShape,
    pub base: f32,
    pub amplitude: f32,
    pub phase: f32,
    pub frequency: f32,
}
impl Wave {
    fn parse_bytes<'a>(args: &mut impl Iterator<Item = &'a [u8]>) -> Option<Self> {
        let raw_shape = args.next()?;
        let shape = if raw_shape.eq_ignore_ascii_case(b"sin") {
            WaveShape::Sin
        } else if raw_shape.eq_ignore_ascii_case(b"triangle") {
            WaveShape::Triangle
        } else if raw_shape.eq_ignore_ascii_case(b"square") {
            WaveShape::Square
        } else if raw_shape.eq_ignore_ascii_case(b"sawtooth") {
            WaveShape::Sawtooth
        } else if raw_shape.eq_ignore_ascii_case(b"inversesawtooth") {
            WaveShape::InverseSawtooth
        } else {
            return None;
        };
        let mut next = || parse_f32_bytes(args.next()?);
        Some(Self {
            shape,
            base: next()?,
            amplitude: next()?,
            phase: next()?,
            frequency: next()?,
        })
    }

    /// Unclamped GL1 `EvalWaveForm` value, used by `tcMod stretch` and `deformVertexes`.
    #[allow(dead_code)]
    pub fn eval(self, seconds: f64) -> f32 {
        // GL1 indexes a 1024-entry function table, with both sine endpoints included.
        let cycles = f64::from(self.phase) + seconds * f64::from(self.frequency);
        let index = (cycles * 1024.).trunc().rem_euclid(1024.) as f32;
        let phase = index / 1024.;
        let level = match self.shape {
            WaveShape::Sin => (index / 1023. * std::f32::consts::TAU).sin(),
            WaveShape::Triangle => 1. - 4. * ((phase + 0.25).fract() - 0.5).abs(),
            WaveShape::Square => {
                if phase < 0.5 {
                    1.
                } else {
                    -1.
                }
            }
            WaveShape::Sawtooth => phase,
            WaveShape::InverseSawtooth => 1. - phase,
        };
        self.base + self.amplitude * level
    }

    /// Clamped GL1 `EvalWaveFormClamped` value in `[0, 1]`, used by `rgbGen`/`alphaGen`.
    pub fn value(self, seconds: f64) -> f32 {
        self.eval(seconds).clamp(0., 1.)
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub enum Generator<const N: usize> {
    #[default]
    Identity,
    Global,
    InverseGlobal,
    InverseVertex,
    Constant([f32; N]),
    Wave(Wave),
}
impl<const N: usize> Generator<N> {
    fn parse_bytes<'a>(mut args: impl Iterator<Item = &'a [u8]>) -> Option<Self> {
        let kind = args.next()?;
        if kind.eq_ignore_ascii_case(b"identity") || kind.eq_ignore_ascii_case(b"identitylighting")
        {
            Some(Self::Identity)
        } else if kind.eq_ignore_ascii_case(b"entity")
            || kind.eq_ignore_ascii_case(b"global")
            || kind.eq_ignore_ascii_case(b"vertex")
            || kind.eq_ignore_ascii_case(b"fromclient")
        {
            Some(Self::Global)
        } else if kind.eq_ignore_ascii_case(b"oneminusentity") {
            Some(Self::InverseGlobal)
        } else if kind.eq_ignore_ascii_case(b"oneminusvertex") {
            Some(Self::InverseVertex)
        } else if kind.eq_ignore_ascii_case(b"constant") || kind.eq_ignore_ascii_case(b"const") {
            let mut values = [0.; N];
            for value in &mut values {
                let mut token = args.next()?;
                if token == b"(" {
                    token = args.next()?;
                }
                let mut start = 0;
                let mut end = token.len();
                while start < end && matches!(token[start], b'(' | b')') {
                    start += 1;
                }
                while end > start && matches!(token[end - 1], b'(' | b')') {
                    end -= 1;
                }
                *value = parse_f32_bytes(&token[start..end])?.clamp(0., 1.);
            }
            Some(Self::Constant(values))
        } else if kind.eq_ignore_ascii_case(b"wave") {
            Wave::parse_bytes(&mut args).map(Self::Wave)
        } else {
            None
        }
    }

    fn evaluate(self, global: [f32; N], seconds: f64) -> [f32; N] {
        match self {
            Self::Identity => [1.; N],
            Self::Global => global,
            Self::InverseGlobal => global.map(|v| 1. - v),
            // GL1 Draw_*Pic passes color2D bytes through RB_Color4f a second time.
            Self::InverseVertex => {
                global.map(|v| 1. - f32::from(0u8.wrapping_sub((255. * v) as u8)) / 255.)
            }
            Self::Constant(value) => value,
            Self::Wave(wave) => [wave.value(seconds); N],
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TexMod {
    Scale([f32; 2]),
    Scroll([f32; 2]),
    Rotate(f32),
    Stretch(Wave),
    Transform {
        m00: f32,
        m01: f32,
        m10: f32,
        m11: f32,
        t0: f32,
        t1: f32,
    },
    Offset([f32; 2]),
    Turb {
        base: f32,
        amplitude: f32,
        phase: f32,
        frequency: f32,
    },
    EntityTranslate,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Deform {
    AutoSprite,
    AutoSprite2,
    Wave { div: f32, wave: Wave },
    Bulge { width: f32, height: f32, speed: f32 },
    Move { dir: [f32; 3], wave: Wave },
}
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Stage {
    pub frames: Vec<String>,
    pub texmods: Vec<TexMod>,
    pub tc_gen: TcGen,
    pub fps: f32,
    pub phase: f32,
    pub once: bool,
    pub rgb_gen: Generator<3>,
    pub alpha_gen: Generator<1>,
    pub clamp: bool,
    pub lightmap: bool,
    pub blend: Blend,
    pub test: AlphaTest,
}
fn compose_uv_matrix(cur: [[f32; 3]; 2], next: [[f32; 3]; 2]) -> [[f32; 3]; 2] {
    [
        [
            next[0][0] * cur[0][0] + next[0][1] * cur[1][0],
            next[0][0] * cur[0][1] + next[0][1] * cur[1][1],
            next[0][0] * cur[0][2] + next[0][1] * cur[1][2] + next[0][2],
        ],
        [
            next[1][0] * cur[0][0] + next[1][1] * cur[1][0],
            next[1][0] * cur[0][1] + next[1][1] * cur[1][1],
            next[1][0] * cur[0][2] + next[1][1] * cur[1][2] + next[1][2],
        ],
    ]
}
impl Stage {
    pub fn color(&self, [r, g, b, a]: [f32; 4], seconds: f64) -> [f32; 4] {
        let [r, g, b] = self.rgb_gen.evaluate([r, g, b], seconds);
        let [a] = self.alpha_gen.evaluate([a], seconds);
        // GL1 passes generated stage colors to GL as unsigned bytes.
        [r, g, b, a].map(|v| (v.clamp(0., 1.) * 255.).trunc() / 255.)
    }
    /// 2x3 row-major affine UV transform matrix (`s' = m[0][0]*s + m[0][1]*t + m[0][2]`,
    /// `t' = m[1][0]*s + m[1][1]*t + m[1][2]`), composing scale, scroll, offset, rotate,
    /// stretch, and transform in declaration order to match GL1 `tr_shade_calc.c`.
    pub fn uv_matrix(&self, seconds: f64) -> [[f32; 3]; 2] {
        let mut m = [[1., 0., 0.], [0., 1., 0.]];
        for op in &self.texmods {
            let next = match *op {
                TexMod::Scale([sx, sy]) => [[sx, 0., 0.], [0., sy, 0.]],
                TexMod::Scroll([vx, vy]) => {
                    let ds = (seconds * f64::from(vx)).rem_euclid(1.) as f32;
                    let dt = (seconds * f64::from(vy)).rem_euclid(1.) as f32;
                    [[1., 0., ds], [0., 1., dt]]
                }
                TexMod::Offset([ox, oy]) => [[1., 0., ox], [0., 1., oy]],
                TexMod::Rotate(deg_per_sec) => {
                    let rad = (-f64::from(deg_per_sec) * seconds)
                        .rem_euclid(360.)
                        .to_radians();
                    let (s, c) = (rad.sin() as f32, rad.cos() as f32);
                    [
                        [c, -s, 0.5 - 0.5 * c + 0.5 * s],
                        [s, c, 0.5 - 0.5 * s - 0.5 * c],
                    ]
                }
                TexMod::Stretch(wave) => {
                    let w = wave.eval(seconds);
                    if !w.is_finite() || w.abs() <= 1e-6 {
                        continue;
                    }
                    let p = 1. / w;
                    let t = 0.5 - 0.5 * p;
                    [[p, 0., t], [0., p, t]]
                }
                // GL1 RB_CalcTransformTexCoords:
                //   s' = s * m00 + t * m10 + t0
                //   t' = s * m01 + t * m11 + t1
                TexMod::Transform {
                    m00,
                    m01,
                    m10,
                    m11,
                    t0,
                    t1,
                } => [[m00, m10, t0], [m01, m11, t1]],
                TexMod::Turb { .. } | TexMod::EntityTranslate => continue,
            };
            m = compose_uv_matrix(m, next);
        }
        m
    }
    /// Returns `[amplitude, phase_rad, 0.0, 0.0]` for the stage's turbulent UV distortion, if any.
    #[allow(dead_code)]
    pub fn turb(&self, seconds: f64) -> Option<[f32; 4]> {
        self.texmods.iter().rev().find_map(|op| match *op {
            TexMod::Turb {
                amplitude,
                phase,
                frequency,
                ..
            } => {
                let cycles = (f64::from(phase) + seconds * f64::from(frequency)).rem_euclid(1.);
                let phase_rad = (cycles * std::f64::consts::TAU) as f32;
                Some([amplitude, phase_rad, 0., 0.])
            }
            _ => None,
        })
    }
    pub fn frame(&self, seconds: f64, count: usize) -> usize {
        if count == 0 {
            0
        } else {
            let index = ((seconds + f64::from(self.phase)) * f64::from(self.fps)).floor() as usize;
            if self.once {
                index.min(count - 1)
            } else {
                index % count
            }
        }
    }
}
/// Normalize a shader name for lookup, borrowing directly when already lowercase
/// with forward slashes (zero heap allocation on the common path).
pub fn shader_key_cow(name: &str) -> Cow<'_, str> {
    let trimmed = match name.rsplit_once('.') {
        Some((stem, ext))
            if ext.eq_ignore_ascii_case("tga")
                || ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("jpeg")
                || ext.eq_ignore_ascii_case("dds") =>
        {
            stem
        }
        _ => name,
    };
    if !trimmed
        .bytes()
        .any(|b| b == b'\\' || b.is_ascii_uppercase())
    {
        Cow::Borrowed(trimmed)
    } else {
        let mut out = String::with_capacity(trimmed.len());
        for ch in trimmed.chars() {
            out.push(if ch == '\\' {
                '/'
            } else {
                ch.to_ascii_lowercase()
            });
        }
        Cow::Owned(out)
    }
}
pub fn shader_key(name: &str) -> String {
    shader_key_cow(name).into_owned()
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum SpriteGen {
    #[default]
    Parallel,
    ParallelOriented,
    ParallelUpright,
    Oriented,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    pub sky: crate::sky::SkyShader,
    pub stages: Vec<Stage>,
    pub sprite_gen: SpriteGen,
    pub sprite_scale: f32,
    pub autosprite: bool,
    #[allow(dead_code)]
    pub cull: CullMode,
    #[allow(dead_code)]
    pub polygon_offset: bool,
    #[allow(dead_code)]
    pub no_mipmaps: bool,
    #[allow(dead_code)]
    pub no_picmip: bool,
    #[allow(dead_code)]
    pub deforms: Vec<Deform>,
}
impl Default for Material {
    fn default() -> Self {
        Self {
            stages: Vec::new(),
            sky: Default::default(),
            sprite_gen: SpriteGen::Parallel,
            sprite_scale: 1.,
            autosprite: false,
            cull: CullMode::Back,
            polygon_offset: false,
            no_mipmaps: false,
            no_picmip: false,
            deforms: Vec::new(),
        }
    }
}
pub type Materials = HashMap<String, Material>;

fn parse_material_defs(data: &[u8]) -> Vec<(String, Material)> {
    let words = lex_bytes(data, true);
    let mut defs = Vec::new();
    let mut depth = 0usize;
    let mut previous: &[u8] = b"";
    let mut name = String::new();
    let mut material = Material::default();
    let mut stage = Stage::default();
    let mut has_alpha_gen = false;
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        i += 1;
        if word == b"\n" {
            continue;
        }
        match word {
            b"{" => {
                if depth == 0 {
                    name = shader_key(&String::from_utf8_lossy(previous));
                    material = Material::default();
                } else if depth == 1 {
                    stage = Stage::default();
                    has_alpha_gen = false;
                }
                depth += 1;
            }
            b"}" => {
                if depth == 2 && (!stage.frames.is_empty() || stage.lightmap) {
                    material.stages.push(std::mem::take(&mut stage));
                }
                if depth == 1 {
                    defs.push((std::mem::take(&mut name), std::mem::take(&mut material)));
                }
                depth = depth.saturating_sub(1);
            }
            _ if depth == 1 => {
                let arg = |j: usize| {
                    words
                        .get(j)
                        .copied()
                        .filter(|v| !matches!(*v, b"{" | b"}" | b"\n"))
                };
                let number = |j: usize| arg(j).and_then(parse_f32_bytes);
                if word.eq_ignore_ascii_case(b"cull") {
                    if let Some(mode) = arg(i) {
                        if mode.eq_ignore_ascii_case(b"none")
                            || mode.eq_ignore_ascii_case(b"twosided")
                            || mode.eq_ignore_ascii_case(b"disable")
                        {
                            material.cull = CullMode::None;
                        } else if mode.eq_ignore_ascii_case(b"back")
                            || mode.eq_ignore_ascii_case(b"backside")
                            || mode.eq_ignore_ascii_case(b"backsided")
                        {
                            material.cull = CullMode::Front;
                        } else if mode.eq_ignore_ascii_case(b"front")
                            || mode.eq_ignore_ascii_case(b"frontside")
                            || mode.eq_ignore_ascii_case(b"frontsided")
                        {
                            material.cull = CullMode::Back;
                        }
                        material.sky.parse_directive_bytes(word, &words[i..]);
                        i += 1;
                    }
                } else if word.eq_ignore_ascii_case(b"polygonoffset") {
                    material.polygon_offset = true;
                } else if word.eq_ignore_ascii_case(b"nomipmaps") {
                    material.no_mipmaps = true;
                } else if word.eq_ignore_ascii_case(b"nopicmip") {
                    material.no_picmip = true;
                } else if word.eq_ignore_ascii_case(b"deformvertexes") {
                    if let Some(mode) = arg(i) {
                        if mode.eq_ignore_ascii_case(b"autosprite") {
                            material.autosprite = true;
                            material.deforms.push(Deform::AutoSprite);
                            i += 1;
                        } else if mode.eq_ignore_ascii_case(b"autosprite2") {
                            material.deforms.push(Deform::AutoSprite2);
                            i += 1;
                        } else if mode.eq_ignore_ascii_case(b"wave") {
                            let mut iter = (i + 2..).map_while(arg);
                            if let (Some(div), Some(wave)) =
                                (number(i + 1), Wave::parse_bytes(&mut iter))
                            {
                                material.deforms.push(Deform::Wave { div, wave });
                                i += 7;
                            } else {
                                i += 1;
                            }
                        } else if mode.eq_ignore_ascii_case(b"bulge") {
                            if let (Some(width), Some(height), Some(speed)) =
                                (number(i + 1), number(i + 2), number(i + 3))
                            {
                                material.deforms.push(Deform::Bulge {
                                    width,
                                    height,
                                    speed,
                                });
                                i += 4;
                            } else {
                                i += 1;
                            }
                        } else if mode.eq_ignore_ascii_case(b"move") {
                            let mut iter = (i + 4..).map_while(arg);
                            if let (Some(x), Some(y), Some(z), Some(wave)) = (
                                number(i + 1),
                                number(i + 2),
                                number(i + 3),
                                Wave::parse_bytes(&mut iter),
                            ) {
                                material.deforms.push(Deform::Move {
                                    dir: [x, y, z],
                                    wave,
                                });
                                i += 9;
                            } else {
                                i += 1;
                            }
                        } else {
                            i += 1;
                        }
                    }
                } else if word.eq_ignore_ascii_case(b"spritegen") {
                    if let Some(mode) = arg(i) {
                        if mode.eq_ignore_ascii_case(b"parallel") {
                            material.sprite_gen = SpriteGen::Parallel;
                        } else if mode.eq_ignore_ascii_case(b"parallel_oriented") {
                            material.sprite_gen = SpriteGen::ParallelOriented;
                        } else if mode.eq_ignore_ascii_case(b"parallel_upright") {
                            material.sprite_gen = SpriteGen::ParallelUpright;
                        } else if mode.eq_ignore_ascii_case(b"oriented") {
                            material.sprite_gen = SpriteGen::Oriented;
                        }
                        i += 1;
                    }
                } else if word.eq_ignore_ascii_case(b"spritescale") {
                    if let Some(scale) = number(i) {
                        material.sprite_scale = scale;
                        i += 1;
                    }
                } else {
                    i += material.sky.parse_directive_bytes(word, &words[i..]);
                }
            }
            _ if depth == 2 => {
                let arg = |j: usize| {
                    words
                        .get(j)
                        .copied()
                        .filter(|v| !matches!(*v, b"{" | b"}" | b"\n"))
                };
                if word.eq_ignore_ascii_case(b"nomipmaps") {
                    material.no_mipmaps = true;
                } else if word.eq_ignore_ascii_case(b"nopicmip") {
                    material.no_picmip = true;
                } else if word.eq_ignore_ascii_case(b"tcgen")
                    || word.eq_ignore_ascii_case(b"texgen")
                {
                    if let Some(mode) = arg(i) {
                        if mode.eq_ignore_ascii_case(b"environment")
                            || mode.eq_ignore_ascii_case(b"environmentmodel")
                        {
                            stage.tc_gen = TcGen::Environment;
                        } else if mode.eq_ignore_ascii_case(b"lightmap") {
                            stage.tc_gen = TcGen::Lightmap;
                        } else if mode.eq_ignore_ascii_case(b"texture")
                            || mode.eq_ignore_ascii_case(b"base")
                        {
                            stage.tc_gen = TcGen::Base;
                        }
                        i += 1;
                    }
                } else if word.eq_ignore_ascii_case(b"map")
                    || word.eq_ignore_ascii_case(b"clampmap")
                {
                    if let Some(path) = arg(i) {
                        if path.eq_ignore_ascii_case(b"$lightmap") {
                            stage.lightmap = true;
                        } else {
                            stage.frames = vec![String::from_utf8_lossy(path).into_owned()];
                            stage.clamp = word.eq_ignore_ascii_case(b"clampmap");
                        }
                        i += 1;
                    }
                } else if word.eq_ignore_ascii_case(b"animmap")
                    || word.eq_ignore_ascii_case(b"clampanimmap")
                    || word.eq_ignore_ascii_case(b"animmapphase")
                    || word.eq_ignore_ascii_case(b"animmaponce")
                {
                    stage.once = word.eq_ignore_ascii_case(b"animmaponce");
                    stage.clamp = word.eq_ignore_ascii_case(b"clampanimmap");
                    let parse_raw_f32 = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<f32>().ok();
                    if let Some(f) = arg(i).and_then(parse_raw_f32) {
                        stage.fps = f;
                        i += 1;
                        if word.eq_ignore_ascii_case(b"animmapphase")
                            && let Some(phase) = arg(i).and_then(parse_raw_f32)
                        {
                            stage.phase = phase;
                            i += 1;
                        }
                        while let Some(frame) = arg(i) {
                            stage
                                .frames
                                .push(String::from_utf8_lossy(frame).into_owned());
                            i += 1;
                        }
                    }
                } else if word.eq_ignore_ascii_case(b"tcmod") {
                    let number = |j| arg(j).and_then(parse_f32_bytes);
                    if let Some(op) = arg(i) {
                        if op.eq_ignore_ascii_case(b"scroll") {
                            if let (Some(x), Some(y)) = (number(i + 1), number(i + 2)) {
                                stage.texmods.push(TexMod::Scroll([x, y]));
                                i += 3;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"scale") {
                            if let (Some(x), Some(y)) = (number(i + 1), number(i + 2)) {
                                stage.texmods.push(TexMod::Scale([x, y]));
                                i += 3;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"offset") {
                            if let (Some(x), Some(y)) = (number(i + 1), number(i + 2)) {
                                stage.texmods.push(TexMod::Offset([x, y]));
                                i += 3;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"rotate") {
                            if let Some(deg) = number(i + 1) {
                                stage.texmods.push(TexMod::Rotate(deg));
                                i += 2;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"stretch") {
                            let mut iter = (i + 1..).map_while(arg);
                            if let Some(wave) = Wave::parse_bytes(&mut iter) {
                                stage.texmods.push(TexMod::Stretch(wave));
                                i += 6;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"transform") {
                            if let (
                                Some(m00),
                                Some(m01),
                                Some(m10),
                                Some(m11),
                                Some(t0),
                                Some(t1),
                            ) = (
                                number(i + 1),
                                number(i + 2),
                                number(i + 3),
                                number(i + 4),
                                number(i + 5),
                                number(i + 6),
                            ) {
                                stage.texmods.push(TexMod::Transform {
                                    m00,
                                    m01,
                                    m10,
                                    m11,
                                    t0,
                                    t1,
                                });
                                i += 7;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"turb") {
                            if let (Some(base), Some(amplitude), Some(phase), Some(frequency)) =
                                (number(i + 1), number(i + 2), number(i + 3), number(i + 4))
                            {
                                stage.texmods.push(TexMod::Turb {
                                    base,
                                    amplitude,
                                    phase,
                                    frequency,
                                });
                                i += 5;
                            } else {
                                i += 1;
                            }
                        } else if op.eq_ignore_ascii_case(b"entitytranslate") {
                            stage.texmods.push(TexMod::EntityTranslate);
                            i += 1;
                        } else {
                            i += 1;
                        }
                    }
                } else if word.eq_ignore_ascii_case(b"blendfunc") {
                    if let Some(src_raw) = arg(i) {
                        if src_raw.eq_ignore_ascii_case(b"blend") {
                            stage.blend = Blend::ALPHA;
                            i += 1;
                        } else if src_raw.eq_ignore_ascii_case(b"add") {
                            stage.blend = Blend::ADD;
                            i += 1;
                        } else if src_raw.eq_ignore_ascii_case(b"filter") {
                            stage.blend = Blend::FILTER;
                            i += 1;
                        } else if src_raw.eq_ignore_ascii_case(b"alphaadd") {
                            stage.blend = Blend::SRC_ALPHA_ADD;
                            i += 1;
                        } else {
                            let dst = arg(i + 1);
                            i += if dst.is_some() { 2 } else { 1 };
                            stage.blend = match dst {
                                Some(dst) => Blend::parse_bytes(src_raw, dst),
                                None if src_raw.eq_ignore_ascii_case(b"gl_dst_color") => {
                                    Blend::FILTER
                                }
                                None if src_raw.eq_ignore_ascii_case(b"gl_src_alpha") => {
                                    Blend::SRC_ALPHA_ADD
                                }
                                None => Blend::OPAQUE,
                            };
                        }
                    }
                } else if word.eq_ignore_ascii_case(b"rgbgen") {
                    if let Some(generator) = Generator::parse_bytes(words[i..].iter().copied()) {
                        stage.rgb_gen = generator;
                        if !has_alpha_gen
                            && arg(i).is_some_and(|k| {
                                k.eq_ignore_ascii_case(b"vertex")
                                    || k.eq_ignore_ascii_case(b"fromclient")
                            })
                        {
                            stage.alpha_gen = Generator::Global;
                        }
                    }
                } else if word.eq_ignore_ascii_case(b"alphagen") {
                    if let Some(generator) = Generator::parse_bytes(words[i..].iter().copied()) {
                        stage.alpha_gen = generator;
                        has_alpha_gen = true;
                    }
                } else if word.eq_ignore_ascii_case(b"alphafunc")
                    && let Some(func) = arg(i)
                {
                    stage.test = if func.eq_ignore_ascii_case(b"gt0") {
                        AlphaTest::GreaterZero
                    } else if func.eq_ignore_ascii_case(b"lt128") {
                        AlphaTest::LessHalf
                    } else if func.eq_ignore_ascii_case(b"ge128") {
                        AlphaTest::AtLeastHalf
                    } else if func.eq_ignore_ascii_case(b"lt_foliage1") {
                        AlphaTest::LessFoliage1
                    } else if func.eq_ignore_ascii_case(b"ge_foliage1") {
                        AlphaTest::AtLeastFoliage1
                    } else if func.eq_ignore_ascii_case(b"lt_foliage2") {
                        AlphaTest::LessFoliage2
                    } else if func.eq_ignore_ascii_case(b"ge_foliage2") {
                        AlphaTest::AtLeastFoliage2
                    } else {
                        AlphaTest::None
                    };
                    i += 1;
                }
            }
            _ => {}
        }
        previous = word;
    }
    defs
}

#[cfg(test)]
fn index_materials(files: &mut Materials, data: &[u8]) {
    for (k, v) in parse_material_defs(data) {
        files.insert(k, v);
    }
}

pub fn list_shader_files(ri: &RefImport) -> Vec<String> {
    let (Some(list), Some(free)) = (ri.FS_ListFiles, ri.FS_FreeFileList) else {
        return Vec::new();
    };
    let mut count = 0;
    let names = unsafe { list(c"scripts".as_ptr(), c".shader".as_ptr(), &mut count) };
    if names.is_null() {
        return Vec::new();
    }
    let out: Vec<String> = (0..count.min(4096))
        .map(|i| name(unsafe { *names.add(i as usize) }))
        .collect();
    unsafe { free(names) };
    out
}

pub fn materials(ri: &RefImport) -> Materials {
    let file_names = list_shader_files(ri);
    materials_from_names(ri, &file_names)
}

pub fn materials_from_names(ri: &RefImport, file_names: &[String]) -> Materials {
    let scripts: Vec<Vec<u8>> = file_names
        .iter()
        .filter_map(|file| read(ri, &format!("scripts/{file}")))
        .collect();
    material_index(scripts.into_iter())
}

pub(crate) fn material_index(scripts: impl DoubleEndedIterator<Item = Vec<u8>>) -> Materials {
    let buffers: Vec<Vec<u8>> = scripts.collect();
    let per_file: Vec<Vec<(String, Material)>> = if buffers.len() >= 2 {
        buffers
            .par_iter()
            .map(|script| parse_material_defs(script))
            .collect()
    } else {
        buffers
            .iter()
            .map(|script| parse_material_defs(script))
            .collect()
    };
    let total_defs: usize = per_file.iter().map(Vec::len).sum();
    let mut files = Materials::with_capacity(total_defs);
    // GL1 concatenates files backwards, then prepends each definition to its hash chain.
    // Merging per-file vectors in reverse preserves last_definition_in_first_listed_file_wins
    // as well as empty-material shadowing before the final retain pass.
    for defs in per_file.into_iter().rev() {
        for (k, v) in defs {
            files.insert(k, v);
        }
    }
    files.retain(|_, m| {
        !m.stages.is_empty() || m.sky.surface_kind(0) != crate::sky::SurfaceKind::OpaqueCandidate
    });
    files
}
#[derive(Clone, Copy)]
pub struct ImageOptions {
    pub load_jpg: bool,
    pub compressed: bool,
}

fn image_paths(
    name: &str,
    options: ImageOptions,
) -> impl Iterator<Item = (String, image::ImageFormat)> {
    use image::ImageFormat::{Dds, Jpeg, Tga};
    let (stem, extension) = name
        .rsplit_once('.')
        .filter(|(_, ext)| {
            ["tga", "jpg", "jpeg", "dds"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
        .unwrap_or((name, ""));
    let explicit_jpeg = options.load_jpg && extension.eq_ignore_ascii_case("jpeg");
    // Match GL1 R_LoadImage: optional DDS, then JPG (only when r_loadjpg != 0), then TGA.
    options
        .compressed
        .then_some(("dds", Dds))
        .into_iter()
        .chain(options.load_jpg.then_some(("jpg", Jpeg)))
        .chain(std::iter::once(("tga", Tga)))
        .chain(explicit_jpeg.then_some(("jpeg", Jpeg)))
        .map(move |(ext, format)| (format!("{stem}.{ext}"), format))
}
fn apply_dxt1_punchthrough_alpha(data: &[u8], rgba: &mut image::RgbaImage) {
    let Some(blocks) = data.get(128..) else {
        return;
    };
    let width = rgba.width();
    let height = rgba.height();
    let blocks_w = width.div_ceil(4) as usize;
    for (by, row_y) in (0..height).step_by(4).enumerate() {
        for (bx, col_x) in (0..width).step_by(4).enumerate() {
            let off = (by * blocks_w + bx) * 8;
            let Some(block) = blocks.get(off..off + 8) else {
                continue;
            };
            let c0 = u16::from_le_bytes([block[0], block[1]]);
            let c1 = u16::from_le_bytes([block[2], block[3]]);
            // GL_COMPRESSED_RGBA_S3TC_DXT1_EXT: color0 <= color1 turns index 3 transparent.
            if c0 <= c1 {
                let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
                for py in 0..4u32 {
                    let y = row_y + py;
                    if y >= height {
                        break;
                    }
                    for px in 0..4u32 {
                        let x = col_x + px;
                        if x >= width {
                            break;
                        }
                        if (bits >> (2 * (py * 4 + px))) & 3 == 3 {
                            rgba.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
                        }
                    }
                }
            }
        }
    }
}
fn decode_image(mut data: Vec<u8>, fmt: image::ImageFormat) -> Option<image::RgbaImage> {
    let mut crop = None;
    let mut is_dxt1 = false;
    if fmt == image::ImageFormat::Dds {
        let header = data.get_mut(..128)?;
        let height = u32::from_le_bytes(header[12..16].try_into().ok()?);
        let width = u32::from_le_bytes(header[16..20].try_into().ok()?);
        // GL1 rejects non-power-of-two DDS and accepts only S3TC blocks.
        if !width.is_power_of_two() || !height.is_power_of_two() {
            return None;
        }
        match &header[84..88] {
            b"DXT1" => is_dxt1 = true,
            b"DXT3" | b"DXT5" => {}
            b"DXT2" => header[87] = b'3',
            b"DXT4" => header[87] = b'5',
            _ => return None,
        }
        if width < 4 || height < 4 {
            // Even the expansion's 1x1 dirtball sprite occupies a full 4x4 DXT block.
            header[12..16].copy_from_slice(&height.max(4).to_le_bytes());
            header[16..20].copy_from_slice(&width.max(4).to_le_bytes());
            crop = Some((width, height));
        }
    }
    let mut r = image::ImageReader::with_format(std::io::Cursor::new(&data), fmt);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    r.limits(limits);
    let mut decoded = r.decode().ok()?;
    if let Some((width, height)) = crop {
        decoded = decoded.crop_imm(0, 0, width, height);
    }
    let mut rgba = decoded.into_rgba8();
    if is_dxt1 {
        apply_dxt1_punchthrough_alpha(&data, &mut rgba);
    }
    Some(rgba)
}

fn decode_with(
    name: &str,
    options: ImageOptions,
    mut loader: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Option<image::RgbaImage> {
    image_paths(name, options).find_map(|(path, fmt)| decode_image(loader(&path)?, fmt))
}

pub struct RawImageBytes {
    pub bytes: Vec<u8>,
    pub format: image::ImageFormat,
    pub qpath: String,
}

fn validate_dds_header(data: &[u8]) -> bool {
    let Some(header) = data.get(..128) else {
        return false;
    };
    let Ok(height_bytes) = header[12..16].try_into() else {
        return false;
    };
    let Ok(width_bytes) = header[16..20].try_into() else {
        return false;
    };
    let height = u32::from_le_bytes(height_bytes);
    let width = u32::from_le_bytes(width_bytes);
    if !width.is_power_of_two() || !height.is_power_of_two() {
        return false;
    }
    matches!(
        &header[84..88],
        b"DXT1" | b"DXT2" | b"DXT3" | b"DXT4" | b"DXT5"
    )
}

/// Read the raw compressed image bytes for `name` using exact GL1 format precedence.
/// Invalid DDS headers fall through to JPG/TGA just like `decode`.
pub fn read_image_raw(ri: &RefImport, name: &str, options: ImageOptions) -> Option<RawImageBytes> {
    for (path, fmt) in image_paths(name, options) {
        let Some(bytes) = read(ri, &path) else {
            continue;
        };
        if fmt == image::ImageFormat::Dds && !validate_dds_header(&bytes) {
            continue;
        }
        return Some(RawImageBytes {
            bytes,
            format: fmt,
            qpath: path,
        });
    }
    None
}

pub fn decode_raw_image(data: Vec<u8>, fmt: image::ImageFormat) -> Option<image::RgbaImage> {
    decode_image(data, fmt)
}

pub fn decode(ri: &RefImport, name: &str, options: ImageOptions) -> Option<image::RgbaImage> {
    decode_with(name, options, |path| read(ri, path))
}

pub fn decode_with_path(
    ri: &RefImport,
    name: &str,
    options: ImageOptions,
) -> Option<(image::RgbaImage, String)> {
    image_paths(name, options).find_map(|(path, fmt)| {
        let bytes = read(ri, &path)?;
        let img = decode_image(bytes, fmt)?;
        Some((img, path))
    })
}

#[cfg(test)]
mod material_tests {
    use super::*;
    fn make_dds(width: u32, height: u32, fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut dds = vec![0; 128 + payload.len()];
        dds[..4].copy_from_slice(b"DDS ");
        for (offset, value) in [
            (4, 124_u32),
            (8, 0xa1007),
            (12, height),
            (16, width),
            (76, 32),
            (80, 4),
        ] {
            dds[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        dds[84..88].copy_from_slice(fourcc);
        dds[128..].copy_from_slice(payload);
        dds
    }
    fn make_tga_1x1(rgba: [u8; 4]) -> Vec<u8> {
        let mut tga = vec![0u8; 18 + 4];
        tga[2] = 2; // uncompressed true-color
        tga[12..14].copy_from_slice(&1u16.to_le_bytes());
        tga[14..16].copy_from_slice(&1u16.to_le_bytes());
        tga[16] = 32;
        tga[18..22].copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
        tga
    }
    #[test]
    fn expansion_image_precedence_preserves_dotted_stems() {
        for load_jpg in [true, false] {
            for compressed in [true, false] {
                let options = ImageOptions {
                    load_jpg,
                    compressed,
                };
                for suffix in ["", ".TGA", ".jpg", ".jpeg"] {
                    let name = format!("dir.v1/menu.sign{suffix}");
                    let paths: Vec<_> = image_paths(&name, options).map(|p| p.0).collect();
                    let mut expected = Vec::new();
                    if compressed {
                        expected.push("dir.v1/menu.sign.dds");
                    }
                    if load_jpg {
                        expected.push("dir.v1/menu.sign.jpg");
                    }
                    expected.push("dir.v1/menu.sign.tga");
                    if load_jpg && suffix.eq_ignore_ascii_case(".jpeg") {
                        expected.push("dir.v1/menu.sign.jpeg");
                    }
                    assert_eq!(paths, expected);
                }
            }
        }
    }

    #[test]
    fn dds_uses_gl1_dimensions_including_sub_block_sprites() {
        let dds = make_dds(1, 1, b"DXT5", &[0u8; 16]);
        assert_eq!(
            decode_image(dds, image::ImageFormat::Dds)
                .unwrap()
                .dimensions(),
            (1, 1)
        );
        let non_pot = make_dds(384, 1, b"DXT5", &vec![0u8; 96 * 16]);
        assert!(decode_image(non_pot, image::ImageFormat::Dds).is_none());
    }

    #[test]
    fn dxt1_preserves_punchthrough_alpha_and_opaque_mode() {
        // color0 (0x0000) <= color1 (0xFFFF): index 3 must be transparent black, others opaque.
        let mut block = [0u8; 8];
        block[0..2].copy_from_slice(&0x0000u16.to_le_bytes());
        block[2..4].copy_from_slice(&0xFFFFu16.to_le_bytes());
        // pixel 0 -> idx 0, pixel 1 -> idx 1, pixel 2 -> idx 2, pixel 3 -> idx 3
        let indices: u32 = (1 << 2) | (2 << 4) | (3 << 6);
        block[4..8].copy_from_slice(&indices.to_le_bytes());
        let img = decode_image(make_dds(4, 4, b"DXT1", &block), image::ImageFormat::Dds).unwrap();
        assert_eq!(img.get_pixel(0, 0).0[3], 255);
        assert_eq!(img.get_pixel(1, 0).0[3], 255);
        assert_eq!(img.get_pixel(2, 0).0[3], 255);
        assert_eq!(img.get_pixel(3, 0).0, [0, 0, 0, 0]);

        // color0 (0xFFFF) > color1 (0x0000): all 4 indices are opaque.
        block[0..2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        block[2..4].copy_from_slice(&0x0000u16.to_le_bytes());
        let opaque =
            decode_image(make_dds(4, 4, b"DXT1", &block), image::ImageFormat::Dds).unwrap();
        assert_eq!(opaque.get_pixel(3, 0).0[3], 255);
    }

    #[test]
    fn dxt3_and_invalid_dds_fallback_to_tga() {
        let dxt3 = make_dds(4, 4, b"DXT3", &[0xFFu8; 16]);
        assert_eq!(
            decode_image(dxt3, image::ImageFormat::Dds)
                .unwrap()
                .dimensions(),
            (4, 4)
        );
        let bad_dds = make_dds(384, 1, b"DXT5", &vec![0u8; 96 * 16]);
        let tga = make_tga_1x1([10, 20, 30, 255]);
        let decoded = decode_with(
            "textures/test.tga",
            ImageOptions {
                load_jpg: true,
                compressed: true,
            },
            |path| match path {
                "textures/test.dds" => Some(bad_dds.clone()),
                "textures/test.tga" => Some(tga.clone()),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(decoded.get_pixel(0, 0).0, [10, 20, 30, 255]);

        // With compressed=false, valid DDS must be skipped in favor of TGA.
        let good_dds = make_dds(1, 1, b"DXT5", &[0u8; 16]);
        let skipped = decode_with(
            "textures/test.tga",
            ImageOptions {
                load_jpg: false,
                compressed: false,
            },
            |path| match path {
                "textures/test.dds" => Some(good_dds.clone()),
                "textures/test.tga" => Some(tga.clone()),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(skipped.get_pixel(0, 0).0, [10, 20, 30, 255]);
    }

    #[test]
    fn last_definition_in_first_listed_file_wins() {
        let first = b"wall.tga { { map first } } WALL { { map last } } blank { }".as_slice();
        let second = b"wall { { map lower } } blank { { map lower } }".as_slice();
        let files = material_index([first.to_vec(), second.to_vec()].into_iter());
        assert_eq!(files["wall"].stages[0].frames, ["last"]);
        assert!(!files.contains_key("blank"));
    }

    #[test]
    fn menu_animation_and_color_generators_share_frame_time() {
        let mut materials = Materials::new();
        index_materials(&mut materials, b"fan { { animMap 24 a b c d e f
            rgbGen wave sin .5 .5 0 1
            alphaGen entity } { map $whiteimage rgbGen constant ( 1 0 .2 ) alphaGen wave triangle .5 .5 .25 2 } }");
        let stages = &materials["fan"].stages;
        let global = [0., 0., 0., 0.2];
        for (seconds, frame, intensity) in [
            (0., 0, 127.),
            (0.05, 1, 166.),
            (0.24, 5, 254.),
            (0.25, 0, 254.),
            (0.75, 0, 0.),
        ] {
            assert_eq!(stages[0].frame(seconds, 6), frame);
            assert_eq!(
                stages[0].color(global, seconds),
                [intensity / 255., intensity / 255., intensity / 255., 0.2]
            );
        }
        assert_eq!(stages[1].color(global, 0.), [1., 0., 0.2, 1.]);
        assert_eq!(stages[1].color(global, 0.25), [1., 0., 0.2, 0.]);
    }

    #[test]
    fn phased_fire_and_one_shot_animations() {
        let mut materials = Materials::new();
        index_materials(
            &mut materials,
            b"fire { { animMapPhase 4 .5 a b c
 } { animMapOnce 4 a b c
 } }",
        );
        let stages = &materials["fire"].stages;
        assert_eq!(stages[0].frames, ["a", "b", "c"]);
        assert_eq!(stages[0].frame(0., 3), 2);
        assert_eq!(stages[0].frame(0.25, 3), 0);
        assert_eq!(stages[1].frame(10., 3), 2);
    }
    #[test]
    fn menu_blend_factor_spellings() {
        for (spelling, blend) in [
            ("alphaadd", Blend::SRC_ALPHA_ADD),
            ("GL_SRC_ALPHA GL_ONE", Blend::SRC_ALPHA_ADD),
            ("blend", Blend::ALPHA),
            ("GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA", Blend::ALPHA),
            ("add", Blend::ADD),
            ("GL_ONE GL_ONE", Blend::ADD),
            (
                "GL_ONE GL_ONE_MINUS_SRC_ALPHA",
                Blend(F::One, F::OneMinusSrcAlpha),
            ),
            ("GL_ONE GL_SRC_ALPHA", Blend(F::One, F::SrcAlpha)),
            ("GL_ZERO GL_ONE", Blend(F::Zero, F::One)),
            (
                "GL_ONE GL_ONE_MINUS_SRC_COLOR",
                Blend(F::One, F::OneMinusSrc),
            ),
            ("GL_DST_COLOR GL_ONE", Blend(F::Dst, F::One)),
            ("invalid GL_DST_ALPHA", Blend(F::One, F::DstAlpha)),
            ("GL_DST_ALPHA invalid", Blend(F::DstAlpha, F::One)),
            ("filter", Blend::FILTER),
            ("GL_DST_COLOR GL_ZERO", Blend::FILTER),
            ("GL_ZERO GL_SRC_COLOR", Blend(F::Zero, F::Src)),
            (
                "GL_ZERO GL_ONE_MINUS_SRC_COLOR",
                Blend(F::Zero, F::OneMinusSrc),
            ),
            (
                "GL_ONE_MINUS_SRC_ALPHA GL_SRC_ALPHA",
                Blend(F::OneMinusSrcAlpha, F::SrcAlpha),
            ),
        ] {
            let mut materials = Materials::new();
            index_materials(
                &mut materials,
                format!("menu {{ {{ map $whiteimage blendFunc {spelling} }} }}").as_bytes(),
            );
            assert_eq!(materials["menu"].stages[0].blend, blend);
        }
    }

    #[test]
    fn foliage_spellings_and_blend_fog_modes() {
        for (name, mode) in [
            ("LT_FOLIAGE1", AlphaTest::LessFoliage1),
            ("GE_FOLIAGE1", AlphaTest::AtLeastFoliage1),
            ("LT_FOLIAGE2", AlphaTest::LessFoliage2),
            ("GE_FOLIAGE2", AlphaTest::AtLeastFoliage2),
        ] {
            let mut materials = Materials::new();
            index_materials(
                &mut materials,
                format!("leaf {{ {{ map leaves alphaFunc {name} }} }}").as_bytes(),
            );
            assert_eq!(materials["leaf"].stages[0].test, mode);
        }
        assert_eq!(Blend(F::Dst, F::One).fog_mode(), 1);
        assert_eq!(Blend(F::Zero, F::Src).fog_mode(), 2);
        assert_eq!(Blend(F::One, F::OneMinusSrcAlpha).fog_mode(), 3);
        assert_eq!(Blend::ALPHA.fog_mode(), 0);
    }

    #[test]
    fn sprite_parameters_apply_to_the_material() {
        let mut materials = Materials::new();
        index_materials(
            &mut materials,
            b"effects/flash { spriteGen parallel_oriented { map flash.tga } spriteScale 0.25 }",
        );
        let material = &materials["effects/flash"];
        assert!(matches!(material.sprite_gen, SpriteGen::ParallelOriented));
        assert_eq!(material.sprite_scale, 0.25);
    }
    #[test]
    fn animation_lightmap_and_stage_state() {
        let mut m = Materials::new();
        index_materials(&mut m,b"walls/x { { animMap 2 a b c // comment\n nextbundle\n map $lightmap } { clampmap fog blendfunc add alphafunc GE128 } }");
        let stages = &m["walls/x"].stages;
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0].frames, ["a", "b", "c"]);
        assert!(stages[0].lightmap);
        assert_eq!(stages[0].frame(1.499, 3), 2);
        assert_eq!(stages[0].frame(1.500, 3), 0);
        assert!(stages[1].clamp);
        assert_eq!(stages[1].blend, Blend::ADD);
        assert_eq!(stages[1].test, AlphaTest::AtLeastHalf);
    }

    fn apply_uv(m: [[f32; 3]; 2], [s, t]: [f32; 2]) -> [f32; 2] {
        [
            m[0][0] * s + m[0][1] * t + m[0][2],
            m[1][0] * s + m[1][1] * t + m[1][2],
        ]
    }

    fn assert_close2(actual: [f32; 2], expected: [f32; 2], eps: f32) {
        assert!(
            (actual[0] - expected[0]).abs() <= eps && (actual[1] - expected[1]).abs() <= eps,
            "expected {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn cull_polygon_offset_and_mip_directives_parse() {
        let mut m = Materials::new();
        index_materials(
            &mut m,
            b"default_mat { { map a } }
              none_mat { cull none polygonOffset nomipmaps nopicmip { map a } }
              two_mat { cull twosided { map a } }
              dis_mat { cull disable { map a } }
              back_mat { cull back { map a } }
              backsided_mat { cull backsided { map a } }
              front_mat { cull none cull frontsided { map a } }
              stage_mip_mat { { map a nomipmaps nopicmip } }",
        );
        assert_eq!(m["default_mat"].cull, CullMode::Back);
        assert!(!m["default_mat"].polygon_offset);
        assert!(!m["default_mat"].no_mipmaps);
        assert!(!m["default_mat"].no_picmip);

        assert_eq!(m["none_mat"].cull, CullMode::None);
        assert_eq!(m["none_mat"].sky.cull, crate::sky::Cull::TwoSided);
        assert!(m["none_mat"].polygon_offset);
        assert!(m["none_mat"].no_mipmaps);
        assert!(m["none_mat"].no_picmip);

        assert_eq!(m["two_mat"].cull, CullMode::None);
        assert_eq!(m["dis_mat"].cull, CullMode::None);
        assert_eq!(m["back_mat"].cull, CullMode::Front);
        assert_eq!(m["back_mat"].sky.cull, crate::sky::Cull::Back);
        assert_eq!(m["backsided_mat"].cull, CullMode::Front);
        assert_eq!(m["front_mat"].cull, CullMode::Back);

        assert!(m["stage_mip_mat"].no_mipmaps);
        assert!(m["stage_mip_mat"].no_picmip);
    }

    #[test]
    fn tcgen_and_deform_vertexes_directives_parse() {
        let mut m = Materials::new();
        index_materials(
            &mut m,
            b"fx/banner {
                deformVertexes autoSprite
                deformVertexes autoSprite2
                deformVertexes wave 100 sin 0 5 0.25 0.5
                deformVertexes bulge 3 4 2
                deformVertexes move 1 -2 3 triangle 0.5 1.5 0 2
                { map a tcGen environment }
                { map b texGen lightmap }
                { map c tcGen base }
                { map d tcGen texture }
            }",
        );
        let mat = &m["fx/banner"];
        assert!(mat.autosprite);
        assert_eq!(
            mat.deforms,
            vec![
                Deform::AutoSprite,
                Deform::AutoSprite2,
                Deform::Wave {
                    div: 100.,
                    wave: Wave {
                        shape: WaveShape::Sin,
                        base: 0.,
                        amplitude: 5.,
                        phase: 0.25,
                        frequency: 0.5,
                    },
                },
                Deform::Bulge {
                    width: 3.,
                    height: 4.,
                    speed: 2.,
                },
                Deform::Move {
                    dir: [1., -2., 3.],
                    wave: Wave {
                        shape: WaveShape::Triangle,
                        base: 0.5,
                        amplitude: 1.5,
                        phase: 0.,
                        frequency: 2.,
                    },
                },
            ]
        );
        assert_eq!(mat.stages[0].tc_gen, TcGen::Environment);
        assert_eq!(mat.stages[1].tc_gen, TcGen::Lightmap);
        assert_eq!(mat.stages[2].tc_gen, TcGen::Base);
        assert_eq!(mat.stages[3].tc_gen, TcGen::Base);
    }

    #[test]
    fn texmods_parse_and_uv_matrix_matches_gl1() {
        let mut m = Materials::new();
        index_materials(
            &mut m,
            b"fx/texmods {
                {
                    map a
                    tcMod scale 2 3
                    tcMod offset 0.25 -0.5
                    tcMod scroll 0.5 0.25
                    tcMod entityTranslate
                }
                {
                    map b
                    tcMod rotate 90
                }
                {
                    map c
                    tcMod stretch sin 1.5 0.5 0 1
                }
                {
                    map d
                    tcMod transform 1 2 3 4 5 6
                }
                {
                    map e
                    tcMod turb 0 0.15 0.25 0.5
                }
                {
                    map f
                    tcMod stretch square 0 0 0 1
                }
            }",
        );
        let stages = &m["fx/texmods"].stages;
        assert_eq!(
            stages[0].texmods,
            vec![
                TexMod::Scale([2., 3.]),
                TexMod::Offset([0.25, -0.5]),
                TexMod::Scroll([0.5, 0.25]),
                TexMod::EntityTranslate,
            ]
        );
        let mat0 = stages[0].uv_matrix(1.0);
        // s' = 2*s + 0.25 + 0.5, t' = 3*t - 0.5 + 0.25
        assert_close2(apply_uv(mat0, [0.5, 0.5]), [1.75, 1.25], 1e-5);
        assert_close2([mat0[0][0], mat0[1][1]], [2., 3.], 1e-5);
        assert_close2([mat0[0][2], mat0[1][2]], [0.75, -0.25], 1e-5);

        // Rotate 90 deg/s at t=1.0: GL1 rotates UV coords by -90 deg around (0.5, 0.5).
        let rot = stages[1].uv_matrix(1.0);
        assert_close2(apply_uv(rot, [0.5, 0.5]), [0.5, 0.5], 1e-5);
        assert_close2(apply_uv(rot, [1.0, 0.5]), [0.5, 0.0], 1e-5);
        assert_close2(apply_uv(rot, [0.5, 0.0]), [0.0, 0.5], 1e-5);

        // Stretch sin(base=1.5, amp=0.5, phase=0, freq=1) at t=0.25 -> wave ~= 2.0 -> scale 0.5 around (0.5, 0.5).
        let stretch = stages[2].uv_matrix(0.25);
        assert_close2(apply_uv(stretch, [0.5, 0.5]), [0.5, 0.5], 1e-4);
        assert_close2(apply_uv(stretch, [1.0, 1.0]), [0.75, 0.75], 1e-3);

        // Transform m00=1 m01=2 m10=3 m11=4 t0=5 t1=6:
        // GL1: s' = s*1 + t*3 + 5, t' = s*2 + t*4 + 6.
        let xform = stages[3].uv_matrix(0.0);
        assert_close2(apply_uv(xform, [2., 3.]), [16., 22.], 1e-5);

        // Turb returns [amplitude, phase_rad, 0, 0] with phase wrapped to [0, TAU).
        assert_eq!(stages[0].turb(0.0), None);
        let turb0 = stages[4].turb(0.0).unwrap();
        assert!((turb0[0] - 0.15).abs() <= 1e-6);
        assert!((turb0[1] - std::f32::consts::FRAC_PI_2).abs() <= 1e-5);
        assert_eq!([turb0[2], turb0[3]], [0., 0.]);
        let turb_later = stages[4].turb(100.5).unwrap();
        // cycles = (0.25 + 50.25) mod 1 = 0.5 -> PI
        assert!((turb_later[1] - std::f32::consts::PI).abs() <= 1e-5);

        // Zero-valued stretch wave must not produce NaN/inf.
        let safe = stages[5].uv_matrix(0.0);
        assert!(safe.iter().flatten().all(|v| v.is_finite()));
        assert_close2(apply_uv(safe, [0.25, 0.75]), [0.25, 0.75], 1e-5);
    }

    #[test]
    fn texmod_composition_preserves_declaration_order() {
        // Rotate 90 deg around (0.5, 0.5), then scale by (2, 1), then offset by (0.1, 0.2).
        let stage = Stage {
            texmods: vec![
                TexMod::Rotate(90.),
                TexMod::Scale([2., 1.]),
                TexMod::Offset([0.1, 0.2]),
            ],
            ..Default::default()
        };
        // Input (1.0, 0.5) -> rotate(-90) -> (0.5, 0.0) -> scale(2, 1) -> (1.0, 0.0) -> offset -> (1.1, 0.2).
        let m = stage.uv_matrix(1.0);
        assert_close2(apply_uv(m, [1.0, 0.5]), [1.1, 0.2], 1e-5);
    }

    #[test]
    fn shader_key_cow_borrows_normalized_names_and_matches_shader_key() {
        assert!(matches!(
            shader_key_cow("textures/hud/crosshair"),
            Cow::Borrowed("textures/hud/crosshair")
        ));
        assert!(matches!(
            shader_key_cow("textures/wall.TGA"),
            Cow::Borrowed("textures/wall")
        ));
        assert!(matches!(
            shader_key_cow("dir.v1/menu.sign.jpeg"),
            Cow::Borrowed("dir.v1/menu.sign")
        ));
        assert_eq!(shader_key("TEXTURES\\WALL.JPG"), "textures/wall");
        assert_eq!(shader_key("textures/a.b\\c"), "textures/a.b/c");
        assert_eq!(shader_key("models/prop.dds"), "models/prop");
        assert_eq!(shader_key("models/prop.spr"), "models/prop.spr");
    }
}
