//! Static OpenMoHAA MSG Huffman codes. Offsets count bits from the least
//! significant bit of byte zero. Each successful operation returns the next
//! bit offset, so independent packet cursors need no shared mutable state.
//!
//! The checked-in codebook comes from the engine's frequency table and
//! adaptive tree construction. Only the final immutable tables are needed for
//! MSG fields. The separate adaptive Huff_Compress packet format uses a fresh
//! tree and a length header.
#![forbid(unsafe_code)]

pub mod adaptive;
mod codebook;
use codebook::ENCODE;
use std::{fmt, mem::MaybeUninit};

#[derive(Clone, Copy)]
struct CodeEntry {
    bits: u16,
    len: u8,
}

// The longest code in this tree is 11 bits. Replicating short prefixes costs
// 4 KiB and lets every symbol decode with one lookup, even the longest one.
const WIDTH: usize = 11;
#[derive(Clone, Copy)]
struct DecodeEntry {
    symbol: u8,
    len: u8,
}

static DECODE: [DecodeEntry; 1 << WIDTH] = {
    let mut table = [DecodeEntry { symbol: 0, len: 0 }; 1 << WIDTH];
    let mut symbol = 0;
    while symbol < ENCODE.len() {
        let code = ENCODE[symbol];
        assert!(code.len > 0 && (code.len as usize) <= WIDTH);
        assert!((code.bits as usize) < 1 << code.len);
        let mut index = code.bits as usize;
        while index < table.len() {
            assert!(table[index].len == 0);
            table[index] = DecodeEntry {
                symbol: symbol as u8,
                len: code.len,
            };
            index += 1 << code.len;
        }
        symbol += 1;
    }
    table
};

/// Failure to read or write a static Huffman field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HuffError {
    /// Starting offset lies past the buffer.
    InvalidOffset,
    /// The destination cannot hold the complete encoding.
    OutputTooSmall,
    /// Input ended before the requested symbols were complete.
    TruncatedInput,
    /// The bitstream contains the reserved NYT (not yet transmitted) leaf.
    InvalidCode,
}

impl fmt::Display for HuffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidOffset => "bit offset exceeds buffer",
            Self::OutputTooSmall => "output buffer too small",
            Self::TruncatedInput => "truncated Huffman input",
            Self::InvalidCode => "reserved Huffman code",
        })
    }
}

impl std::error::Error for HuffError {}

#[inline]
fn remaining(len: usize, at: usize) -> Result<usize, HuffError> {
    len.saturating_mul(8)
        .checked_sub(at)
        .ok_or(HuffError::InvalidOffset)
}

/// Advance both engine cursors for a complete OOB byte span. Callers replay
/// partial spans bytewise to retain each operation's short-read/overflow state.
pub fn oob_end(capacity: usize, used: usize, bit: i32, len: usize) -> Option<(usize, i32)> {
    let end = used.checked_add(len)?;
    let bits = i32::try_from(len.checked_mul(8)?).ok()?;
    (bit >= 0 && end <= capacity).then_some((end, bit.checked_add(bits)?))
}

/// Encode a byte and return the next bit offset. As in Huff_offsetTransmit,
/// bits are ORed into an already-started byte. Its unwritten high bits must be
/// zero to obtain a decodable stream. Each newly entered byte is cleared first.
#[inline]
pub fn encode_byte_at(buf: &mut [u8], bit_offset: usize, sym: u8) -> Result<usize, HuffError> {
    let code = ENCODE[sym as usize];
    let len = code.len as usize;
    if len > remaining(buf.len(), bit_offset)? {
        return Err(HuffError::OutputTooSmall);
    }
    let index = bit_offset / 8;
    let shift = bit_offset % 8;
    let bits = (code.bits as u32) << shift;
    let keep = 0u8.wrapping_sub((shift != 0) as u8);
    buf[index] = (buf[index] & keep) | bits as u8;
    if shift + len > 8 {
        buf[index + 1] = (bits >> 8) as u8;
        if shift + len > 16 {
            buf[index + 2] = (bits >> 16) as u8;
        }
    }
    Ok(bit_offset + len)
}

