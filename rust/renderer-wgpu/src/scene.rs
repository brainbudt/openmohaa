//! Scene submissions own their input. Sealed views retain their GPU resources
//! until EndFrame, including when ClearScene starts another view in the frame.
use crate::{
    IMPORTS,
    abi::*,
    assets::{self, AlphaTest, Blend, CullMode, Deform, TcGen},
    cache::{
        CachedDeformedPropInput, CachedSky, CachedStaticMeshInput, CachedStaticPropPlacement,
        CachedStaticSurface, CachedTextureInput, LooseTracker, McacheMmap, SearchDirs, TcacheMmap,
        WorldCacheBuild, WorldCacheConfig, WorldCacheKey, serialize_mcache, write_atomic_and_prune,
    },
    guard, guard_void,
    renderer::{
        DebugLine as FrameDebugLine, PrewarmedTexKey, PrewarmedTexture, Renderer, apply_picmip,
        should_skip_picmip,
    },
    rt_bvh::{self, Bvh, RtUniform},
    tiki::{
        BakedColorTable, Engine, Entity, GpuBone, GpuEntityLighting, ModelName, RawBatch,
        Registered, Registration, SkinnedMeshCache, StaticMesh, StaticMeshCache, StaticModelsOwned,
        Surface as TikiSurface, Tiki, entity_matrix, placement_matrix, transform_bounds,
    },
    with,
    world::{Bounds, Camera, MAP_BYTES, Matrix, V3, Vertex, World, dot},
    world_gpu::{
        Draw, DrawInstance, DrawSource, Layer, Light, Mesh, PropColors, RtResources, Scene,
        SkinnedMeshGpu, Uniform,
    },
};
use rayon::prelude::*;
use std::{
    array,
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ffi::c_char,
    ops::Range,
    path::PathBuf,
    ptr,
    sync::Arc,
};

thread_local! {
    static SKINNED_CACHE: RefCell<SkinnedMeshCache> = RefCell::new(SkinnedMeshCache::new());
    static TIKI_BY_PTR: RefCell<HashMap<usize, Tiki>> = RefCell::new(HashMap::new());
}

struct StaticPropPlacement {
    mesh_id: usize,
    matrix: Matrix,
    world_bounds: Bounds,
    color_offset: u32,
}

struct DeformedProp {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    bounds: Bounds,
    shader: i32,
}

pub struct Map {
    pub bsp: World,
    rt: Option<Arc<RtResources>>,
    rt_attempted: bool,
    rt_cache_source: Option<(PathBuf, [u8; 32])>,
    probe_faces: [Option<image::RgbaImage>; 6],
    rt_materials: Vec<[[f32; 4]; 2]>,
    mesh: Option<Mesh>,
    shaders: Vec<i32>,
    maps: Vec<wgpu::BindGroup>,
    static_meshes: StaticMeshCache,
    static_props: Vec<StaticPropPlacement>,
    deformed_props: Vec<DeformedProp>,
    prop_colors: Option<PropColors>,
    prop_color_cpu: Vec<u32>,
    kinds: Vec<crate::sky::SurfaceKind>,
    skies: HashMap<usize, Sky>,
    portals: Vec<bool>,
}
struct Sky {
    faces: [Option<i32>; 6],
    clouds: Option<(crate::sky::SkyParms, i32)>,
}
#[derive(Clone, Copy)]
pub struct SpriteModel {
    pub shader: i32,
    pub half_size: [f32; 2],
    pub mode: assets::SpriteGen,
}
struct Sprite {
    shader_time: f32,
    renderfx: i32,
    model: SpriteModel,
    origin: V3,
    axis: [V3; 3],
    scale: f32,
    color: [u8; 4],
}
struct Polygon {
    shader: i32,
    vertices: Vec<Vertex>,
}
struct Swipe {
    time: f32,
    life: f32,
    shader: i32,
    points: Vec<(V3, V3, f32)>,
}
struct SkinnedSubmission {
    gpu: SkinnedMeshGpu,
    passes: Vec<(Range<u32>, i32)>,
    matrix: Matrix,
    world_bounds: Bounds,
    bone_offset: u32,
    bone_count: u32,
    light_offset: u32,
    shader_rgba: [u8; 4],
    renderfx: i32,
    shader_time: f32,
}
#[derive(Default)]
pub struct Submission {
    polys: Vec<Polygon>,
    terrain_marks: crate::marks::TerrainMarks,
    swipes: Vec<Swipe>,
    active_swipe: Option<Swipe>,
    entities: Vec<usize>,
    models: Vec<(crate::tiki::Batch, i32, [u8; 4])>,
    skinned_models: Vec<SkinnedSubmission>,
    bones: Vec<GpuBone>,
    entity_lights: Vec<GpuEntityLighting>,
    sprites: Vec<Sprite>,
    lights: Vec<Light>,
    verts: usize,
}
enum SurfaceSource {
    World,
    Dynamic,
    DynamicTransformed {
        matrix: Matrix,
    },
    InlineModel {
        matrix: Matrix,
    },
    StaticProp {
        mesh: Mesh,
        instances: Vec<(Matrix, u32)>,
    },
    Skinned {
        mesh: SkinnedMeshGpu,
        matrix: Matrix,
        bone_offset: u32,
        light_offset: u32,
    },
}
struct Surface {
    bsp_shader: Option<usize>,
    shader_start: f32,
    range: Range<u32>,
    shader: i32,
    lm: Option<usize>,
    layer: Layer,
    source: SurfaceSource,
    cull_override: Option<CullMode>,
    force_polygon_offset: bool,
    blend_override: Option<Blend>,
    distance: f32,
}

fn transform_point(m: Matrix, p: V3) -> V3 {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

fn translation_matrix(delta: V3) -> Matrix {
    [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [delta[0], delta[1], delta[2], 1.],
    ]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: V3) -> Option<V3> {
    let len_sq = dot(v, v);
    if len_sq.is_finite() && len_sq > 1e-12 {
        let inv = 1. / len_sq.sqrt();
        Some([v[0] * inv, v[1] * inv, v[2] * inv])
    } else {
        None
    }
}

fn material_for(r: &Renderer, shader: i32) -> Option<crate::cache::MaterialRef<'_>> {
    let name = r.ui.texture(shader).name.to_str().ok()?;
    let key = assets::shader_key(name);
    if let Some(target) = r.shader_remaps.get(&key)
        && let Some(mat) = r.materials.get(target)
    {
        return Some(mat);
    }
    r.materials.get(&key)
}

fn has_any_deform(r: &Renderer, shader: i32) -> bool {
    r.autosprites.contains(&shader)
        || material_for(r, shader).is_some_and(|m| !m.deforms.is_empty())
}

fn has_cpu_deform(r: &Renderer, shader: i32) -> bool {
    r.autosprites.contains(&shader)
        || material_for(r, shader)
            .is_some_and(|m| m.deforms.iter().any(|d| !matches!(d, Deform::Move { .. })))
}

fn transparent_shader(r: &Renderer, shader: i32) -> bool {
    r.ui.stages
        .get(&shader)
        .and_then(|st| st.first())
        .is_some_and(|st| st.definition.blend != Blend::OPAQUE)
}

fn diffuse_group(r: &Renderer, h: i32) -> &wgpu::BindGroup {
    let tex = r.ui.texture(h);
    if h > 0
        && let Ok(name) = tex.name.to_str()
        && let Some(slot) = name
            .strip_prefix("*scratch")
            .or_else(|| name.strip_prefix("scratchImage"))
            .and_then(|s| s.parse::<i32>().ok())
        && let Some(groups) = r.ui.cinematic_groups(slot)
    {
        return &groups.world;
    }
    &tex.group.world
}

fn world_bvh(r: &Renderer, map: &Map) -> Bvh {
    let bsp = &map.bsp;
    let mut triangles = Vec::new();
    let mut props_kept = 0usize;
    let mut props_filtered = 0usize;
    let is_caster = |shader, name: &str, flags, contents| {
        let foliage = rt_bvh::is_foliage(name, flags, contents);
        let opaque =
            r.ui.stages
                .get(&shader)
                .and_then(|st| st.first())
                .is_none_or(|s| {
                    if s.definition.test == AlphaTest::None {
                        s.definition.blend == Blend::OPAQUE
                    } else {
                        foliage
                    }
                });
        (rt_bvh::casts_shadow(name, flags, contents, opaque), foliage)
    };
    for f in bsp.faces.iter().chain(&bsp.terrain) {
        let i = f.shader;
        if map.kinds[i] != crate::sky::SurfaceKind::OpaqueCandidate {
            continue;
        }
        let shader = map.shaders[i];
        let name = &bsp.shaders[i];
        let flags = bsp.shader_flags[i];
        let contents = bsp.shader_contents[i];
        let (casts, foliage) = is_caster(shader, name, flags, contents);
        if !casts {
            continue;
        }
        let albedo = r.ui.texture(shader).albedo;
        for indices in bsp.indices[f.indices.start as usize..f.indices.end as usize]
            .as_chunks::<3>()
            .0
        {
            let vertices = indices.map(|idx| &bsp.vertices[idx as usize]);
            let lighting: V3 = if let Some(lm) = f.lightmap {
                let uv = array::from_fn(|k| vertices.iter().map(|v| v.lm[k]).sum::<f32>() / 3.);
                rt_bvh::sample_lightmap_rgb(&bsp.maps, lm, uv)
            } else {
                array::from_fn(|k| {
                    vertices.iter().map(|v| f32::from(v.color[k])).sum::<f32>() / (3. * 255.)
                })
            };
            let [a, b, c] = vertices.map(|v| v.xyz);
            if let Some(tri) =
                rt_bvh::triangle(a, b, c, array::from_fn(|k| albedo[k] * lighting[k]), flags)
            {
                if foliage && !rt_bvh::prop_casts(&tri) {
                    continue;
                }
                triangles.push(tri);
            }
        }
    }
    for placement in &map.static_props {
        let Some(mesh) = map.static_meshes.get(placement.mesh_id) else {
            continue;
        };
        if mesh.vertices.is_empty() || mesh.indices.is_empty() {
            continue;
        }
        for surf in &mesh.surfaces {
            let name = r.ui.texture(surf.shader).name.to_str().unwrap_or_default();
            let (casts, _) = is_caster(surf.shader, name, 0, 0);
            if !casts {
                continue;
            }
            let albedo = r.ui.texture(surf.shader).albedo;
            let Some(surf_indices) = mesh
                .indices
                .get(surf.indices.start as usize..surf.indices.end as usize)
            else {
                continue;
            };
            for indices in surf_indices.as_chunks::<3>().0 {
                let Some(verts) = (|| {
                    Some([
                        mesh.vertices.get(indices[0] as usize)?,
                        mesh.vertices.get(indices[1] as usize)?,
                        mesh.vertices.get(indices[2] as usize)?,
                    ])
                })() else {
                    continue;
                };
                let lighting: V3 = if placement.color_offset != BakedColorTable::NONE {
                    let mut sum = [0.; 3];
                    for &idx in indices {
                        let color = map
                            .prop_color_cpu
                            .get(placement.color_offset as usize + idx as usize)
                            .copied()
                            .map(u32::to_le_bytes)
                            .unwrap_or([255; 4]);
                        for k in 0..3 {
                            sum[k] += f32::from(color[k]);
                        }
                    }
                    sum.map(|s| s / (3. * 255.))
                } else {
                    array::from_fn(|k| {
                        verts.iter().map(|v| f32::from(v.color[k])).sum::<f32>() / (3. * 255.)
                    })
                };
                let [a, b, c] = verts.map(|v| transform_point(placement.matrix, v.xyz));
                if let Some(tri) =
                    rt_bvh::triangle(a, b, c, array::from_fn(|k| albedo[k] * lighting[k]), 0)
                {
                    if !rt_bvh::prop_casts(&tri) {
                        props_filtered += 1;
                        continue;
                    }
                    props_kept += 1;
                    triangles.push(tri);
                }
            }
        }
    }
    crate::log(&format!(
        "wgpu rt casters: {} BSP/terrain, {props_kept} static prop, {props_filtered} small prop triangles filtered\n",
        triangles.len() - props_kept
    ));
    Bvh::build(triangles)
}

fn ensure_map_rt(r: &mut Renderer) {
    let needs_build = r.map.as_ref().is_some_and(|m| !m.rt_attempted);
    if !needs_build {
        return;
    }
    // If the map was warm-loaded with r_wgpu_rt == 0, lazily reload the CPU RT geometry
    // and lightmaps from .mcache so toggling r_wgpu_rt 1 at runtime works seamlessly.
    if let Some(map) = r.map.as_mut()
        && map.bsp.maps.is_empty()
        && let Some((ref cache_path, config_hash)) = map.rt_cache_source
        && let Some(supp) = crate::cache::load_rt_supplement(cache_path, config_hash)
    {
        map.bsp.maps = supp.lightmaps_rgb;
        map.probe_faces = supp.probe_faces;
        map.prop_color_cpu = supp.prop_color_cpu;
        for (mesh, (vs, idxs)) in map
            .static_meshes
            .meshes_mut()
            .iter_mut()
            .zip(supp.static_mesh_cpu)
        {
            mesh.vertices = vs;
            mesh.indices = idxs;
        }
    }
    let (bvh, sky_env, elapsed_ms) = {
        let map = r.map.as_ref().unwrap();
        let start = std::time::Instant::now();
        let sky_env = rt_bvh::build_sky_environment(
            map.bsp.lighting.sun(),
            &map.probe_faces.each_ref().map(Option::as_ref),
            map.bsp.lighting.fog_color,
        );
        let bvh = world_bvh(r, map);
        (bvh, sky_env, start.elapsed().as_secs_f64() * 1000.)
    };
    crate::log(&format!(
        "wgpu rt: {} tris, {} BVH nodes in {:.1} ms\n",
        bvh.real_tris,
        if bvh.is_empty() { 0 } else { bvh.nodes.len() },
        elapsed_ms
    ));
    let rt = {
        let gpu = &r.ui.gpu;
        match RtResources::new(&gpu.device, &gpu.queue, &gpu.world.rt_layout, bvh, sky_env) {
            Ok(rt) => Some(Arc::new(rt)),
            Err(error) => {
                crate::log(&format!("wgpu rt disabled for this map: {error}\n"));
                None
            }
        }
    };
    if let Some(map) = r.map.as_mut() {
        map.rt_attempted = true;
        map.rt = rt;
        map.bsp.maps = Vec::new();
        map.probe_faces = Default::default();
        map.prop_color_cpu = Vec::new();
        map.static_meshes.drop_cpu_geometry();
    }
}

fn is_builtin_white(path: &str) -> bool {
    path.eq_ignore_ascii_case("*white")
        || path.eq_ignore_ascii_case("$whiteimage")
        || path.eq_ignore_ascii_case("white")
}

/// Collect every `(orig_path, path_lower, do_picmip, mipmaps, clamp)` image request
/// that registering `shader_name` will perform, mirroring `Renderer::refresh_with`.
fn collect_shader_image_requests(
    r: &Renderer,
    shader_name: &str,
    out_variants: &mut HashSet<(String, bool, bool)>,
    out_clamps: &mut HashSet<PrewarmedTexKey>,
    out_orig_paths: &mut HashMap<String, String>,
) {
    let mut key = assets::shader_key(shader_name);
    if r.cached_shader(shader_name).is_some() {
        return;
    }
    if let Some(target) = r.shader_remaps.get(&key)
        && *target != key
    {
        key = target.clone();
    }
    let mut record =
        |owner: &str, img_path: &str, mipmaps: bool, allow_picmip: bool, clamp: bool| {
            if is_builtin_white(img_path) {
                return;
            }
            let path_lower = img_path.to_ascii_lowercase();
            let do_picmip = allow_picmip
                && r.picmip > 0
                && !should_skip_picmip(owner, img_path, false, !mipmaps);
            out_orig_paths
                .entry(path_lower.clone())
                .or_insert_with(|| img_path.to_owned());
            out_variants.insert((path_lower.clone(), do_picmip, mipmaps));
            out_clamps.insert((path_lower, do_picmip, mipmaps, clamp));
        };

    let Some(material) = r.materials.get(&key) else {
        record(shader_name, shader_name, true, true, false);
        return;
    };
    let mipmaps = !material.no_mipmaps;
    let allow_picmip = !material.no_picmip && !material.no_mipmaps;
    let mut defs = material.stages.clone();
    defs.retain(|d| !d.frames.is_empty());
    if defs.is_empty() {
        return;
    }
    for (si, def) in defs.iter().enumerate() {
        for (fi, frame_path) in def.frames.iter().enumerate() {
            let owner = if (si, fi) == (0, 0) {
                shader_name
            } else {
                frame_path.as_str()
            };
            record(owner, frame_path, mipmaps, allow_picmip, def.clamp);
        }
    }
}

