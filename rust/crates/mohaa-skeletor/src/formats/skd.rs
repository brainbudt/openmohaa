use super::{name, read_name};
use crate::skinning::RawVertex;
use crate::{Error, Result, count, floats, int, size, take};

#[derive(Debug)]
pub struct Skd<'a> {
    pub name: &'a str,
    pub version: i32,
    /// File scale (implicit 1.0 in v5). TIKI multiplies this by 0.52.
    pub scale: f32,
    pub lod_indices: [i32; 10],
    pub bones: Vec<ModelBone<'a>>,
    pub surfaces: Vec<Surface<'a>>,
    /// SKD stores a bone index per hitbox. Frame bounds are carried by SKC.
    pub hitboxes: Vec<u32>,
    pub morph_targets: Vec<&'a str>,
}
#[derive(Debug)]
pub struct ModelBone<'a> {
    pub name: &'a str,
    pub parent: &'a str,
    pub kind: i32,
    pub base: BoneBase,
    /// Original type-specific LE payload.
    pub base_data: &'a [u8],
    pub channels: Vec<&'a str>,
    pub references: Vec<&'a str>,
}
/// Type-specific values read by LoadBoneFromBuffer2.
#[derive(Debug, Clone, Copy)]
pub enum BoneBase {
    None,
    Rotation {
        offset: [f32; 3],
    },
    IkShoulder {
        orientation: [f32; 4],
        offset: [f32; 3],
    },
    IkLimb {
        offset: [f32; 3],
    },
    AverageRotation {
        ratio: f32,
        offset: [f32; 3],
    },
    HoseRotation {
        bend_ratio: f32,
        bend_max: f32,
        spin_ratio: f32,
        offset: [f32; 3],
        subtype: i32,
    },
}
#[derive(Debug)]
pub struct Surface<'a> {
    pub name: &'a str,
    pub num_vertices: usize,
    pub vertex_bytes: &'a [u8],
    pub triangles: Vec<[u32; 3]>,
    pub collapse: Vec<u32>,
    pub collapse_index: Vec<i32>,
}
/// Bound each offset-addressed section by the following section, irrespective of disk order.
fn section<'a>(data: &'a [u8], start: usize, header: usize, offsets: &[usize]) -> Result<&'a [u8]> {
    let end = offsets
        .iter()
        .copied()
        .filter(|&o| o > start)
        .min()
        .unwrap_or(data.len());
    if start < header {
        return Err(Error("section overlaps header"));
    }
    data.get(start..end).ok_or(Error("invalid section offset"))
}
fn indices(b: &[u8], n: usize) -> Result<impl Iterator<Item = i32> + '_> {
    Ok(b.get(..size(n, 4)?)
        .ok_or(Error("truncated indices"))?
        .as_chunks::<4>()
        .0
        .iter()
        .map(|x| int(x, 0)))
}
fn bounded(index: i32, limit: usize) -> Result<u32> {
    if index < 0 || index as usize >= limit {
        return Err(Error("index outside table"));
    }
    Ok(index as u32)
}
fn bone<'a>(bytes: &mut &'a [u8]) -> Result<ModelBone<'a>> {
    let h = bytes.get(..84).ok_or(Error("truncated bone"))?;
    let b = take(bytes, count(h, 80)?)?;
    let (base, ch, refs) = (count(h, 68)?, count(h, 72)?, count(h, 76)?);
    if base < 84 || base > ch || ch > refs || refs > b.len() {
        return Err(Error("invalid bone offsets"));
    }
    let kind = int(h, 64);
    let (min_base, nch, nrefs) = match kind {
        0 => (12, 1, 0),
        1 => (0, 2, 0),
        2 => (28, 0, 0),
        3 => (12, 0, 1),
        4 => (12, 2, 1),
        5 | 10 | 11 => (40, 0, 1),
        6 => (16, 0, 2),
        7 | 9 => (0, 0, 0),
        _ => return Err(Error("unknown bone type")),
    };
    let base_data = &b[base..ch];
    if base_data.len() < min_base {
        return Err(Error("truncated bone base data"));
    }
    let base = match kind {
        0 => BoneBase::Rotation {
            offset: floats(base_data, 0),
        },
        2 => BoneBase::IkShoulder {
            orientation: floats(base_data, 0),
            offset: floats(base_data, 16),
        },
        3 | 4 => BoneBase::IkLimb {
            offset: floats(base_data, 0),
        },
        5 | 10 | 11 => BoneBase::HoseRotation {
            bend_ratio: floats::<1>(base_data, 0)[0],
            bend_max: floats::<1>(base_data, 4)[0],
            spin_ratio: floats::<1>(base_data, 8)[0],
            offset: floats(base_data, 12),
            subtype: int(base_data, 36),
        },
        6 => BoneBase::AverageRotation {
            ratio: floats::<1>(base_data, 0)[0],
            offset: floats(base_data, 4),
        },
        _ => BoneBase::None,
    };
    let mut channel_bytes = &b[ch..refs];
    let mut ref_bytes = &b[refs..];
    Ok(ModelBone {
        name: name(&h[..32])?,
        parent: name(&h[32..64])?,
        kind,
        base,
        base_data,
        channels: (0..nch)
            .map(|_| read_name(&mut channel_bytes))
            .collect::<Result<_>>()?,
        references: (0..nrefs)
            .map(|_| read_name(&mut ref_bytes))
            .collect::<Result<_>>()?,
    })
}
fn surface<'a>(bytes: &mut &'a [u8], nb: usize, nm: usize) -> Result<Surface<'a>> {
    let h = bytes.get(..100).ok_or(Error("truncated surface header"))?;
    if &h[..4] != b"SKL " {
        return Err(Error("invalid surface magic"));
    }
    let s = take(bytes, count(h, 92)?)?;
    let offs = [count(h, 80)?, count(h, 84)?, count(h, 88)?, count(h, 96)?];
    let nv = count(h, 72)?;
    let nt = count(h, 68)?;
    let sec = |i: usize| section(s, offs[i], 100, &offs);
    let tris = sec(0)?
        .get(..size(nt, 12)?)
        .ok_or(Error("truncated triangles"))?;
    let triangles = tris
        .as_chunks::<12>()
        .0
        .iter()
        .map(|t| {
            Ok([
                bounded(int(t, 0), nv)?,
                bounded(int(t, 4), nv)?,
                bounded(int(t, 8), nv)?,
            ])
        })
        .collect::<Result<_>>()?;
    let verts = sec(1)?;
    let mut tail = verts;
    for _ in 0..nv {
        let vertex = RawVertex::read(&mut tail)?;
        if vertex.weights().any(|w| w.bone as usize >= nb) {
            return Err(Error("invalid weight bone"));
        }
        if vertex.morphs().any(|m| m.index as usize >= nm) {
            return Err(Error("invalid morph index"));
        }
    }
    Ok(Surface {
        name: name(&h[4..68])?,
        num_vertices: nv,
        vertex_bytes: &verts[..verts.len() - tail.len()],
        triangles,
        collapse: indices(sec(2)?, nv)?
            .map(|v| bounded(v, nv))
            .collect::<Result<_>>()?,
        collapse_index: indices(sec(3)?, nv)?.collect(),
    })
}
pub fn parse_skd(data: &[u8]) -> Result<Skd<'_>> {
    let h = data.get(..148).ok_or(Error("truncated SKD header"))?;
    if &h[..4] != b"SKMD" {
        return Err(Error("invalid SKD magic"));
    }
    let version = int(h, 4);
    let header = match version {
        5 => 148,
        6 => 152,
        _ => return Err(Error("unsupported SKD version")),
    };
    let declared = count(h, 88)?;
    if declared < header {
        return Err(Error("invalid SKD size"));
    }
    let file = &data[..declared.min(data.len())];
    if file.len() < header {
        return Err(Error("invalid SKD size"));
    }
    let ns = count(h, 72)?;
    let nb = count(h, 76)?;
    if ns == 0 {
        return Err(Error("SKD without surfaces"));
    }
    let nbox = count(h, 132)?;
    let nm = count(h, 140)?;
    let offs = [count(h, 80)?, count(h, 84)?, count(h, 136)?, count(h, 144)?];
    let in_bounds_offs = [
        offs[0].min(file.len()),
        offs[1].min(file.len()),
        offs[2].min(file.len()),
        offs[3].min(file.len()),
    ];
    let sec = |i: usize| section(file, offs[i], header, &in_bounds_offs);
    let mut bones = Vec::new();
    let mut bone_bytes = sec(0)?;
    for _ in 0..nb {
        bones.push(bone(&mut bone_bytes)?);
    }
    let mut surfaces = Vec::new();
    let mut surface_bytes = sec(1)?;
    for _ in 0..ns {
        surfaces.push(surface(&mut surface_bytes, nb, nm)?);
    }
    let mut hitboxes = Vec::new();
    if nbox != 0
        && let Ok(box_bytes) = sec(2)
        && let Ok(iter) = indices(box_bytes, nbox)
    {
        for id in iter {
            hitboxes.push(bounded(id, nb)?);
        }
    }
    let mut morph_targets = Vec::new();
    if nm != 0 {
        let mut names = sec(3)?;
        for _ in 0..nm {
            morph_targets.push(read_name(&mut names)?);
        }
    }
    Ok(Skd {
        name: name(&h[8..72])?,
        version,
        scale: if version == 6 {
            floats::<1>(file, 148)[0]
        } else {
            1.
        },
        lod_indices: std::array::from_fn(|i| int(h, 92 + 4 * i)),
        bones,
        surfaces,
        hitboxes,
        morph_targets,
    })
}