/// Encode a field using the same partial-byte convention as [`encode_byte_at`].
/// An error leaves the destination untouched.
pub fn encode_bytes_at(dst: &mut [u8], bit_offset: usize, src: &[u8]) -> Result<usize, HuffError> {
    let partial = if !bit_offset.is_multiple_of(8) {
        dst.get(bit_offset / 8).copied().unwrap_or(0)
    } else {
        0
    };
    encode_to(dst.len(), bit_offset, partial, src, |i, b| dst[i] = b)
}

/// Encode into a byte sink whose unused capacity need not be initialized.
/// Only the first partial byte is input. Capacity failures issue no writes.
pub fn encode_to(
    capacity: usize,
    bit_offset: usize,
    partial: u8,
    src: &[u8],
    mut write: impl FnMut(usize, u8),
) -> Result<usize, HuffError> {
    let available = remaining(capacity, bit_offset)?;
    if src.is_empty() {
        return Ok(bit_offset);
    }
    // Avoid a length pass whenever even the worst-case field fits.
    if src.len() > available / WIDTH {
        let mut left = available;
        for &sym in src {
            left = left
                .checked_sub(ENCODE[sym as usize].len as usize)
                .ok_or(HuffError::OutputTooSmall)?;
        }
    }
    let mut byte = bit_offset / 8;
    let mut used = bit_offset % 8;
    let mut pending = if used == 0 { 0 } else { u32::from(partial) };
    for &sym in src {
        let code = ENCODE[sym as usize];
        pending |= (code.bits as u32) << used;
        used += code.len as usize;
        while used >= 8 {
            write(byte, pending as u8);
            pending >>= 8;
            byte += 1;
            used -= 8;
        }
    }
    if used != 0 {
        write(byte, pending as u8);
    }
    Ok(byte * 8 + used)
}

#[inline]
fn decode(src: &[u8], at: usize, limit: usize) -> Result<(u8, usize), HuffError> {
    let tail = &src[at / 8..];
    // The common path supplies all 11 lookahead bits at any alignment.
    // At the end, zero-fill lookahead and check the actual consumed length.
    let word = match tail {
        [a, b, c, ..] => u32::from_le_bytes([*a, *b, *c, 0]),
        [a, b] => u16::from_le_bytes([*a, *b]) as u32,
        [a] => *a as u32,
        [] => return Err(HuffError::TruncatedInput),
    };
    let index = ((word >> (at % 8)) as usize) & (DECODE.len() - 1);
    let entry = DECODE[index];
    let left = limit - at;
    if entry.len == 0 {
        return Err(if left < WIDTH {
            HuffError::TruncatedInput
        } else {
            HuffError::InvalidCode
        });
    }
    if entry.len as usize > left {
        return Err(HuffError::TruncatedInput);
    }
    Ok((entry.symbol, at + entry.len as usize))
}

/// Decode one byte, returning the symbol and next bit offset.
#[inline]
pub fn decode_byte_at(buf: &[u8], bit_offset: usize) -> Result<(u8, usize), HuffError> {
    let left = remaining(buf.len(), bit_offset)?;
    decode(buf, bit_offset, bit_offset + left)
}

#[inline]
fn decode_bytes_impl<T>(
    src: &[u8],
    bit_offset: usize,
    dst: &mut [T],
    mut write: impl FnMut(&mut T, u8),
) -> Result<usize, HuffError> {
    let limit = bit_offset + remaining(src.len(), bit_offset)?;
    let mut at = bit_offset;
    // Five maximum-length codes plus the initial bit shift fit in one word.
    // Reuse that lookahead across symbols to avoid a dependent load per byte.
    let mut tail = dst;
    while tail.len() >= 5 {
        let Some(bytes) = src[at / 8..].first_chunk::<8>() else {
            break;
        };
        if limit - at < 5 * WIDTH {
            break;
        }
        let mut word = u64::from_le_bytes(*bytes) >> (at % 8);
        let (group, rest) = tail.split_at_mut(5);
        for out in group {
            let entry = DECODE[word as usize & (DECODE.len() - 1)];
            if entry.len == 0 {
                return Err(HuffError::InvalidCode);
            }
            write(out, entry.symbol);
            word >>= entry.len;
            at += entry.len as usize;
        }
        tail = rest;
    }
    for out in tail {
        let (symbol, end) = decode(src, at, limit)?;
        write(out, symbol);
        at = end;
    }
    Ok(at)
}