fn prewarm_tcache(r: &mut Renderer, ri: &RefImport, cache_key: &WorldCacheKey) -> usize {
    let Some(tcache) = TcacheMmap::open(&cache_key.tcache_path, cache_key.config_hash) else {
        r.start_ent_texture_recording(cache_key.tcache_path.clone(), cache_key.config_hash, ri);
        return 0;
    };
    let max_dim = r.ui.gpu.max_texture();
    let mut uploaded = 0usize;
    for entry in &tcache.textures {
        if entry.tex_w == 0
            || entry.tex_h == 0
            || entry.tex_w > max_dim
            || entry.tex_h > max_dim
            || entry.mip_count == 0
        {
            continue;
        }
        let Some(mip_bytes) = tcache.texture_mip_bytes(entry) else {
            continue;
        };
        let tex_key: PrewarmedTexKey = (
            entry.key.clone(),
            entry.picmip_applied,
            entry.mipmaps,
            entry.clamp,
        );
        if r.prewarmed_textures.contains_key(&tex_key) {
            continue;
        }
        let pic = r.ui.gpu.picture_precomputed_mips(
            entry.tex_w,
            entry.tex_h,
            entry.clamp,
            entry.mip_count,
        );
        r.ui.gpu
            .write_picture_mip_chain(&pic, mip_bytes, &entry.mip_offsets);
        r.prewarmed_textures.insert(
            tex_key,
            PrewarmedTexture {
                groups: pic.groups,
                logical_w: entry.logical_w,
                logical_h: entry.logical_h,
                albedo: entry.average_rgb,
                bytes: pic.bytes,
                claimed: false,
            },
        );
        uploaded += 1;
    }
    for missing in &tcache.missing_images {
        r.prewarmed_missing.insert(missing.clone());
    }
    uploaded
}

fn load_world_from_mcache(
    r: &mut Renderer,
    ri: &RefImport,
    path: &str,
    external: *const u8,
    mcache: McacheMmap,
    cache_key: WorldCacheKey,
    load_start: std::time::Instant,
) -> Result<(), &'static str> {
    let timing = r.timing;
    let rt_enabled = r.rt_settings().0 != 0;
    let device = r.ui.gpu.device.clone();

    let world_verts = mcache.world_vertices().ok_or("invalid mcache vertices")?;
    let world_indices = mcache.world_indices().ok_or("invalid mcache indices")?;
    let mesh = Mesh::new(&device, &world_verts, &world_indices);
    if mesh.is_none() && !world_indices.is_empty() {
        return Err("world geometry exceeds adapter limit");
    }
    let mut bsp = mcache
        .build_world(rt_enabled)
        .ok_or("invalid mcache world")?;
    if !external.is_null() && !bsp.vis.is_empty() {
        let len = bsp.vis.len();
        bsp.vis
            .copy_from_slice(unsafe { std::slice::from_raw_parts(external, len) });
    }

    // Determine exact (path_lower, do_picmip, mipmaps, clamp) GPU uploads needed from .mcache.
    let mut needed_variants: HashSet<(String, bool, bool)> = HashSet::new();
    let mut needed_clamps: HashSet<PrewarmedTexKey> = HashSet::new();
    let mut orig_paths: HashMap<String, String> = HashMap::new();

    for cmesh in &mcache.meta.static_meshes {
        for surf in &cmesh.surfaces {
            if let Some(sh) = &surf.shader_name {
                collect_shader_image_requests(
                    r,
                    sh,
                    &mut needed_variants,
                    &mut needed_clamps,
                    &mut orig_paths,
                );
            }
        }
    }
    for dp in &mcache.meta.deformed_props {
        collect_shader_image_requests(
            r,
            &dp.shader_name,
            &mut needed_variants,
            &mut needed_clamps,
            &mut orig_paths,
        );
    }
    for sky in &mcache.meta.skies {
        for fp in sky.farbox_paths.iter().flatten() {
            let lower = fp.to_ascii_lowercase();
            needed_variants.insert((lower.clone(), false, true));
            needed_clamps.insert((lower, false, true, true));
        }
        if let Some((_, sh)) = &sky.clouds {
            collect_shader_image_requests(
                r,
                sh,
                &mut needed_variants,
                &mut needed_clamps,
                &mut orig_paths,
            );
        }
    }
    for (i, name) in mcache.meta.shaders.iter().enumerate() {
        if mcache.meta.kinds[i] == crate::sky::SurfaceKind::OpaqueCandidate
            || (mcache.meta.kinds[i] == crate::sky::SurfaceKind::Sky
                && r.materials
                    .get(&assets::shader_key(name))
                    .is_some_and(|m| !m.stages.is_empty()))
        {
            collect_shader_image_requests(
                r,
                name,
                &mut needed_variants,
                &mut needed_clamps,
                &mut orig_paths,
            );
        }
    }

    // Index cached texture entries for O(1) lookup and upload straight from mmap.
    let mut tex_by_variant: HashMap<(&str, bool, bool), usize> =
        HashMap::with_capacity(mcache.meta.textures.len());
    for (idx, t) in mcache.meta.textures.iter().enumerate() {
        tex_by_variant.insert((t.key.as_str(), t.picmip_applied, t.mipmaps), idx);
    }
    let max_dim = r.ui.gpu.max_texture();
    let mut uploaded_world_textures = 0usize;
    for key in needed_clamps {
        let Some(&idx) = tex_by_variant.get(&(key.0.as_str(), key.1, key.2)) else {
            continue;
        };
        let entry = &mcache.meta.textures[idx];
        if entry.tex_w == 0
            || entry.tex_h == 0
            || entry.tex_w > max_dim
            || entry.tex_h > max_dim
            || entry.mip_count == 0
        {
            continue;
        }
        let Some(mip_bytes) = mcache.texture_mip_bytes(entry) else {
            continue;
        };
        let pic =
            r.ui.gpu
                .picture_precomputed_mips(entry.tex_w, entry.tex_h, key.3, entry.mip_count);
        r.ui.gpu
            .write_picture_mip_chain(&pic, mip_bytes, &entry.mip_offsets);
        r.prewarmed_textures.insert(
            key,
            PrewarmedTexture {
                groups: pic.groups,
                logical_w: entry.logical_w,
                logical_h: entry.logical_h,
                albedo: entry.average_rgb,
                bytes: pic.bytes,
                claimed: false,
            },
        );
        uploaded_world_textures += 1;
    }
    for missing in &mcache.meta.missing_images {
        r.prewarmed_missing.insert(missing.clone());
    }

    // Static prop meshes + placements + deformed props + baked colors directly from mmap.
    let mut static_meshes = StaticMeshCache::new();
    for cmesh in &mcache.meta.static_meshes {
        let vs = mcache
            .static_mesh_vertices(cmesh)
            .ok_or("invalid mcache prop verts")?;
        let idxs = mcache
            .static_mesh_indices(cmesh)
            .ok_or("invalid mcache prop indices")?;
        let gpu = Mesh::new(&device, &vs, &idxs);
        let surfaces: Vec<TikiSurface> = cmesh
            .surfaces
            .iter()
            .map(|s| {
                let handle = match &s.shader_name {
                    Some(name) => r.shader(ri, name),
                    None => s.override_handle,
                };
                TikiSurface {
                    indices: s.indices.clone(),
                    bounds: s.bounds,
                    shader: handle,
                }
            })
            .collect();
        static_meshes.push_prebuilt(
            cmesh.model_key.clone(),
            StaticMesh {
                gpu,
                vertices: if rt_enabled {
                    vs.into_owned()
                } else {
                    Vec::new()
                },
                indices: if rt_enabled {
                    idxs.into_owned()
                } else {
                    Vec::new()
                },
                vertex_count: cmesh.vertex_count as usize,
                bounds: cmesh.bounds,
                surfaces,
            },
        );
    }
    let prop_colors_slice = mcache.prop_colors().ok_or("invalid mcache prop colors")?;
    let prop_colors = PropColors::new(&device, &prop_colors_slice);
    let prop_color_cpu = if rt_enabled {
        prop_colors_slice.into_owned()
    } else {
        Vec::new()
    };
    let static_props: Vec<StaticPropPlacement> = mcache
        .meta
        .static_props
        .iter()
        .map(|p| StaticPropPlacement {
            mesh_id: p.mesh_id as usize,
            matrix: p.matrix,
            world_bounds: p.world_bounds,
            color_offset: p.color_offset,
        })
        .collect();
    let mut deformed_props = Vec::with_capacity(mcache.meta.deformed_props.len());
    for dp in &mcache.meta.deformed_props {
        let vs = mcache
            .deformed_prop_vertices(dp)
            .ok_or("invalid mcache deformed verts")?;
        let idxs = mcache
            .deformed_prop_indices(dp)
            .ok_or("invalid mcache deformed indices")?;
        let shader = r.shader(ri, &dp.shader_name);
        deformed_props.push(DeformedProp {
            vertices: vs.into_owned(),
            indices: idxs.into_owned(),
            bounds: dp.bounds,
            shader,
        });
    }

    // Reconstruct skies & BSP shader handles from prewarmed mmap textures.
    let mut skies = HashMap::with_capacity(mcache.meta.skies.len());
    for sky in &mcache.meta.skies {
        let mut faces = [None; 6];
        for (out, fp_opt) in faces.iter_mut().zip(&sky.farbox_paths) {
            let Some(fp) = fp_opt else { continue };
            let key: PrewarmedTexKey = (fp.to_ascii_lowercase(), false, true, true);
            if let Some(pw) = r.prewarmed_textures.get_mut(&key) {
                let bytes = if pw.claimed {
                    0
                } else {
                    pw.claimed = true;
                    pw.bytes
                };
                let groups = pw.groups.clone();
                let logical_size = (pw.logical_w, pw.logical_h);
                let albedo = pw.albedo;
                *out =
                    r.ui.store_prewarmed_group(fp, logical_size, groups, albedo, bytes, None);
            }
        }
        let clouds = sky
            .clouds
            .as_ref()
            .map(|(parms, sh_name)| (parms.clone(), r.shader(ri, sh_name)));
        skies.insert(sky.bsp_shader_idx as usize, Sky { faces, clouds });
    }
    let kinds = mcache.meta.kinds.clone();
    let portals = mcache.meta.portals.clone();
    let rt_materials = mcache.meta.rt_materials.clone();
    let shaders: Vec<i32> = bsp
        .shaders
        .iter()
        .enumerate()
        .map(|(i, name)| match kinds[i] {
            crate::sky::SurfaceKind::Hidden => 0,
            crate::sky::SurfaceKind::Sky => {
                if let Some((_, cloud_shader)) = skies.get(&i).and_then(|s| s.clouds.as_ref()) {
                    *cloud_shader
                } else if r
                    .materials
                    .get(&assets::shader_key(name))
                    .is_some_and(|m| !m.stages.is_empty())
                {
                    r.shader(ri, name)
                } else {
                    0
                }
            }
            crate::sky::SurfaceKind::OpaqueCandidate => r.shader(ri, name),
        })
        .collect();

    // Upload lightmaps straight from mmap pages (zero copy).
    let lm_count = mcache.meta.lm_count as usize;
    let mut maps = Vec::with_capacity(lm_count);
    for page in 0..lm_count {
        let rgba = mcache
            .lightmap_rgba_page(page)
            .ok_or("invalid mcache lightmap")?;
        let tex = r.ui.gpu.create_picture(128, 128, true);
        r.ui.gpu.write_picture(&tex, rgba);
        maps.push(tex.groups.world);
    }

    let probe_faces = if rt_enabled {
        mcache.extract_probe_faces()
    } else {
        Default::default()
    };

    // Unmap .mcache cleanly before pre-warming companion .tcache.
    drop(mcache);
    r.prewarmed_textures.clear();
    r.prewarmed_missing.clear();
    let ent_prewarmed = prewarm_tcache(r, ri, &cache_key);

    r.map = Some(Map {
        rt: None,
        rt_attempted: false,
        rt_cache_source: Some((cache_key.mcache_path, cache_key.config_hash)),
        probe_faces,
        rt_materials,
        static_meshes,
        static_props,
        deformed_props,
        prop_colors,
        prop_color_cpu,
        kinds,
        skies,
        portals,
        bsp,
        mesh,
        shaders,
        maps,
    });
    r.awaiting_first_3d_frame = true;

    if timing {
        let elapsed = load_start.elapsed();
        crate::emit_timing(
            "wgpu_world_cache_hit",
            elapsed,
            &format!(
                "{path} (textures={uploaded_world_textures}, lightmaps={lm_count}, ent_prewarmed={ent_prewarmed})"
            ),
        );
        crate::emit_timing("wgpu_load_world", elapsed, &format!("{path} (cache_hit=1)"));
    }
    Ok(())
}

