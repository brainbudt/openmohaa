//! MOHAA sky surfaces, in Quake world coordinates (+X forward, +Y left, +Z up).
//! Collect Sky faces during PVS traversal, before discarding empty index ranges.
//! Draw the selected box with clamped samplers, a white lightmap and no dynamic
//! lights. A portal without a secondary view can use the farplane clear color.

use crate::world::{Matrix, V3, Vertex};

pub const SURF_SKY: u32 = 0x4;
pub const SURF_NODRAW: u32 = 0x80;
pub const SURF_HINT: u32 = 0x4000_0000;
// Retail MOHAA has no on-disk SURF_SKIP. The Q3 tool's 0x200 is MOHAA ALPHASHADOW.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cull {
    #[default]
    Front,
    Back,
    TwoSided,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceKind {
    OpaqueCandidate,
    Sky,
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SkyParms {
    pub farbox: Option<String>,
    pub cloud_height: f32,
    pub nearbox: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkyShader {
    pub parms: Option<SkyParms>,
    pub portal_sky: bool,
    pub cull: Cull,
    pub(crate) surface_flags: u32,
}

impl SkyShader {
    /// Zero-allocation byte-slice equivalent of `parse_directive` for the shader lexer.
    pub fn parse_directive_bytes(&mut self, keyword: &[u8], args: &[&[u8]]) -> usize {
        let arg = |i: usize| {
            args.get(i)
                .copied()
                .filter(|s| !matches!(*s, b"" | b"{" | b"}" | b"\n"))
        };
        if keyword.eq_ignore_ascii_case(b"portalsky") {
            self.portal_sky = true;
            return 0;
        }
        let Some(first) = arg(0) else { return 0 };
        if keyword.eq_ignore_ascii_case(b"skyparms") {
            let (Some(height), Some(nearbox)) = (arg(1), arg(2)) else {
                return 0;
            };
            let box_name =
                |b: &[u8]| (b != b"-").then(|| String::from_utf8_lossy(b).replace('\\', "/"));
            self.parms = Some(SkyParms {
                farbox: box_name(first),
                cloud_height: std::str::from_utf8(height)
                    .ok()
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|n| n.is_finite() && *n > 0.)
                    .unwrap_or(512.),
                nearbox: box_name(nearbox),
            });
            return 3;
        }
        if keyword.eq_ignore_ascii_case(b"surfaceparm") {
            self.surface_flags |= if first.eq_ignore_ascii_case(b"sky") {
                SURF_SKY
            } else if first.eq_ignore_ascii_case(b"hint") {
                SURF_HINT
            } else if first.eq_ignore_ascii_case(b"nodraw") || first.eq_ignore_ascii_case(b"skip") {
                SURF_NODRAW
            } else {
                return 0;
            };
            return 1;
        }
        if keyword.eq_ignore_ascii_case(b"cull") {
            self.cull = if first.eq_ignore_ascii_case(b"disable")
                || first.eq_ignore_ascii_case(b"none")
                || first.eq_ignore_ascii_case(b"twosided")
            {
                Cull::TwoSided
            } else if first.eq_ignore_ascii_case(b"back")
                || first.eq_ignore_ascii_case(b"backside")
                || first.eq_ignore_ascii_case(b"backsided")
            {
                Cull::Back
            } else {
                return 0;
            };
            return 1;
        }
        0
    }

    /// Call for top-level material directives, passing the remaining tokens
    /// from assets' line-preserving lexer. Returns the number of arguments used.
    #[allow(dead_code)]
    pub fn parse_directive(&mut self, keyword: &str, args: &[impl AsRef<str>]) -> usize {
        let arg = |i: usize| {
            args.get(i)
                .map(AsRef::as_ref)
                .filter(|s| !matches!(*s, "" | "{" | "}" | "\n"))
        };
        if keyword.eq_ignore_ascii_case("portalsky") {
            self.portal_sky = true;
            return 0;
        }
        let Some(first) = arg(0) else { return 0 };
        if keyword.eq_ignore_ascii_case("skyparms") {
            let (Some(height), Some(nearbox)) = (arg(1), arg(2)) else {
                return 0;
            };
            let box_name = |s: &str| (s != "-").then(|| s.replace('\\', "/"));
            self.parms = Some(SkyParms {
                farbox: box_name(first),
                cloud_height: height
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && *n > 0.)
                    .unwrap_or(512.),
                nearbox: box_name(nearbox),
            });
            return 3;
        }
        if keyword.eq_ignore_ascii_case("surfaceparm") {
            self.surface_flags |= match first.to_ascii_lowercase().as_str() {
                "sky" => SURF_SKY,
                "hint" => SURF_HINT,
                "nodraw" | "skip" => SURF_NODRAW,
                _ => return 0,
            };
            return 1;
        }
        if keyword.eq_ignore_ascii_case("cull") {
            self.cull = match first.to_ascii_lowercase().as_str() {
                "disable" | "none" | "twosided" => Cull::TwoSided,
                "back" | "backside" | "backsided" => Cull::Back,
                _ => return 0,
            };
            return 1;
        }
        0
    }

    /// Classify the shader of each PVS-visible face using dshader_t.surfaceFlags.
    pub fn surface_kind(&self, bsp_flags: u32) -> SurfaceKind {
        let flags = bsp_flags | self.surface_flags;
        if flags & (SURF_NODRAW | SURF_HINT) != 0 {
            SurfaceKind::Hidden
        } else if flags & SURF_SKY != 0 || self.portal_sky || self.parms.is_some() {
            SurfaceKind::Sky
        } else {
            SurfaceKind::OpaqueCandidate
        }
    }
}

