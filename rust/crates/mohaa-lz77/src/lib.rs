//! OpenMoHAA's block LZ77 codec. Keep one encoder per ordered stream.
#![deny(unsafe_op_in_unsafe_fn)]

use std::{error::Error, fmt, mem::MaybeUninit};

const SLOTS: usize = 1 << 14;
const END: [u8; 3] = [17, 0, 0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lz77Error {
    OutputTooSmall,
    TruncatedInput,
    InvalidBackReference,
    InvalidEndMarker,
    TrailingData,
    LengthOverflow,
}

impl fmt::Display for Lz77Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::OutputTooSmall => "output buffer too small",
            Self::TruncatedInput => "compressed input ended early",
            Self::InvalidBackReference => "match precedes start of block",
            Self::InvalidEndMarker => "invalid end marker",
            Self::TrailingData => "data follows end marker",
            Self::LengthOverflow => "length exceeds codec limits",
        };
        f.write_str(msg)
    }
}

impl Error for Lz77Error {}

/// Dictionary entries are offsets into the *current* input, even when they
/// were populated by an earlier call. This mirrors the game's static table.
pub struct Lz77 {
    dictionary: Box<[u32; SLOTS]>,
}

impl Default for Lz77 {
    fn default() -> Self {
        Self::new()
    }
}

impl Lz77 {
    pub fn new() -> Self {
        Self {
            dictionary: Box::new([0; SLOTS]),
        }
    }

    pub fn reset(&mut self) {
        self.dictionary.fill(0);
    }

    /// Encode one independent block with an initially empty dictionary.
    pub fn compress_fresh(src: &[u8], dst: &mut [u8]) -> Result<usize, Lz77Error> {
        Self::new().compress(src, dst)
    }

    /// Conservative worst-case output capacity that avoids an internal
    /// dictionary snapshot copy during `compress`.
    pub const fn max_compressed_len(src_len: usize) -> usize {
        src_len.saturating_add(src_len / 4).saturating_add(4)
    }

    /// Returns the number of bytes written. On error the dictionary is
    /// unchanged and the destination may contain a partial block.
    pub fn compress(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Lz77Error> {
        self.compress_uninit(src, output_slots(dst))
    }

    /// On success, exactly the returned prefix contains initialized output.
    pub fn compress_uninit(
        &mut self,
        src: &[u8],
        dst: &mut [MaybeUninit<u8>],
    ) -> Result<usize, Lz77Error> {
        if src.len() > u32::MAX as usize {
            return Err(Lz77Error::LengthOverflow);
        }
        // Each match costs at most its input length. Every literal header
        // costs at most one byte per four literals, plus the initial tag.
        let bound = Self::max_compressed_len(src.len());
        if src.len() <= 17 || dst.len() >= bound {
            return encode(&mut self.dictionary, src, dst);
        }
        let mut trial = self.dictionary.clone();
        let written = encode(&mut trial, src, dst)?;
        self.dictionary = trial;
        Ok(written)
    }

    pub fn decompress(src: &[u8], dst: &mut [u8]) -> Result<usize, Lz77Error> {
        decompress(src, dst)
    }
}

// The codec only writes initialized bytes, even on error. Keep this conversion
// private so callers cannot replace initialized input slots with uninitialized ones.
fn output_slots(buf: &mut [u8]) -> &mut [MaybeUninit<u8>] {
    unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), buf.len()) }
}

struct Writer<'a> {
    buf: &'a mut [MaybeUninit<u8>],
    pos: usize,
}