pub extern "C" fn LoadWorld(path: *const c_char) {
    guard_void(|| {
        let path = assets::name(path);
        let ri = IMPORTS.get();
        let result = with(|r| {
            let load_start = std::time::Instant::now();
            let timing = r.timing;
            r.map = None;
            r.submission = Default::default();
            r.awaiting_first_3d_frame = false;
            r.first_3d_scene_start = None;
            r.clear_ent_texture_cache_state();
            let external = std::mem::replace(&mut r.pending_vis, ptr::null());
            let was_batching = r.ui.gpu.is_upload_batch_active();
            r.ui.gpu.begin_upload_batch();
            let outcome = (|| -> Result<(), &'static str> {
                let cache_root = crate::cache::cache_dir(&ri);
                r.cache_max_bytes = crate::cache::cache_max_bytes(&ri);
                let pak_manifest = crate::cache::cvar_string(&ri, c"fs_pak_manifest_hash");
                let max_tex = r.ui.gpu.max_texture();

                // Fast warm probe without reading/decompressing the 20-50 MB BSP when
                // fs_pak_manifest_hash is available.
                let mut precomputed_key: Option<WorldCacheKey> = None;
                if let Some(root) = &cache_root
                    && !pak_manifest.is_empty()
                    && let Some(bsp_len) = assets::file_len(&ri, &path)
                {
                    let cfg = WorldCacheConfig::from_engine(
                        &ri,
                        &path,
                        bsp_len,
                        None,
                        r.shader_db_key16,
                        r.picmip,
                        r.image_options,
                        max_tex,
                    );
                    let key = cfg.paths(root);
                    if let Some(mcache) = McacheMmap::open(&key.mcache_path, key.config_hash) {
                        return load_world_from_mcache(
                            r, &ri, &path, external, mcache, key, load_start,
                        );
                    }
                    precomputed_key = Some(key);
                }

                // Cold path: zero-copy BSP borrow via assets::with_file (eliminates 20-50 MB copy).
                let parse_start = std::time::Instant::now();
                enum BspLoadOutcome {
                    WarmHit(Box<McacheMmap>, WorldCacheKey),
                    Parsed(Box<World>, StaticModelsOwned, Option<WorldCacheKey>),
                }
                let bsp_outcome = assets::with_file(&ri, &path, |bytes| {
                    let bsp_len = bytes.len() as u64;
                    let cache_key = if let Some(existing) = precomputed_key.take() {
                        Some(existing)
                    } else if let Some(root) = &cache_root {
                        let bsp_hash = if pak_manifest.is_empty() {
                            Some(*blake3::hash(bytes).as_bytes())
                        } else {
                            None
                        };
                        let cfg = WorldCacheConfig::from_engine(
                            &ri,
                            &path,
                            bsp_len,
                            bsp_hash,
                            r.shader_db_key16,
                            r.picmip,
                            r.image_options,
                            max_tex,
                        );
                        let key = cfg.paths(root);
                        if let Some(mcache) = McacheMmap::open(&key.mcache_path, key.config_hash) {
                            return Ok(BspLoadOutcome::WarmHit(Box::new(mcache), key));
                        }
                        Some(key)
                    } else {
                        None
                    };
                    let bsp = World::parse(bytes)?;
                    let static_models = StaticModelsOwned::parse(bytes)?;
                    Ok(BspLoadOutcome::Parsed(
                        Box::new(bsp),
                        static_models,
                        cache_key,
                    ))
                })
                .ok_or("could not read BSP")??;

                let (mut bsp, static_models, cache_key) = match bsp_outcome {
                    BspLoadOutcome::WarmHit(mcache, key) => {
                        return load_world_from_mcache(
                            r, &ri, &path, external, *mcache, key, load_start,
                        );
                    }
                    BspLoadOutcome::Parsed(bsp, static_models, key) => (*bsp, static_models, key),
                };

                // CM_VisibilityPointer supplies the current map's row data, without
                // a header. The validated BSP header supplies its length.
                if !external.is_null() && !bsp.vis.is_empty() {
                    let len = bsp.vis.len();
                    bsp.vis
                        .copy_from_slice(unsafe { std::slice::from_raw_parts(external, len) });
                }
                if timing {
                    crate::emit_timing(
                        "wgpu_bsp_parse",
                        parse_start.elapsed(),
                        &format!(
                            "{} faces, {} terrain, {} shaders",
                            bsp.faces.len(),
                            bsp.terrain.len(),
                            bsp.shaders.len()
                        ),
                    );
                }

                let mut loose_tracker = cache_key
                    .as_ref()
                    .map(|_| LooseTracker::new(&SearchDirs::from_engine(&ri)));
                if let Some(tracker) = loose_tracker.as_mut() {
                    tracker.record_asset(&path);
                }

                // Step 1: Bake unique static prop TIKIs on main thread without decoding textures yet.
                let props_start = std::time::Instant::now();
                let engine = unsafe { Engine::new(&ri) };
                let mut raw_mesh_by_key: HashMap<String, Option<usize>> = HashMap::new();
                let mut raw_meshes: Vec<(String, RawBatch)> = Vec::new();
                let mut placement_mesh_ids: Vec<Option<usize>> =
                    Vec::with_capacity(static_models.placements.len());
                for p in &static_models.placements {
                    let model_str = p.model.to_string_lossy();
                    let model_key = model_str.to_ascii_lowercase();
                    if let Some(&cached_id) = raw_mesh_by_key.get(&model_key) {
                        placement_mesh_ids.push(cached_id);
                        continue;
                    }
                    if let Some(tracker) = loose_tracker.as_mut() {
                        tracker.record_asset(&model_str);
                    }
                    let built = engine
                        .register(&p.model, false)
                        .and_then(|t| engine.bake_local_raw(t).ok())
                        .map(|batch| {
                            let id = raw_meshes.len();
                            raw_meshes.push((model_key.clone(), batch));
                            id
                        });
                    if built.is_none() {
                        crate::log(&format!("wgpu static {:?}: missing static TIKI\n", p.model));
                    }
                    raw_mesh_by_key.insert(model_key, built);
                    placement_mesh_ids.push(built);
                }

                // Step 2: Classify BSP shaders & collect ALL unique image requests across
                // static props, skybox faces, and BSP shaders.
                let shaders_start = std::time::Instant::now();
                let mut kinds = Vec::with_capacity(bsp.shaders.len());
                let mut portals = Vec::with_capacity(bsp.shaders.len());
                let mut sky_has_stages = Vec::with_capacity(bsp.shaders.len());
                let mut sky_specs: Vec<(usize, crate::sky::SkyParms, bool, String)> = Vec::new();

                for (index, (name, &flags)) in bsp.shaders.iter().zip(&bsp.shader_flags).enumerate()
                {
                    let (kind, portal_sky, has_stages, sky_parms) = {
                        let mat = r.materials.get(&assets::shader_key(name));
                        let kind = mat.as_deref().map_or_else(
                            || crate::sky::SkyShader::default().surface_kind(flags),
                            |m| m.sky.surface_kind(flags),
                        );
                        let portal_sky = mat.as_deref().is_some_and(|m| m.sky.portal_sky);
                        let has_stages = mat.as_deref().is_some_and(|m| !m.stages.is_empty());
                        let sky_parms = (kind == crate::sky::SurfaceKind::Sky)
                            .then(|| mat.as_deref().and_then(|m| m.sky.parms.clone()))
                            .flatten();
                        (kind, portal_sky, has_stages, sky_parms)
                    };
                    kinds.push(kind);
                    portals.push(portal_sky);
                    sky_has_stages.push(has_stages);
                    if kind == crate::sky::SurfaceKind::Sky
                        && let Some(parms) = sky_parms
                    {
                        sky_specs.push((index, parms, has_stages, name.clone()));
                    }
                }

                let mut needed_variants: HashSet<(String, bool, bool)> = HashSet::new();
                let mut needed_clamps: HashSet<PrewarmedTexKey> = HashSet::new();
                let mut orig_paths: HashMap<String, String> = HashMap::new();

                for (_, batch) in &raw_meshes {
                    for surf in &batch.surfaces {
                        if let Some(sh) = &surf.shader_name {
                            collect_shader_image_requests(
                                r,
                                sh,
                                &mut needed_variants,
                                &mut needed_clamps,
                                &mut orig_paths,
                            );
                        }
                    }
                }
                for (_, parms, has_stages, name) in &sky_specs {
                    if let Some(base) = &parms.farbox {
                        for face_path in crate::sky::box_images(base) {
                            let lower = face_path.to_ascii_lowercase();
                            orig_paths.entry(lower.clone()).or_insert(face_path);
                            needed_variants.insert((lower.clone(), false, true));
                            needed_clamps.insert((lower, false, true, true));
                        }
                    }
                    if *has_stages {
                        collect_shader_image_requests(
                            r,
                            name,
                            &mut needed_variants,
                            &mut needed_clamps,
                            &mut orig_paths,
                        );
                    }
                }
                for (i, name) in bsp.shaders.iter().enumerate() {
                    match kinds[i] {
                        crate::sky::SurfaceKind::Hidden => {}
                        crate::sky::SurfaceKind::Sky => {
                            if sky_has_stages[i] {
                                collect_shader_image_requests(
                                    r,
                                    name,
                                    &mut needed_variants,
                                    &mut needed_clamps,
                                    &mut orig_paths,
                                );
                            }
                        }
                        crate::sky::SurfaceKind::OpaqueCandidate => {
                            collect_shader_image_requests(
                                r,
                                name,
                                &mut needed_variants,
                                &mut needed_clamps,
                                &mut orig_paths,
                            );
                        }
                    }
                }

                // Step 3: Read raw compressed image bytes once per unique path on main thread.
                let mut raw_images: Vec<(String, assets::RawImageBytes)> =
                    Vec::with_capacity(orig_paths.len());
                let mut missing_images: Vec<String> = Vec::new();
                for (lower, orig) in &orig_paths {
                    if let Some(raw) = assets::read_image_raw(&ri, orig, r.image_options) {
                        if let Some(tracker) = loose_tracker.as_mut() {
                            tracker.record_asset(&raw.qpath);
                        }
                        raw_images.push((lower.clone(), raw));
                    } else {
                        missing_images.push(lower.clone());
                    }
                }
                missing_images.sort_unstable();

                // Step 4: Decode all JPEG/TGA/DDS images in parallel across all CPU cores!
                let decoded_base: HashMap<String, image::RgbaImage> = raw_images
                    .into_par_iter()
                    .filter_map(|(lower, raw)| {
                        let img = assets::decode_raw_image(raw.bytes, raw.format)?;
                        Some((lower, img))
                    })
                    .collect();

                // Step 5: Apply r_picmip + generate full CPU alpha-weighted mip chains +
                // analyze_rgba in parallel across all CPU cores!
                let picmip = r.picmip;
                let variant_list: Vec<(String, bool, bool)> = needed_variants.into_iter().collect();
                let decoded_chains_vec: Vec<CachedTextureInput> = variant_list
                    .into_par_iter()
                    .filter_map(|(lower, do_picmip, mipmaps)| {
                        let img = decoded_base.get(&lower)?;
                        let logical_size = img.dimensions();
                        let processed;
                        let src_img = if do_picmip && picmip > 0 {
                            processed = apply_picmip(img.clone(), picmip);
                            &processed
                        } else {
                            img
                        };
                        let (tw, th) = src_img.dimensions();
                        if tw == 0 || th == 0 || tw > max_tex || th > max_tex {
                            return None;
                        }
                        let chain =
                            crate::mipgen::generate_cpu_chain(src_img.as_raw(), tw, th, mipmaps)?;
                        Some(CachedTextureInput {
                            key: lower,
                            picmip_applied: do_picmip,
                            mipmaps,
                            logical_w: logical_size.0,
                            logical_h: logical_size.1,
                            chain: Arc::new(chain),
                        })
                    })
                    .collect();

                let mut chain_index: HashMap<(&str, bool, bool), usize> =
                    HashMap::with_capacity(decoded_chains_vec.len());
                for (idx, item) in decoded_chains_vec.iter().enumerate() {
                    chain_index.insert((item.key.as_str(), item.picmip_applied, item.mipmaps), idx);
                }

                // Upload all precomputed CPU mip chains directly via queue.write_texture
                // (ZERO GPU mipgen render passes!).
                for key in needed_clamps {
                    let Some(&idx) = chain_index.get(&(key.0.as_str(), key.1, key.2)) else {
                        continue;
                    };
                    let item = &decoded_chains_vec[idx];
                    let pic = r.ui.gpu.picture_precomputed_mips(
                        item.chain.width,
                        item.chain.height,
                        key.3,
                        item.chain.mip_count,
                    );
                    r.ui.gpu.write_picture_mip_chain(
                        &pic,
                        &item.chain.data,
                        &item.chain.mip_offsets,
                    );
                    r.prewarmed_textures.insert(
                        key,
                        PrewarmedTexture {
                            groups: pic.groups,
                            logical_w: item.logical_w,
                            logical_h: item.logical_h,
                            albedo: item.chain.average_rgb,
                            bytes: pic.bytes,
                            claimed: false,
                        },
                    );
                }
                for m in &missing_images {
                    r.prewarmed_missing.insert(m.clone());
                }

                // Step 6: Finish static props — resolve shaders (0.001 ms prewarmed hits),
                // upload static meshes, and parallel-shift baked vertex colors!
                let device = r.ui.gpu.device.clone();
                let mut static_meshes = StaticMeshCache::new();
                let mut cached_mesh_inputs: Vec<CachedStaticMeshInput> =
                    Vec::with_capacity(raw_meshes.len());
                let mut mesh_surface_shader_names: Vec<Vec<Option<String>>> =
                    Vec::with_capacity(raw_meshes.len());

                for (model_key, batch) in raw_meshes {
                    let gpu = Mesh::new(&device, &batch.vertices, &batch.indices);
                    let vertex_count = batch.vertices.len();
                    let mut surfaces = Vec::with_capacity(batch.surfaces.len());
                    let mut cached_surfs = Vec::with_capacity(batch.surfaces.len());
                    let mut surf_names = Vec::with_capacity(batch.surfaces.len());
                    for s in batch.surfaces {
                        let handle = match &s.shader_name {
                            Some(sh) => r.shader(&ri, sh),
                            None => s.override_handle,
                        };
                        surfaces.push(TikiSurface {
                            indices: s.indices.clone(),
                            bounds: s.bounds,
                            shader: handle,
                        });
                        cached_surfs.push(CachedStaticSurface {
                            indices: s.indices,
                            bounds: s.bounds,
                            shader_name: s.shader_name.clone(),
                            override_handle: s.override_handle,
                        });
                        surf_names.push(s.shader_name);
                    }
                    if cache_key.is_some() {
                        cached_mesh_inputs.push(CachedStaticMeshInput {
                            model_key: model_key.clone(),
                            vertex_count: vertex_count as u32,
                            bounds: batch.bounds,
                            vertices: batch.vertices.clone(),
                            indices: batch.indices.clone(),
                            surfaces: cached_surfs,
                        });
                    }
                    mesh_surface_shader_names.push(surf_names);
                    static_meshes.push_prebuilt(
                        model_key,
                        StaticMesh {
                            gpu,
                            vertices: batch.vertices,
                            indices: batch.indices,
                            vertex_count,
                            bounds: batch.bounds,
                            surfaces,
                        },
                    );
                }

                // Prepare parallel baked color shifting for valid placements.
                let mut valid_placements: Vec<(usize, usize)> =
                    Vec::with_capacity(static_models.placements.len());
                let mut color_jobs: Vec<(Option<&[u8]>, usize)> =
                    Vec::with_capacity(static_models.placements.len());
                for (pi, mesh_opt) in placement_mesh_ids.iter().enumerate() {
                    let Some(mesh_id) = *mesh_opt else {
                        continue;
                    };
                    let Some(m) = static_meshes.get(mesh_id) else {
                        continue;
                    };
                    if m.gpu.is_none() || m.vertex_count == 0 {
                        continue;
                    }
                    valid_placements.push((pi, mesh_id));
                    color_jobs.push((
                        static_models.color_slice(&static_models.placements[pi].color_range),
                        m.vertex_count,
                    ));
                }
                let (color_table, color_offsets) =
                    BakedColorTable::build_parallel(&color_jobs, color_shift_lighting_bytes);

                let mut static_props = Vec::with_capacity(valid_placements.len());
                let mut cached_static_props = Vec::with_capacity(valid_placements.len());
                let mut deformed_props = Vec::new();
                let mut cached_deformed_props = Vec::new();
                for ((pi, mesh_id), offset_res) in valid_placements.into_iter().zip(color_offsets) {
                    let p = &static_models.placements[pi];
                    let color_offset = match offset_res {
                        Ok(offset) => offset,
                        Err(why) => {
                            crate::log(&format!("wgpu static {:?}: {why}\n", p.model));
                            continue;
                        }
                    };
                    let local_bounds = static_meshes.get(mesh_id).unwrap().bounds;
                    let matrix = placement_matrix(p.origin, p.angles, p.scale);
                    let world_bounds = transform_bounds(local_bounds, matrix);
                    if let Some(m) = static_meshes.get(mesh_id) {
                        for (si, surf) in m.surfaces.iter().enumerate() {
                            if has_cpu_deform(r, surf.shader)
                                && let Some(surf_indices) = m
                                    .indices
                                    .get(surf.indices.start as usize..surf.indices.end as usize)
                            {
                                let mut verts = Vec::with_capacity(surf_indices.len());
                                let mut idxs = Vec::with_capacity(surf_indices.len());
                                let mut remap = HashMap::new();
                                for &vi in surf_indices {
                                    let local_i = *remap.entry(vi).or_insert_with(|| {
                                        let mut v = m.vertices[vi as usize];
                                        v.xyz = transform_point(matrix, v.xyz);
                                        if color_offset != BakedColorTable::NONE
                                            && let Some(&packed) = color_table
                                                .as_slice()
                                                .get(color_offset as usize + vi as usize)
                                        {
                                            v.color = packed.to_le_bytes();
                                        }
                                        let id = verts.len() as u32;
                                        verts.push(v);
                                        id
                                    });
                                    idxs.push(local_i);
                                }
                                let bounds = Bounds::of(&verts);
                                if cache_key.is_some() {
                                    let shader_name = mesh_surface_shader_names[mesh_id][si]
                                        .clone()
                                        .unwrap_or_else(|| {
                                            r.ui.texture(surf.shader)
                                                .name
                                                .to_string_lossy()
                                                .into_owned()
                                        });
                                    cached_deformed_props.push(CachedDeformedPropInput {
                                        vertices: verts.clone(),
                                        indices: idxs.clone(),
                                        bounds,
                                        shader_name,
                                    });
                                }
                                deformed_props.push(DeformedProp {
                                    vertices: verts,
                                    indices: idxs,
                                    bounds,
                                    shader: surf.shader,
                                });
                            }
                        }
                    }
                    if cache_key.is_some() {
                        cached_static_props.push(CachedStaticPropPlacement {
                            mesh_id: mesh_id as u32,
                            matrix,
                            world_bounds,
                            color_offset,
                        });
                    }
                    static_props.push(StaticPropPlacement {
                        mesh_id,
                        matrix,
                        world_bounds,
                        color_offset,
                    });
                }
                let prop_colors = PropColors::new(&device, color_table.as_slice());
                let prop_color_cpu = color_table.colors;
                crate::log(&format!(
                    "wgpu world: {} terrain groups, {} unique static meshes, {} prop placements, {} leaf references\n",
                    bsp.terrain.len(),
                    static_meshes.meshes().len(),
                    static_props.len(),
                    static_models.references.len()
                ));
                if timing {
                    crate::emit_timing(
                        "wgpu_static_props",
                        props_start.elapsed(),
                        &format!(
                            "{} unique meshes, {} placements",
                            static_meshes.meshes().len(),
                            static_props.len()
                        ),
                    );
                }

                // Step 7: Register skybox faces & BSP shaders (hitting prewarmed GPU textures!).
                let mut skies = HashMap::new();
                let mut cached_skies = Vec::with_capacity(sky_specs.len());
                let mut probe_faces: [Option<image::RgbaImage>; 6] = Default::default();
                let mut probe_face_keys: [Option<String>; 6] = Default::default();

                for (index, parms, has_stages, name) in sky_specs {
                    let mut faces = [None; 6];
                    let mut farbox_paths: [Option<String>; 6] = Default::default();
                    let mut face_imgs: [Option<image::RgbaImage>; 6] = Default::default();
                    let mut face_keys: [Option<String>; 6] = Default::default();
                    if let Some(base) = &parms.farbox {
                        let box_paths = crate::sky::box_images(base);
                        for (fi, face_path) in box_paths.into_iter().enumerate() {
                            let lower = face_path.to_ascii_lowercase();
                            let key: PrewarmedTexKey = (lower.clone(), false, true, true);
                            if let Some(pw) = r.prewarmed_textures.get_mut(&key) {
                                let bytes = if pw.claimed {
                                    0
                                } else {
                                    pw.claimed = true;
                                    pw.bytes
                                };
                                let groups = pw.groups.clone();
                                let logical_size = (pw.logical_w, pw.logical_h);
                                let albedo = pw.albedo;
                                faces[fi] = r.ui.store_prewarmed_group(
                                    &face_path,
                                    logical_size,
                                    groups,
                                    albedo,
                                    bytes,
                                    None,
                                );
                                if faces[fi].is_some() {
                                    farbox_paths[fi] = Some(face_path);
                                    face_keys[fi] = Some(lower.clone());
                                    if let Some(img) = decoded_base.get(&lower) {
                                        face_imgs[fi] = Some(img.clone());
                                    }
                                }
                            } else if !r.prewarmed_missing.contains(&lower)
                                && let Some(img) = assets::decode(&ri, &face_path, r.image_options)
                            {
                                let (tw, th) = img.dimensions();
                                if let Some(chain) =
                                    crate::mipgen::generate_cpu_chain(img.as_raw(), tw, th, true)
                                {
                                    faces[fi] = r.ui.upload_mip_chain(
                                        &face_path,
                                        chain.width,
                                        chain.height,
                                        chain.mip_count,
                                        &chain.data,
                                        &chain.mip_offsets,
                                        true,
                                        (tw, th),
                                        chain.average_rgb,
                                        None,
                                    );
                                    if faces[fi].is_some() {
                                        farbox_paths[fi] = Some(face_path);
                                        face_keys[fi] = Some(lower);
                                        face_imgs[fi] = Some(img);
                                    }
                                }
                            }
                        }
                        if faces.iter().flatten().count() > probe_faces.iter().flatten().count() {
                            probe_faces = face_imgs;
                            probe_face_keys = face_keys;
                        }
                    }
                    let clouds = has_stages.then(|| (parms.clone(), r.shader(&ri, &name)));
                    if cache_key.is_some() {
                        cached_skies.push(CachedSky {
                            bsp_shader_idx: index as u32,
                            farbox_paths,
                            clouds: has_stages.then_some((parms, name)),
                        });
                    }
                    skies.insert(index, Sky { faces, clouds });
                }

                let mut registered_shaders = 0usize;
                let mut skipped_shaders = 0usize;
                let shaders: Vec<_> = bsp
                    .shaders
                    .iter()
                    .enumerate()
                    .map(|(i, name)| match kinds[i] {
                        crate::sky::SurfaceKind::Hidden => {
                            skipped_shaders += 1;
                            0
                        }
                        crate::sky::SurfaceKind::Sky => {
                            if let Some((_, cloud_shader)) =
                                skies.get(&i).and_then(|s| s.clouds.as_ref())
                            {
                                registered_shaders += 1;
                                *cloud_shader
                            } else if sky_has_stages[i] {
                                registered_shaders += 1;
                                r.shader(&ri, name)
                            } else {
                                skipped_shaders += 1;
                                0
                            }
                        }
                        crate::sky::SurfaceKind::OpaqueCandidate => {
                            registered_shaders += 1;
                            r.shader(&ri, name)
                        }
                    })
                    .collect();
                if timing {
                    crate::emit_timing(
                        "wgpu_bsp_shaders",
                        shaders_start.elapsed(),
                        &format!("{registered_shaders} registered, {skipped_shaders} skipped"),
                    );
                }

                // Step 8: Parallel lightmap color shift + RGB -> RGBA8 expansion + GPU upload.
                let lm_start = std::time::Instant::now();
                let lm_count = bsp.maps.len() / MAP_BYTES;
                const LM_RGBA_BYTES: usize = 128 * 128 * 4;
                let mut lm_rgba_pages = vec![255u8; lm_count * LM_RGBA_BYTES];
                if lm_count >= 2 {
                    bsp.maps
                        .par_chunks_exact_mut(MAP_BYTES)
                        .zip(lm_rgba_pages.par_chunks_exact_mut(LM_RGBA_BYTES))
                        .for_each(|(rgb, rgba)| {
                            for (dst, src) in rgba
                                .as_chunks_mut::<4>()
                                .0
                                .iter_mut()
                                .zip(rgb.as_chunks_mut::<3>().0)
                            {
                                *src = color_shift_lighting_bytes(*src);
                                dst[..3].copy_from_slice(src);
                            }
                        });
                } else {
                    for (rgb, rgba) in bsp
                        .maps
                        .as_chunks_mut::<MAP_BYTES>()
                        .0
                        .iter_mut()
                        .zip(lm_rgba_pages.as_chunks_mut::<LM_RGBA_BYTES>().0)
                    {
                        for (dst, src) in rgba
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(rgb.as_chunks_mut::<3>().0)
                        {
                            *src = color_shift_lighting_bytes(*src);
                            dst[..3].copy_from_slice(src);
                        }
                    }
                }
                let mut maps = Vec::with_capacity(lm_count);
                for page in lm_rgba_pages.as_chunks::<LM_RGBA_BYTES>().0 {
                    let tex = r.ui.gpu.create_picture(128, 128, true);
                    r.ui.gpu.write_picture(&tex, page);
                    maps.push(tex.groups.world);
                }
                if timing {
                    crate::emit_timing(
                        "wgpu_lightmaps",
                        lm_start.elapsed(),
                        &format!("{} lightmaps", maps.len()),
                    );
                }

                // Step 9: Upload world geometry.
                let upload_start = std::time::Instant::now();
                let mesh = Mesh::new(&r.ui.gpu.device, &bsp.vertices, &bsp.indices);
                if mesh.is_none() && !bsp.indices.is_empty() {
                    return Err("world geometry exceeds adapter limit");
                }
                let batched_mips = r.ui.gpu.flush_upload_batch();
                if timing {
                    crate::emit_timing(
                        "wgpu_gpu_upload",
                        upload_start.elapsed(),
                        &format!(
                            "{} verts, {} indices, {} mipgen textures",
                            bsp.vertices.len(),
                            bsp.indices.len(),
                            batched_mips
                        ),
                    );
                }

                let rt_materials: Vec<[[f32; 4]; 2]> = bsp
                    .shaders
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        [false, true].map(|opaque| {
                            rt_bvh::classify_material(
                                name,
                                bsp.shader_flags[i],
                                bsp.shader_contents[i],
                                opaque,
                                false,
                            )
                        })
                    })
                    .collect();

                // Release temporary world prewarmed map and begin recording entity/weapon
                // textures loaded between LoadWorld and EndRegistration (+ first 3D frame).
                r.prewarmed_textures.clear();
                r.prewarmed_missing.clear();

                let rt_cache_source = if let Some(key) = cache_key {
                    let (loose_dirs, loose_files) = loose_tracker
                        .as_ref()
                        .map(LooseTracker::finalize)
                        .unwrap_or_default();
                    let build = WorldCacheBuild {
                        config_hash: key.config_hash,
                        loose_dirs,
                        loose_files,
                        version: bsp.version,
                        shaders: bsp.shaders.clone(),
                        shader_flags: bsp.shader_flags.clone(),
                        shader_contents: bsp.shader_contents.clone(),
                        vertices: bsp.vertices.clone(),
                        indices: bsp.indices.clone(),
                        faces: bsp.faces.clone(),
                        terrain: bsp.terrain.clone(),
                        models: bsp.models.clone(),
                        model_bounds: bsp.model_bounds.clone(),
                        planes: bsp.planes.clone(),
                        nodes: bsp.nodes.clone(),
                        leaves: bsp.leaves.clone(),
                        marks: bsp.marks.clone(),
                        vis: bsp.vis.clone(),
                        row_bytes: bsp.row_bytes,
                        lighting: bsp.lighting.clone(),
                        grid: bsp.grid.clone(),
                        lm_count: lm_count as u32,
                        lm_rgba_pages,
                        kinds: kinds.clone(),
                        portals: portals.clone(),
                        rt_materials: rt_materials.clone(),
                        skies: cached_skies,
                        probe_face_keys,
                        static_meshes: cached_mesh_inputs,
                        static_props: cached_static_props,
                        deformed_props: cached_deformed_props,
                        prop_colors: prop_color_cpu.clone(),
                        textures: decoded_chains_vec,
                        missing_images,
                    };
                    let mcache_path = key.mcache_path.clone();
                    let max_bytes = r.cache_max_bytes;
                    r.cache_writers.spawn(move || {
                        if let Some(blob) = serialize_mcache(&build) {
                            let _ = write_atomic_and_prune(&mcache_path, &blob, max_bytes);
                        }
                    });
                    // Pre-warm .tcache if one already exists for this config, else record one.
                    let _ = prewarm_tcache(r, &ri, &key);
                    Some((key.mcache_path, key.config_hash))
                } else {
                    None
                };

                r.map = Some(Map {
                    rt: None,
                    rt_attempted: false,
                    rt_cache_source,
                    probe_faces,
                    rt_materials,
                    static_meshes,
                    static_props,
                    deformed_props,
                    prop_colors,
                    prop_color_cpu,
                    kinds,
                    skies,
                    portals,
                    bsp,
                    mesh,
                    shaders,
                    maps,
                });
                r.awaiting_first_3d_frame = true;
                if timing {
                    crate::emit_timing(
                        "wgpu_load_world",
                        load_start.elapsed(),
                        &format!("{path} (cache_hit=0)"),
                    );
                }
                Ok(())
            })();
            if !was_batching {
                r.ui.gpu.end_upload_batch();
            } else if outcome.is_err() {
                r.ui.gpu.flush_upload_batch();
            }
            Some(outcome)
        });
        if let Some(Err(error)) = result {
            crate::log(&format!("Loading {path} failed: {error}\n"));
            if let Some(drop_client) = ri.Error {
                unsafe { drop_client(1, c"wgpu: could not load BSP (see console)".as_ptr()) };
            }
        }
    });
}
pub extern "C" fn SetWorldVisData(vis: *const u8) {
    guard_void(|| with(|r| r.pending_vis = vis));
}
pub extern "C" fn MapVersion() -> i32 {
    guard(0, || with(|r| r.map.as_ref().map_or(0, |m| m.bsp.version)))
}
pub unsafe extern "C" fn inPVS(a: *const f32, b: *const f32) -> qboolean {
    guard(0, || {
        let (Some(a), Some(b)) = (unsafe { a.cast::<V3>().as_ref() }, unsafe {
            b.cast::<V3>().as_ref()
        }) else {
            return 0;
        };
        with(|r| {
            r.map
                .as_ref()
                .is_some_and(|m| m.bsp.pvs(m.bsp.cluster(*a), m.bsp.cluster(*b)))
                as qboolean
        })
    })
}
fn register(name: *const c_char, how: Registration) -> Option<Registered> {
    let name = assets::name(name);
    let ri = IMPORTS.get();
    let engine = unsafe { Engine::new(&ri) };
    with(|r| {
        let kind = ModelName::parse(&name)?;
        let other = match kind {
            ModelName::Sprite(stem) => {
                let shader = r.shader(&ri, stem);
                let model = r.sprite_model(shader)?;
                let handle = (1 << 30) | shader;
                r.sprites.insert(handle, model);
                Some(handle)
            }
            ModelName::Inline(i) => r
                .map
                .as_ref()
                .is_some_and(|m| i < m.bsp.models.len())
                .then_some(i as i32),
            ModelName::Tiki => None,
        };
        let reg = r.models.register(engine, &name, how, |_| other)?;
        if let Some(t) = r.models.tiki(reg.handle) {
            TIKI_BY_PTR.with(|map| map.borrow_mut().insert(t.as_ptr() as usize, t));
        }
        Some(reg)
    })
}
fn register_init(name: *const c_char, how: Registration) -> i32 {
    let ri = IMPORTS.get();
    let Some(reg) = register(name, how) else {
        return 0;
    };
    reg.initialize(unsafe { Engine::new(&ri) });
    reg.handle
}
pub extern "C" fn RegisterModel(name: *const c_char) -> i32 {
    guard(0, || register_init(name, Registration::Client))
}
pub extern "C" fn RegisterServerModel(name: *const c_char) -> i32 {
    guard(0, || register_init(name, Registration::Server))
}
pub extern "C" fn UnregisterServerModel(h: i32) {
    guard_void(|| {
        let ri = IMPORTS.get();
        if let Some(t) = with(|r| r.models.unregister_server(h)) {
            SKINNED_CACHE.with(|c| c.borrow_mut().remove(t));
            TIKI_BY_PTR.with(|m| m.borrow_mut().remove(&(t.as_ptr() as usize)));
            unsafe { Engine::new(&ri) }.end(t)
        }
    });
}
pub extern "C" fn FreeModels() {
    guard_void(|| {
        SKINNED_CACHE.with(|c| c.borrow_mut().clear());
        TIKI_BY_PTR.with(|m| m.borrow_mut().clear());
        let ri = IMPORTS.get();
        let models = with(|r| r.models.clear());
        for t in models {
            unsafe { Engine::new(&ri) }.end(t)
        }
    });
}
pub unsafe extern "C" fn SpawnEffectModel(
    name: *const c_char,
    pos: *mut f32,
    axis: *mut V3,
) -> i32 {
    guard(0, || {
        let ri = IMPORTS.get();
        let Some(pos) = (unsafe { pos.cast::<V3>().as_ref() }) else {
            return 0;
        };
        let Some(reg) = register(name, Registration::Effect) else {
            return 0;
        };
        reg.spawn_effect(
            unsafe { Engine::new(&ri) },
            *pos,
            unsafe { axis.cast::<[V3; 3]>().as_ref() }.copied(),
        );
        reg.handle
    })
}
pub extern "C" fn R_Model_GetHandle(h: i32) -> *mut dtiki_t {
    guard(ptr::null_mut(), || {
        with(|r| r.models.tiki(h)).map_or(ptr::null_mut(), |t| t.as_ptr())
    })
}
pub extern "C" fn ModelRadius(h: i32) -> f32 {
    guard(0., || {
        let ri = IMPORTS.get();
        with(|r| {
            if let Some(t) = r.models.tiki(h) {
                return unsafe { Engine::new(&ri) }.radius(t);
            }
            if let Some(sprite) = r.sprites.get(&h) {
                return sprite.half_size[0].max(sprite.half_size[1]);
            }
            r.map
                .as_ref()
                .and_then(|m| m.bsp.model_bounds.get(h as usize))
                .map_or(0., |b| {
                    (0..3)
                        .map(|i| b.0[i].abs().max(b.1[i].abs()).powi(2))
                        .sum::<f32>()
                        .sqrt()
                })
        })
    })
}
pub extern "C" fn GetModelName(h: i32) -> *const c_char {
    guard(c"".as_ptr(), || {
        with(|r| Some(r.models.name(h).as_ptr())).unwrap_or(c"".as_ptr())
    })
}
pub unsafe extern "C" fn ForceUpdatePose(e: *mut refEntity_t) {
    guard_void(|| {
        if let Some(e) = unsafe { e.as_ref() } {
            unsafe { Engine::new(&IMPORTS.get()).pose(Entity::from_engine(e)) };
        }
    });
}
pub unsafe extern "C" fn TIKI_Orientation(e: *mut refEntity_t, tag: i32) -> orientation_t {
    guard(crate::stubs::identity(), || unsafe {
        e.as_ref().map_or_else(crate::stubs::identity, |e| {
            Engine::new(&IMPORTS.get()).orientation(Entity::from_engine(e), tag)
        })
    })
}
pub unsafe extern "C" fn TIKI_IsOnGround(
    e: *mut refEntity_t,
    tag: i32,
    threshold: f32,
) -> qboolean {
    guard(0, || unsafe {
        e.as_ref()
            .is_some_and(|e| {
                Engine::new(&IMPORTS.get()).on_ground(Entity::from_engine(e), tag, threshold)
            })
            .into()
    })
}
pub unsafe extern "C" fn AddRefSpriteToScene(ent: *const refEntity_t) {
    guard_void(|| {
        let Some(e) = (unsafe { ent.as_ref() }) else {
            return;
        };
        with(|r| {
            if r.submission.sprites.len() >= MAX_SPRITES as usize
                || e.renderfx & (RF_SKYENTITY | RF_SHADOW_PLANE) as i32 != 0
            {
                return;
            }
            let Some(mut model) = r
                .sprites
                .get(&e.hModel)
                .copied()
                .or_else(|| r.sprite_model(e.customShader))
            else {
                return;
            };
            if e.customShader > 0 {
                model.shader = e.customShader;
            }
            r.submission.sprites.push(Sprite {
                shader_time: e.shaderTime,
                renderfx: e.renderfx,
                model,
                origin: e.origin,
                axis: e.axis,
                scale: e.scale,
                color: e.shaderRGBA,
            });
        });
    });
}
pub extern "C" fn ClearScene() {
    guard_void(|| with(|r| r.submission = Default::default()));
}
pub const ENTITY_LIMIT: usize = ENTITYNUM_WORLD as usize;
pub unsafe extern "C" fn AddRefEntityToScene(ent: *const refEntity_t, parent: i32) {
    guard_void(|| {
        let Some(mut e) = (unsafe { ent.as_ref() }).copied() else {
            return;
        };
        with(|r| {
            if r.frame_entities.len() >= ENTITY_LIMIT {
                return;
            }
            e.parentEntity = if parent == ENTITYNUM_NONE as i32 {
                ENTITYNUM_NONE as i32
            } else {
                r.submission
                    .entities
                    .iter()
                    .position(|&i| r.frame_entities[i].entityNumber == parent)
                    .map_or(ENTITYNUM_NONE as i32, |i| i as i32)
            };
            if e.reType == refEntityType_t_RT_MODEL && e.renderfx & RF_THIRD_PERSON as i32 == 0 {
                let mut tiki_token = r.models.tiki(e.hModel);
                if e.tiki.is_null() {
                    e.tiki = tiki_token.map_or(ptr::null_mut(), |t| t.as_ptr());
                } else if tiki_token.is_none_or(|t| t.as_ptr() != e.tiki) {
                    tiki_token = TIKI_BY_PTR.with(|m| m.borrow().get(&(e.tiki as usize)).copied());
                }
                if !e.tiki.is_null() {
                    let ri = IMPORTS.get();
                    let ambient = r.map.as_ref().map_or_else(
                        || crate::lighting::ModelLighting::ambient([255.; 3]),
                        |m| {
                            let origin = e.lightingOrigin;
                            let trace_origin = r
                                .submission
                                .entities
                                .get(e.parentEntity as usize)
                                .map_or(origin, |&index| r.frame_entities[index].lightingOrigin);
                            let scale = unsafe { r.entity_light_scale.as_ref() }
                                .map_or(1.3, |v| v.value)
                                * 2.;
                            m.bsp.lighting.sample(
                                &ri,
                                origin,
                                trace_origin,
                                m.bsp.light_at(origin),
                                scale,
                            )
                        },
                    );
                    let engine = unsafe { Engine::new(&ri) };
                    let mut gpu_submitted = false;
                    if let Some(tiki) = tiki_token {
                        let device = r.ui.gpu.device.clone();
                        let bones_before = r.submission.bones.len();
                        let pose = unsafe {
                            engine.eval_pose(Entity::from_engine(&e), &mut r.submission.bones)
                        };
                        if let Some(pose) = pose {
                            let total_scale = pose.load_scale * e.scale;
                            let gpu_pack = SKINNED_CACHE.with(|cache| {
                                let mut cache = cache.borrow_mut();
                                let mesh = cache.get_or_extract(&device, engine, tiki, |name| {
                                    r.shader(&ri, name)
                                })?;
                                if !mesh.can_gpu_skin(&pose)
                                    || !total_scale.is_finite()
                                    || total_scale <= 0.
                                {
                                    return None;
                                }
                                let gpu = mesh.gpu.clone()?;
                                let mut passes = Vec::new();
                                mesh.resolve_passes(&e, &mut passes);
                                if passes.iter().any(|&(_, sh)| has_cpu_deform(r, sh)) {
                                    return None;
                                }
                                Some((gpu, passes))
                            });
                            if let Some((gpu, passes)) = gpu_pack {
                                let matrix = entity_matrix(e.origin, e.axis, total_scale);
                                let lb = pose.local_bounds;
                                let has_bounds = (0..3).all(|i| {
                                    lb.0[i].is_finite() && lb.1[i].is_finite() && lb.0[i] <= lb.1[i]
                                }) && (0..3)
                                    .any(|i| lb.0[i] != 0. || lb.1[i] != 0.);
                                let mut world_bounds = if has_bounds {
                                    transform_bounds(lb, matrix)
                                } else {
                                    let rad = (pose.radius * total_scale).max(64.);
                                    Bounds(e.origin.map(|v| v - rad), e.origin.map(|v| v + rad))
                                };
                                if pose.radius.is_finite() && pose.radius > 0. {
                                    let rad = pose.radius * total_scale;
                                    for i in 0..3 {
                                        world_bounds.0[i] =
                                            world_bounds.0[i].min(e.origin[i] - rad);
                                        world_bounds.1[i] =
                                            world_bounds.1[i].max(e.origin[i] + rad);
                                    }
                                }
                                let light_offset = r.submission.entity_lights.len() as u32;
                                r.submission.entity_lights.push(
                                    GpuEntityLighting::from_model_lighting(&ambient, e.shaderRGBA),
                                );
                                r.submission.skinned_models.push(SkinnedSubmission {
                                    gpu,
                                    passes,
                                    matrix,
                                    world_bounds,
                                    bone_offset: pose.bone_offset,
                                    bone_count: pose.bone_count,
                                    light_offset,
                                    shader_rgba: e.shaderRGBA,
                                    renderfx: e.renderfx,
                                    shader_time: e.shaderTime,
                                });
                                gpu_submitted = true;
                            } else {
                                r.submission.bones.truncate(bones_before);
                            }
                        }
                    }
                    if !gpu_submitted {
                        let result = unsafe {
                            engine.skin(Entity::from_engine(&e), &ambient, |name| {
                                r.shader(&ri, name)
                            })
                        };
                        if let Ok(batch) = result {
                            r.submission.models.push((batch, e.renderfx, e.shaderRGBA));
                        }
                    }
                }
            }
            r.submission.entities.push(r.frame_entities.len());
            r.frame_entities.push(e);
        });
    });
}
pub extern "C" fn GetRenderEntity(number: i32) -> *mut refEntity_t {
    guard(ptr::null_mut(), || {
        with(|r| {
            r.frame_entities
                .iter_mut()
                .find(|e| e.entityNumber == number)
                .map(|e| e as *mut _)
        })
        .unwrap_or(ptr::null_mut())
    })
}
pub unsafe extern "C" fn ModelBounds(model: i32, mins: *mut f32, maxs: *mut f32) {
    guard_void(|| {
        let ri = IMPORTS.get();
        let bounds = with(|r| {
            if let Some(t) = r.models.tiki(model) {
                return Some(unsafe { Engine::new(&ri) }.bounds(t));
            }
            if let Some(sprite) = r.sprites.get(&model) {
                let [w, h] = sprite.half_size;
                return Some(Bounds([-w, -h, 0.], [w, h, 0.]));
            }
            r.map
                .as_ref()?
                .bsp
                .model_bounds
                .get(model as usize)
                .copied()
        })
        .unwrap_or(Bounds([0.; 3], [0.; 3]));
        if !mins.is_null() {
            unsafe {
                mins.cast::<V3>().write(bounds.0);
            }
        }
        if !maxs.is_null() {
            unsafe {
                maxs.cast::<V3>().write(bounds.1);
            }
        }
    });
}
pub unsafe extern "C" fn AddPolyToScene(
    shader: i32,
    n: i32,
    v: *const polyVert_t,
    _renderfx: i32,
) -> qboolean {
    guard(0, || {
        if v.is_null() || !(3..=65536).contains(&n) {
            return 0;
        }
        with(|r| {
            if r.submission.verts + n as usize > 1_048_576 {
                return 0;
            }
            let v = unsafe { std::slice::from_raw_parts(v, n as usize) };
            let vertices = v
                .iter()
                .map(|v| Vertex {
                    xyz: v.xyz,
                    uv: v.st,
                    lm: [0.; 2],
                    color: v.modulate,
                })
                .collect();
            r.submission.verts += n as usize;
            r.submission.polys.push(Polygon { shader, vertices });
            1
        })
    })
}
pub unsafe extern "C" fn AddTerrainMarkToScene(
    terrain_index: i32,
    shader: qhandle_t,
    num_verts: i32,
    verts: *const polyVert_t,
    _renderfx: i32,
) {
    guard_void(|| {
        if verts.is_null() || !(3..=65536).contains(&num_verts) {
            return;
        }
        let slice = unsafe { std::slice::from_raw_parts(verts, num_verts as usize) };
        with(|r| {
            r.submission
                .terrain_marks
                .push_poly_verts(terrain_index, shader, slice);
        });
    });
}
pub unsafe extern "C" fn AddLightToScene(
    org: *const f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
    _kind: i32,
) {
    guard_void(|| {
        let Some(&[x, y, z]) = (unsafe { org.cast::<V3>().as_ref() }) else {
            return;
        };
        if ![x, y, z, r, g, b, radius].iter().all(|v| v.is_finite()) || radius <= 0. {
            return;
        }
        with(|s| {
            if s.submission.lights.len() < 32 {
                s.submission.lights.push(Light {
                    position_radius: [x, y, z, radius],
                    color: [r, g, b, 1.],
                });
            }
        });
    });
}
pub unsafe extern "C" fn AddAdditiveLightToScene(
    org: *const f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
) {
    unsafe { AddLightToScene(org, radius, r, g, b, 0) }
}

