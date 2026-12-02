//! RIFF/WAVE header scanner and decoder.
//!
//! [`HeaderScanner`] and [`parse_header`] match the OpenMoHAA engine WAV codec
//! (`code/client/snd_codec_wav.c`), including truncated RIFF length clamping,
//! 8/16-bit PCM and 4-bit IMA ADPCM validation, and optional `smpl` loop points.
//! [`decode`] decodes full files to interleaved, signed, full-scale `i32` samples.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopPoints {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Audio {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<i32>,
    pub loop_points: Option<LoopPoints>,
}

/// Engine-validated WAV metadata (`#[repr(C)]`, matches `mohaa_wav_info`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    pub rate: i32,
    pub channels: i32,
    pub bits: i32,
    pub format: i32,
    pub block_align: i32,
    pub dataalign: i32,
    pub samples: i32,
    pub size: i32,
    pub data_offset: i32,
    pub loop_start: i32,
    pub loop_end: i32,
}

impl Default for WavInfo {
    fn default() -> Self {
        Self {
            rate: 0,
            channels: 0,
            bits: 0,
            format: 0,
            block_align: 0,
            dataalign: 0,
            samples: 0,
            size: 0,
            data_offset: 0,
            loop_start: -1,
            loop_end: -1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unsupported,
    Capacity,
}

/// Scale a sample-frame loop point when downsampling from `source_rate` to `target_rate`.
///
/// Mirrors `S_ResidentLoopFrame` in `code/client/snd_mem_new.cpp`: returns `frame`
/// unchanged when negative, invalid, or not downsampled; otherwise computes
/// `floor(frame * target_rate / source_rate)`.
pub fn scale_loop_frame(frame: i32, source_rate: i32, target_rate: i32) -> i32 {
    if frame < 0 || source_rate <= 0 || target_rate <= 0 || target_rate >= source_rate {
        return frame;
    }
    ((i64::from(frame) * i64::from(target_rate)) / i64::from(source_rate)) as i32
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

fn parse_smpl_loop(body: &[u8]) -> Option<LoopPoints> {
    // 36-byte smpl header + at least one 24-byte sample loop record.
    if body.len() < 60 || u32le(body, 28) == 0 {
        return None;
    }
    let start = u32le(body, 44);
    let end = u32le(body, 48);
    (start < end).then_some(LoopPoints { start, end })
}

struct FmtSpec {
    rate: i32,
    channels: i32,
    bits: i32,
    format: i32,
    block_align: i32,
    dataalign: i32,
}

fn parse_engine_fmt(body: &[u8], full_chunk_size: u32) -> Result<FmtSpec, Error> {
    if body.len() < 16 || full_chunk_size < 16 {
        return Err(Error::Invalid);
    }
    let codec = u16le(body, 0);
    let channels = u16le(body, 2);
    let rate = u32le(body, 4);
    let byte_rate = u32le(body, 8);
    let align = u16le(body, 12);
    let bits = u16le(body, 14);

    if !(1..=2).contains(&channels) || rate == 0 || rate > i32::MAX as u32 || align == 0 {
        return Err(Error::Invalid);
    }

    let frames = match codec {
        1 => {
            if (bits != 8 && bits != 16)
                || u32::from(align) != u32::from(channels) * u32::from(bits) / 8
                || u64::from(rate) * u64::from(align) != u64::from(byte_rate)
            {
                return Err(Error::Invalid);
            }
            1_u32
        }
        17 => {
            if bits != 4 || body.len() < 20 {
                return Err(Error::Invalid);
            }
            let cb_size = u32::from(u16le(body, 16));
            let group = u32::from(channels) * 4;
            let max_cb = full_chunk_size.checked_sub(18).ok_or(Error::Invalid)?;
            if cb_size < 2
                || cb_size > max_cb
                || u32::from(align) < group
                || !u32::from(align).is_multiple_of(group)
            {
                return Err(Error::Invalid);
            }
            let frames = 1 + (u32::from(align) / u32::from(channels) - 4) * 2;
            if frames != u32::from(u16le(body, 18)) {
                return Err(Error::Invalid);
            }
            frames
        }
        _ => return Err(Error::Unsupported),
    };

    Ok(FmtSpec {
        rate: rate as i32,
        channels: i32::from(channels),
        bits: i32::from(bits),
        format: i32::from(codec),
        block_align: i32::from(align),
        dataalign: frames as i32,
    })
}

fn validate_engine_data(
    fmt: &FmtSpec,
    size: u32,
    data_offset: u32,
) -> Result<(i32, i32, i32), Error> {
    let align = u32::try_from(fmt.block_align).map_err(|_| Error::Invalid)?;
    let frames = u64::try_from(fmt.dataalign).map_err(|_| Error::Invalid)?;
    if align == 0 || size == 0 || !size.is_multiple_of(align) {
        return Err(Error::Invalid);
    }
    let blocks = u64::from(size / align);
    let samples = blocks.checked_mul(frames).ok_or(Error::Invalid)?;
    let samples = i32::try_from(samples).map_err(|_| Error::Invalid)?;
    let size = i32::try_from(size).map_err(|_| Error::Invalid)?;
    let data_offset = i32::try_from(data_offset).map_err(|_| Error::Invalid)?;
    Ok((size, samples, data_offset))
}

const STATE_RIFF: u8 = 0;
const STATE_CHUNK_HEADER: u8 = 1;
const STATE_FMT: u8 = 2;
const STATE_SMPL: u8 = 3;
const STATE_FACT: u8 = 4;
const STATE_DONE: u8 = 5;

/// Incremental RIFF/WAVE header scanner (`#[repr(C)]`, matches `mohaa_wav_scanner`).
///
/// The VFS can exit a read via `Com_Error`/`longjmp`, so C performs `FS_Read` / `FS_Seek`
/// and feeds only small header buffers (`<= 60` bytes) to Rust. Scanning stops as soon as
/// the `data` chunk header is validated, leaving the file cursor at the start of audio data.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderScanner {
    pub info: WavInfo,
    file_len: u32,
    file_pos: u32,
    remaining: u32,
    chunk_size: u32,
    fact_samples: u32,
    raw_loop_start: i32,
    raw_loop_end: i32,
    state: u8,
    has_fmt: u8,
    has_fact: u8,
    has_loop: u8,
}

impl HeaderScanner {
    /// Create a scanner for a file of `file_length` bytes.
    /// Returns `(scanner, next_read, next_skip)` where the caller first skips `next_skip`
    /// bytes and then reads `next_read` bytes to pass to [`Self::step`].
    pub fn init(file_length: i32) -> Result<(Self, u32, u32), Error> {
        if file_length < 12 {
            return Err(Error::Invalid);
        }
        Ok((
            Self {
                info: WavInfo::default(),
                file_len: file_length as u32,
                file_pos: 0,
                remaining: 0,
                chunk_size: 0,
                fact_samples: 0,
                raw_loop_start: -1,
                raw_loop_end: -1,
                state: STATE_RIFF,
                has_fmt: 0,
                has_fact: 0,
                has_loop: 0,
            },
            12,
            0,
        ))
    }

    pub fn is_done(&self) -> bool {
        self.state == STATE_DONE
    }

    fn skip_chunk_tail(&mut self, consumed: u32) -> Result<(u32, u32), Error> {
        if self.chunk_size > self.remaining {
            return Err(Error::Invalid);
        }
        let padded = self
            .chunk_size
            .checked_add(self.chunk_size & 1)
            .ok_or(Error::Invalid)?;
        if padded > self.remaining {
            return Err(Error::Invalid);
        }
        let tail_skip = padded.checked_sub(consumed).ok_or(Error::Invalid)?;
        self.remaining -= padded;
        self.file_pos = self.file_pos.checked_add(padded).ok_or(Error::Invalid)?;
        if self.remaining < 8 {
            return Err(Error::Invalid);
        }
        self.state = STATE_CHUNK_HEADER;
        Ok((8, tail_skip))
    }

    /// Feed the exact byte count requested by the previous `init`/`step` call.
    /// Returns `(next_read, next_skip)`; `(0, 0)` indicates header parsing is complete
    /// and `self.info` is valid.
    pub fn step(&mut self, data: &[u8]) -> Result<(u32, u32), Error> {
        match self.state {
            STATE_RIFF => {
                if data.len() != 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WAVE" {
                    return Err(Error::Invalid);
                }
                let riff_size = u32le(data, 4);
                if riff_size < 4 {
                    return Err(Error::Invalid);
                }
                let max_riff = self.file_len.checked_sub(8).ok_or(Error::Invalid)?;
                self.remaining = riff_size.min(max_riff) - 4;
                self.file_pos = 12;
                if self.remaining < 8 {
                    return Err(Error::Invalid);
                }
                self.state = STATE_CHUNK_HEADER;
                Ok((8, 0))
            }
            STATE_CHUNK_HEADER => {
                if data.len() != 8 || self.remaining < 8 {
                    return Err(Error::Invalid);
                }
                let id = &data[..4];
                let size = u32le(data, 4);
                self.remaining -= 8;
                self.file_pos = self.file_pos.checked_add(8).ok_or(Error::Invalid)?;
                if size > self.remaining {
                    return Err(Error::Invalid);
                }
                self.chunk_size = size;
                match id {
                    b"fmt " => {
                        if self.has_fmt != 0 || size < 16 {
                            return Err(Error::Invalid);
                        }
                        self.state = STATE_FMT;
                        Ok((size.min(20), 0))
                    }
                    b"data" => {
                        if self.has_fmt == 0 {
                            return Err(Error::Invalid);
                        }
                        let spec = FmtSpec {
                            rate: self.info.rate,
                            channels: self.info.channels,
                            bits: self.info.bits,
                            format: self.info.format,
                            block_align: self.info.block_align,
                            dataalign: self.info.dataalign,
                        };
                        let (data_size, samples, data_offset) =
                            validate_engine_data(&spec, size, self.file_pos)?;
                        self.info.size = data_size;
                        self.info.samples = samples;
                        self.info.data_offset = data_offset;
                        if self.has_loop != 0
                            && self.raw_loop_start >= 0
                            && self.raw_loop_end > self.raw_loop_start
                            && self.raw_loop_end <= samples
                        {
                            self.info.loop_start = self.raw_loop_start;
                            self.info.loop_end = self.raw_loop_end;
                        } else {
                            self.info.loop_start = -1;
                            self.info.loop_end = -1;
                        }
                        self.state = STATE_DONE;
                        Ok((0, 0))
                    }
                    b"smpl" if size >= 60 && self.has_loop == 0 => {
                        self.state = STATE_SMPL;
                        Ok((60, 0))
                    }
                    b"fact" if size >= 4 && self.has_fact == 0 => {
                        self.state = STATE_FACT;
                        Ok((4, 0))
                    }
                    _ => self.skip_chunk_tail(0),
                }
            }
            STATE_FMT => {
                let expected = self.chunk_size.min(20);
                if self.has_fmt != 0 || self.chunk_size < 16 || data.len() != expected as usize {
                    return Err(Error::Invalid);
                }
                let spec = parse_engine_fmt(data, self.chunk_size)?;
                self.info.rate = spec.rate;
                self.info.channels = spec.channels;
                self.info.bits = spec.bits;
                self.info.format = spec.format;
                self.info.block_align = spec.block_align;
                self.info.dataalign = spec.dataalign;
                self.has_fmt = 1;
                self.skip_chunk_tail(expected)
            }
            STATE_SMPL => {
                if self.chunk_size < 60 || data.len() != 60 {
                    return Err(Error::Invalid);
                }
                if let Some(lp) = parse_smpl_loop(data)
                    && let (Ok(start), Ok(end)) = (i32::try_from(lp.start), i32::try_from(lp.end))
                {
                    self.raw_loop_start = start;
                    self.raw_loop_end = end;
                    self.has_loop = 1;
                }
                self.skip_chunk_tail(60)
            }
            STATE_FACT => {
                if self.chunk_size < 4 || data.len() != 4 {
                    return Err(Error::Invalid);
                }
                self.fact_samples = u32le(data, 0);
                self.has_fact = 1;
                self.skip_chunk_tail(4)
            }
            _ => Err(Error::Invalid),
        }
    }
}

/// Parse RIFF/WAVE header metadata from a complete in-memory file buffer.
///
/// Validates `fmt ` and `data` with the exact same engine rules as [`HeaderScanner`]
/// (including RIFF size clamping) and additionally scans chunks after `data` so trailing
/// `smpl` loop points are captured.
pub fn parse_header(file: &[u8]) -> Result<WavInfo, Error> {
    let file_len = i32::try_from(file.len()).map_err(|_| Error::Invalid)?;
    if file_len < 12 || &file[..4] != b"RIFF" || &file[8..12] != b"WAVE" {
        return Err(Error::Invalid);
    }
    let riff_size = u32le(file, 4);
    if riff_size < 4 {
        return Err(Error::Invalid);
    }
    let clamped = riff_size.min((file_len as u32) - 8);
    let end = 8 + clamped as usize;

    let mut pos = 12usize;
    let mut fmt: Option<FmtSpec> = None;
    let mut data_info: Option<(i32, i32, i32)> = None;
    let mut loop_points: Option<LoopPoints> = None;

    while pos < end {
        if end - pos < 8 {
            if data_info.is_some() {
                break;
            }
            return Err(Error::Invalid);
        }
        let id = &file[pos..pos + 4];
        let size = u32le(file, pos + 4);
        pos += 8;
        let remaining = (end - pos) as u32;
        if size > remaining {
            if data_info.is_some() {
                break;
            }
            return Err(Error::Invalid);
        }
        let body = &file[pos..pos + size as usize];
        match id {
            b"fmt " => {
                if fmt.is_some() {
                    return Err(Error::Invalid);
                }
                fmt = Some(parse_engine_fmt(body, size)?);
            }
            b"data" => {
                if data_info.is_some() {
                    return Err(Error::Invalid);
                }
                let spec = fmt.as_ref().ok_or(Error::Invalid)?;
                data_info = Some(validate_engine_data(spec, size, pos as u32)?);
            }
            b"smpl" if loop_points.is_none() => {
                loop_points = parse_smpl_loop(body);
            }
            _ => {}
        }
        let padded = size.checked_add(size & 1).ok_or(Error::Invalid)?;
        if padded > remaining {
            if data_info.is_some() {
                break;
            }
            return Err(Error::Invalid);
        }
        pos += padded as usize;
    }

    let spec = fmt.ok_or(Error::Invalid)?;
    let (size, samples, data_offset) = data_info.ok_or(Error::Invalid)?;
    let (loop_start, loop_end) = match loop_points {
        Some(lp)
            if i32::try_from(lp.end).is_ok_and(|end| end <= samples)
                && i32::try_from(lp.start).is_ok_and(|start| start < lp.end as i32) =>
        {
            (lp.start as i32, lp.end as i32)
        }
        _ => (-1, -1),
    };

    Ok(WavInfo {
        rate: spec.rate,
        channels: spec.channels,
        bits: spec.bits,
        format: spec.format,
        block_align: spec.block_align,
        dataalign: spec.dataalign,
        samples,
        size,
        data_offset,
        loop_start,
        loop_end,
    })
}

pub fn decode(file: &[u8]) -> Result<Audio, Error> {
    if file.len() < 12 || &file[..4] != b"RIFF" || &file[8..12] != b"WAVE" {
        return Err(Error::Invalid);
    }
    let riff_size = u32le(file, 4) as usize;
    if riff_size < 4 {
        return Err(Error::Invalid);
    }
    let clamped = riff_size.min(file.len() - 8);
    let was_clamped = riff_size > file.len() - 8;
    let mut riff = &file[12..8 + clamped];
    let (mut fmt, mut data, mut fact, mut smpl) = (None, None, None, None);
    while !riff.is_empty() {
        if riff.len() < 8 {
            if data.is_some() && was_clamped {
                break;
            }
            return Err(Error::Invalid);
        }
        let size = u32le(riff, 4) as usize;
        let Some(body) = riff[8..].get(..size) else {
            if data.is_some() && was_clamped {
                break;
            }
            return Err(Error::Invalid);
        };
        match &riff[..4] {
            b"fmt " if fmt.is_none() => fmt = Some(body),
            b"data" if data.is_none() => data = Some(body),
            b"fmt " | b"data" => return Err(Error::Invalid),
            b"fact" => {
                if body.len() < 4 {
                    return Err(Error::Invalid);
                }
                fact = Some(u32le(body, 0) as usize);
            }
            b"smpl" if smpl.is_none() => {
                smpl = parse_smpl_loop(body);
            }
            _ => {}
        }
        let tail = &riff[8 + size..];
        if size & 1 != 0 {
            if let Some(rest) = tail.get(1..) {
                riff = rest;
            } else if data.is_some() {
                break;
            } else {
                return Err(Error::Invalid);
            }
        } else {
            riff = tail;
        }
    }
    let f = fmt.filter(|b| b.len() >= 16).ok_or(Error::Invalid)?;
    let data = data.ok_or(Error::Invalid)?;
    let codec = u16le(f, 0);
    let channels = u16le(f, 2);
    let rate = u32le(f, 4);
    let align = u16le(f, 12) as usize;
    let bits = u16le(f, 14);
    if !(1..=2).contains(&channels) || rate == 0 || align == 0 {
        return Err(Error::Invalid);
    }
    let ch = channels as usize;
    let mut samples = Vec::new();
    match (codec, bits) {
        (1, 8 | 16 | 24) => {
            let width = bits as usize / 8;
            if align != width * ch
                || !data.len().is_multiple_of(align)
                || u64::from(rate) * align as u64 != u64::from(u32le(f, 8))
            {
                return Err(Error::Invalid);
            }
            samples
                .try_reserve_exact(data.len() / width)
                .map_err(|_| Error::Capacity)?;
            for p in data.chunks_exact(width) {
                samples.push(match width {
                    1 => (i32::from(p[0]) - 128) << 24,
                    2 => i32::from(i16::from_le_bytes([p[0], p[1]])) << 16,
                    _ => i32::from_le_bytes([0, p[0], p[1], p[2]]),
                });
            }
        }
        (17, 4) => {
            if f.len() < 20
                || u16le(f, 16) < 2
                || 18 + u16le(f, 16) as usize > f.len()
                || align < 4 * ch
                || !align.is_multiple_of(4 * ch)
                || u16le(f, 18) as usize != 1 + (align / ch - 4) * 2
            {
                return Err(Error::Invalid);
            }
            for block in data.chunks(align) {
                decode_ima(block, ch, &mut samples)?;
            }
            // The last compressed block can include padding samples.
            if let Some(n) = fact {
                let count = n
                    .checked_mul(ch)
                    .filter(|&n| n <= samples.len())
                    .ok_or(Error::Invalid)?;
                samples.truncate(count);
            }
        }
        _ => return Err(Error::Unsupported),
    }
    let total_frames = samples.len() / ch;
    let loop_points = smpl.filter(|lp| (lp.end as usize) <= total_frames);
    Ok(Audio {
        rate,
        channels,
        samples,
        loop_points,
    })
}

const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[inline]
fn ima_step(predictor: &mut i32, index: &mut usize, nibble: u8) -> i16 {
    let step = STEP[*index];
    let mut delta = step >> 3;
    if nibble & 1 != 0 {
        delta += step >> 2;
    }
    if nibble & 2 != 0 {
        delta += step >> 1;
    }
    if nibble & 4 != 0 {
        delta += step;
    }
    if nibble & 8 != 0 {
        delta = -delta;
    }
    *predictor = (*predictor + delta).clamp(-32768, 32767);
    let change = [-1, -1, -1, -1, 2, 4, 6, 8][usize::from(nibble & 7)];
    *index = (*index as i32 + change).clamp(0, 88) as usize;
    *predictor as i16
}

/// Number of interleaved `i16` samples produced by decoding one IMA ADPCM block.
pub fn ima_block_samples(block_len: usize, channels: u16) -> Result<usize, Error> {
    if !(1..=2).contains(&channels) {
        return Err(Error::Invalid);
    }
    let ch = channels as usize;
    let group = ch * 4;
    if block_len < group || !block_len.is_multiple_of(group) {
        return Err(Error::Invalid);
    }
    let encoded_len = block_len - group;
    encoded_len
        .checked_mul(2)
        .and_then(|n| n.checked_add(ch))
        .ok_or(Error::Invalid)
}

/// Decode a single IMA ADPCM block into interleaved 16-bit signed PCM samples.
/// Returns the number of `i16` samples written.
pub fn decode_ima_block_i16(block: &[u8], channels: u16, out: &mut [i16]) -> Result<usize, Error> {
    let needed = ima_block_samples(block.len(), channels)?;
    if out.len() < needed {
        return Err(Error::Capacity);
    }
    let ch = channels as usize;
    let group = ch * 4;
    let (headers, encoded) = block.split_at(group);
    let mut predictor = [0_i32; 2];
    let mut index = [0_usize; 2];
    let mut written = 0_usize;
    for (c, h) in headers.as_chunks::<4>().0.iter().enumerate() {
        predictor[c] = i16::from_le_bytes([h[0], h[1]]) as i32;
        index[c] = h[2] as usize;
        if index[c] >= STEP.len() || h[3] != 0 {
            return Err(Error::Invalid);
        }
        out[written] = predictor[c] as i16;
        written += 1;
    }
    for group_bytes in encoded.chunks_exact(group) {
        for i in 0..8 {
            for c in 0..ch {
                let nibble = (group_bytes[c * 4 + i / 2] >> (4 * (i % 2))) & 15;
                out[written] = ima_step(&mut predictor[c], &mut index[c], nibble);
                written += 1;
            }
        }
    }
    Ok(written)
}

fn decode_ima(block: &[u8], channels: usize, out: &mut Vec<i32>) -> Result<(), Error> {
    let group = channels * 4;
    if block.len() < group || !block.len().is_multiple_of(group) {
        return Err(Error::Invalid);
    }
    let (headers, encoded) = block.split_at(group);
    out.try_reserve(channels + encoded.len() * 2)
        .map_err(|_| Error::Capacity)?;
    let mut predictor = [0i32; 2];
    let mut index = [0usize; 2];
    for (c, h) in headers.as_chunks::<4>().0.iter().enumerate() {
        predictor[c] = i16::from_le_bytes([h[0], h[1]]) as i32;
        index[c] = h[2] as usize;
        if index[c] >= STEP.len() || h[3] != 0 {
            return Err(Error::Invalid);
        }
        out.push(predictor[c] << 16);
    }
    for group in encoded.chunks_exact(group) {
        for i in 0..8 {
            for c in 0..channels {
                let nibble = (group[c * 4 + i / 2] >> (4 * (i % 2))) & 15;
                let sample = ima_step(&mut predictor[c], &mut index[c], nibble);
                out.push(i32::from(sample) << 16);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend((data.len() as u32).to_le_bytes());
        v.extend(data);
        if data.len() % 2 == 1 {
            v.push(0);
        }
        v
    }
    fn smpl_chunk(loops: &[(u32, u32)]) -> Vec<u8> {
        let mut body = vec![0_u8; 36];
        body[28..32].copy_from_slice(&(loops.len() as u32).to_le_bytes());
        for &(start, end) in loops {
            let mut rec = [0_u8; 24];
            rec[8..12].copy_from_slice(&start.to_le_bytes());
            rec[12..16].copy_from_slice(&end.to_le_bytes());
            body.extend(rec);
        }
        chunk(b"smpl", &body)
    }
    fn fmt_body(tag: u16, bits: u16, ch: u16, rate: u32, align: u16) -> Vec<u8> {
        let mut f = Vec::new();
        for n in [tag, ch] {
            f.extend(n.to_le_bytes());
        }
        f.extend(rate.to_le_bytes());
        f.extend((rate * u32::from(align)).to_le_bytes());
        f.extend(align.to_le_bytes());
        f.extend(bits.to_le_bytes());
        if tag == 17 {
            f.extend(2u16.to_le_bytes());
            f.extend((1 + (align / ch - 4) * 2).to_le_bytes());
        }
        f
    }
    fn wave(tag: u16, bits: u16, ch: u16, align: u16, data: &[u8], fact: Option<u32>) -> Vec<u8> {
        let f = fmt_body(tag, bits, ch, 8000, align);
        let mut body = b"WAVE".to_vec();
        body.extend(chunk(b"JUNK", &[1]));
        body.extend(chunk(b"fmt ", &f));
        if let Some(n) = fact {
            body.extend(chunk(b"fact", &n.to_le_bytes()));
        }
        body.extend(chunk(b"data", data));
        chunk(b"RIFF", &body)
    }
    fn run_scanner(file: &[u8]) -> Result<(WavInfo, usize), Error> {
        let len = i32::try_from(file.len()).map_err(|_| Error::Invalid)?;
        let (mut scan, mut read_len, mut skip_len) = HeaderScanner::init(len)?;
        let mut cursor = 0_usize;
        while read_len > 0 {
            cursor = cursor
                .checked_add(skip_len as usize)
                .filter(|&p| p <= file.len())
                .ok_or(Error::Invalid)?;
            let end = cursor
                .checked_add(read_len as usize)
                .filter(|&p| p <= file.len())
                .ok_or(Error::Invalid)?;
            let slice = &file[cursor..end];
            cursor = end;
            (read_len, skip_len) = scan.step(slice)?;
        }
        assert_eq!(skip_len, 0);
        assert!(scan.is_done());
        Ok((scan.info, cursor))
    }

    #[test]
    fn abi_struct_sizes_match_c_header() {
        assert_eq!(size_of::<WavInfo>(), 44);
        assert_eq!(align_of::<WavInfo>(), 4);
        assert_eq!(size_of::<HeaderScanner>(), 76);
        assert_eq!(align_of::<HeaderScanner>(), 4);
    }

    #[test]
    fn pcm_widths_and_interleaving() {
        for (bits, bytes, expected) in [
            (8, vec![0, 255], vec![i32::MIN, 127 << 24]),
            (16, vec![0, 128, 255, 127], vec![i32::MIN, 32767 << 16]),
            (
                24,
                vec![0, 0, 128, 255, 255, 127],
                vec![i32::MIN, 0x7fffff00],
            ),
        ] {
            let a = decode(&wave(1, bits, 2, bits / 4, &bytes, None)).unwrap();
            assert_eq!(
                (a.channels, a.rate, a.samples, a.loop_points),
                (2, 8000, expected, None)
            );
        }
    }

    #[test]
    fn ima_stereo_nibble_order_and_fact_trim() {
        let b = [0, 0, 0, 0, 0, 0, 0, 0, 0x17, 0, 0, 0, 0x9f, 0, 0, 0];
        let a = decode(&wave(17, 4, 2, 16, &b, Some(3))).unwrap();
        assert_eq!(a.samples, [0, 0, 11 << 16, -11 << 16, 17 << 16, -17 << 16]);
    }

    #[test]
    fn ima_clamps_and_resets_each_block() {
        let b = [
            255, 127, 88, 0, 119, 119, 119, 119, 0, 128, 88, 0, 255, 255, 255, 255,
        ];
        let a = decode(&wave(17, 4, 1, 8, &b, None)).unwrap();
        assert_eq!(a.samples[..9], [32767 << 16; 9]);
        assert_eq!(a.samples[9..], [i32::MIN; 9]);
    }

    #[test]
    fn decode_ima_block_i16_matches_full_decode_and_checks_capacity() {
        let stereo_block = [0, 0, 0, 0, 0, 0, 0, 0, 0x17, 0, 0, 0, 0x9f, 0, 0, 0];
        let full = decode(&wave(17, 4, 2, 16, &stereo_block, None)).unwrap();
        let needed = ima_block_samples(stereo_block.len(), 2).unwrap();
        assert_eq!(needed, full.samples.len());
        let mut out = vec![0_i16; needed];
        let written = decode_ima_block_i16(&stereo_block, 2, &mut out).unwrap();
        assert_eq!(written, needed);
        let expected: Vec<i16> = full.samples.iter().map(|&s| (s >> 16) as i16).collect();
        assert_eq!(out, expected);

        // Insufficient output buffer returns Capacity error.
        let mut short = vec![0_i16; needed - 1];
        assert_eq!(
            decode_ima_block_i16(&stereo_block, 2, &mut short),
            Err(Error::Capacity)
        );
        // Invalid channels / step index / non-zero reserved byte rejected.
        assert_eq!(
            decode_ima_block_i16(&stereo_block, 0, &mut out),
            Err(Error::Invalid)
        );
        assert_eq!(
            decode_ima_block_i16(&stereo_block, 3, &mut out),
            Err(Error::Invalid)
        );
        let mut bad_idx = stereo_block;
        bad_idx[2] = 89;
        assert_eq!(
            decode_ima_block_i16(&bad_idx, 2, &mut out),
            Err(Error::Invalid)
        );
        let mut bad_res = stereo_block;
        bad_res[3] = 1;
        assert_eq!(
            decode_ima_block_i16(&bad_res, 2, &mut out),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn header_scanner_and_parse_header_match_pcm_and_ima_adpcm() {
        // 8-bit mono PCM with odd payload and extended 18-byte fmt chunk.
        let mut fmt_ext = fmt_body(1, 8, 1, 22050, 1);
        fmt_ext.extend(0_u16.to_le_bytes()); // cbSize = 0
        let mut body = b"WAVE".to_vec();
        body.extend(chunk(b"JUNK", &[0xaa, 0xbb, 0xcc])); // odd chunk -> padded
        body.extend(chunk(b"fmt ", &fmt_ext));
        body.extend(chunk(b"data", &[128, 129, 130]));
        let pcm8 = chunk(b"RIFF", &body);
        let (scan_info, cursor) = run_scanner(&pcm8).unwrap();
        let buf_info = parse_header(&pcm8).unwrap();
        assert_eq!(scan_info, buf_info);
        assert_eq!(cursor, scan_info.data_offset as usize);
        assert_eq!(&pcm8[cursor..cursor + 3], &[128, 129, 130]);
        assert_eq!(
            (
                scan_info.rate,
                scan_info.channels,
                scan_info.bits,
                scan_info.format,
                scan_info.block_align,
                scan_info.dataalign,
                scan_info.samples,
                scan_info.size,
            ),
            (22050, 1, 8, 1, 1, 1, 3, 3)
        );

        // 16-bit stereo PCM.
        let pcm16 = wave(1, 16, 2, 4, &[1, 2, 3, 4, 5, 6, 7, 8], None);
        let (scan16, cur16) = run_scanner(&pcm16).unwrap();
        assert_eq!(scan16, parse_header(&pcm16).unwrap());
        assert_eq!(cur16, scan16.data_offset as usize);
        assert_eq!(
            (scan16.bits, scan16.channels, scan16.samples, scan16.size),
            (16, 2, 2, 8)
        );

        // 4-bit stereo IMA ADPCM (block_align = 16 -> 9 frames per block, 2 blocks = 18 frames).
        let ima_data = [0_u8; 32];
        let ima = wave(17, 4, 2, 16, &ima_data, Some(15));
        let (scan_ima, cur_ima) = run_scanner(&ima).unwrap();
        assert_eq!(scan_ima, parse_header(&ima).unwrap());
        assert_eq!(cur_ima, scan_ima.data_offset as usize);
        // OpenAL block-aligned sample count stays (size / align) * dataalign = 18.
        assert_eq!(
            (
                scan_ima.format,
                scan_ima.bits,
                scan_ima.block_align,
                scan_ima.dataalign,
                scan_ima.samples,
                scan_ima.size,
            ),
            (17, 4, 16, 9, 18, 32)
        );
    }

    #[test]
    fn truncated_riff_header_clamping_and_odd_eof_data() {
        // Overstated RIFF chunk size (larger than file_len - 8) must clamp to EOF.
        let mut pcm = wave(1, 16, 1, 2, &[0, 0, 1, 0, 2, 0], None);
        pcm[4..8].copy_from_slice(&0x0010_0000_u32.to_le_bytes());
        let (scan_info, cursor) = run_scanner(&pcm).unwrap();
        let buf_info = parse_header(&pcm).unwrap();
        assert_eq!(scan_info, buf_info);
        assert_eq!(scan_info.samples, 3);
        assert_eq!(cursor, scan_info.data_offset as usize);
        let decoded = decode(&pcm).unwrap();
        assert_eq!(decoded.samples, [0, 1 << 16, 2 << 16]);

        // Odd-sized 8-bit mono data at EOF without trailing RIFF pad byte.
        let mut odd = wave(1, 8, 1, 1, &[128, 129, 130], None);
        odd.pop(); // drop trailing RIFF pad byte
        let (odd_scan, _) = run_scanner(&odd).unwrap();
        assert_eq!(odd_scan, parse_header(&odd).unwrap());
        assert_eq!(odd_scan.samples, 3);
        assert_eq!(decode(&odd).unwrap().samples.len(), 3);

        // RIFF size < 4 is always invalid.
        let mut tiny_riff = pcm.clone();
        tiny_riff[4..8].copy_from_slice(&3_u32.to_le_bytes());
        assert_eq!(run_scanner(&tiny_riff), Err(Error::Invalid));
        assert_eq!(parse_header(&tiny_riff), Err(Error::Invalid));
        assert_eq!(decode(&tiny_riff), Err(Error::Invalid));
    }

    #[test]
    fn smpl_loop_points_and_downsampled_scaling() {
        let samples_bytes = vec![0_u8; 200]; // 100 frames of 16-bit mono PCM
        // Case 1: smpl before data -> seen by HeaderScanner, parse_header, and decode.
        let mut before = b"WAVE".to_vec();
        before.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 44100, 2)));
        before.extend(smpl_chunk(&[(12, 88)]));
        before.extend(chunk(b"data", &samples_bytes));
        let wav_before = chunk(b"RIFF", &before);

        let (scan_info, _) = run_scanner(&wav_before).unwrap();
        let buf_info = parse_header(&wav_before).unwrap();
        let decoded = decode(&wav_before).unwrap();
        assert_eq!(scan_info, buf_info);
        assert_eq!((scan_info.loop_start, scan_info.loop_end), (12, 88));
        assert_eq!(decoded.loop_points, Some(LoopPoints { start: 12, end: 88 }));

        // Case 2: smpl after data -> seen by parse_header and decode; scanner stops at data.
        let mut after = b"WAVE".to_vec();
        after.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 44100, 2)));
        after.extend(chunk(b"data", &samples_bytes));
        after.extend(smpl_chunk(&[(20, 100)]));
        let wav_after = chunk(b"RIFF", &after);