/// Same order as the geometry (+X, -X, +Y, -Y, +Z, -Z).
/// Hand the names to assets::decode, which tries TGA, JPG and JPEG via the VFS.
/// Keep the textures independent: retail down faces are smaller than the sides.
pub fn box_images(base: &str) -> [String; 6] {
    ["rt", "lf", "bk", "ft", "up", "dn"].map(|suffix| format!("{base}_{suffix}.tga"))
}

/// Preserve camera XY and perspective W, and put all sky fragments at NDC depth 1.
pub fn far_depth_matrix(mut view_projection: Matrix) -> Matrix {
    for column in &mut view_projection {
        column[2] = column[3];
    }
    view_projection
}

pub fn sky_depth_state(format: wgpu::TextureFormat) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: false,
        depth_compare: wgpu::CompareFunction::LessEqual,
        stencil: Default::default(),
        bias: Default::default(),
    }
}

/// Accept the whitespace-separated r_farplane_color cvar or worldspawn value.
pub fn parse_farplane_color(value: &str) -> Option<V3> {
    let mut args = value.split_ascii_whitespace();
    let mut rgb = [0.; 3];
    for v in &mut rgb {
        *v = args.next()?.parse::<f32>().ok()?;
    }
    rgb.iter().all(|v| v.is_finite() && *v >= 0.).then_some(rgb)
}

/// Clear for a missing farbox or a portal without a rendered secondary view.
/// Pass refdef.farplane_color or the active r_farplane_color override.
pub fn farplane_clear(rgb: V3) -> wgpu::Color {
    if !rgb.iter().all(|v| v.is_finite() && *v >= 0.) {
        return wgpu::Color::BLACK;
    }
    let [r, g, b] = rgb.map(|v| f64::from(v.min(1.)));
    wgpu::Color { r, g, b, a: 1. }
}

// MakeSkyVec's st_to_vec table, expressed in signed (s,t,1) coordinates.
fn direction(face: usize, s: f32, t: f32) -> V3 {
    match face {
        0 => [1., -s, t],
        1 => [-1., s, t],
        2 => [s, 1., t],
        3 => [-s, -1., t],
        4 => [-t, -s, 1.],
        5 => [t, -s, -1.],
        _ => unreachable!(),
    }
}

fn vertex(vieworg: V3, dir: V3, uv: [f32; 2]) -> Vertex {
    // With z_clip = w_clip only the direction matters.
    Vertex {
        xyz: std::array::from_fn(|i| vieworg[i] + 1024. * dir[i]),
        uv,
        lm: [0.; 2],
        color: [255; 4],
    }
}

/// Four vertices per face in box_images order. Use SKY_INDICES per face with
/// its corresponding base vertex, or offset the indices when batching.
pub fn skybox(vieworg: V3) -> [[Vertex; 4]; 6] {
    std::array::from_fn(|face| {
        [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)].map(|(s, t)| {
            vertex(
                vieworg,
                direction(face, s, t),
                [(s + 1.) * 0.5, (1. - t) * 0.5],
            )
        })
    })
}

/// GL1 R_InitSkyTexCoords intersects each ray with a cloud sphere of radius
/// 4096 + height centered 4096 units below the viewpoint.
fn cloud_uv(dir: V3, height: f32) -> [f32; 2] {
    let [x, y, z] = dir.map(f64::from);
    let r = 4096.;
    let h = f64::from(height);
    let a = x * x + y * y + z * z;
    let b = z * r;
    let c = h * (2. * r + h);
    let root = (b * b + a * c).sqrt();
    let p = if b >= 0. {
        c / (root + b)
    } else {
        (root - b) / a
    };
    [x, y].map(|v| (v * p / (r + h)).clamp(-1., 1.).acos() as f32)
}