fn collect_dlights(lights: &[Light]) -> Vec<([f32; 3], f32, [f32; 3])> {
    lights
        .iter()
        .map(|l| {
            (
                [
                    l.position_radius[0],
                    l.position_radius[1],
                    l.position_radius[2],
                ],
                l.position_radius[3],
                [l.color[0], l.color[1], l.color[2]],
            )
        })
        .collect()
}

pub unsafe extern "C" fn GetLightingForSmoke(light: *mut vec_t, origin: *const vec_t) {
    guard_void(|| {
        if light.is_null() {
            return;
        }
        let rgb = if let Some(&org) = unsafe { origin.cast::<V3>().as_ref() }
            && org.iter().all(|v| v.is_finite())
        {
            with(|r| {
                let m = r.map.as_ref()?;
                let dlights = collect_dlights(&r.submission.lights);
                let grid = m.bsp.light_at(org).map(f32::from);
                Some(m.bsp.lighting.lighting_for_smoke(org, grid, &dlights))
            })
            .unwrap_or([1.0; 3])
        } else {
            [1.0; 3]
        };
        unsafe { light.cast::<V3>().write(rgb) };
    });
}

pub unsafe extern "C" fn GetLightingForDecal(
    light: *mut vec_t,
    facing: *const vec_t,
    origin: *const vec_t,
) {
    guard_void(|| {
        if light.is_null() {
            return;
        }
        let rgb = if let Some(&org) = unsafe { origin.cast::<V3>().as_ref() }
            && org.iter().all(|v| v.is_finite())
        {
            let dir = unsafe { facing.cast::<V3>().as_ref() }
                .copied()
                .filter(|v| v.iter().all(|c| c.is_finite()))
                .unwrap_or([0.; 3]);
            with(|r| {
                let m = r.map.as_ref()?;
                let dlights = collect_dlights(&r.submission.lights);
                let grid = m.bsp.light_at(org).map(f32::from);
                Some(m.bsp.lighting.lighting_for_decal(dir, org, grid, &dlights))
            })
            .unwrap_or([255.0; 3])
        } else {
            [255.0; 3]
        };
        unsafe { light.cast::<V3>().write(rgb) };
    });
}