impl Writer<'_> {
    fn reserve(&mut self, n: usize) -> Result<&mut [MaybeUninit<u8>], Lz77Error> {
        let end = self.pos.checked_add(n).ok_or(Lz77Error::OutputTooSmall)?;
        let region = self
            .buf
            .get_mut(self.pos..end)
            .ok_or(Lz77Error::OutputTooSmall)?;
        self.pos = end;
        Ok(region)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Lz77Error> {
        self.reserve(bytes.len())?.write_copy_of_slice(bytes);
        Ok(())
    }

    fn length(&mut self, tag: u8, excess: usize) -> Result<(), Lz77Error> {
        let zeros = (excess - 1) / 255;
        let header = self.reserve(zeros + 2)?;
        header[0].write(tag);
        header[1..=zeros].fill(MaybeUninit::new(0));
        header[zeros + 1].write((excess - 255 * zeros) as u8);
        Ok(())
    }

    fn literals(&mut self, bytes: &[u8], tail: bool) -> Result<(), Lz77Error> {
        let len = bytes.len();
        if len == 0 {
            return Ok(());
        }
        if tail && self.pos == 0 && len <= 238 {
            self.write(&[17 + len as u8])?;
        } else if len <= 3 {
            let tag = &mut self.buf[..self.pos][self.pos - 2];
            // All previous writes completed before this trailing-literal fixup.
            *unsafe { tag.assume_init_mut() } |= len as u8;
        } else if len <= 18 {
            self.write(&[len as u8 - 3])?;
        } else {
            self.length(0, len - 18)?;
        }
        self.write(bytes)
    }

    fn backref(&mut self, dist: usize, len: usize) -> Result<(), Lz77Error> {
        let (offset, tag, limit) = if dist > 0x4000 {
            let off = dist - 0x4000;
            (off, 16 | ((off & 0x4000) >> 11) as u8, 9)
        } else {
            (dist - 1, 32, 33)
        };
        if len > limit {
            self.length(tag, len - limit)?;
        } else {
            self.write(&[tag | (len - 2) as u8])?;
        }
        self.write(&((offset << 2) as u16).to_le_bytes())
    }
}

// The first differing byte in a little-endian word is its lowest set XOR byte.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let (words_a, rest_a) = a.as_chunks::<8>();
    let (words_b, rest_b) = b[..a.len()].as_chunks::<8>();
    for (i, (&left, &right)) in words_a.iter().zip(words_b).enumerate() {
        let diff = u64::from_le_bytes(left) ^ u64::from_le_bytes(right);
        if diff != 0 {
            return i * 8 + diff.trailing_zeros() as usize / 8;
        }
    }
    words_a.len() * 8
        + rest_a
            .iter()
            .zip(rest_b)
            .take_while(|(x, y)| x == y)
            .count()
}

fn encode(
    dict: &mut [u32; SLOTS],
    src: &[u8],
    dst: &mut [MaybeUninit<u8>],
) -> Result<usize, Lz77Error> {
    if src.is_empty() {
        return Ok(0);
    }
    let mut out = Writer { buf: dst, pos: 0 };
    let mut literals = 0;
    let mut pos = 4;
    while pos <= src.len() && src.len() - pos >= 14 {
        let [a, b, c, d] = *src[pos..].first_chunk::<4>().unwrap();
        let hash = ((a as u32) ^ ((((d as u32) << 6 ^ c as u32) << 5 ^ b as u32) << 5))
            .wrapping_mul(33)
            >> 5;
        let mut slot = hash as usize & 0x3fff;
        let mut matched = None;
        for probe in 0..2 {
            let previous = dict[slot] as usize;
            if previous >= pos {
                break;
            }
            let distance = pos - previous;
            if distance > 0xbfff {
                break;
            }
            let [p, q, r, s] = *src[previous..].first_chunk::<4>().unwrap();
            if [p, q, r] == [a, b, c] && (distance <= 0x800 || s == d) {
                matched = Some(previous);
                break;
            }
            if probe == 0 {
                slot = (slot & 0x7ff) ^ 0x201f;
            }
        }
        dict[slot] = pos as u32;
        if let Some(previous) = matched {
            out.literals(&src[literals..pos], false)?;
            let len = 3 + common_prefix(&src[pos + 3..], &src[previous + 3..]);
            out.backref(pos - previous, len)?;
            pos += len;
            literals = pos;
        } else {
            pos += 1;
        }
    }
    out.literals(&src[literals..], true)?;
    out.write(&END)?;
    Ok(out.pos)
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8], Lz77Error> {
    let (head, tail) = input
        .split_at_checked(len)
        .ok_or(Lz77Error::TruncatedInput)?;
    *input = tail;
    Ok(head)
}

fn byte(input: &mut &[u8]) -> Result<u8, Lz77Error> {
    let (&value, tail) = input.split_first().ok_or(Lz77Error::TruncatedInput)?;
    *input = tail;
    Ok(value)
}

