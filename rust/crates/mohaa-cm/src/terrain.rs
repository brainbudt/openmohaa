use crate::{FacetMesh, Vec3};
use std::sync::OnceLock;

type Vertex = [usize; 2];

/// Each terminal bintree node covers two triangles. Its two high bits remove
/// those triangles independently. The two root orientations use opposite diagonals.
fn mark_holes(
    enabled: &mut [[[bool; 2]; 8]; 8],
    flags: &[u8],
    node: usize,
    a: Vertex,
    b: Vertex,
    c: Vertex,
) {
    let middle = [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2];
    if node < 32 {
        mark_holes(enabled, flags, node * 2, b, c, middle);
        mark_holes(enabled, flags, node * 2 + 1, c, a, middle);
        return;
    }
    let index = (node - 1) * 2;
    let mask = u16::from_le_bytes([flags[index], flags[index + 1]]);
    for (tip, bit) in [(b, 0x2000), (a, 0x1000)] {
        let x = tip[0].min(c[0]).min(middle[0]);
        let y = tip[1].min(c[1]).min(middle[1]);
        let first_corner = [x + ((x + y) & 1), y + 1];
        let tri = usize::from(![tip, c, middle].contains(&first_corner));
        enabled[y][x][tri] = mask & bit == 0;
    }
}

pub(crate) struct Terrain {
    pub shader: usize,
    origin: Vec3,
    heights: [u8; 81],
    enabled: [[[bool; 2]; 8]; 8],
    flipped: bool,
    mesh: OnceLock<FacetMesh>,
}

impl Terrain {
    pub fn decode(row: &[u8], shader: usize) -> Self {
        let mut enabled = [[[true; 2]; 8]; 8];
        let [a, b, c, d] = [[0, 0], [8, 0], [8, 8], [0, 8]];
        let roots = if row[0] & 0x80 != 0 {
            [[b, d, c], [d, b, a]]
        } else {
            [[c, a, d], [a, c, b]]
        };
        for (tree, [a, b, c]) in roots.into_iter().enumerate() {
            mark_holes(&mut enabled, &row[52 + tree * 126..], 1, a, b, c);
        }
        Self {
            shader,
            origin: [
                f32::from(row[36] as i8) * 64.,
                f32::from(row[37] as i8) * 64.,
                f32::from(i16::from_le_bytes([row[38], row[39]])),
            ],
            heights: row[304..385].try_into().unwrap(),
            enabled,
            flipped: row[0] & 0x40 != 0,
            mesh: OnceLock::new(),
        }
    }
    pub fn mesh_for(&self, start: Vec3, end: Vec3, half: Vec3) -> Option<&FacetMesh> {
        if (0..2).any(|i| {
            start[i].max(end[i]) + half[i] < self.origin[i]
                || start[i].min(end[i]) - half[i] > self.origin[i] + 512.
        }) {
            return None;
        }
        Some(self.mesh.get_or_init(|| {
            let mut mesh = FacetMesh::new(true);
            let vertex = |x: usize, y: usize| {
                [
                    self.origin[0] + 64. * x as f32,
                    self.origin[1] + 64. * y as f32,
                    self.origin[2] + 2. * f32::from(self.heights[9 * y + x]),
                ]
            };
            for y in 0..8 {
                for x in 0..8 {
                    mesh.add_terrain_quad(
                        [
                            vertex(x, y),
                            vertex(x + 1, y),
                            vertex(x + 1, y + 1),
                            vertex(x, y + 1),
                        ],
                        (x + y) % 2 != 0,
                        self.enabled[y][x],
                        self.flipped,
                    );
                }
            }
            mesh
        }))
    }
}