pub unsafe extern "C" fn LightForPoint(
    point: *mut vec_t,
    ambient_light: *mut vec_t,
    directed_light: *mut vec_t,
    light_dir: *mut vec_t,
) -> i32 {
    guard(0, || {
        let sampled = if let Some(&pt) = unsafe { point.cast::<V3>().as_ref() }
            && pt.iter().all(|v| v.is_finite())
        {
            with(|r| {
                let m = r.map.as_ref()?;
                let grid = m.bsp.light_at(pt).map(f32::from);
                Some(m.bsp.lighting.light_for_point(pt, grid))
            })
        } else {
            None
        };
        if let Some((ambient, directed, dir)) = sampled {
            unsafe {
                if !ambient_light.is_null() {
                    ambient_light.cast::<V3>().write(ambient);
                }
                if !directed_light.is_null() {
                    directed_light.cast::<V3>().write(directed);
                }
                if !light_dir.is_null() {
                    light_dir.cast::<V3>().write(dir);
                }
            }
            1
        } else {
            unsafe {
                if !ambient_light.is_null() {
                    ambient_light.cast::<V3>().write([0.; 3]);
                }
                if !directed_light.is_null() {
                    directed_light.cast::<V3>().write([0.; 3]);
                }
                if !light_dir.is_null() {
                    light_dir.cast::<V3>().write([0.; 3]);
                }
            }
            0
        }
    })
}

pub unsafe extern "C" fn R_GatherLightSources(
    pos: *const vec_t,
    light_pos: *mut vec3_t,
    light_intensity: *mut vec3_t,
    max_lights: i32,
) -> i32 {
    guard(0, || {
        if pos.is_null() || light_pos.is_null() || light_intensity.is_null() || max_lights <= 0 {
            return 0;
        }
        let origin = unsafe { *pos.cast::<V3>() };
        if !origin.iter().all(|v| v.is_finite()) {
            return 0;
        }
        let limit = (max_lights as usize).min(8);
        let ri = IMPORTS.get();
        let sources = with(|r| {
            let Some(m) = r.map.as_ref() else {
                return Vec::new();
            };
            let dlights = collect_dlights(&r.submission.lights);
            let sun_test = |sun_end: V3| -> bool {
                let Some(cast) = ri.CM_BoxTrace else {
                    return true;
                };
                let mut hit: trace_t = unsafe { std::mem::zeroed() };
                let zero = [0.; 3];
                unsafe {
                    cast(
                        &mut hit,
                        origin.as_ptr(),
                        sun_end.as_ptr(),
                        zero.as_ptr(),
                        zero.as_ptr(),
                        0,
                        0x2001,
                        0,
                    )
                };
                hit.surfaceFlags & 4 != 0 || hit.fraction >= 1.
            };
            m.bsp
                .lighting
                .gather_light_sources_with_sun_test(origin, &dlights, limit, sun_test)
        });
        let count = sources.len().min(limit);
        for (i, &(p, intensity)) in sources.iter().take(count).enumerate() {
            unsafe {
                light_pos.add(i).write(p);
                light_intensity.add(i).write(intensity);
            }
        }
        count as i32
    })
}

unsafe fn write_mark_results(
    pts: &[V3],
    frags: &[crate::marks::MarkFragment],
    max_points: usize,
    point_buffer: *mut vec_t,
    max_fragments: usize,
    fragment_buffer: *mut markFragment_t,
) -> i32 {
    let written_pts = pts.len().min(max_points);
    let dst_pts = point_buffer.cast::<V3>();
    for (i, &p) in pts.iter().take(written_pts).enumerate() {
        unsafe { dst_pts.add(i).write(p) };
    }
    let mut written_frags = 0usize;
    for frag in frags {
        if written_frags >= max_fragments {
            break;
        }
        let Ok(first) = usize::try_from(frag.first_point) else {
            continue;
        };
        let Ok(num) = usize::try_from(frag.num_points) else {
            continue;
        };
        if num < 3 || first.checked_add(num).is_none_or(|end| end > written_pts) {
            continue;
        }
        unsafe {
            fragment_buffer.add(written_frags).write(markFragment_t {
                firstPoint: frag.first_point,
                numPoints: frag.num_points,
                iIndex: frag.index,
            });
        }
        written_frags += 1;
    }
    written_frags as i32
}

