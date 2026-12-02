use super::{huffman::Message, ignored_channels, name};
use crate::{Error, Result, count, floats, int, size, take};

pub type Bounds = [[f32; 3]; 2];
#[derive(Debug)]
pub struct Frame {
    pub bounds: Bounds,
    pub radius: f32,
    pub delta: [f32; 3],
    pub angle_delta: f32,
}
impl Frame {
    fn read(b: &[u8]) -> Self {
        Self {
            bounds: [floats(b, 0), floats(b, 12)],
            radius: floats::<1>(b, 24)[0],
            delta: floats(b, 28),
            angle_delta: floats::<1>(b, 40)[0],
        }
    }
}
#[derive(Debug)]
pub struct Key {
    pub frame: usize,
    pub previous: usize,
    pub value: [f32; 4],
}
#[derive(Debug)]
pub enum Keys {
    Dense(Vec<[f32; 4]>),
    Rle(Vec<Key>),
}
#[derive(Debug)]
pub struct Channel {
    pub name: String,
    pub keys: Keys,
}
#[derive(Debug)]
pub struct Skc {
    pub version: i32,
    pub flags: i32,
    pub frame_time: f32,
    pub total_delta: [f32; 3],
    pub total_angle_delta: f32,
    /// Stored only by version 14: hasDelta, hasUpper, hasMorph.
    pub features: Option<[bool; 3]>,
    pub bounds: Bounds,
    pub frames: Vec<Frame>,
    pub channels: Vec<Channel>,
}
impl Skc {
    /// DecodeRLE* uses the following key's previous-key index between stored frames.
    pub fn sample(&self, channel: usize, frame: usize) -> Option<[f32; 4]> {
        if frame >= self.frames.len() {
            return None;
        }
        match &self.channels.get(channel)?.keys {
            Keys::Dense(v) => v.get(frame).copied(),
            Keys::Rle(v) => {
                let k = v.get(v.partition_point(|k| k.frame < frame))?;
                if k.frame == frame {
                    Some(k.value)
                } else {
                    v.get(k.previous).map(|k| k.value)
                }
            }
        }
    }
}
fn dense(data: &[u8]) -> Result<Skc> {
    let h = data.get(..48).ok_or(Error("truncated SKC header"))?;
    let file = data
        .get(..count(h, 12)?)
        .filter(|b| b.len() >= 48)
        .ok_or(Error("invalid SKC size"))?;
    let n = count(h, 44)?;
    if n == 0 {
        return Err(Error("animation without frames"));
    }
    let nc = count(h, 36)?;
    let mut tail = &file[48..];
    let records = take(&mut tail, size(n, 48)?)?;
    let stride = size(nc, 16)?;
    let values = take(&mut tail, size(n, stride)?)?;
    let names_offset = count(h, 40)?;
    if names_offset < file.len() - tail.len() {
        return Err(Error("channel names overlap frames"));
    }
    let mut names = file
        .get(names_offset..)
        .ok_or(Error("invalid channel names offset"))?;
    let mut channels = Vec::new();
    for _ in 0..nc {
        channels.push(Channel {
            name: name(take(&mut names, 32)?)?.to_owned(),
            keys: Keys::Dense(Vec::with_capacity(n)),
        });
    }
    let mut frames = Vec::with_capacity(n);
    let mut bounds = [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]];
    for (i, r) in records.as_chunks::<48>().0.iter().enumerate() {
        if count(r, 44)? != 48 + records.len() + i * stride {
            return Err(Error("invalid frame channel offset"));
        }
        let frame = Frame::read(r);
        // ConvertSkelFileToGame reads the contiguous block after all frame headers.
        for (j, channel) in channels.iter_mut().enumerate() {
            if let Keys::Dense(keys) = &mut channel.keys {
                keys.push(floats(values, i * stride + j * 16));
            }
        }
        bounds[0] = std::array::from_fn(|j| bounds[0][j].min(frame.bounds[0][j]));
        bounds[1] = std::array::from_fn(|j| bounds[1][j].max(frame.bounds[1][j]));
        frames.push(frame);
    }
    Ok(Skc {
        version: 13,
        flags: int(h, 8),
        frame_time: floats::<1>(h, 16)[0],
        total_delta: floats(h, 20),
        total_angle_delta: floats::<1>(h, 32)[0],
        features: None,
        bounds,
        frames,
        channels,
    })
}
fn width(name: &str) -> usize {
    if name.ends_with(" rotFK")
        || (name.contains("Bip0") && !name.contains("Bip01") && !name.contains("Footsteps"))
        || ignored_channels::NAMES
            .iter()
            .any(|x| x.eq_ignore_ascii_case(name))
    {
        0
    } else if name.ends_with(" rot") {
        4
    } else if name.ends_with(" pos") {
        3
    } else {
        1
    }
}
fn compressed(payload: &[u8]) -> Result<Skc> {
    let mut msg = Message::new(payload);
    let nc = msg.short()?;
    let flags = i32::from_le_bytes(msg.bytes()?);
    let [frame_time] = msg.floats()?;
    let total_delta = msg.floats()?;
    let [total_angle_delta] = msg.floats()?;
    let n = usize::try_from(i32::from_le_bytes(msg.bytes()?))
        .map_err(|_| Error("negative frame count"))?;
    if n == 0 {
        return Err(Error("animation without frames"));
    }
    let features = Some(msg.bytes::<3>()?.map(|b| b != 0));
    let mut channels = Vec::new();
    for _ in 0..nc {
        let mut name = Vec::new();
        loop {
            let c = msg.byte()?;
            if c == 0 {
                break;
            }
            name.push(c);
        }
        channels.push(Channel {
            name: String::from_utf8(name).map_err(|_| Error("invalid channel name"))?,
            keys: Keys::Rle(Vec::new()),
        });
    }
    let mut frames = Vec::new();
    for _ in 0..n {
        frames.push(Frame {
            bounds: [msg.floats()?, msg.floats()?],
            radius: msg.floats::<1>()?[0],
            delta: msg.floats()?,
            angle_delta: msg.floats::<1>()?[0],
        });
    }
    let bounds = [msg.floats()?, msg.floats()?];
    for ch in &mut channels {
        let num = msg.short()?;
        let components = width(&ch.name);
        if components == 0 {
            continue;
        }
        let mut keys = Vec::<Key>::new();
        for i in 0..num {
            let frame = msg.short()?;
            let previous = msg.short()?;
            if frame >= n
                || keys.last().is_some_and(|k| k.frame >= frame)
                || previous > i
                || (i > 0 && previous == i)
            {
                return Err(Error("invalid RLE key"));
            }
            let mut value = [0.; 4];
            for x in &mut value[..components] {
                *x = msg.floats::<1>()?[0];
            }
            keys.push(Key {
                frame,
                previous,
                value,
            });
        }
        if !keys.is_empty() && (keys[0].frame != 0 || keys.last().unwrap().frame != n - 1) {
            return Err(Error("incomplete RLE frame range"));
        }
        ch.keys = Keys::Rle(keys);
    }
    Ok(Skc {
        version: 14,
        flags,
        frame_time,
        total_delta,
        total_angle_delta,
        features,
        bounds,
        frames,
        channels,
    })
}
pub fn parse_skc(data: &[u8]) -> Result<Skc> {
    let h = data.get(..8).ok_or(Error("truncated SKC header"))?;
    if &h[..4] != b"SKAN" {
        return Err(Error("invalid SKC magic"));
    }
    match int(h, 4) {
        13 => dense(data),
        14 => compressed(&data[8..]),
        _ => Err(Error("unsupported SKC version")),
    }
}
