#[repr(C)]
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Vertex {
    pub xyz: [f32; 3],
    pub uv: [f32; 2],
    pub lm: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
pub struct Patch {
    pub v_head: u16,
    pub t_head: u16,
    pub nv: i32,
    pub nt: i32,
    pub lightmap: i32,
    pub lm_scale: f32,
    pub lm_x: f32,
    pub lm_y: f32,
}
impl Patch {
    fn map_vertex(self, mut v: Vertex) -> Vertex {
        if self.lightmap != 0 {
            v.lm = [
                v.xyz[0] * self.lm_scale + self.lm_x,
                v.xyz[1] * self.lm_scale + self.lm_y,
            ];
        }
        v
    }
}

/// Static coordinates are packed once, before the terrain LOD interpolates them.
pub fn atlas_uv(uv: [f32; 2], map: i32, cols: i32, rows: i32, deluxe: bool) -> [f32; 2] {
    if map < 0 || cols <= 0 || rows <= 0 {
        return uv;
    }
    let tile = if deluxe { map / 2 } else { map };
    [
        (uv[0] + (tile % cols) as f32) / cols as f32,
        (uv[1] + (tile / cols % rows) as f32) / rows as f32,
    ]
}

#[derive(Default)]
pub struct Geometry {
    // One reusable scratch table for the entire renderer thread. A reverse
    // lookup distinguishes a slot in this patch from a previous patch.
    local: Vec<u16>,
    slots: Vec<u16>,
    pub packed: Vec<Vertex>,
    pub indices: Vec<u32>,
}

impl Geometry {
    pub fn prepare(
        &mut self,
        p: Patch,
        vertex_count: usize,
        triangle_count: usize,
        vertex: impl Fn(u16) -> (u16, Vertex),
        triangle: impl Fn(u16) -> (u16, [u16; 3], bool),
    ) -> Option<()> {
        if !(0..=65535).contains(&p.nv)
            || !(0..=65535).contains(&p.nt)
            || p.nv as usize > vertex_count.saturating_sub(1)
            || p.nt as usize > triangle_count.saturating_sub(1)
        {
            return None;
        }
        self.slots.clear();
        self.packed.clear();
        self.indices.clear();
        let mut slot = p.v_head;
        for index in 0..p.nv {
            if slot == 0 || slot as usize >= vertex_count {
                return None;
            }
            let id = slot as usize;
            if id >= self.local.len() {
                self.local.resize(id + 1, 0);
            }
            if self.slots.get(self.local[id] as usize) == Some(&slot) {
                return None;
            }
            self.local[id] = index as u16;
            self.slots.push(slot);
            let (next, v) = vertex(slot);
            self.packed.push(p.map_vertex(v));
            slot = next;
        }
        if slot != 0 {
            return None;
        }
        slot = p.t_head;
        for _ in 0..p.nt {
            if slot == 0 || slot as usize >= triangle_count {
                return None;
            }
            let (next, points, draw) = triangle(slot);
            for point in points {
                if point == 0 || point as usize >= vertex_count {
                    return None;
                }
                let index = *self.local.get(point as usize)?;
                if self.slots.get(index as usize) != Some(&point) {
                    return None;
                }
                if draw {
                    self.indices.push(u32::from(index));
                }
            }
            slot = next;
        }
        (slot == 0).then_some(())
    }
}