pub unsafe extern "C" fn MarkFragments(
    num_points: i32,
    points: *const vec3_t,
    projection: *const vec_t,
    max_points: i32,
    point_buffer: *mut vec_t,
    max_fragments: i32,
    fragment_buffer: *mut markFragment_t,
    radius_sq: f32,
) -> i32 {
    guard(0, || {
        if num_points < 3
            || points.is_null()
            || projection.is_null()
            || max_points < 3
            || point_buffer.is_null()
            || max_fragments <= 0
            || fragment_buffer.is_null()
        {
            return 0;
        }
        let n = (num_points as usize).min(64);
        let pts = unsafe { std::slice::from_raw_parts(points, n) };
        let proj = unsafe { *projection.cast::<V3>() };
        let (out_pts, out_frags) = with(|r| {
            let Some(m) = r.map.as_ref() else {
                return (Vec::new(), Vec::new());
            };
            crate::marks::mark_fragments(
                &m.bsp,
                None,
                [0.; 3],
                None,
                pts,
                proj,
                max_points as usize,
                max_fragments as usize,
                radius_sq,
            )
        });
        unsafe {
            write_mark_results(
                &out_pts,
                &out_frags,
                max_points as usize,
                point_buffer,
                max_fragments as usize,
                fragment_buffer,
            )
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn MarkFragmentsForInlineModel(
    bmodel: clipHandle_t,
    angles: *const vec_t,
    origin: *const vec_t,
    num_points: i32,
    points: *const vec3_t,
    projection: *const vec_t,
    max_points: i32,
    point_buffer: *mut vec_t,
    max_fragments: i32,
    fragment_buffer: *mut markFragment_t,
    radius_sq: f32,
) -> i32 {
    guard(0, || {
        if bmodel <= 0
            || num_points < 3
            || points.is_null()
            || projection.is_null()
            || max_points < 3
            || point_buffer.is_null()
            || max_fragments <= 0
            || fragment_buffer.is_null()
        {
            return 0;
        }
        let n = (num_points as usize).min(64);
        let pts = unsafe { std::slice::from_raw_parts(points, n) };
        let proj = unsafe { *projection.cast::<V3>() };
        let model_origin = unsafe { origin.cast::<V3>().as_ref() }
            .copied()
            .unwrap_or([0.; 3]);
        let model_axis = unsafe { angles.cast::<V3>().as_ref() }
            .copied()
            .filter(|a| a.iter().all(|v| v.is_finite()) && (a[0] != 0. || a[1] != 0. || a[2] != 0.))
            .map(crate::marks::angle_vectors_left);
        let (out_pts, out_frags) = with(|r| {
            let Some(m) = r.map.as_ref() else {
                return (Vec::new(), Vec::new());
            };
            let Some(faces) = m.bsp.models.get(bmodel as usize).cloned() else {
                return (Vec::new(), Vec::new());
            };
            crate::marks::mark_fragments(
                &m.bsp,
                Some(faces),
                model_origin,
                model_axis,
                pts,
                proj,
                max_points as usize,
                max_fragments as usize,
                radius_sq,
            )
        });
        unsafe {
            write_mark_results(
                &out_pts,
                &out_frags,
                max_points as usize,
                point_buffer,
                max_fragments as usize,
                fragment_buffer,
            )
        }
    })
}

pub unsafe extern "C" fn SwipeBegin(this_time: f32, life: f32, shader: qhandle_t) {
    guard_void(|| {
        with(|r| {
            if let Some(prev) = r.submission.active_swipe.take()
                && prev.points.len() >= 2
                && r.submission.swipes.len() < 32
            {
                r.submission.swipes.push(prev);
            }
            if shader > 0
                && life > 0.
                && life.is_finite()
                && this_time.is_finite()
                && r.submission.swipes.len() < 32
            {
                r.submission.active_swipe = Some(Swipe {
                    time: this_time,
                    life,
                    shader,
                    points: Vec::new(),
                });
            }
        });
    });
}

pub unsafe extern "C" fn SwipePoint(point1: *mut vec_t, point2: *mut vec_t, time: f32) {
    guard_void(|| {
        let (Some(&p1), Some(&p2)) = (unsafe { point1.cast::<V3>().as_ref() }, unsafe {
            point2.cast::<V3>().as_ref()
        }) else {
            return;
        };
        if !time.is_finite() || !p1.iter().chain(&p2).all(|v| v.is_finite()) {
            return;
        }
        with(|r| {
            if let Some(swipe) = r.submission.active_swipe.as_mut()
                && swipe.points.len() < 1024
            {
                swipe.points.push((p1, p2, time));
            }
        });
    });
}

pub unsafe extern "C" fn SwipeEnd() {
    guard_void(|| {
        with(|r| {
            if let Some(swipe) = r.submission.active_swipe.take()
                && swipe.points.len() >= 2
                && r.submission.swipes.len() < 32
            {
                r.submission.swipes.push(swipe);
            }
        });
    });
}

fn apply_noworldmodel_lighting_slices(
    skinned_lights: impl IntoIterator<Item = (u32, [u8; 4])>,
    entity_lights: &mut [GpuEntityLighting],
    models: &mut [(crate::tiki::Batch, i32, [u8; 4])],
) {
    for (light_offset, shader_rgba) in skinned_lights {
        if let Some(lit) = entity_lights.get_mut(light_offset as usize) {
            *lit = GpuEntityLighting::unlit(shader_rgba);
        }
    }
    for (batch, _, shader_rgba) in models {
        batch.set_unlit_color(*shader_rgba);
    }
}

fn apply_noworldmodel_lighting(input: &mut Submission) {
    apply_noworldmodel_lighting_slices(
        input
            .skinned_models
            .iter()
            .map(|sub| (sub.light_offset, sub.shader_rgba)),
        &mut input.entity_lights,
        &mut input.models,
    );
}

pub unsafe extern "C" fn RenderScene(rd: *const refdef_t) {
    guard_void(|| {
        if let Some(rd) = unsafe { rd.as_ref() } {
            with(|r| {
                if r.awaiting_first_3d_frame && r.first_3d_scene_start.is_none() {
                    r.first_3d_scene_start = Some(std::time::Instant::now());
                }
                r.ui.gpu.flush_upload_batch();
                if rd.rdflags & 1 == 0 && r.rt_settings().0 != 0 {
                    ensure_map_rt(r);
                }
                let mut input = std::mem::take(&mut r.submission);
                if rd.rdflags & 1 != 0 {
                    apply_noworldmodel_lighting(&mut input);
                }
                let debug_lines = if rd.rdflags & 1 == 0 {
                    std::mem::take(&mut r.debug_lines)
                } else {
                    Vec::new()
                };
                let mut sky_input = Submission::default();
                let (sky_models, models) = input
                    .models
                    .into_iter()
                    .partition(|(_, fx, _)| fx & RF_SKYENTITY as i32 != 0);
                input.models = models;
                sky_input.models = sky_models;
                let (sky_skinned, world_skinned): (Vec<_>, Vec<_>) = input
                    .skinned_models
                    .into_iter()
                    .partition(|m| m.renderfx & RF_SKYENTITY as i32 != 0);
                input.skinned_models = world_skinned;
                for mut m in sky_skinned {
                    let bone_start = sky_input.bones.len() as u32;
                    let bone_end = m.bone_offset.saturating_add(m.bone_count) as usize;
                    if let Some(slice) = input.bones.get(m.bone_offset as usize..bone_end) {
                        sky_input.bones.extend_from_slice(slice);
                        m.bone_offset = bone_start;
                    }
                    let light_idx = sky_input.entity_lights.len() as u32;
                    if let Some(&lit) = input.entity_lights.get(m.light_offset as usize) {
                        sky_input.entity_lights.push(lit);
                        m.light_offset = light_idx;
                    }
                    sky_input.skinned_models.push(m);
                }
                if let Some((scene, portal)) = render(r, input, &debug_lines, rd, false) {
                    if portal && rd.sky_portal != 0 {
                        let mut sky = *rd;
                        sky.vieworg = rd.sky_origin;
                        sky.viewaxis = array::from_fn(|i| {
                            array::from_fn(|j| {
                                (0..3).map(|k| rd.viewaxis[i][k] * rd.sky_axis[k][j]).sum()
                            })
                        });
                        sky.farplane_distance = rd.skybox_farplane as f32;
                        sky.farplane_bias = if rd.farplane_distance > 0. {
                            rd.farplane_bias * sky.farplane_distance / rd.farplane_distance
                        } else {
                            0.
                        };
                        sky.farclipOverride = 0.;
                        if let Some((background, _)) = render(r, sky_input, &[], &sky, true) {
                            r.ui.push_scene(background);
                        }
                    }
                    r.ui.push_scene(scene);
                }
            });
        }
    });
}
fn viewport(rd: &refdef_t, logical: [i32; 2], drawable: [u32; 2]) -> Option<[u32; 4]> {
    let edge = |x: i64, i: usize| {
        ((x as f64 * drawable[i] as f64 / logical[i].max(1) as f64).round())
            .clamp(0., drawable[i] as f64) as u32
    };
    let x = edge(rd.x.into(), 0);
    let y = edge(rd.y.into(), 1);
    let right = edge(i64::from(rd.x) + i64::from(rd.width), 0);
    let bottom = edge(i64::from(rd.y) + i64::from(rd.height), 1);
    (right > x && bottom > y).then(|| [x, y, right - x, bottom - y])
}
fn center_distance(b: Bounds, rd: &refdef_t) -> f32 {
    dot(
        array::from_fn(|i| (b.0[i] + b.1[i]) * 0.5 - rd.vieworg[i]),
        rd.viewaxis[0],
    )
}

#[derive(Default)]
struct Geometry {
    vs: Vec<Vertex>,
    indices: Vec<u32>,
}
impl Geometry {
    fn polygon(&mut self, vertices: &[Vertex]) -> Range<u32> {
        let start = self.indices.len() as u32;
        if vertices.len() < 3 {
            return start..start;
        }
        let base = self.vs.len() as u32;
        self.vs.extend_from_slice(vertices);
        for i in 1..vertices.len() as u32 - 1 {
            self.indices.extend([base, base + i, base + i + 1]);
        }
        start..self.indices.len() as u32
    }
}

fn swipe_quads(swipe: &Swipe) -> Vec<[Vertex; 4]> {
    if swipe.life <= 0. || !swipe.life.is_finite() || swipe.points.len() < 2 {
        return Vec::new();
    }
    let oo_life = 1. / swipe.life;
    let valid: Vec<(V3, V3, u8)> = swipe
        .points
        .iter()
        .filter_map(|&(p1, p2, t)| {
            let f = 1. - (swipe.time - t) * oo_life;
            (f > 0. && swipe.time >= t).then(|| {
                let a = (f.clamp(0., 1.) * 255.).round() as u8;
                (p1, p2, a)
            })
        })
        .collect();
    if valid.len() < 2 {
        return Vec::new();
    }
    let denom = (valid.len() - 1) as f32;
    let mut quads = Vec::with_capacity(valid.len() - 1);
    for i in 0..valid.len() - 1 {
        let (a1, a2, ca) = valid[i];
        let (b1, b2, cb) = valid[i + 1];
        let u0 = i as f32 / denom;
        let u1 = (i + 1) as f32 / denom;
        quads.push([
            Vertex {
                xyz: a1,
                uv: [u0, 0.],
                lm: [0.; 2],
                color: [ca; 4],
            },
            Vertex {
                xyz: a2,
                uv: [u0, 1.],
                lm: [0.; 2],
                color: [ca; 4],
            },
            Vertex {
                xyz: b2,
                uv: [u1, 1.],
                lm: [0.; 2],
                color: [cb; 4],
            },
            Vertex {
                xyz: b1,
                uv: [u1, 0.],
                lm: [0.; 2],
                color: [cb; 4],
            },
        ]);
    }
    quads
}

fn debug_line_quad(line: &FrameDebugLine, rd: &refdef_t) -> Option<[Vertex; 4]> {
    let axis: V3 = array::from_fn(|i| line.end[i] - line.start[i]);
    if dot(axis, axis) <= f32::EPSILON {
        return None;
    }
    let mid: V3 = array::from_fn(|i| 0.5 * (line.start[i] + line.end[i]));
    let eye: V3 = array::from_fn(|i| rd.vieworg[i] - mid[i]);
    let side = normalize(cross(axis, eye)).or_else(|| normalize(rd.viewaxis[1]))?;
    let dist = dot(array::from_fn(|i| mid[i] - rd.vieworg[i]), rd.viewaxis[0])
        .abs()
        .max(1.);
    let half_w = (dist * 0.0025).clamp(0.15, 4.);
    let color = line.color.map(|c| (c.clamp(0., 1.) * 255.).round() as u8);
    let offset = |p: V3, sign: f32| array::from_fn(|i| p[i] + side[i] * sign * half_w);
    Some([
        Vertex {
            xyz: offset(line.start, -1.),
            uv: [0., 0.],
            lm: [0.; 2],
            color,
        },
        Vertex {
            xyz: offset(line.end, -1.),
            uv: [1., 0.],
            lm: [0.; 2],
            color,
        },
        Vertex {
            xyz: offset(line.end, 1.),
            uv: [1., 1.],
            lm: [0.; 2],
            color,
        },
        Vertex {
            xyz: offset(line.start, 1.),
            uv: [0., 1.],
            lm: [0.; 2],
            color,
        },
    ])
}

fn vertex_normals(vs: &[Vertex], indices: &[u32]) -> Vec<V3> {
    let mut accum = vec![[0.0f32; 3]; vs.len()];
    for &[i0, i1, i2] in indices.as_chunks::<3>().0 {
        let (a, b, c) = (
            vs[i0 as usize].xyz,
            vs[i1 as usize].xyz,
            vs[i2 as usize].xyz,
        );
        let e1 = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let e2 = [c[0] - b[0], c[1] - b[1], c[2] - b[2]];
        let n = cross(e1, e2);
        for &idx in &[i0, i1, i2] {
            let dst = &mut accum[idx as usize];
            dst[0] += n[0];
            dst[1] += n[1];
            dst[2] += n[2];
        }
    }
    accum
        .into_iter()
        .map(|n| normalize(n).unwrap_or([0., 0., 1.]))
        .collect()
}

fn apply_deforms_cpu(
    vs: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    deforms: &[Deform],
    seconds: f64,
    rd: &refdef_t,
) -> bool {
    let mut force_two_sided = false;
    for deform in deforms {
        match *deform {
            Deform::Move { dir, wave } => {
                let scale = wave.eval(seconds);
                let delta = dir.map(|c| c * scale);
                for v in vs.iter_mut() {
                    for (dst, d) in v.xyz.iter_mut().zip(delta) {
                        *dst += d;
                    }
                }
            }
            Deform::Wave { div, wave } => {
                let normals = vertex_normals(vs, indices);
                let spread = if div != 0. && div.is_finite() {
                    1. / div
                } else {
                    100.
                };
                if wave.frequency == 0. {
                    let scale = wave.eval(seconds);
                    for (v, n) in vs.iter_mut().zip(&normals) {
                        for (dst, &nk) in v.xyz.iter_mut().zip(n) {
                            *dst += nk * scale;
                        }
                    }
                } else {
                    for (v, n) in vs.iter_mut().zip(&normals) {
                        let off = (v.xyz[0] + v.xyz[1] + v.xyz[2]) * spread;
                        let mut w = wave;
                        w.phase += off;
                        let scale = w.eval(seconds);
                        for (dst, &nk) in v.xyz.iter_mut().zip(n) {
                            *dst += nk * scale;
                        }
                    }
                }
            }
            Deform::Bulge {
                width,
                height,
                speed,
            } => {
                let normals = vertex_normals(vs, indices);
                let now = seconds as f32 * speed;
                for (v, n) in vs.iter_mut().zip(&normals) {
                    let phase = (v.uv[0] * width + now).rem_euclid(1.) * std::f32::consts::TAU;
                    let scale = phase.sin() * height;
                    for (dst, &nk) in v.xyz.iter_mut().zip(n) {
                        *dst += nk * scale;
                    }
                }
            }
            Deform::AutoSprite => {
                force_two_sided = true;
                let mut new_vs = Vec::new();
                let mut new_indices = Vec::new();
                for pair in indices.as_chunks::<6>().0 {
                    let mut ids = *pair;
                    ids.sort_unstable();
                    let mut unique = ids
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, id)| (i == 0 || ids[i - 1] != id).then_some(id));
                    let [Some(a), Some(b), Some(c), Some(d)] = array::from_fn(|_| unique.next())
                    else {
                        continue;
                    };
                    if unique.next().is_some() {
                        continue;
                    }
                    let corners = [a, b, c, d].map(|i| vs[i as usize].xyz);
                    let color = vs[a as usize].color;
                    let center: V3 =
                        array::from_fn(|i| corners.iter().map(|v| v[i]).sum::<f32>() * 0.25);
                    let delta = array::from_fn(|i| corners[0][i] - center[i]);
                    let radius = dot(delta, delta).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
                    let base = new_vs.len() as u32;
                    for uv in [[0., 0.], [1., 0.], [1., 1.], [0., 1.]] {
                        new_vs.push(Vertex {
                            xyz: array::from_fn(|i| {
                                center[i]
                                    + radius
                                        * ((1. - 2. * uv[0]) * rd.viewaxis[1][i]
                                            + (1. - 2. * uv[1]) * rd.viewaxis[2][i])
                            }),
                            uv,
                            lm: [0.; 2],
                            color,
                        });
                    }
                    new_indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
                }
                if !new_indices.is_empty() {
                    *vs = new_vs;
                    *indices = new_indices;
                }
            }
            Deform::AutoSprite2 => {
                force_two_sided = true;
                const EDGE_VERTS: [[usize; 2]; 6] =
                    [[0, 1], [0, 3], [0, 2], [1, 3], [1, 2], [3, 2]];
                let mut new_vs = Vec::new();
                let mut new_indices = Vec::new();
                for pair in indices.as_chunks::<6>().0 {
                    let mut uniq = [0u32; 4];
                    let mut uniq_len = 0usize;
                    let mut local_idx = [0u32; 6];
                    let mut valid = true;
                    for (slot, &id) in pair.iter().enumerate() {
                        if let Some(pos) = uniq[..uniq_len].iter().position(|&u| u == id) {
                            local_idx[slot] = pos as u32;
                        } else if uniq_len < 4 {
                            uniq[uniq_len] = id;
                            local_idx[slot] = uniq_len as u32;
                            uniq_len += 1;
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    if !valid || uniq_len != 4 {
                        continue;
                    }
                    let mut quad = uniq.map(|i| vs[i as usize]);
                    let mut short_nums = [0usize; 2];
                    let mut short_lens = [f32::INFINITY; 2];
                    let mut long_nums = [0usize; 2];
                    let mut long_lens = [0.0f32; 2];
                    for (j, &[ea, eb]) in EDGE_VERTS.iter().enumerate() {
                        let d: V3 = array::from_fn(|k| quad[ea].xyz[k] - quad[eb].xyz[k]);
                        let len_sq = dot(d, d);
                        if len_sq < short_lens[0] {
                            short_nums[1] = short_nums[0];
                            short_lens[1] = short_lens[0];
                            short_nums[0] = j;
                            short_lens[0] = len_sq;
                        } else if len_sq < short_lens[1] {
                            short_nums[1] = j;
                            short_lens[1] = len_sq;
                        }
                        if len_sq > long_lens[0] {
                            long_nums[1] = long_nums[0];
                            long_lens[1] = long_lens[0];
                            long_nums[0] = j;
                            long_lens[0] = len_sq;
                        } else if len_sq > long_lens[1] {
                            long_nums[1] = j;
                            long_lens[1] = len_sq;
                        }
                    }
                    let e_s0 = EDGE_VERTS[short_nums[0]];
                    let e_s1 = EDGE_VERTS[short_nums[1]];
                    let e_l0 = EDGE_VERTS[long_nums[0]];
                    let e_l1 = EDGE_VERTS[long_nums[1]];
                    let mid0: V3 =
                        array::from_fn(|k| 0.5 * (quad[e_s0[0]].xyz[k] + quad[e_s0[1]].xyz[k]));
                    let mid1: V3 =
                        array::from_fn(|k| 0.5 * (quad[e_s1[0]].xyz[k] + quad[e_s1[1]].xyz[k]));
                    let major: V3 = array::from_fn(|k| mid1[k] - mid0[k]);
                    if let Some(minor) = normalize(cross(major, rd.viewaxis[0])) {
                        let first_on_left = e_s0[0] == e_l0[0] || e_s0[0] == e_l0[1];
                        let second_on_left = e_s1[0] == e_l1[0] || e_s1[0] == e_l1[1];
                        let (i1, i2) = (e_s0[0], e_s0[1]);
                        let (i3, i4) = if first_on_left == second_on_left {
                            (e_s1[0], e_s1[1])
                        } else {
                            (e_s1[1], e_s1[0])
                        };
                        let half0 = short_lens[0].sqrt() * 0.5;
                        let half1 = short_lens[1].sqrt() * 0.5;
                        for k in 0..3 {
                            quad[i1].xyz[k] = mid0[k] - half0 * minor[k];
                            quad[i2].xyz[k] = mid0[k] + half0 * minor[k];
                            quad[i3].xyz[k] = mid1[k] - half1 * minor[k];
                            quad[i4].xyz[k] = mid1[k] + half1 * minor[k];
                        }
                    }
                    let base = new_vs.len() as u32;
                    new_vs.extend_from_slice(&quad);
                    new_indices.extend(local_idx.into_iter().map(|i| base + i));
                }
                if !new_indices.is_empty() {
                    *vs = new_vs;
                    *indices = new_indices;
                }
            }
        }
    }
    force_two_sided
}

fn render(
    r: &Renderer,
    mut input: Submission,
    debug_lines: &[FrameDebugLine],
    rd: &refdef_t,
    portal_view: bool,
) -> Option<(Scene, bool)> {
    if !r.ui.visible {
        return None;
    }
    let mut view = *rd;
    let fog = r.fog.apply(&mut view, portal_view);
    let rd = &view;
    let camera = Camera::new(rd, r.fog.near())?;
    let viewport = viewport(rd, r.ui.gpu.logical, r.ui.gpu.drawable())?;
    let map = r.map.as_ref();
    let world = map.filter(|_| rd.rdflags & 1 == 0);
    let leaves = world.map(|m| m.bsp.visible_leaves(rd, &camera));
    let mut traversal = Vec::new();
    let mut visible = |b: Bounds| {
        camera.sees(b)
            && world
                .zip(leaves.as_ref())
                .is_none_or(|(m, ls)| m.bsp.intersects_visible_leaf(b, ls, &mut traversal))
    };
    let mut surfaces = Vec::new();
    let mut sky_index = None;
    let mut portal = false;
    if let (Some(m), Some(ls)) = (world, &leaves) {
        let faces = m.bsp.visible_faces(ls, &camera);
        for f in faces.into_iter().map(|i| &m.bsp.faces[i]).chain(
            m.bsp
                .terrain
                .iter()
                .filter(|f| rd.renderTerrain != 0 && camera.sees(f.bounds)),
        ) {
            if m.kinds[f.shader] == crate::sky::SurfaceKind::Sky {
                portal |= m.portals[f.shader];
                if m.skies.contains_key(&f.shader) {
                    sky_index = Some(f.shader);
                }
            }
            if m.kinds[f.shader] != crate::sky::SurfaceKind::OpaqueCandidate {
                continue;
            }
            surfaces.push(Surface {
                bsp_shader: Some(f.shader),
                shader_start: 0.,
                range: f.indices.clone(),
                shader: m.shaders[f.shader],
                lm: f.lightmap,
                layer: Layer::World,
                source: SurfaceSource::World,
                cull_override: None,
                force_polygon_offset: false,
                blend_override: None,
                distance: center_distance(f.bounds, rd),
            });
        }
    }
    let mut dynamic = Geometry::default();
    if let Some(m) = world {
        let mut opaque_prop_batches: BTreeMap<(usize, usize, i32), Vec<(Matrix, u32)>> =
            BTreeMap::new();
        for p in &m.static_props {
            if !visible(p.world_bounds) {
                continue;
            }
            let Some(mesh) = m.static_meshes.get(p.mesh_id) else {
                continue;
            };
            let Some(gpu) = mesh.gpu.as_ref() else {
                continue;
            };
            for (surf_idx, surf) in mesh.surfaces.iter().enumerate() {
                if surf.indices.is_empty() || has_cpu_deform(r, surf.shader) {
                    continue;
                }
                if transparent_shader(r, surf.shader) {
                    let b = transform_bounds(surf.bounds, p.matrix);
                    surfaces.push(Surface {
                        bsp_shader: None,
                        shader_start: 0.,
                        range: surf.indices.clone(),
                        shader: surf.shader,
                        lm: None,
                        layer: Layer::World,
                        source: SurfaceSource::StaticProp {
                            mesh: gpu.clone(),
                            instances: vec![(p.matrix, p.color_offset)],
                        },
                        cull_override: None,
                        force_polygon_offset: false,
                        blend_override: None,
                        distance: center_distance(b, rd),
                    });
                } else {
                    opaque_prop_batches
                        .entry((p.mesh_id, surf_idx, surf.shader))
                        .or_default()
                        .push((p.matrix, p.color_offset));
                }
            }
        }
        for ((mesh_id, surf_idx, shader), inst_list) in opaque_prop_batches {
            if let Some(mesh) = m.static_meshes.get(mesh_id)
                && let Some(gpu) = mesh.gpu.as_ref()
                && let Some(surf) = mesh.surfaces.get(surf_idx)
            {
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: 0.,
                    range: surf.indices.clone(),
                    shader,
                    lm: None,
                    layer: Layer::World,
                    source: SurfaceSource::StaticProp {
                        mesh: gpu.clone(),
                        instances: inst_list,
                    },
                    cull_override: None,
                    force_polygon_offset: false,
                    blend_override: None,
                    distance: 0.,
                });
            }
        }
        for dp in &m.deformed_props {
            if visible(dp.bounds) && !dp.indices.is_empty() {
                let base = dynamic.vs.len() as u32;
                let start = dynamic.indices.len() as u32;
                dynamic.vs.extend_from_slice(&dp.vertices);
                dynamic.indices.extend(dp.indices.iter().map(|&i| base + i));
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: 0.,
                    range: start..dynamic.indices.len() as u32,
                    shader: dp.shader,
                    lm: None,
                    layer: Layer::World,
                    source: SurfaceSource::Dynamic,
                    cull_override: None,
                    force_polygon_offset: false,
                    blend_override: None,
                    distance: center_distance(dp.bounds, rd),
                });
            }
        }
        if let Some(sky) = sky_index.and_then(|i| m.skies.get(&i)) {
            for (quad, texture) in crate::sky::skybox(rd.vieworg).iter().zip(sky.faces) {
                if let Some(shader) = texture {
                    surfaces.push(Surface {
                        bsp_shader: None,
                        shader_start: 0.,
                        range: dynamic.polygon(quad),
                        shader,
                        lm: None,
                        layer: Layer::Sky,
                        source: SurfaceSource::Dynamic,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: None,
                        distance: f32::INFINITY,
                    });
                }
            }
            if let Some((parms, shader)) = &sky.clouds {
                let (vs, idx) = crate::sky::cloud_layer(rd.vieworg, parms);
                let base = dynamic.vs.len() as u32;
                let start = dynamic.indices.len() as u32;
                dynamic.vs.extend(vs);
                dynamic.indices.extend(idx.into_iter().map(|i| i + base));
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: 0.,
                    range: start..dynamic.indices.len() as u32,
                    shader: *shader,
                    lm: None,
                    layer: Layer::Sky,
                    source: SurfaceSource::Dynamic,
                    cull_override: Some(CullMode::None),
                    force_polygon_offset: false,
                    blend_override: None,
                    distance: f32::INFINITY,
                });
            }
        }
    }
    for sub in input.skinned_models {
        if sub.renderfx & RF_SHADOW_PLANE as i32 != 0
            || (portal_view && sub.renderfx & RF_FIRST_PERSON as i32 != 0)
        {
            continue;
        }
        let always_visible = sub.renderfx & (RF_DEPTHHACK | RF_FIRST_PERSON) as i32 != 0;
        if !always_visible && !camera.sees(sub.world_bounds) {
            continue;
        }
        let layer = entity_layer(sub.renderfx);
        let distance = center_distance(sub.world_bounds, rd);
        for (range, shader) in sub.passes {
            if range.is_empty() {
                continue;
            }
            surfaces.push(Surface {
                bsp_shader: None,
                shader_start: sub.shader_time,
                range,
                shader,
                lm: None,
                layer,
                source: SurfaceSource::Skinned {
                    mesh: sub.gpu.clone(),
                    matrix: sub.matrix,
                    bone_offset: sub.bone_offset,
                    light_offset: sub.light_offset,
                },
                cull_override: None,
                force_polygon_offset: false,
                blend_override: None,
                distance,
            });
        }
    }
    for (batch, fx, _) in input.models {
        if fx & RF_SHADOW_PLANE as i32 != 0 || (portal_view && fx & RF_FIRST_PERSON as i32 != 0) {
            continue;
        }
        let layer = entity_layer(fx);
        if let Ok(parts) = batch.append_to(&mut dynamic.vs, &mut dynamic.indices) {
            for part in parts {
                if camera.sees(part.bounds) {
                    surfaces.push(Surface {
                        bsp_shader: None,
                        shader_start: 0.,
                        range: part.indices,
                        shader: part.shader,
                        lm: None,
                        layer,
                        source: SurfaceSource::Dynamic,
                        cull_override: None,
                        force_polygon_offset: false,
                        blend_override: None,
                        distance: center_distance(part.bounds, rd),
                    })
                }
            }
        }
    }
    for p in input.polys {
        let b = Bounds::of(&p.vertices);
        if visible(b) {
            surfaces.push(Surface {
                bsp_shader: None,
                shader_start: 0.,
                range: dynamic.polygon(&p.vertices),
                shader: p.shader,
                lm: None,
                layer: Layer::World,
                source: SurfaceSource::Dynamic,
                cull_override: Some(CullMode::None),
                force_polygon_offset: true,
                blend_override: None,
                distance: center_distance(b, rd),
            });
        }
    }
    if !portal_view && rd.rdflags & 1 == 0 {
        for mark in input.terrain_marks.into_marks() {
            let b = Bounds::of(&mark.vertices);
            if camera.sees(b) {
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: 0.,
                    range: dynamic.polygon(&mark.vertices),
                    shader: mark.shader,
                    lm: None,
                    layer: Layer::World,
                    source: SurfaceSource::Dynamic,
                    cull_override: Some(CullMode::None),
                    force_polygon_offset: true,
                    blend_override: None,
                    distance: center_distance(b, rd),
                });
            }
        }
        if let Some(active) = input.active_swipe.take()
            && active.points.len() >= 2
        {
            input.swipes.push(active);
        }
        for swipe in input.swipes {
            let quads = swipe_quads(&swipe);
            if quads.is_empty() {
                continue;
            }
            let start = dynamic.indices.len() as u32;
            let mut b = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for quad in &quads {
                dynamic.polygon(quad);
                let qb = Bounds::of(quad);
                for k in 0..3 {
                    b.0[k] = b.0[k].min(qb.0[k]);
                    b.1[k] = b.1[k].max(qb.1[k]);
                }
            }
            surfaces.push(Surface {
                bsp_shader: None,
                shader_start: 0.,
                range: start..dynamic.indices.len() as u32,
                shader: swipe.shader,
                lm: None,
                layer: Layer::World,
                source: SurfaceSource::Dynamic,
                cull_override: Some(CullMode::None),
                force_polygon_offset: false,
                blend_override: None,
                distance: center_distance(b, rd),
            });
        }
        if !debug_lines.is_empty() {
            let start = dynamic.indices.len() as u32;
            for line in debug_lines {
                if let Some(quad) = debug_line_quad(line, rd) {
                    dynamic.polygon(&quad);
                }
            }
            let end = dynamic.indices.len() as u32;
            if end > start {
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: 0.,
                    range: start..end,
                    shader: 0,
                    lm: None,
                    layer: Layer::World,
                    source: SurfaceSource::Dynamic,
                    cull_override: Some(CullMode::None),
                    force_polygon_offset: false,
                    blend_override: Some(Blend::ALPHA),
                    distance: 0.,
                });
            }
        }
    }
    for sprite in input.sprites {
        if let Some(vertices) = sprite.quad(rd) {
            let b = Bounds::of(&vertices);
            if visible(b) {
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: sprite.shader_time,
                    range: dynamic.polygon(&vertices),
                    shader: sprite.model.shader,
                    lm: None,
                    layer: entity_layer(sprite.renderfx),
                    source: SurfaceSource::Dynamic,
                    cull_override: Some(CullMode::None),
                    force_polygon_offset: false,
                    blend_override: None,
                    distance: center_distance(b, rd),
                });
            }
        }
    }
    for index in input.entities {
        let e = &r.frame_entities[index];
        if e.renderfx & RF_THIRD_PERSON as i32 != 0 {
            continue;
        }
        if e.reType == refEntityType_t_RT_MODEL {
            let Some(m) = map else { continue };
            if e.hModel <= 0 {
                continue;
            }
            let Some(faces) = m.bsp.models.get(e.hModel as usize) else {
                continue;
            };
            let scale = if e.scale == 0. { 1. } else { e.scale };
            let matrix = entity_matrix(e.origin, e.axis, scale);
            let layer = entity_layer(e.renderfx);
            for f in &m.bsp.faces[faces.clone()] {
                if f.indices.is_empty() || m.kinds[f.shader] == crate::sky::SurfaceKind::Hidden {
                    continue;
                }
                let b = transform_bounds(f.bounds, matrix);
                if !visible(b) {
                    continue;
                }
                surfaces.push(Surface {
                    bsp_shader: (e.customShader == 0).then_some(f.shader),
                    shader_start: e.shaderTime,
                    range: f.indices.clone(),
                    shader: if e.customShader != 0 {
                        e.customShader
                    } else {
                        m.shaders[f.shader]
                    },
                    lm: f.lightmap,
                    layer,
                    source: SurfaceSource::InlineModel { matrix },
                    cull_override: None,
                    force_polygon_offset: false,
                    blend_override: None,
                    distance: center_distance(b, rd),
                });
            }
        } else if let Some(vertices) = entity_quad(e, rd) {
            let b = Bounds::of(&vertices);
            if visible(b) {
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: e.shaderTime,
                    range: dynamic.polygon(&vertices),
                    shader: e.customShader,
                    lm: None,
                    layer: entity_layer(e.renderfx),
                    source: SurfaceSource::Dynamic,
                    cull_override: Some(CullMode::None),
                    force_polygon_offset: false,
                    blend_override: None,
                    distance: center_distance(b, rd),
                });
            }
        }
    }
    // Keep each surface's stages contiguous and draw translucent surfaces back to front.
    let transparent = |s: &Surface| {
        s.blend_override.is_some_and(|b| b != Blend::OPAQUE) || transparent_shader(r, s.shader)
    };
    surfaces.sort_by(|a, b| {
        a.layer
            .cmp(&b.layer)
            .then_with(|| match (transparent(a), transparent(b)) {
                (true, true) => b.distance.total_cmp(&a.distance),
                (x, y) => x.cmp(&y),
            })
    });
    let white = &r.ui.texture(0).group.world;
    let mut draws = Vec::new();
    let mut instances = Vec::new();
    for mut s in surfaces {
        let seconds = (f64::from(rd.time) / 1000. - f64::from(s.shader_start)).max(0.);
        let material = material_for(r, s.shader);
        if has_any_deform(r, s.shader) {
            let mut deforms = material
                .as_deref()
                .map(|m| m.deforms.clone())
                .unwrap_or_default();
            if r.autosprites.contains(&s.shader)
                && !deforms
                    .iter()
                    .any(|d| matches!(d, Deform::AutoSprite | Deform::AutoSprite2))
            {
                deforms.push(Deform::AutoSprite);
            }
            if !deforms.iter().any(|d| !matches!(d, Deform::Move { .. })) {
                let mut delta = [0.0f32; 3];
                for deform in &deforms {
                    if let Deform::Move { dir, wave } = *deform {
                        let scale = wave.eval(seconds);
                        for k in 0..3 {
                            delta[k] += dir[k] * scale;
                        }
                    }
                }
                match &mut s.source {
                    SurfaceSource::World => {
                        s.source = SurfaceSource::InlineModel {
                            matrix: translation_matrix(delta),
                        };
                    }
                    SurfaceSource::Dynamic => {
                        s.source = SurfaceSource::DynamicTransformed {
                            matrix: translation_matrix(delta),
                        };
                    }
                    SurfaceSource::DynamicTransformed { matrix }
                    | SurfaceSource::InlineModel { matrix }
                    | SurfaceSource::Skinned { matrix, .. } => {
                        for k in 0..3 {
                            matrix[3][k] += delta[k];
                        }
                    }
                    SurfaceSource::StaticProp {
                        instances: prop_insts,
                        ..
                    } => {
                        for (mat, _) in prop_insts.iter_mut() {
                            for k in 0..3 {
                                mat[3][k] += delta[k];
                            }
                        }
                    }
                }
            } else {
                let extracted = match &s.source {
                    SurfaceSource::World => map.map(|m| (&m.bsp.vertices, &m.bsp.indices, None)),
                    SurfaceSource::InlineModel { matrix } => {
                        map.map(|m| (&m.bsp.vertices, &m.bsp.indices, Some(*matrix)))
                    }
                    SurfaceSource::Dynamic => Some((&dynamic.vs, &dynamic.indices, None)),
                    SurfaceSource::DynamicTransformed { matrix } => {
                        Some((&dynamic.vs, &dynamic.indices, Some(*matrix)))
                    }
                    SurfaceSource::StaticProp { .. } | SurfaceSource::Skinned { .. } => None,
                };
                if let Some((src_vs, src_indices, xform)) = extracted
                    && let Some(idx_slice) =
                        src_indices.get(s.range.start as usize..s.range.end as usize)
                {
                    let mut local_vs = Vec::new();
                    let mut local_indices = Vec::with_capacity(idx_slice.len());
                    let mut remap = HashMap::new();
                    for &vi in idx_slice {
                        let mapped = *remap.entry(vi).or_insert_with(|| {
                            let mut v = src_vs[vi as usize];
                            if let Some(mat) = xform {
                                v.xyz = transform_point(mat, v.xyz);
                            }
                            let id = local_vs.len() as u32;
                            local_vs.push(v);
                            id
                        });
                        local_indices.push(mapped);
                    }
                    let force_two_sided =
                        apply_deforms_cpu(&mut local_vs, &mut local_indices, &deforms, seconds, rd);
                    if force_two_sided {
                        s.cull_override = Some(CullMode::None);
                    }
                    if !local_indices.is_empty() {
                        let base = dynamic.vs.len() as u32;
                        let start = dynamic.indices.len() as u32;
                        dynamic.vs.extend(local_vs);
                        dynamic
                            .indices
                            .extend(local_indices.into_iter().map(|i| base + i));
                        s.range = start..dynamic.indices.len() as u32;
                        s.source = SurfaceSource::Dynamic;
                    }
                }
            }
        }
        let cull = if matches!(s.layer, Layer::Sky | Layer::ShadowFinish) {
            CullMode::None
        } else {
            s.cull_override
                .unwrap_or_else(|| material.as_deref().map_or(CullMode::Back, |m| m.cull))
        };
        let polygon_offset =
            s.force_polygon_offset || material.as_deref().is_some_and(|m| m.polygon_offset);
        let lm = s.lm.and_then(|i| map?.maps.get(i)).unwrap_or(white);
        let rt_mat = |blend| {
            if s.layer == Layer::Sky {
                return [0.; 4];
            }
            let opaque = blend == Blend::OPAQUE;
            if let Some((m, i)) = map.zip(s.bsp_shader) {
                return m.rt_materials[i][usize::from(opaque)];
            }
            rt_bvh::classify_material(
                r.ui.texture(s.shader).name.to_str().unwrap_or_default(),
                0,
                0,
                opaque,
                s.layer == Layer::Viewmodel,
            )
        };
        let mut emit_draw = |uv_row0: [f32; 4],
                             uv_row1: [f32; 4],
                             tc_gen: TcGen,
                             rt_mat_val: [f32; 4],
                             diffuse: wgpu::BindGroup,
                             lightmap: wgpu::BindGroup,
                             blend: Blend,
                             alpha: AlphaTest| {
            let (draw_source, instance_range) = match &s.source {
                SurfaceSource::World => (DrawSource::World, None),
                SurfaceSource::Dynamic => (DrawSource::Dynamic, None),
                SurfaceSource::DynamicTransformed { matrix } => {
                    let start = instances.len() as u32;
                    instances.push(DrawInstance::transformed(
                        *matrix, uv_row0, uv_row1, rt_mat_val, tc_gen,
                    ));
                    (DrawSource::Dynamic, Some(start..start + 1))
                }
                SurfaceSource::InlineModel { matrix } => {
                    let start = instances.len() as u32;
                    instances.push(DrawInstance::transformed(
                        *matrix, uv_row0, uv_row1, rt_mat_val, tc_gen,
                    ));
                    (DrawSource::World, Some(start..start + 1))
                }
                SurfaceSource::StaticProp {
                    mesh,
                    instances: prop_insts,
                } => {
                    let start = instances.len() as u32;
                    for &(mat, color_offset) in prop_insts {
                        instances.push(DrawInstance::static_prop(
                            mat,
                            color_offset,
                            uv_row0,
                            uv_row1,
                            rt_mat_val,
                            tc_gen,
                        ));
                    }
                    let end = instances.len() as u32;
                    (DrawSource::Mesh(mesh.clone()), Some(start..end))
                }
                SurfaceSource::Skinned {
                    mesh,
                    matrix,
                    bone_offset,
                    light_offset,
                } => {
                    let start = instances.len() as u32;
                    instances.push(DrawInstance::skinned(
                        *matrix,
                        *bone_offset,
                        *light_offset,
                        uv_row0,
                        uv_row1,
                        rt_mat_val,
                        tc_gen,
                    ));
                    (DrawSource::Skinned(mesh.clone()), Some(start..start + 1))
                }
            };
            draws.push(Draw {
                rt_mat: rt_mat_val,
                uv_row0,
                uv_row1,
                tc_gen,
                cull,
                polygon_offset,
                layer: s.layer,
                source: draw_source,
                indices: s.range.clone(),
                instance_range,
                diffuse,
                lightmap,
                blend,
                alpha,
            });
        };
        if let Some(stages) = r.ui.stages.get(&s.shader) {
            let primary = stages
                .first()
                .map(|stage| rt_mat(stage.definition.blend))
                .unwrap_or_default();
            for (i, stage) in stages.iter().enumerate() {
                let def = &stage.definition;
                let h = stage.handles[def.frame(seconds, stage.handles.len())];
                let stage_rt_mat = if i == 0 {
                    primary
                } else if i == 1
                    && primary[2] == 1.
                    && matches!(def.blend, Blend::ADD | Blend::SRC_ALPHA_ADD)
                    && stages[0].definition.frames == def.frames
                {
                    // The same wave texture is registered under two GPU handles.
                    [0., 0., 1., 0.]
                } else {
                    [0.; 4]
                };
                let (uv_row0, uv_row1) =
                    DrawInstance::uv_rows(def.uv_matrix(seconds), def.turb(seconds));
                emit_draw(
                    uv_row0,
                    uv_row1,
                    def.tc_gen,
                    stage_rt_mat,
                    diffuse_group(r, h).clone(),
                    if def.lightmap { lm } else { white }.clone(),
                    s.blend_override.unwrap_or(def.blend),
                    def.test,
                );
            }
        } else {
            let blend = s.blend_override.unwrap_or(Blend::OPAQUE);
            emit_draw(
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
                rt_mat(blend),
                diffuse_group(r, s.shader).clone(),
                lm.clone(),
                blend,
                AlphaTest::None,
            );
        }
    }
    let shadow_mode = unsafe { r.shadows.as_ref() }.map_or(0, |cv| cv.integer);
    if shadow_mode == 2 && r.stencil_bits >= 4 {
        // RB_RenderDrawSurfList runs RB_ShadowFinish before and after the flares.
        // Its quad is ten units from the eye, so foreground viewmodels retain their color.
        let [forward, left, up] = rd.viewaxis;
        let quad =
            [[-100., 100.], [100., 100.], [100., -100.], [-100., -100.]].map(|[x, y]| Vertex {
                xyz: array::from_fn(|i| rd.vieworg[i] + 10. * forward[i] - x * left[i] + y * up[i]),
                ..Default::default()
            });
        let range = dynamic.polygon(&quad);
        for _ in 0..2 {
            draws.push(Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull: CullMode::None,
                polygon_offset: false,
                rt_mat: [0.; 4],
                layer: Layer::ShadowFinish,
                source: DrawSource::Dynamic,
                indices: range.clone(),
                instance_range: None,
                diffuse: white.clone(),
                lightmap: white.clone(),
                blend: Blend::FILTER,
                alpha: AlphaTest::None,
            });
        }
    }
    let mut uniforms = Uniform {
        fog_color: [
            rd.farplane_color[0],
            rd.farplane_color[1],
            rd.farplane_color[2],
            1.,
        ],
        fog: [
            rd.farplane_bias,
            if fog { rd.farplane_distance } else { 0. },
        ],
        foliage: r.ui.foliage_thresholds,
        matrix: camera.matrix,
        lights: [Light::default(); 32],
        counts: [input.lights.len() as u32, 0, 0, 0],
    };
    uniforms.lights[..input.lights.len()].copy_from_slice(&input.lights);
    let (rt_mode, [shadows, ao, reflections, gi, bump]) = r.rt_settings();
    let rt = (rt_mode != 0)
        .then(|| world.and_then(|m| m.rt.clone()))
        .flatten();
    let rt_uniform = rt.as_ref().map_or_else(RtUniform::default, |rt| {
        let sky = &rt.sky_env;
        let mut points = [Light::default(); 8];
        let mut cones = [[0.; 4]; 8];
        let mut count = 0;
        if let Some(map) = world.filter(|_| rt_mode != 0) {
            let light_fade = |origin: V3, radius: f32| {
                let offset = array::from_fn(|i| origin[i] - rd.vieworg[i]);
                ((2048. + radius - dot(offset, offset).sqrt()) / 512.).clamp(0., 1.)
            };
            for (position_radius, color) in
                map.bsp
                    .lighting
                    .nearest_points(rd.vieworg, 8, |origin, radius| {
                        let bounds = Bounds(origin.map(|v| v - radius), origin.map(|v| v + radius));
                        light_fade(origin, radius) > 0. && visible(bounds)
                    })
            {
                let [x, y, z, radius] = position_radius;
                let fade = light_fade([x, y, z], radius);
                cones[count] = map.bsp.lighting.spot_cone(color[3] as usize);
                let color = [color[0] * fade, color[1] * fade, color[2] * fade, 1.];
                points[count] = Light {
                    position_radius,
                    color,
                };
                count += 1;
            }
        }
        let vec4 = |[x, y, z]: V3, w| [x, y, z, w];
        RtUniform {
            camera_pos: vec4(rd.vieworg, rd.time as f32 * 0.001),
            sun_dir: vec4(sky.sun_dir, sky.sun_strength),
            sun_color: vec4(sky.sun_color, 1.),
            sky_zenith: vec4(sky.zenith, 0.),
            sky_horizon: vec4(sky.horizon, 0.),
            params: [shadows, ao, reflections, f32::from(sky.has_sky_tex)],
            counts: [rt_mode, rt.node_count, rt.tri_count, count as u32],
            effects: [gi, bump, sky.sun_disk, rt_bvh::luminance(sky.horizon)],
            points,
            cones,
        }
    });
    Some((
        Scene {
            rt,
            rt_uniform,
            rt_scale: r.rt_scale(),
            camera_pos: Some(rd.vieworg),
            portal_background: portal_view,
            clear_stencil: shadow_mode == 3,
            viewport,
            uniforms,
            draws,
            instances,
            bones: input.bones,
            entity_lights: input.entity_lights,
            prop_colors: world.and_then(|m| m.prop_colors.clone()),
            world: world.and_then(|m| m.mesh.clone()),
            dynamic: None,
            dynamic_vertices: dynamic.vs,
            dynamic_indices: dynamic.indices,
        },
        portal,
    ))
}
fn entity_layer(flags: i32) -> Layer {
    if flags & RF_DEPTHHACK as i32 != 0 {
        Layer::Viewmodel
    } else {
        Layer::World
    }
}

