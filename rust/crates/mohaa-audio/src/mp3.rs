use hashbrown::HashMap;

#[repr(C)]
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    pub rate: i32,
    pub channels: i32,
    pub width: i32,
    pub samples: i32,
    pub size: i32,
    pub dataofs: i32,     // Offset in decoded PCM.
    pub audio_start: i32, // Offset past ID3 in the encoded file.
}

impl Metadata {
    fn valid(self, len: i32) -> bool {
        matches!(
            self.rate,
            8000 | 11025 | 12000 | 16000 | 22050 | 24000 | 32000 | 44100 | 48000
        ) && matches!(self.channels, 1 | 2)
            && self.width == 2
            && self.samples > 0
            && self.samples.checked_mul(self.channels * 2) == Some(self.size)
            && self.dataofs == 0
            && (0..len).contains(&self.audio_start)
    }
}

#[derive(Default)]
pub struct Cache(HashMap<Box<[u8]>, (i32, u64, Metadata)>);

impl Cache {
    pub fn get(&self, path: &[u8], len: i32, fingerprint: u64) -> Option<Metadata> {
        self.0
            .get(path)
            .filter(|(n, hash, _)| *n == len && *hash == fingerprint)
            .map(|(_, _, m)| *m)
    }

    pub fn store(&mut self, path: &[u8], len: i32, fingerprint: u64, meta: Metadata) -> bool {
        if path.is_empty() || !meta.valid(len) {
            return false;
        }
        self.0.insert(path.into(), (len, fingerprint, meta));
        true
    }
}

struct Frame {
    layer: u8,
    bytes: usize,
    samples: i32,
    rate: i32,
    channels: i32,
}

