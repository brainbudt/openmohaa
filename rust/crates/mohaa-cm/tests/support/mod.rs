use mohaa_cm::{CollisionMap, TraceResult, Vec3};
use std::{path::PathBuf, process::Command};

pub const ALLIED_ASSAULT: (&str, &str) = ("main/Pak5.pk3", "maps/DM/mohdm1.bsp");
pub const SPEARHEAD: (&str, &str) = ("mainta/pak3.pk3", "maps/t1l3.bsp");
pub const BREAKTHROUGH: (&str, &str) = ("maintt/pak1.pk3", "maps/e1l4.bsp");

pub fn extract((archive, name): (&str, &str)) -> Vec<u8> {
    let root = std::env::var_os("MOHAA_GAMEDATA").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../gamedata"),
        PathBuf::from,
    );
    let archive = root.join(archive);
    let bsp = Command::new("unzip")
        .arg("-p")
        .arg(&archive)
        .arg(name)
        .output()
        .expect("run unzip");
    assert!(
        bsp.status.success() && !bsp.stdout.is_empty(),
        "extract {} / {name}: {}",
        archive.display(),
        String::from_utf8_lossy(&bsp.stderr)
    );
    bsp.stdout
}

#[derive(Debug)]
pub struct Query {
    pub start: Vec3,
    pub end: Vec3,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub model: usize,
    pub mask: i32,
    pub capsule: bool,
}

impl Query {
    pub fn trace(&self, map: &CollisionMap) -> TraceResult {
        map.box_trace(
            self.start,
            self.end,
            self.mins,
            self.maxs,
            self.model,
            self.mask,
            self.capsule,
        )
    }

    pub fn scalar(&self, map: &CollisionMap) -> TraceResult {
        map.box_trace_scalar(
            self.start,
            self.end,
            self.mins,
            self.maxs,
            self.model,
            self.mask,
            self.capsule,
        )
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }

    fn between(&mut self, lo: f32, hi: f32) -> f32 {
        let unit = (self.next() >> 8) as f32 * (1.0 / (1 << 24) as f32);
        lo + (hi - lo) * unit
    }

    fn index(&mut self, count: usize) -> usize {
        self.next() as usize % count
    }
}

pub fn queries(map: &CollisionMap, count: usize) -> Vec<Query> {
    let mut random = Random(0xd13b_58f4_602a_7531);
    let brush_models: Vec<_> = map
        .models()
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, model)| !model.brushes.is_empty())
        .map(|(index, _)| index)
        .collect();

    (0..count)
        .map(|i| {
            let model = if i % 8 == 0 && !brush_models.is_empty() {
                brush_models[random.index(brush_models.len())]
            } else {
                0
            };
            let bounds = &map.models()[model];
            let random_point = |random: &mut Random| {
                std::array::from_fn(|axis| random.between(bounds.mins[axis], bounds.maxs[axis]))
            };
            let brush = if model == 0 {
                map.leaf_brushes()[random.index(map.leaf_brushes().len())]
            } else {
                bounds.brushes.start + random.index(bounds.brushes.len())
            };
            let [low, high] = map.brush_bounds(brush).unwrap();
            let anchored = low.iter().chain(&high).all(|value| value.is_finite());
            let start = if i % 3 != 0 && anchored {
                std::array::from_fn(|axis| random.between(low[axis] - 24.0, high[axis] + 24.0))
            } else {
                random_point(&mut random)
            };
            let end = match i % 9 {
                0 => start,
                1 | 2 if anchored => {
                    std::array::from_fn(|axis| random.between(low[axis], high[axis]))
                }
                3 => random_point(&mut random),
                4 => [start[0], start[1], start[2] - random.between(0.0, 512.0)],
                _ => start.map(|position| position + random.between(-384.0, 384.0)),
            };
            let (mins, maxs, capsule) = match i % 7 {
                0 => ([-16.0, -16.0, 0.0], [16.0, 16.0, 72.0], true),
                1 => ([-22.0, -7.0, -8.0], [14.0, 7.0, 24.0], true),
                2 => ([-16.0, -16.0, 0.0], [16.0, 16.0, 72.0], false),
                3 => ([-6.0, -8.0, -5.0], [15.0, 8.0, 7.0], false),
                _ => ([0.0; 3], [0.0; 3], false),
            };
            let mask = match i % 5 {
                0 => 1,
                1 => 0x2000,
                2 => 1 | 0x1_0000 | 0x2_0000 | 0x4_0000,
                _ => -1,
            };
            Query {
                start,
                end,
                mins,
                maxs,
                model,
                mask,
                capsule,
            }
        })
        .collect()
}