impl Sprite {
    fn quad(&self, rd: &refdef_t) -> Option<[Vertex; 4]> {
        use assets::SpriteGen::*;
        let [forward, left, up] = rd.viewaxis;
        let (right, up): (V3, V3) = match self.model.mode {
            Parallel => (left.map(|v| -v), up),
            Oriented => (self.axis[1], self.axis[2]),
            ParallelOriented => {
                let [_, y, z] = self.axis[1];
                let len = y.hypot(z);
                if len <= f32::EPSILON {
                    return None;
                }
                let (c, s) = (y / len, z / len);
                (
                    array::from_fn(|i| left[i] * c + up[i] * s),
                    array::from_fn(|i| up[i] * c - left[i] * s),
                )
            }
            ParallelUpright => {
                let [x, y, z] = forward;
                let len = x.hypot(y);
                if z.abs() > 0.999 || len <= f32::EPSILON {
                    return None;
                }
                ([y / len, -x / len, 0.], [0., 0., 1.])
            }
        };
        let [w, h] = self.model.half_size.map(|s| s * self.scale);
        Some(
            [[0., 0.], [1., 0.], [1., 1.], [0., 1.]].map(|[u, v]| Vertex {
                xyz: array::from_fn(|i| {
                    self.origin[i] + (2. * u - 1.) * w * right[i] + (1. - 2. * v) * h * up[i]
                }),
                uv: [u, v],
                lm: [0.; 2],
                color: self.color,
            }),
        )
    }
}
#[allow(non_upper_case_globals)] // bindgen preserves the engine enum names
fn entity_quad(e: &refEntity_t, rd: &refdef_t) -> Option<[Vertex; 4]> {
    let positions = match e.reType {
        refEntityType_t_RT_SPRITE => {
            let (sin, cos) = e.rotation.to_radians().sin_cos();
            [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)].map(|(x, y)| {
                array::from_fn(|i| {
                    e.origin[i]
                        + e.radius
                            * ((x * cos + y * sin) * rd.viewaxis[1][i]
                                + (y * cos - x * sin) * rd.viewaxis[2][i])
                })
            })
        }
        refEntityType_t_RT_BEAM | refEntityType_t_RT_RAIL_CORE | refEntityType_t_RT_LIGHTNING => {
            let axis: V3 = array::from_fn(|i| e.oldorigin[i] - e.origin[i]);
            let eye: V3 = array::from_fn(|i| rd.vieworg[i] - e.origin[i]);
            let side: V3 = array::from_fn(|i| {
                axis[(i + 1) % 3] * eye[(i + 2) % 3] - axis[(i + 2) % 3] * eye[(i + 1) % 3]
            });
            let length = dot(side, side).sqrt();
            if length <= f32::EPSILON {
                return None;
            }
            let radius = if e.radius > 0. {
                e.radius
            } else {
                (e.frame.max(1) as f32) * 0.5
            };
            [
                (e.origin, -1.),
                (e.oldorigin, -1.),
                (e.oldorigin, 1.),
                (e.origin, 1.),
            ]
            .map(|(p, t)| array::from_fn(|i| p[i] + side[i] * t * radius / length))
        }
        _ => return None,
    };
    let tex = [[1., 1.], [0., 1.], [0., 0.], [1., 0.]];
    Some(array::from_fn(|i| Vertex {
        xyz: positions[i],
        uv: tex[i],
        lm: [0.; 2],
        color: e.shaderRGBA,
    }))
}