        let (scan_after, _) = run_scanner(&wav_after).unwrap();
        let buf_after = parse_header(&wav_after).unwrap();
        let decoded_after = decode(&wav_after).unwrap();
        assert_eq!((scan_after.loop_start, scan_after.loop_end), (-1, -1));
        assert_eq!((buf_after.loop_start, buf_after.loop_end), (20, 100));
        assert_eq!(
            decoded_after.loop_points,
            Some(LoopPoints {
                start: 20,
                end: 100
            })
        );

        // Case 3: out-of-bounds or reversed smpl loop is ignored without failing WAV load.
        let mut bad_loop = b"WAVE".to_vec();
        bad_loop.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 44100, 2)));
        bad_loop.extend(smpl_chunk(&[(10, 150)])); // > 100 frames
        bad_loop.extend(chunk(b"data", &samples_bytes));
        let wav_bad = chunk(b"RIFF", &bad_loop);
        let (scan_bad, _) = run_scanner(&wav_bad).unwrap();
        assert_eq!((scan_bad.loop_start, scan_bad.loop_end), (-1, -1));
        assert_eq!(decode(&wav_bad).unwrap().loop_points, None);

        // Downsampled WAV loop frame scaling (S_ResidentLoopFrame parity).
        assert_eq!(scale_loop_frame(-1, 44100, 22050), -1);
        assert_eq!(scale_loop_frame(100, 22050, 22050), 100);
        assert_eq!(scale_loop_frame(100, 22050, 44100), 100);
        assert_eq!(scale_loop_frame(100, 44100, 22050), 50);
        assert_eq!(scale_loop_frame(101, 44100, 22050), 50);
        assert_eq!(scale_loop_frame(1000, 44100, 11025), 250);
    }

    #[test]
    fn rejects_truncation_and_invalid_geometry() {
        let file = wave(1, 16, 1, 2, &[1, 2], None);
        for n in 0..file.len() {
            assert!(decode(&file[..n]).is_err());
            assert!(parse_header(&file[..n]).is_err());
            assert!(run_scanner(&file[..n]).is_err());
        }
        for file in [
            wave(1, 16, 0, 2, &[0, 0], None),
            wave(1, 16, 2, 2, &[0, 0], None),
            wave(1, 8, 1, 1, &[0], None)[..45].to_vec(),
            wave(17, 4, 1, 8, &[0, 0, 89, 0], None),
            wave(17, 4, 1, 8, &[0; 6], None),
            wave(17, 4, 1, 8, &[0; 8], Some(10)),
        ] {
            assert!(decode(&file).is_err());
        }

        // Engine header parser rejects 24-bit PCM, empty data, data before fmt, duplicate fmt,
        // misaligned data, and unsupported codec tags.
        let pcm24 = wave(1, 24, 1, 3, &[0, 0, 0], None);
        assert!(decode(&pcm24).is_ok());
        assert_eq!(run_scanner(&pcm24), Err(Error::Invalid));
        assert_eq!(parse_header(&pcm24), Err(Error::Invalid));

        let empty_data = wave(1, 16, 1, 2, &[], None);
        assert_eq!(run_scanner(&empty_data), Err(Error::Invalid));
        assert_eq!(parse_header(&empty_data), Err(Error::Invalid));

        let mut data_first = b"WAVE".to_vec();
        data_first.extend(chunk(b"data", &[0, 0]));
        data_first.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 8000, 2)));
        let data_first = chunk(b"RIFF", &data_first);
        assert_eq!(run_scanner(&data_first), Err(Error::Invalid));
        assert_eq!(parse_header(&data_first), Err(Error::Invalid));

        let mut dup_fmt = b"WAVE".to_vec();
        dup_fmt.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 8000, 2)));
        dup_fmt.extend(chunk(b"fmt ", &fmt_body(1, 16, 1, 8000, 2)));
        dup_fmt.extend(chunk(b"data", &[0, 0]));
        let dup_fmt = chunk(b"RIFF", &dup_fmt);
        assert_eq!(run_scanner(&dup_fmt), Err(Error::Invalid));
        assert_eq!(parse_header(&dup_fmt), Err(Error::Invalid));

        let bad_codec = wave(3, 16, 1, 2, &[0, 0], None);
        assert_eq!(run_scanner(&bad_codec), Err(Error::Unsupported));
        assert_eq!(parse_header(&bad_codec), Err(Error::Unsupported));

        // Stepping after completion or with wrong slice length returns Invalid.
        let (mut scan, read_len, _) = HeaderScanner::init(file.len() as i32).unwrap();
        assert_eq!(read_len, 12);
        assert_eq!(scan.step(&file[..8]), Err(Error::Invalid));
    }
}
