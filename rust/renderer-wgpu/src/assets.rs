use crate::abi::*;
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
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
pub fn name(s: *const c_char) -> String {
    String::from_utf8_lossy(unsafe { bytes(s) }).into_owned()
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
pub fn read(ri: &RefImport, path: &str) -> Option<Vec<u8>> {
    let free = ri.FS_FreeFile?;
    let path = CString::new(path).ok()?;
    let mut buf = ptr::null_mut();
    let size = unsafe {
        if let Some(f) = ri.FS_ReadFileEx {
            f(path.as_ptr(), &mut buf, 1)
        } else {
            ri.FS_ReadFile?(path.as_ptr(), &mut buf)
        }
    };
    if buf.is_null() {
        return None;
    }
    let data = (0..=256 * 1024 * 1024)
        .contains(&size)
        .then(|| unsafe { std::slice::from_raw_parts(buf.cast(), size as usize) }.to_vec());
    unsafe { free(buf) };
    data
}
pub fn tokens(data: &[u8]) -> Vec<String> {
    lex(data, false)
}
fn lex(data: &[u8], lines: bool) -> Vec<String> {
    let text = String::from_utf8_lossy(data);
    let mut chars = text.chars().peekable();
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            '\n' if lines => out.push("\n".into()),
            c if c.is_whitespace() => continue,
            '/' if chars.peek() == Some(&'/') => {
                chars.by_ref().take_while(|c| *c != '\n').for_each(drop);
                if lines {
                    out.push("\n".into());
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        break;
                    }
                }
            }
            '{' | '}' => out.push(c.to_string()),
            '"' => out.push(chars.by_ref().take_while(|c| *c != '"').collect()),
            _ => {
                let mut word = c.to_string();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || c == '{' || c == '}' {
                        break;
                    }
                    word.push(c);
                    chars.next();
                }
                out.push(word);
            }
        }
    }
    out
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

    fn parse(src: &str, dst: &str) -> Self {
        // GL1 substitutes ONE independently for each unknown or invalid factor.
        let factor = |name: &str, source| match name {
            "gl_zero" => F::Zero,
            "gl_dst_color" if source => F::Dst,
            "gl_one_minus_dst_color" if source => F::OneMinusDst,
            "gl_src_alpha_saturate" if source => F::SrcAlphaSaturated,
            "gl_src_color" if !source => F::Src,
            "gl_one_minus_src_color" if !source => F::OneMinusSrc,
            "gl_src_alpha" => F::SrcAlpha,
            "gl_one_minus_src_alpha" => F::OneMinusSrcAlpha,
            "gl_dst_alpha" => F::DstAlpha,
            "gl_one_minus_dst_alpha" => F::OneMinusDstAlpha,
            _ => F::One,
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
#[derive(Clone, Copy, Debug)]
pub enum WaveShape {
    Sin,
    Triangle,
    Square,
    Sawtooth,
    InverseSawtooth,
}

#[derive(Clone, Copy, Debug)]
pub struct Wave {
    shape: WaveShape,
    base: f32,
    amplitude: f32,
    phase: f32,
    frequency: f32,
}
impl Wave {
    fn value(self, seconds: f64) -> f32 {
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
        (self.base + self.amplitude * level).clamp(0., 1.)
    }
}

#[derive(Clone, Copy, Default, Debug)]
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
    fn parse<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<Self> {
        let kind = args.next()?.to_ascii_lowercase();
        let number = |s: &str| s.parse::<f32>().ok().filter(|n| n.is_finite());
        match kind.as_str() {
            "identity" | "identitylighting" => Some(Self::Identity),
            "entity" | "global" | "vertex" | "fromclient" => Some(Self::Global),
            "oneminusentity" => Some(Self::InverseGlobal),
            "oneminusvertex" => Some(Self::InverseVertex),
            "constant" | "const" => {
                let mut values = [0.; N];
                for value in &mut values {
                    let mut token = args.next()?;
                    if token == "(" {
                        token = args.next()?;
                    }
                    *value = number(token.trim_matches(['(', ')']))?.clamp(0., 1.);
                }
                Some(Self::Constant(values))
            }
            "wave" => {
                let shape = match args.next()?.to_ascii_lowercase().as_str() {
                    "sin" => WaveShape::Sin,
                    "triangle" => WaveShape::Triangle,
                    "square" => WaveShape::Square,
                    "sawtooth" => WaveShape::Sawtooth,
                    "inversesawtooth" => WaveShape::InverseSawtooth,
                    _ => return None,
                };
                let mut next = || number(args.next()?);
                Some(Self::Wave(Wave {
                    shape,
                    base: next()?,
                    amplitude: next()?,
                    phase: next()?,
                    frequency: next()?,
                }))
            }
            _ => None,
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
#[derive(Clone, Debug)]
pub enum TexMod {
    Scale([f32; 2]),
    Scroll([f32; 2]),
}
#[derive(Default, Clone, Debug)]
pub struct Stage {
    pub frames: Vec<String>,
    pub texmods: Vec<TexMod>,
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
impl Stage {
    pub fn color(&self, [r, g, b, a]: [f32; 4], seconds: f64) -> [f32; 4] {
        let [r, g, b] = self.rgb_gen.evaluate([r, g, b], seconds);
        let [a] = self.alpha_gen.evaluate([a], seconds);
        // GL1 passes generated stage colors to GL as unsigned bytes.
        [r, g, b, a].map(|v| (v.clamp(0., 1.) * 255.).trunc() / 255.)
    }
    pub fn uv_transform(&self, seconds: f32) -> [f32; 4] {
        let mut t = [1., 1., 0., 0.];
        for op in &self.texmods {
            match op {
                TexMod::Scale(scale) => {
                    for i in 0..2 {
                        t[i] *= scale[i];
                        t[i + 2] *= scale[i];
                    }
                }
                TexMod::Scroll(speed) => {
                    for i in 0..2 {
                        t[i + 2] += (seconds * speed[i]).rem_euclid(1.);
                    }
                }
            }
        }
        t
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
pub fn shader_key(name: &str) -> String {
    let path = name.replace('\\', "/").to_ascii_lowercase();
    match path.rsplit_once('.') {
        Some((stem, "tga" | "jpg" | "jpeg" | "dds")) => stem.to_string(),
        _ => path,
    }
}
#[derive(Clone, Copy, Default)]
pub enum SpriteGen {
    #[default]
    Parallel,
    ParallelOriented,
    ParallelUpright,
    Oriented,
}
#[derive(Clone)]
pub struct Material {
    pub sky: crate::sky::SkyShader,
    pub stages: Vec<Stage>,
    pub sprite_gen: SpriteGen,
    pub sprite_scale: f32,
    pub autosprite: bool,
}
impl Default for Material {
    fn default() -> Self {
        Self {
            stages: Vec::new(),
            sky: Default::default(),
            sprite_gen: SpriteGen::Parallel,
            sprite_scale: 1.,
            autosprite: false,
        }
    }
}
pub type Materials = HashMap<String, Material>;
fn index_materials(files: &mut Materials, data: &[u8]) {
    let words = lex(data, true);
    let mut depth = 0usize;
    let mut previous = "";
    let mut name = String::new();
    let mut material = Material::default();
    let mut stage = Stage::default();
    let mut has_alpha_gen = false;
    let mut i = 0;
    while i < words.len() {
        let word = words[i].as_str();
        i += 1;
        if word == "\n" {
            continue;
        }
        match word {
            "{" => {
                if depth == 0 {
                    name = shader_key(previous);
                    material = Material::default();
                } else if depth == 1 {
                    stage = Stage::default();
                    has_alpha_gen = false;
                }
                depth += 1;
            }
            "}" => {
                if depth == 2 && (!stage.frames.is_empty() || stage.lightmap) {
                    material.stages.push(std::mem::take(&mut stage));
                }
                if depth == 1 {
                    files.insert(std::mem::take(&mut name), std::mem::take(&mut material));
                }
                depth = depth.saturating_sub(1);
            }
            _ if depth == 1
                && word.eq_ignore_ascii_case("deformvertexes")
                && words
                    .get(i)
                    .is_some_and(|mode| mode.eq_ignore_ascii_case("autosprite")) =>
            {
                material.autosprite = true;
                i += 1;
            }
            _ if depth == 1 && word.eq_ignore_ascii_case("spritegen") => {
                if let Some(mode) = words.get(i) {
                    material.sprite_gen = match mode.to_ascii_lowercase().as_str() {
                        "parallel" => SpriteGen::Parallel,
                        "parallel_oriented" => SpriteGen::ParallelOriented,
                        "parallel_upright" => SpriteGen::ParallelUpright,
                        "oriented" => SpriteGen::Oriented,
                        _ => material.sprite_gen,
                    };
                }
            }
            _ if depth == 1 && word.eq_ignore_ascii_case("spritescale") => {
                if let Some(scale) = words
                    .get(i)
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|s| s.is_finite())
                {
                    material.sprite_scale = scale;
                }
            }
            _ if depth == 1 => i += material.sky.parse_directive(word, &words[i..]),
            _ if depth == 2 => {
                let arg = |j: usize| {
                    words
                        .get(j)
                        .map(|v| v.as_str())
                        .filter(|v| !matches!(*v, "{" | "}" | "\n"))
                };
                match word.to_ascii_lowercase().as_str() {
                    "map" | "clampmap" => {
                        if let Some(path) = arg(i) {
                            if path.eq_ignore_ascii_case("$lightmap") {
                                stage.lightmap = true;
                            } else {
                                stage.frames = vec![path.to_string()];
                                stage.clamp = word.eq_ignore_ascii_case("clampmap");
                            }
                            i += 1;
                        }
                    }
                    "animmap" | "clampanimmap" | "animmapphase" | "animmaponce" => {
                        stage.once = word.eq_ignore_ascii_case("animmaponce");
                        stage.clamp = word.eq_ignore_ascii_case("clampanimmap");
                        if let Some(f) = arg(i).and_then(|s| s.parse::<f32>().ok()) {
                            stage.fps = f;
                            i += 1;
                            if word.eq_ignore_ascii_case("animmapphase")
                                && let Some(phase) = arg(i).and_then(|s| s.parse::<f32>().ok())
                            {
                                stage.phase = phase;
                                i += 1;
                            }
                            while let Some(frame) = arg(i) {
                                stage.frames.push(frame.to_string());
                                i += 1;
                            }
                        }
                    }
                    "tcmod" => {
                        let number = |i| arg(i)?.parse::<f32>().ok().filter(|v| v.is_finite());
                        if let (Some(op), Some(x), Some(y)) = (arg(i), number(i + 1), number(i + 2))
                        {
                            match op.to_ascii_lowercase().as_str() {
                                "scroll" => stage.texmods.push(TexMod::Scroll([x, y])),
                                "scale" => stage.texmods.push(TexMod::Scale([x, y])),
                                _ => {}
                            }
                        }
                    }
                    "blendfunc" => {
                        if let Some(src_raw) = arg(i) {
                            let src = src_raw.to_ascii_lowercase();
                            match src.as_str() {
                                "blend" => {
                                    stage.blend = Blend::ALPHA;
                                    i += 1;
                                }
                                "add" => {
                                    stage.blend = Blend::ADD;
                                    i += 1;
                                }
                                "filter" => {
                                    stage.blend = Blend::FILTER;
                                    i += 1;
                                }
                                "alphaadd" => {
                                    stage.blend = Blend::SRC_ALPHA_ADD;
                                    i += 1;
                                }
                                _ => {
                                    let dst = arg(i + 1).map(str::to_ascii_lowercase);
                                    i += if dst.is_some() { 2 } else { 1 };
                                    stage.blend = match dst {
                                        Some(dst) => Blend::parse(&src, &dst),
                                        None if src == "gl_dst_color" => Blend::FILTER,
                                        None if src == "gl_src_alpha" => Blend::SRC_ALPHA_ADD,
                                        None => Blend::OPAQUE,
                                    };
                                }
                            }
                        }
                    }
                    "rgbgen" => {
                        if let Some(generator) =
                            Generator::parse(words[i..].iter().map(String::as_str))
                        {
                            stage.rgb_gen = generator;
                            if !has_alpha_gen
                                && arg(i).is_some_and(|k| {
                                    k.eq_ignore_ascii_case("vertex")
                                        || k.eq_ignore_ascii_case("fromclient")
                                })
                            {
                                stage.alpha_gen = Generator::Global;
                            }
                        }
                    }
                    "alphagen" => {
                        if let Some(generator) =
                            Generator::parse(words[i..].iter().map(String::as_str))
                        {
                            stage.alpha_gen = generator;
                            has_alpha_gen = true;
                        }
                    }
                    "alphafunc" => {
                        if let Some(func) = arg(i) {
                            stage.test = match func.to_ascii_lowercase().as_str() {
                                "gt0" => AlphaTest::GreaterZero,
                                "lt128" => AlphaTest::LessHalf,
                                "ge128" => AlphaTest::AtLeastHalf,
                                "lt_foliage1" => AlphaTest::LessFoliage1,
                                "ge_foliage1" => AlphaTest::AtLeastFoliage1,
                                "lt_foliage2" => AlphaTest::LessFoliage2,
                                "ge_foliage2" => AlphaTest::AtLeastFoliage2,
                                _ => AlphaTest::None,
                            };
                            i += 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        previous = word;
    }
}
pub fn materials(ri: &RefImport) -> Materials {
    let (Some(list), Some(free)) = (ri.FS_ListFiles, ri.FS_FreeFileList) else {
        return Materials::new();
    };
    let mut count = 0;
    let names = unsafe { list(c"scripts".as_ptr(), c".shader".as_ptr(), &mut count) };
    if names.is_null() {
        return Materials::new();
    }
    let scripts = (0..count.min(4096)).filter_map(|i| {
        let file = name(unsafe { *names.add(i as usize) });
        read(ri, &format!("scripts/{file}"))
    });
    let files = material_index(scripts);
    unsafe { free(names) };
    files
}

fn material_index(scripts: impl DoubleEndedIterator<Item = Vec<u8>>) -> Materials {
    let mut files = Materials::new();
    // GL1 concatenates files backwards, then prepends each definition to its hash chain.
    for script in scripts.rev() {
        index_materials(&mut files, &script);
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
pub fn image_exists(ri: &RefImport, name: &str, options: ImageOptions) -> bool {
    !name.is_empty()
        && image_paths(name, options).any(|(path, _)| {
            let Ok(path) = CString::new(path) else {
                return false;
            };
            // The engine returns the VFS file length for a null output buffer.
            unsafe {
                if let Some(read) = ri.FS_ReadFileEx {
                    read(path.as_ptr(), ptr::null_mut(), 1) >= 0
                } else {
                    ri.FS_ReadFile
                        .is_some_and(|read| read(path.as_ptr(), ptr::null_mut()) >= 0)
                }
            }
        })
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

pub fn decode(ri: &RefImport, name: &str, options: ImageOptions) -> Option<image::RgbaImage> {
    decode_with(name, options, |path| read(ri, path))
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
}