fn length(input: &mut &[u8], field: u8, base: usize) -> Result<usize, Lz77Error> {
    if field != 0 {
        return Ok(field as usize);
    }
    let zeros = input
        .iter()
        .position(|&v| v != 0)
        .ok_or(Lz77Error::TruncatedInput)?;
    let extra = take(input, zeros + 1)?[zeros] as usize;
    zeros
        .checked_mul(255)
        .and_then(|v| v.checked_add(base + extra))
        .ok_or(Lz77Error::LengthOverflow)
}

impl Writer<'_> {
    fn repeat(&mut self, dist: usize, len: usize) -> Result<(), Lz77Error> {
        let start = self
            .pos
            .checked_sub(dist)
            .ok_or(Lz77Error::InvalidBackReference)?;
        let (history, space) = self.buf.split_at_mut(self.pos);
        let dst = space.get_mut(..len).ok_or(Lz77Error::OutputTooSmall)?;
        let first = dist.min(len);
        dst[..first].copy_from_slice(&history[start..start + first]);
        // Double the initialized prefix on each copy for overlapping matches.
        let mut filled = first;
        while filled < len {
            let count = filled.min(len - filled);
            let (prefix, tail) = dst.split_at_mut(filled);
            tail[..count].copy_from_slice(&prefix[..count]);
            filled += count;
        }
        self.pos += len;
        Ok(())
    }
}

/// Decode exactly one block. Empty input decodes to zero bytes. A nonempty
/// block must finish with the canonical three-byte terminator.
pub fn decompress(src: &[u8], dst: &mut [u8]) -> Result<usize, Lz77Error> {
    decompress_uninit(src, output_slots(dst))
}

/// On success, the returned prefix is initialized. Matches only copy bytes
/// from earlier literals or matches in this block.
pub fn decompress_uninit(mut src: &[u8], dst: &mut [MaybeUninit<u8>]) -> Result<usize, Lz77Error> {
    if src.is_empty() {
        return Ok(0);
    }
    let mut out = Writer { buf: dst, pos: 0 };
    let mut tag = byte(&mut src)?;
    if tag > 17 {
        out.write(take(&mut src, (tag - 17) as usize)?)?;
        tag = byte(&mut src)?;
    }
    loop {
        if tag <= 15 {
            let n = length(&mut src, tag, 15)?
                .checked_add(3)
                .ok_or(Lz77Error::LengthOverflow)?;
            out.write(take(&mut src, n)?)?;
            tag = byte(&mut src)?;
            if tag <= 15 {
                let dist = 2049 + (tag as usize >> 2) + 4 * byte(&mut src)? as usize;
                out.repeat(dist, 3)?;
                // The reference reuses this tag in the outer literal loop.
                continue;
            }
        }
        let tail = if tag >= 64 {
            let dist = 1 + ((tag as usize >> 2) & 7) + 8 * byte(&mut src)? as usize;
            out.repeat(dist, (tag as usize >> 5) + 1)?;
            tag & 3
        } else {
            let near = tag >= 32;
            let (mask, base) = if near { (31, 31) } else { (7, 7) };
            let n = length(&mut src, tag & mask, base)?;
            let offset = u16::from_le_bytes(take(&mut src, 2)?.try_into().unwrap());
            let dist = (offset >> 2) as usize;
            let dist = if near {
                dist + 1
            } else {
                if tag & 8 == 0 && dist == 0 {
                    if tag != 17 || offset != 0 {
                        return Err(Lz77Error::InvalidEndMarker);
                    }
                    return if src.is_empty() {
                        Ok(out.pos)
                    } else {
                        Err(Lz77Error::TrailingData)
                    };
                }
                dist + 0x4000 + ((tag as usize & 8) << 11)
            };
            out.repeat(dist, n.checked_add(2).ok_or(Lz77Error::LengthOverflow)?)?;
            offset as u8 & 3
        };
        if tail != 0 {
            out.write(take(&mut src, tail as usize)?)?;
        }
        tag = byte(&mut src)?;
    }
}

#[cfg(test)]
mod tests;