/// Match `R_ColorShiftLightingBytes` (default LDR shift = 1 with hue-preserving saturation).
pub(crate) fn color_shift_lighting_bytes(src: [u8; 3]) -> [u8; 3] {
    let mut r = u32::from(src[0]) << 1;
    let mut g = u32::from(src[1]) << 1;
    let mut b = u32::from(src[2]) << 1;
    if (r | g | b) > 255 {
        let max = r.max(g).max(b);
        r = r * 255 / max;
        g = g * 255 / max;
        b = b * 255 / max;
    }
    [r as u8, g as u8, b as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightmap_overbright_shift_matches_engine() {
        assert_eq!(color_shift_lighting_bytes([0, 0, 0]), [0, 0, 0]);
        assert_eq!(color_shift_lighting_bytes([64, 32, 16]), [128, 64, 32]);
        assert_eq!(color_shift_lighting_bytes([128, 64, 32]), [255, 127, 63]);
        assert_eq!(color_shift_lighting_bytes([255, 128, 0]), [255, 128, 0]);
    }

    #[test]
    fn ffi_guard_catches_panics_and_returns_fallback() {
        assert_eq!(guard(42, || 7), 7);
        assert_eq!(guard(42, || panic!("boom")), 42);
        guard_void(|| panic!("void boom"));
    }

    #[test]
    fn lighting_callbacks_return_safe_defaults_without_map() {
        let mut smoke = [0.0f32; 3];
        let origin = [10., 20., 30.];
        unsafe { GetLightingForSmoke(smoke.as_mut_ptr(), origin.as_ptr()) };
        assert_eq!(smoke, [1.0, 1.0, 1.0]);

        let mut decal = [0.0f32; 3];
        let facing = [0., 0., 1.];
        unsafe { GetLightingForDecal(decal.as_mut_ptr(), facing.as_ptr(), origin.as_ptr()) };
        assert_eq!(decal, [255.0, 255.0, 255.0]);

        let mut pt = origin;
        let mut amb = [9.0f32; 3];
        let mut dir_c = [9.0f32; 3];
        let mut dir = [9.0f32; 3];
        let ok = unsafe {
            LightForPoint(
                pt.as_mut_ptr(),
                amb.as_mut_ptr(),
                dir_c.as_mut_ptr(),
                dir.as_mut_ptr(),
            )
        };
        assert_eq!(ok, 0);
        assert_eq!(amb, [0.; 3]);
        assert_eq!(dir_c, [0.; 3]);
        assert_eq!(dir, [0.; 3]);
    }

    #[test]
    fn swipe_quads_fade_and_expire_points() {
        let swipe = Swipe {
            time: 100.,
            life: 50.,
            shader: 5,
            points: vec![
                ([0., 0., 0.], [0., 10., 0.], 40.),    // expired (f = -0.2)
                ([10., 0., 0.], [10., 10., 0.], 75.),  // half life (alpha ~ 128)
                ([20., 0., 0.], [20., 10., 0.], 100.), // full life (alpha = 255)
            ],
        };
        let quads = swipe_quads(&swipe);
        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0][0].xyz, [10., 0., 0.]);
        assert_eq!(quads[0][0].color[3], 128);
        assert_eq!(quads[0][2].xyz, [20., 10., 0.]);
        assert_eq!(quads[0][2].color[3], 255);
    }

    #[test]
    fn deform_move_and_autosprite2_transform_vertices() {
        let mut rd: refdef_t = unsafe { std::mem::zeroed() };
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        // Tall vertical rectangle along Z, short edge along X (depth), so AutoSprite2
        // pivots its short edge onto the Y (screen horizontal) axis.
        let mut vs = vec![
            Vertex {
                xyz: [-1., 0., 0.],
                uv: [0., 0.],
                ..Default::default()
            },
            Vertex {
                xyz: [1., 0., 0.],
                uv: [1., 0.],
                ..Default::default()
            },
            Vertex {
                xyz: [1., 0., 20.],
                uv: [1., 1.],
                ..Default::default()
            },
            Vertex {
                xyz: [-1., 0., 20.],
                uv: [0., 1.],
                ..Default::default()
            },
        ];
        let mut indices = vec![0, 1, 2, 0, 2, 3];
        let two_sided = apply_deforms_cpu(
            &mut vs,
            &mut indices,
            &[
                Deform::AutoSprite2,
                Deform::Move {
                    dir: [0., 0., 5.],
                    wave: assets::Wave {
                        shape: assets::WaveShape::Square,
                        base: 1.,
                        amplitude: 0.,
                        phase: 0.,
                        frequency: 0.,
                    },
                },
            ],
            0.,
            &rd,
        );
        assert!(two_sided);
        assert_eq!(vs.len(), 4);
        // After AutoSprite2 pivoting around Z with view forward = +X, minor axis = +/-Y,
        // so all X coordinates collapse to 0 and Y spans [-1, +1], shifted +5 in Z.
        for v in &vs {
            assert!(v.xyz[0].abs() < 1e-4);
            assert!((v.xyz[1].abs() - 1.).abs() < 1e-4);
            assert!((v.xyz[2] - 5.).abs() < 1e-4 || (v.xyz[2] - 25.).abs() < 1e-4);
        }
    }

    #[test]
    fn noworldmodel_lighting_overrides_dark_world_samples_for_skinned_and_cpu_models() {
        let mut entity_lights = vec![
            GpuEntityLighting::default(),
            GpuEntityLighting {
                ambient_count: [10., 20., 30., 2.],
                shader_rgba: [0.5, 0.25, 1., 0.75],
                light_axis: [[1., 0., 0., 0.]; 8],
                light_color: [[40., 40., 40., 0.]; 8],
            },
        ];
        let mut models = vec![(
            crate::tiki::Batch {
                vertices: vec![
                    Vertex {
                        color: [0, 0, 0, 255],
                        ..Default::default()
                    },
                    Vertex {
                        color: [12, 34, 56, 255],
                        ..Default::default()
                    },
                ],
                indices: vec![0, 1],
                surfaces: Vec::new(),
            },
            0,
            [255, 255, 255, 255],
        )];

        apply_noworldmodel_lighting_slices(
            [(0, [255, 255, 255, 255]), (1, [128, 64, 255, 200])],
            &mut entity_lights,
            &mut models,
        );

        assert_eq!(
            entity_lights[0],
            GpuEntityLighting::unlit([255, 255, 255, 255])
        );
        assert_eq!(
            entity_lights[1],
            GpuEntityLighting::unlit([128, 64, 255, 200])
        );
        assert!(
            models[0]
                .0
                .vertices
                .iter()
                .all(|v| v.color == [255, 255, 255, 255])
        );
    }
}