fn frame([sync, flags, format, mode]: [u8; 4]) -> Option<Frame> {
    if sync != 0xff || flags & 0xe0 != 0xe0 {
        return None;
    }
    let version = (flags >> 3) & 3;
    let layer = 4 - ((flags >> 1) & 3);
    let divisor = match version {
        3 => 1,
        2 => 2,
        0 => 4,
        _ => return None,
    };
    let rate = [44100, 48000, 32000].get(((format >> 2) & 3) as usize)? / divisor;
    // Indices 0 (free format) and 15 require fallback or are invalid.
    let rates = match (version, layer) {
        (3, 1) => [
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        (3, 2) => [
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        (3, 3) => [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        (_, 1) => [
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        (_, 2 | 3) => [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        _ => return None,
    };
    let bitrate = rates.get((format >> 4).checked_sub(1)? as usize)? * 1000;
    let pad = i32::from((format >> 1) & 1);
    let (bytes, samples) = match (version, layer) {
        (_, 1) => ((12 * bitrate / rate + pad) * 4, 384),
        (0 | 2, 3) => (72 * bitrate / rate + pad, 576),
        _ => (144 * bitrate / rate + pad, 1152),
    };
    Some(Frame {
        layer,
        bytes: bytes as usize,
        samples,
        rate,
        channels: if mode >> 6 == 3 { 1 } else { 2 },
    })
}

fn tag_size(header: &[u8; 10]) -> Option<i32> {
    if !(2..=4).contains(&header[3]) || header[4] == 0xff {
        return None;
    }
    let mut size = 0;
    for &b in &header[6..10] {
        if b >= 128 {
            return None;
        }
        size = size * 128 + i32::from(b);
    }
    let footer = header[3] == 4 && header[5] & 0x10 != 0;
    Some(10 + size + if footer { 10 } else { 0 })
}

// The VFS can exit a read via Com_Error/longjmp. Keep reads on the C side
// and carry only a partial header and the next header offset across blocks.
#[derive(Default)]
#[repr(C)]
pub struct Scanner {
    pub meta: Metadata,
    next: i32,
    header: [u8; 10],
}

impl Scanner {
    pub fn block(&mut self, bytes: &[u8], start: i32, len: i32) -> Option<()> {
        let end = start.checked_add(i32::try_from(bytes.len()).ok()?)?;
        if start < 0 || end > len || self.next < 0 {
            return None;
        }
        while self.next < end {
            let pos = self.next.max(start);
            let prefix = (pos - self.next) as usize;
            let filled = ((end - self.next) as usize).min(self.header.len());
            let n = filled.checked_sub(prefix)?;
            let i = (pos - start) as usize;
            self.header[prefix..filled].copy_from_slice(&bytes[i..i + n]);
            if filled < self.header.len() {
                break;
            }
            if self.next == 0 && &self.header[..3] == b"ID3" {
                self.next = tag_size(&self.header)?;
                if self.next > len {
                    return None;
                }
                self.meta.audio_start = self.next;
                continue;
            }
            if len - self.next == 128 && &self.header[..3] == b"TAG" {
                self.next = len;
                break;
            }

            let f = frame(self.header[..4].try_into().ok()?)?;
            self.next = self.next.checked_add(f.bytes as i32)?;
            if self.next > len {
                return None;
            }
            // The decoder requires eight real lookahead bytes at EOF.
            if len - self.next < 8 {
                self.next = len;
                break;
            }
            if f.layer != 3
                || (self.meta.samples != 0
                    && (self.meta.rate != f.rate || self.meta.channels != f.channels))
            {
                return None;
            }

            self.meta.rate = f.rate;
            self.meta.channels = f.channels;
            self.meta.width = 2;
            self.meta.samples = self.meta.samples.checked_add(f.samples)?;
        }
        if end == len {
            self.meta.size = self
                .meta
                .samples
                .checked_mul(self.meta.channels * self.meta.width)?;
            if self.next != len || !self.meta.valid(len) {
                return None;
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_versions_layers_and_padding() {
        for (flags, bytes, samples, rate) in [
            (0xff, 316, 384, 44100),
            (0xfd, 523, 1152, 44100),
            (0xfb, 418, 1152, 44100),
            (0xf7, 316, 384, 22050),
            (0xf5, 523, 1152, 22050),
            (0xf3, 262, 576, 22050),
            (0xe7, 628, 384, 11025),
            (0xe5, 1045, 1152, 11025),
            (0xe3, 523, 576, 11025),
        ] {
            let f = frame([0xff, flags, 0x92, 0xc0]).unwrap();
            assert_eq!(
                (f.bytes, f.samples, f.rate, f.channels),
                (bytes, samples, rate, 1)
            );
        }
        for h in [
            [0, 0xfb, 0x90, 0],
            [0xff, 0xeb, 0x90, 0],
            [0xff, 0xf9, 0x90, 0],
            [0xff, 0xfb, 0, 0],
            [0xff, 0xfb, 0xf0, 0],
            [0xff, 0xfb, 0x9c, 0],
        ] {
            assert!(frame(h).is_none());
        }
    }

    fn encoded(header: [u8; 4]) -> Vec<u8> {
        let mut v = header.to_vec();
        v.resize(frame(header).unwrap().bytes, 0);
        v
    }
    fn info(bytes: &[u8]) -> Option<Metadata> {
        let mut state = Scanner::default();
        let mut off = 0;
        for chunk in bytes.chunks(13) {
            state.block(chunk, off, bytes.len() as i32)?;
            off += chunk.len() as i32;
        }
        Some(state.meta)
    }

    #[test]
    fn tagged_vbr_and_decoder_eof() {
        let mut bytes = b"ID3\x04\x00\x10\x00\x00\x01\x01".to_vec();
        bytes.resize(149, 0); // 10 header, 129 payload, 10 footer
        bytes.extend(encoded([0xff, 0xfb, 0x90, 0]));
        bytes.extend(encoded([0xff, 0xfb, 0xb2, 0]));
        assert_eq!(info(&bytes).unwrap().samples, 1152);
        bytes.extend(b"TAG");
        bytes.resize(bytes.len() + 125, 0);
        let m = info(&bytes).unwrap();
        assert_eq!(
            (m.audio_start, m.samples, m.size, m.dataofs),
            (149, 2304, 9216, 0)
        );
        bytes[9] = 128;
        assert!(info(&bytes).is_none());
    }

    #[test]
    fn rejects_format_changes_and_incomplete_input() {
        let mut bytes = encoded([0xff, 0xfb, 0x90, 0]);
        bytes.extend(encoded([0xff, 0xfb, 0x90, 0xc0]));
        bytes.extend([0; 8]);
        assert!(info(&bytes).is_none());
        assert!(info(&bytes[..420]).is_none());
        assert!(info(b"ID3\x04").is_none());
        assert!(info(&encoded([0xff, 0xfb, 0x90, 0])).is_none());
    }

    #[test]
    fn cache_requires_exact_path_length_and_consistent_pcm() {
        let meta = Metadata {
            rate: 44100,
            channels: 2,
            width: 2,
            samples: 1152,
            size: 4608,
            ..Metadata::default()
        };
        let mut c = Cache::default();
        assert!(c.store(b"song.mp3", 830, 1, meta));
        assert_eq!(c.get(b"song.mp3", 830, 1), Some(meta));
        assert_eq!(c.get(b"song.mp3", 830, 2), None);
        assert_eq!(c.get(b"song.mp3", 831, 1), None);
        assert_eq!(c.get(b"other.mp3", 830, 1), None);
        assert!(!c.store(b"song.mp3", 831, 1, Metadata { size: 7, ..meta }));
        assert!(c.store(b"song.mp3", 831, 1, meta));
        assert_eq!(c.get(b"song.mp3", 830, 1), None);
    }
}