/// Decode exactly `dst.len()` bytes. On error, successfully decoded prefix
/// bytes have already been written and the rest of the destination is untouched.
pub fn decode_bytes_at(src: &[u8], bit_offset: usize, dst: &mut [u8]) -> Result<usize, HuffError> {
    decode_bytes_impl(src, bit_offset, dst, |out, sym| *out = sym)
}

/// Decode exactly `dst.len()` bytes directly into potentially uninitialized
/// storage. On success, every element of `dst` has been initialized. On error,
/// only the successfully decoded prefix has been written.
pub fn decode_bytes_uninit(
    src: &[u8],
    bit_offset: usize,
    dst: &mut [MaybeUninit<u8>],
) -> Result<usize, HuffError> {
    decode_bytes_impl(src, bit_offset, dst, |out, sym| {
        out.write(sym);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_fits_exactly_and_every_shorter_prefix_fails() {
        for (sym, entry) in ENCODE.iter().enumerate() {
            let start = 16 - entry.len as usize;
            let mut wire = [0; 2];
            assert_eq!(encode_byte_at(&mut wire, start, sym as u8), Ok(16));
            assert_eq!(decode_byte_at(&wire, start), Ok((sym as u8, 16)));
            let mut bulk = [0; 2];
            assert_eq!(encode_bytes_at(&mut bulk, start, &[sym as u8]), Ok(16));
            assert_eq!(wire, bulk);
            for kept in 0..entry.len as usize {
                let start = 16 - kept;
                let prefix = ((entry.bits as u32) << start) as u16;
                assert_eq!(
                    decode_byte_at(&prefix.to_le_bytes(), start),
                    Err(HuffError::TruncatedInput)
                );
                assert_eq!(
                    encode_byte_at(&mut wire, start, sym as u8),
                    Err(HuffError::OutputTooSmall)
                );
                assert_eq!(
                    encode_bytes_at(&mut bulk, start, &[sym as u8]),
                    Err(HuffError::OutputTooSmall)
                );
            }
        }
    }

    #[test]
    fn empty_fields_and_offsets() {
        for at in [0, 3, 8] {
            let mut buf = [0xa5];
            assert_eq!(encode_bytes_at(&mut buf, at, &[]), Ok(at));
            assert_eq!(decode_bytes_at(&buf, at, &mut []), Ok(at));
            assert_eq!(buf, [0xa5]);
        }
        assert_eq!(encode_bytes_at(&mut [], 0, &[]), Ok(0));
        assert_eq!(decode_byte_at(&[], 0), Err(HuffError::TruncatedInput));
        for at in [1, usize::MAX] {
            assert_eq!(
                encode_byte_at(&mut [], at, 0),
                Err(HuffError::InvalidOffset)
            );
            assert_eq!(decode_byte_at(&[], at), Err(HuffError::InvalidOffset));
            assert_eq!(
                encode_bytes_at(&mut [], at, &[]),
                Err(HuffError::InvalidOffset)
            );
            assert_eq!(
                decode_bytes_at(&[], at, &mut []),
                Err(HuffError::InvalidOffset)
            );
        }
    }

    #[test]
    fn bulk_failure_has_documented_prefix_semantics() {
        let mut buf = [0xcc];
        assert_eq!(
            encode_bytes_at(&mut buf, 4, &[0, 0, 0]),
            Err(HuffError::OutputTooSmall)
        );
        assert_eq!(buf, [0xcc]);
        let mut dst = [0xdb; 3];
        assert_eq!(
            decode_bytes_at(&[0xa0], 4, &mut dst),
            Err(HuffError::TruncatedInput)
        );
        assert_eq!(dst, [0, 0, 0xdb]);
    }

    #[test]
    fn invalid_code_inside_bulk_lookahead_stops_at_failing_symbol() {
        let reserved = DECODE.iter().position(|entry| entry.len == 0).unwrap();
        for prefix_len in 0..5 {
            let mut wire = [0; 16];
            let at = encode_bytes_at(&mut wire, 3, &[0; 5][..prefix_len]).unwrap();
            for bit in 0..WIDTH {
                wire[(at + bit) / 8] |= (((reserved >> bit) & 1) as u8) << ((at + bit) % 8);
            }
            let mut out = [0xff; 5];
            assert_eq!(
                decode_bytes_at(&wire, 3, &mut out),
                Err(HuffError::InvalidCode)
            );
            assert_eq!(&out[..prefix_len], &[0; 5][..prefix_len]);
            assert_eq!(&out[prefix_len..], &[0xff; 5][prefix_len..]);
        }
    }

    #[test]
    fn reserved_leaf_is_an_error() {
        let mut invalid = (0..DECODE.len()).filter(|&i| DECODE[i].len == 0);
        let bits = invalid.next().unwrap() as u16;
        assert_eq!(invalid.next(), None);
        assert_eq!(
            decode_byte_at(&bits.to_le_bytes(), 0),
            Err(HuffError::InvalidCode)
        );
    }

    #[test]
    fn decode_bytes_uninit_reports_exact_bit_offsets_and_errors() {
        let plain = [0u8, 1, 42, 128, 255, 7, 13, 0, 99, 200, 17, 3];
        let mut wire = [0u8; 32];
        let end = encode_bytes_at(&mut wire, 5, &plain).unwrap();
        let encoded = &wire[..end.div_ceil(8)];
        let mut uninit = [MaybeUninit::<u8>::uninit(); 12];
        assert_eq!(decode_bytes_uninit(encoded, 5, &mut uninit), Ok(end));
        assert_eq!(decode_bytes_uninit(encoded, 5, &mut []), Ok(5));
        let mut short_dst = [MaybeUninit::<u8>::uninit(); 3];
        assert_eq!(
            decode_bytes_uninit(&[0xa0], 4, &mut short_dst),
            Err(HuffError::TruncatedInput)
        );
    }
}

#[cfg(test)]
mod span_tests {
    use super::*;

    #[test]
    fn oob_and_in_band_read_the_same_bytes_with_separate_cursor_rules() {
        let plain = [0, 1, 0, 128, 255, 3];
        let mut wire = [0; 12];
        let end = encode_bytes_at(&mut wire, 3, &plain).unwrap();
        for count in 0..=plain.len() {
            let mut decoded = [0; 6];
            let bit = decode_bytes_at(&wire[..end.div_ceil(8)], 3, &mut decoded[..count]).unwrap();
            let (next, oob_bit) = oob_end(plain.len(), 0, 3, count).unwrap();
            assert_eq!(&decoded[..count], &plain[..next]);
            assert_eq!(oob_bit, 3 + 8 * count as i32);
            assert!(bit <= end);
            assert_eq!(oob_end(count, count, oob_bit, 1), None);
        }
        assert_eq!(oob_end(3, 1, 13, 2), Some((3, 29)));
        assert_eq!(oob_end(usize::MAX, usize::MAX, 0, 1), None);
        assert_eq!(oob_end(1, 0, i32::MAX, 1), None);
    }

    #[test]
    fn byte_sink_matches_scalar_for_every_alignment_and_capacity() {
        let input = [255, 0, 42, 128, 0, 10, 11, 0];
        for at in 0..8 {
            for capacity in 1..16 {
                let mut reference = [0xa5; 16];
                let mut out = reference;
                let mut at_scalar = Ok(at);
                for byte in input {
                    at_scalar =
                        at_scalar.and_then(|n| encode_byte_at(&mut reference[..capacity], n, byte));
                }
                let result = encode_to(capacity, at, out[0], &input, |i, b| out[i] = b);
                assert_eq!(result, at_scalar);
                if result.is_ok() {
                    assert_eq!(out, reference);
                } else {
                    assert_eq!(out, [0xa5; 16]);
                }
            }
        }
    }
}