/// One mesh for the material's cloud stages. GL1 uses an 8x8 grid per face,
/// omits the bottom and lets each stage apply its own texture transforms.
pub fn cloud_layer(vieworg: V3, parms: &SkyParms) -> (Vec<Vertex>, Vec<u32>) {
    const N: u32 = 8;
    let mut vertices = Vec::with_capacity(5 * 81);
    let mut indices = Vec::with_capacity(5 * 64 * 6);
    for face in 0..5 {
        let start = vertices.len() as u32;
        for row in 0..=N {
            for col in 0..=N {
                let coord = |v| 2. * v as f32 / N as f32 - 1.;
                let dir = direction(face, coord(col), coord(row));
                vertices.push(vertex(vieworg, dir, cloud_uv(dir, parms.cloud_height)));
                if row < N && col < N {
                    let i = start + row * (N + 1) + col;
                    // Same cell diagonal as FillCloudySkySide.
                    indices.extend([i, i + 1, i + N + 1, i + N + 1, i + 1, i + N + 2]);
                }
            }
        }
    }
    (vertices, indices)
}

/// Alias matching cloud-layer callers that refer to `CloudParms`.
#[allow(dead_code)]
pub type CloudParms = SkyParms;

/// Static origin-centered skybox mesh (`vieworg = [0.; 3]`), computed once at map load.
/// Contains 24 vertices (4 per face in `box_images` order) and 36 indices (`face * 6..face * 6 + 6`).
/// Draw with a per-frame translation matrix by `rd.vieworg`.
#[allow(dead_code)]
pub fn static_skybox() -> (Vec<Vertex>, Vec<u32>) {
    let faces = skybox([0.; 3]);
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (face, quad) in faces.into_iter().enumerate() {
        let base = (face as u32) * 4;
        vertices.extend_from_slice(&quad);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (vertices, indices)
}

/// Static origin-centered cloud hemisphere mesh (`vieworg = [0.; 3]`), computed once at map
/// load with zero per-frame `acos`/`sqrt` calls. Draw with a per-frame translation by `rd.vieworg`.
#[allow(dead_code)]
pub fn static_cloud_layer(parms: &CloudParms) -> (Vec<Vertex>, Vec<u32>) {
    cloud_layer([0.; 3], parms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directives_respect_line_boundaries_and_retail_surface_bits() {
        let mut shader = SkyShader::default();
        assert_eq!(shader.surface_kind(0x200), SurfaceKind::OpaqueCandidate);
        assert_eq!(shader.surface_kind(SURF_HINT), SurfaceKind::Hidden);
        assert_eq!(shader.surface_kind(SURF_NODRAW), SurfaceKind::Hidden);
        assert_eq!(shader.surface_kind(SURF_SKY), SurfaceKind::Sky);
        assert_eq!(shader.parse_directive("skyparms", &["-", "\n", "x"]), 0);
        assert!(shader.parms.is_none());
        assert_eq!(
            shader.parse_directive("SkYpArMs", &["env/test", "-", "-"]),
            3
        );
        let p = shader.parms.as_ref().unwrap();
        assert_eq!(p.farbox.as_deref(), Some("env/test"));
        assert_eq!(p.nearbox, None);
        assert_eq!(p.cloud_height, 512.);
        assert_eq!(shader.surface_kind(0), SurfaceKind::Sky);
        for mode in ["NONE", "disable", "twosided"] {
            shader.parse_directive("cull", &["backsided"]);
            assert_eq!(shader.cull, Cull::Back);
            shader.parse_directive("CULL", &[mode]);
            assert_eq!(shader.cull, Cull::TwoSided);
        }
        for (parm, kind) in [
            ("sky", SurfaceKind::Sky),
            ("hint", SurfaceKind::Hidden),
            ("skip", SurfaceKind::Hidden),
            ("nodraw", SurfaceKind::Hidden),
        ] {
            let mut material = SkyShader::default();
            material.parse_directive("surfaceParm", &[parm]);
            assert_eq!(material.surface_kind(0), kind);
        }
        let mut portal = SkyShader::default();
        portal.parse_directive("portalSky", &[] as &[String]);
        assert_eq!(portal.surface_kind(0), SurfaceKind::Sky);
        assert_eq!(parse_farplane_color(".7 .7 .55"), Some([0.7, 0.7, 0.55]));
        assert_eq!(parse_farplane_color("-1 -1 -1"), None);
        assert_eq!(farplane_clear([f32::NAN; 3]), wgpu::Color::BLACK);
    }

    #[test]
    fn face_uvs_match_gl_projection_and_cover_all_eight_corners() {
        let eye = [81., -37., 4.];
        let faces = skybox(eye);
        let names = box_images("env/sky");
        let mut corners = std::collections::BTreeMap::new();
        for (i, face) in faces.iter().enumerate() {
            for v in face {
                let [x, y, z] = std::array::from_fn(|axis| (v.xyz[axis] - eye[axis]) / 1024.);
                *corners.entry([x as i8, y as i8, z as i8]).or_insert(0) += 1;
                // AddSkyPolygon's inverse projection, independent of MakeSkyVec.
                let (normal, s, t, name) = match i {
                    0 => (x, -y, z, "rt"),
                    1 => (-x, y, z, "lf"),
                    2 => (y, x, z, "bk"),
                    3 => (-y, -x, z, "ft"),
                    4 => (z, -y, -x, "up"),
                    _ => (-z, -y, x, "dn"),
                };
                assert_eq!(normal, 1.);
                assert_eq!(names[i], format!("env/sky_{name}.tga"));
                assert_eq!(v.uv, [(1. + s) / 2., (1. - t) / 2.]);
            }
        }
        assert_eq!(corners.len(), 8);
        assert!(corners.values().all(|&n| n == 3));
        let mut matrix = [[0.; 4]; 4];
        for (i, col) in matrix.iter_mut().enumerate() {
            col[i] = 1.;
        }
        assert!(far_depth_matrix(matrix).iter().all(|c| c[2] == c[3]));
        let depth = sky_depth_state(wgpu::TextureFormat::Depth32Float);
        assert!(!depth.depth_write_enabled);
        assert_eq!(depth.depth_compare, wgpu::CompareFunction::LessEqual);
    }

    #[test]
    fn cloud_grid_is_continuous_and_has_no_lower_face() {
        let mut mat = SkyShader::default();
        mat.parse_directive("skyparms", &["-", "128", "-"]);
        let (verts, indices) = cloud_layer([0.; 3], mat.parms.as_ref().unwrap());
        assert_eq!(verts.len(), 5 * 9 * 9);
        assert_eq!(indices.len(), 5 * 8 * 8 * 6);
        assert!(indices.iter().all(|&i| (i as usize) < verts.len()));
        let mut shared = std::collections::BTreeMap::new();
        for v in verts {
            assert!(v.uv.iter().all(|a| a.is_finite()));
            if let Some(uv) = shared.insert(v.xyz.map(|x| x as i32), v.uv) {
                assert_eq!(uv, v.uv);
            }
        }
        assert_eq!(shared[&[0, 0, 1024]], [std::f32::consts::FRAC_PI_2; 2]);
        assert!(!shared.contains_key(&[0, 0, -1024]));
    }

    #[test]
    fn static_skybox_and_cloud_layer_are_origin_centered_and_match_dynamic() {
        let (sb_verts, sb_indices) = static_skybox();
        assert_eq!(sb_verts.len(), 24);
        assert_eq!(sb_indices.len(), 36);
        let eye = [123., -45., 67.];
        let dyn_faces = skybox(eye);
        for (face, quad) in dyn_faces.iter().enumerate() {
            let base = face * 4;
            for k in 0..4 {
                let sv = sb_verts[base + k];
                let dv = quad[k];
                assert_eq!(sv.uv, dv.uv);
                assert_eq!(sv.color, dv.color);
                for (axis, &e) in eye.iter().enumerate() {
                    assert_eq!(sv.xyz[axis] + e, dv.xyz[axis]);
                }
            }
            assert_eq!(
                &sb_indices[face * 6..(face + 1) * 6],
                &[
                    base as u32,
                    base as u32 + 1,
                    base as u32 + 2,
                    base as u32,
                    base as u32 + 2,
                    base as u32 + 3,
                ]
            );
        }

        let parms = CloudParms {
            farbox: None,
            cloud_height: 256.,
            nearbox: None,
        };
        let (sc_verts, sc_indices) = static_cloud_layer(&parms);
        let (dc_verts, dc_indices) = cloud_layer(eye, &parms);
        assert_eq!(sc_indices, dc_indices);
        assert_eq!(sc_verts.len(), dc_verts.len());
        for (sv, dv) in sc_verts.iter().zip(&dc_verts) {
            assert_eq!(sv.uv, dv.uv);
            assert_eq!(sv.color, dv.color);
            for (axis, &e) in eye.iter().enumerate() {
                assert_eq!(sv.xyz[axis] + e, dv.xyz[axis]);
            }
        }
    }
}
