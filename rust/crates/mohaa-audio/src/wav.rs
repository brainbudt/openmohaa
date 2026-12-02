//! RIFF/WAVE decoder. Output samples are interleaved, signed, full-scale i32.
#[derive(Debug, PartialEq, Eq)]
pub struct Audio {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unsupported,
    Capacity,
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

pub fn decode(file: &[u8]) -> Result<Audio, Error> {
    if file.get(..4) != Some(b"RIFF") || file.get(8..12) != Some(b"WAVE") {
        return Err(Error::Invalid);
    }
    let mut riff = file[8..]
        .get(..u32le(file, 4) as usize)
        .and_then(|b| b.get(4..))
        .ok_or(Error::Invalid)?;
    let (mut fmt, mut data, mut fact) = (None, None, None);
    while !riff.is_empty() {
        if riff.len() < 8 {
            return Err(Error::Invalid);
        }
        let size = u32le(riff, 4) as usize;
        let body = riff[8..].get(..size).ok_or(Error::Invalid)?;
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
            _ => {}
        }
        let tail = &riff[8 + size..];
        riff = tail.get(size & 1..).ok_or(Error::Invalid)?;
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
    Ok(Audio {
        rate,
        channels,
        samples,
    })
}

const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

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
                let step = STEP[index[c]];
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
                predictor[c] = (predictor[c] + delta).clamp(-32768, 32767);
                let change = [-1, -1, -1, -1, 2, 4, 6, 8][usize::from(nibble & 7)];
                index[c] = (index[c] as i32 + change).clamp(0, 88) as usize;
                out.push(predictor[c] << 16);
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
    fn wave(tag: u16, bits: u16, ch: u16, align: u16, data: &[u8], fact: Option<u32>) -> Vec<u8> {
        let mut f = Vec::new();
        for n in [tag, ch] {
            f.extend(n.to_le_bytes());
        }
        f.extend(8000u32.to_le_bytes());
        f.extend((8000u32 * u32::from(align)).to_le_bytes());
        f.extend(align.to_le_bytes());
        f.extend(bits.to_le_bytes());
        if tag == 17 {
            f.extend(2u16.to_le_bytes());
            f.extend((1 + (align / ch - 4) * 2).to_le_bytes());
        }
        let mut body = b"WAVE".to_vec();
        body.extend(chunk(b"JUNK", &[1]));
        body.extend(chunk(b"fmt ", &f));
        if let Some(n) = fact {
            body.extend(chunk(b"fact", &n.to_le_bytes()));
        }
        body.extend(chunk(b"data", data));
        chunk(b"RIFF", &body)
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
            assert_eq!((a.channels, a.rate, a.samples), (2, 8000, expected));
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
    fn rejects_truncation_and_invalid_geometry() {
        let file = wave(1, 16, 1, 2, &[1, 2], None);
        for n in 0..file.len() {
            assert!(decode(&file[..n]).is_err());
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
    }
}
