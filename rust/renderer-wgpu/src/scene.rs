//! Scene submissions own their input. Sealed views retain their GPU resources
//! until EndFrame, including when ClearScene starts another view in the frame.
use crate::{
    IMPORTS,
    abi::*,
    assets::{self, AlphaTest, Blend},
    renderer::Renderer,
    rt_bvh::{self, Bvh, RtUniform},
    with,
    world::{Bounds, Camera, MAP_BYTES, V3, Vertex, World, dot},
    world_gpu::{Draw, Layer, Light, Mesh, RtResources, Scene, Uniform},
};
use std::{array, ffi::c_char, ops::Range, ptr, sync::Arc};
pub struct Map {
    pub bsp: World,
    rt: Option<Arc<RtResources>>,
    rt_materials: Vec<[[f32; 4]; 2]>,
    mesh: Option<Mesh>,
    shaders: Vec<i32>,
    maps: Vec<wgpu::BindGroup>,
    props: Vec<crate::tiki::Surface>,
    kinds: Vec<crate::sky::SurfaceKind>,
    skies: std::collections::HashMap<usize, Sky>,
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
#[derive(Default)]
pub struct Submission {
    polys: Vec<Polygon>,
    entities: Vec<usize>,
    models: Vec<(crate::tiki::Batch, i32)>,
    sprites: Vec<Sprite>,
    lights: Vec<Light>,
    verts: usize,
}
struct Surface {
    bsp_shader: Option<usize>,
    shader_start: f32,
    range: Range<u32>,
    shader: i32,
    lm: Option<usize>,
    layer: Layer,
    dynamic: bool,
    distance: f32,
}

fn world_bvh(
    r: &Renderer,
    bsp: &World,
    kinds: &[crate::sky::SurfaceKind],
    shaders: &[i32],
    props: &[crate::tiki::Surface],
) -> Bvh {
    let mut triangles = Vec::new();
    let mut props_kept = 0;
    let mut props_filtered = 0;
    let mut add =
        |range: &Range<u32>, shader, name: &str, flags, contents, lightmap, prop: bool| {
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
            if !rt_bvh::casts_shadow(name, flags, contents, opaque) {
                return;
            }
            let albedo = r.ui.texture(shader).albedo;
            for indices in bsp.indices[range.start as usize..range.end as usize]
                .as_chunks::<3>()
                .0
            {
                let vertices = indices.map(|i| &bsp.vertices[i as usize]);
                let lighting: V3 = if let Some(lm) = lightmap {
                    let uv = array::from_fn(|i| vertices.iter().map(|v| v.lm[i]).sum::<f32>() / 3.);
                    rt_bvh::sample_lightmap_rgb(&bsp.maps, lm, uv)
                } else {
                    array::from_fn(|i| {
                        vertices.iter().map(|v| f32::from(v.color[i])).sum::<f32>() / (3. * 255.)
                    })
                };
                let [a, b, c] = vertices.map(|v| v.xyz);
                if let Some(tri) =
                    rt_bvh::triangle(a, b, c, array::from_fn(|i| albedo[i] * lighting[i]), flags)
                {
                    if (prop || foliage) && !rt_bvh::prop_casts(&tri) {
                        props_filtered += usize::from(prop);
                        continue;
                    }
                    if prop {
                        props_kept += 1;
                    }
                    triangles.push(tri);
                }
            }
        };
    for f in bsp.faces.iter().chain(&bsp.terrain) {
        let i = f.shader;
        if kinds[i] == crate::sky::SurfaceKind::OpaqueCandidate {
            add(
                &f.indices,
                shaders[i],
                &bsp.shaders[i],
                bsp.shader_flags[i],
                bsp.shader_contents[i],
                f.lightmap,
                false,
            );
        }
    }
    for p in props {
        add(
            &p.indices,
            p.shader,
            r.ui.texture(p.shader).name.to_str().unwrap_or_default(),
            0,
            0,
            None,
            true,
        );
    }
    crate::log(&format!(
        "wgpu rt casters: {} BSP/terrain, {props_kept} static prop, {props_filtered} small prop triangles filtered\n",
        triangles.len() - props_kept
    ));
    Bvh::build(triangles)
}

pub extern "C" fn LoadWorld(path: *const c_char) {
    let path = assets::name(path);
    let ri = IMPORTS.get();
    let result = with(|r| {
        r.map = None;
        r.submission = Default::default();
        let external = std::mem::replace(&mut r.pending_vis, ptr::null());
        Some((|| {
            let bytes = assets::read(&ri, &path).ok_or("could not read BSP")?;
            let mut bsp = World::parse(&bytes)?;
            let engine = unsafe { crate::tiki::Engine::new(&ri) };
            let static_models = crate::tiki::StaticModels::parse(&bytes)?;
            let mut baked = static_models.bake(
                engine,
                |s| r.shader(&ri, s),
                |_, name, why| crate::log(&format!("wgpu static {name:?}: {why}\n")),
            )?;
            for v in &mut baked.vertices {
                let [r, g, b, _] = v.color;
                v.color[..3].copy_from_slice(&color_shift_lighting_bytes([r, g, b]));
            }
            let props = baked.append_to(&mut bsp.vertices, &mut bsp.indices)?;
            crate::log(&format!(
                "wgpu world: {} terrain groups, {} prop surfaces, {} leaf references\n",
                bsp.terrain.len(),
                props.len(),
                static_models.references.len()
            ));
            drop(bytes);
            let mut kinds = Vec::new();
            let mut skies = std::collections::HashMap::new();
            let mut portals = Vec::new();
            let mut probe_faces: [Option<image::RgbaImage>; 6] = Default::default();
            for (name, &flags) in bsp.shaders.iter().zip(&bsp.shader_flags) {
                let material = r
                    .materials
                    .get(&assets::shader_key(name))
                    .cloned()
                    .unwrap_or_default();
                let kind = material.sky.surface_kind(flags);
                let index = kinds.len();
                kinds.push(kind);
                portals.push(material.sky.portal_sky);
                if kind == crate::sky::SurfaceKind::Sky
                    && let Some(parms) = material.sky.parms
                {
                    let mut faces = [None; 6];
                    if let Some(base) = &parms.farbox {
                        let decoded = crate::sky::box_images(base).map(|path| {
                            let img = assets::decode(&ri, &path, r.image_options);
                            (path, img)
                        });
                        for (out, (path, image)) in faces.iter_mut().zip(&decoded) {
                            *out = image
                                .as_ref()
                                .and_then(|img| r.ui.upload(path, img, true, None));
                        }
                        // Pick one coherent farbox, preferring the most complete set.
                        if faces.iter().flatten().count() > probe_faces.iter().flatten().count() {
                            probe_faces = decoded.map(|(_, img)| img);
                        }
                    }
                    let clouds =
                        (!material.stages.is_empty()).then(|| (parms, r.shader(&ri, name)));
                    skies.insert(index, Sky { faces, clouds });
                }
            }
            // CM_VisibilityPointer supplies the current map's row data, without
            // a header. The validated BSP header supplies its length.
            if !external.is_null() && !bsp.vis.is_empty() {
                let len = bsp.vis.len();
                bsp.vis
                    .copy_from_slice(unsafe { std::slice::from_raw_parts(external, len) });
            }
            let mesh = Mesh::new(&r.ui.gpu.device, &bsp.vertices, &bsp.indices);
            if mesh.is_none() && !bsp.indices.is_empty() {
                return Err("world geometry exceeds adapter limit");
            }
            let shaders: Vec<_> = bsp.shaders.iter().map(|name| r.shader(&ri, name)).collect();
            let mut maps = Vec::new();
            let mut rgba = vec![255; 128 * 128 * 4];
            for rgb in bsp.maps.as_chunks_mut::<MAP_BYTES>().0 {
                for (dst, src) in rgba
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(rgb.as_chunks_mut::<3>().0)
                {
                    *src = color_shift_lighting_bytes(*src);
                    dst[..3].copy_from_slice(src);
                }
                let tex = r.ui.gpu.create_picture(128, 128, true);
                r.ui.gpu.write_picture(&tex, &rgba);
                maps.push(tex.groups.world);
            }
            let sky_env = rt_bvh::build_sky_environment(
                bsp.lighting.sun(),
                &probe_faces.each_ref().map(Option::as_ref),
                bsp.lighting.fog_color,
            );
            let start = std::time::Instant::now();
            let bvh = world_bvh(r, &bsp, &kinds, &shaders, &props);
            crate::log(&format!(
                "wgpu rt: {} tris, {} BVH nodes in {:.1} ms\n",
                bvh.real_tris,
                if bvh.is_empty() { 0 } else { bvh.nodes.len() },
                start.elapsed().as_secs_f64() * 1000.
            ));
            let gpu = &r.ui.gpu;
            let rt =
                match RtResources::new(&gpu.device, &gpu.queue, &gpu.world.rt_layout, bvh, sky_env)
                {
                    Ok(rt) => Some(Arc::new(rt)),
                    Err(error) => {
                        crate::log(&format!("wgpu rt disabled for this map: {error}\n"));
                        None
                    }
                };
            let rt_materials = bsp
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
            bsp.maps = Vec::new();
            r.map = Some(Map {
                rt,
                rt_materials,
                props,
                kinds,
                skies,
                portals,
                bsp,
                mesh,
                shaders,
                maps,
            });
            Ok(())
        })())
    });
    if let Some(Err(error)) = result {
        crate::log(&format!("Loading {path} failed: {error}\n"));
        if let Some(drop_client) = ri.Error {
            unsafe { drop_client(1, c"wgpu: could not load BSP (see console)".as_ptr()) };
        }
    }
}
pub extern "C" fn SetWorldVisData(vis: *const u8) {
    with(|r| r.pending_vis = vis);
}
pub extern "C" fn MapVersion() -> i32 {
    with(|r| r.map.as_ref().map_or(0, |m| m.bsp.version))
}
pub unsafe extern "C" fn inPVS(a: *const f32, b: *const f32) -> qboolean {
    let (Some(a), Some(b)) = (unsafe { a.cast::<V3>().as_ref() }, unsafe {
        b.cast::<V3>().as_ref()
    }) else {
        return 0;
    };
    with(|r| {
        r.map
            .as_ref()
            .is_some_and(|m| m.bsp.pvs(m.bsp.cluster(*a), m.bsp.cluster(*b))) as qboolean
    })
}
use crate::tiki::{Engine, Entity, ModelName, Registered, Registration};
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
        r.models.register(engine, &name, how, |_| other)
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
    register_init(name, Registration::Client)
}
pub extern "C" fn RegisterServerModel(name: *const c_char) -> i32 {
    register_init(name, Registration::Server)
}
pub extern "C" fn UnregisterServerModel(h: i32) {
    let ri = IMPORTS.get();
    if let Some(t) = with(|r| r.models.unregister_server(h)) {
        unsafe { Engine::new(&ri) }.end(t)
    }
}
pub extern "C" fn FreeModels() {
    let ri = IMPORTS.get();
    let models = with(|r| r.models.clear());
    for t in models {
        unsafe { Engine::new(&ri) }.end(t)
    }
}
pub unsafe extern "C" fn SpawnEffectModel(
    name: *const c_char,
    pos: *mut f32,
    axis: *mut V3,
) -> i32 {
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
}
pub extern "C" fn R_Model_GetHandle(h: i32) -> *mut dtiki_t {
    with(|r| r.models.tiki(h)).map_or(ptr::null_mut(), |t| t.as_ptr())
}
pub extern "C" fn ModelRadius(h: i32) -> f32 {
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
}
pub extern "C" fn GetModelName(h: i32) -> *const c_char {
    with(|r| Some(r.models.name(h).as_ptr())).unwrap_or(c"".as_ptr())
}
pub unsafe extern "C" fn ForceUpdatePose(e: *mut refEntity_t) {
    if let Some(e) = unsafe { e.as_ref() } {
        unsafe { Engine::new(&IMPORTS.get()).pose(Entity::from_engine(e)) };
    }
}
pub unsafe extern "C" fn TIKI_Orientation(e: *mut refEntity_t, tag: i32) -> orientation_t {
    unsafe {
        e.as_ref().map_or_else(crate::stubs::identity, |e| {
            Engine::new(&IMPORTS.get()).orientation(Entity::from_engine(e), tag)
        })
    }
}
pub unsafe extern "C" fn TIKI_IsOnGround(
    e: *mut refEntity_t,
    tag: i32,
    threshold: f32,
) -> qboolean {
    unsafe {
        e.as_ref()
            .is_some_and(|e| {
                Engine::new(&IMPORTS.get()).on_ground(Entity::from_engine(e), tag, threshold)
            })
            .into()
    }
}
pub unsafe extern "C" fn AddRefSpriteToScene(ent: *const refEntity_t) {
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
}
pub extern "C" fn ClearScene() {
    with(|r| r.submission = Default::default());
}
pub const ENTITY_LIMIT: usize = ENTITYNUM_WORLD as usize;
pub unsafe extern "C" fn AddRefEntityToScene(ent: *const refEntity_t, parent: i32) {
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
            if e.tiki.is_null() {
                e.tiki = r
                    .models
                    .tiki(e.hModel)
                    .map_or(ptr::null_mut(), |t| t.as_ptr());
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
                        let scale =
                            unsafe { r.entity_light_scale.as_ref() }.map_or(1.3, |v| v.value) * 2.;
                        m.bsp.lighting.sample(
                            &ri,
                            origin,
                            trace_origin,
                            m.bsp.light_at(origin),
                            scale,
                        )
                    },
                );
                let result = unsafe {
                    Engine::new(&ri).skin(Entity::from_engine(&e), &ambient, |name| {
                        r.shader(&ri, name)
                    })
                };
                if let Ok(batch) = result {
                    r.submission.models.push((batch, e.renderfx));
                }
            }
        }
        r.submission.entities.push(r.frame_entities.len());
        r.frame_entities.push(e);
    });
}
pub extern "C" fn GetRenderEntity(number: i32) -> *mut refEntity_t {
    with(|r| {
        r.frame_entities
            .iter_mut()
            .find(|e| e.entityNumber == number)
            .map(|e| e as *mut _)
    })
    .unwrap_or(ptr::null_mut())
}
pub unsafe extern "C" fn ModelBounds(model: i32, mins: *mut f32, maxs: *mut f32) {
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
}
pub unsafe extern "C" fn AddPolyToScene(
    shader: i32,
    n: i32,
    v: *const polyVert_t,
    _renderfx: i32,
) -> qboolean {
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
}
pub unsafe extern "C" fn AddLightToScene(
    org: *const f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
    _kind: i32,
) {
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
pub unsafe extern "C" fn RenderScene(rd: *const refdef_t) {
    if let Some(rd) = unsafe { rd.as_ref() } {
        with(|r| {
            let mut input = std::mem::take(&mut r.submission);
            let mut sky_input = Submission::default();
            let (sky_models, models) = input
                .models
                .into_iter()
                .partition(|(_, fx)| fx & RF_SKYENTITY as i32 != 0);
            input.models = models;
            sky_input.models = sky_models;
            if let Some((scene, portal)) = render(r, input, rd, false) {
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
                    if let Some((background, _)) = render(r, sky_input, &sky, true) {
                        r.ui.push_scene(background);
                    }
                }
                r.ui.push_scene(scene);
            }
        });
    }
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
fn render(
    r: &Renderer,
    input: Submission,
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
                dynamic: false,
                distance: center_distance(f.bounds, rd),
            });
        }
    }
    let mut dynamic = Geometry::default();
    if let Some(m) = world {
        for prop in &m.props {
            if visible(prop.bounds) {
                surfaces.push(Surface {
                    bsp_shader: None,
                    shader_start: 0.,
                    range: prop.indices.clone(),
                    shader: prop.shader,
                    lm: None,
                    dynamic: false,
                    layer: Layer::World,
                    distance: center_distance(prop.bounds, rd),
                })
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
                        dynamic: true,
                        layer: Layer::Sky,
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
                    dynamic: true,
                    layer: Layer::Sky,
                    distance: f32::INFINITY,
                });
            }
        }
    }
    for (batch, fx) in input.models {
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
                        dynamic: true,
                        layer,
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
                dynamic: true,
                distance: center_distance(b, rd),
            });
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
                    dynamic: true,
                    distance: center_distance(b, rd),
                });
            }
        }
    }
    for index in input.entities {
        let e = &r.frame_entities[index];
        if e.renderfx & 2 != 0 {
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
            for f in &m.bsp.faces[faces.clone()] {
                let transform = |p: V3| {
                    array::from_fn(|i| {
                        e.origin[i]
                            + (0..3).map(|j| e.axis[j][i] * p[j]).sum::<f32>()
                                * if e.scale == 0. { 1. } else { e.scale }
                    })
                };
                let mut corners = [Vertex::default(); 8];
                for (k, c) in corners.iter_mut().enumerate() {
                    c.xyz = transform(array::from_fn(|i| {
                        if k & (1 << i) == 0 {
                            f.bounds.0[i]
                        } else {
                            f.bounds.1[i]
                        }
                    }));
                }
                let b = Bounds::of(&corners);
                if !visible(b) || f.indices.is_empty() {
                    continue;
                }
                let start = dynamic.indices.len() as u32;
                if dynamic.vs.len() + f.indices.len() > 4 * 1024 * 1024 {
                    continue;
                }
                for &idx in &m.bsp.indices[f.indices.start as usize..f.indices.end as usize] {
                    let mut v = m.bsp.vertices[idx as usize];
                    v.xyz = transform(v.xyz);
                    dynamic.indices.push(dynamic.vs.len() as u32);
                    dynamic.vs.push(v);
                }
                surfaces.push(Surface {
                    bsp_shader: (e.customShader == 0).then_some(f.shader),
                    shader_start: 0.,
                    range: start..dynamic.indices.len() as u32,
                    shader: if e.customShader != 0 {
                        e.customShader
                    } else {
                        m.shaders[f.shader]
                    },
                    lm: f.lightmap,
                    layer: Layer::World,
                    dynamic: true,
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
                    dynamic: true,
                    distance: center_distance(b, rd),
                });
            }
        }
    }
    // Keep each surface's stages contiguous and draw translucent surfaces back to front.
    let transparent = |s: &Surface| {
        r.ui.stages
            .get(&s.shader)
            .and_then(|st| st.first())
            .is_some_and(|s| s.definition.blend != Blend::OPAQUE)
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
    for mut s in surfaces {
        if r.autosprites.contains(&s.shader) {
            let source = if s.dynamic {
                Some((&dynamic.vs, &dynamic.indices))
            } else {
                map.map(|m| (&m.bsp.vertices, &m.bsp.indices))
            };
            if let Some((vs, indices)) = source {
                // AutospriteDeform rebuilds each pair of indexed triangles as a camera-facing quad.
                let mut quads = Vec::new();
                for pair in indices[s.range.start as usize..s.range.end as usize]
                    .as_chunks::<6>()
                    .0
                {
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
                    let center: V3 =
                        array::from_fn(|i| corners.iter().map(|v| v[i]).sum::<f32>() * 0.25);
                    let delta = array::from_fn(|i| corners[0][i] - center[i]);
                    let radius = dot(delta, delta).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
                    quads.push([[0., 0.], [1., 0.], [1., 1.], [0., 1.]].map(|uv| Vertex {
                        xyz: array::from_fn(|i| {
                            center[i]
                                + radius
                                    * ((1. - 2. * uv[0]) * rd.viewaxis[1][i]
                                        + (1. - 2. * uv[1]) * rd.viewaxis[2][i])
                        }),
                        uv,
                        lm: [0.; 2],
                        color: [255; 4],
                    }));
                }
                if !quads.is_empty() {
                    let start = dynamic.indices.len() as u32;
                    for quad in quads {
                        dynamic.polygon(&quad);
                    }
                    s.range = start..dynamic.indices.len() as u32;
                    s.dynamic = true;
                }
            }
        }
        let lm = s.lm.and_then(|i| map?.maps.get(i)).unwrap_or(white);
        let seconds = (f64::from(rd.time) / 1000. - f64::from(s.shader_start)).max(0.);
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
        if let Some(stages) = r.ui.stages.get(&s.shader) {
            let primary = stages
                .first()
                .map(|stage| rt_mat(stage.definition.blend))
                .unwrap_or_default();
            for (i, stage) in stages.iter().enumerate() {
                let def = &stage.definition;
                let h = stage.handles[def.frame(seconds, stage.handles.len())];
                draws.push(Draw {
                    // Foam, glow and other overlays blend over the already relit surface.
                    rt_mat: if i == 0 {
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
                    },
                    uv_transform: def.uv_transform(seconds as f32),
                    layer: s.layer,
                    dynamic: s.dynamic,
                    indices: s.range.clone(),
                    diffuse: r.ui.texture(h).group.world.clone(),
                    lightmap: if def.lightmap { lm } else { white }.clone(),
                    blend: def.blend,
                    alpha: def.test,
                });
            }
        } else {
            draws.push(Draw {
                uv_transform: [1., 1., 0., 0.],
                rt_mat: rt_mat(Blend::OPAQUE),
                layer: s.layer,
                dynamic: s.dynamic,
                indices: s.range,
                diffuse: r.ui.texture(s.shader).group.world.clone(),
                lightmap: lm.clone(),
                blend: Blend::OPAQUE,
                alpha: AlphaTest::None,
            });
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
                uv_transform: [1., 1., 0., 0.],
                rt_mat: [0.; 4],
                layer: Layer::ShadowFinish,
                dynamic: true,
                indices: range.clone(),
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
    let rt = world.and_then(|m| m.rt.clone());
    let rt_uniform = rt.as_ref().map_or_else(RtUniform::default, |rt| {
        let sky = &rt.sky_env;
        let (mode, [shadows, ao, reflections, gi, bump]) = r.rt_settings();
        let mut points = [Light::default(); 8];
        let mut cones = [[0.; 4]; 8];
        let mut count = 0;
        if let Some(map) = world.filter(|_| mode != 0) {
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
            counts: [mode, rt.node_count, rt.tri_count, count as u32],
            effects: [gi, bump, sky.sun_disk, rt_bvh::luminance(sky.horizon)],
            points,
            cones,
        }
    });
    Some((
        Scene {
            rt,
            rt_uniform,
            portal_background: portal_view,
            clear_stencil: shadow_mode == 3,
            viewport,
            uniforms,
            draws,
            world: world.and_then(|m| m.mesh.clone()),
            dynamic: Mesh::new(&r.ui.gpu.device, &dynamic.vs, &dynamic.indices),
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
    use super::color_shift_lighting_bytes;

    #[test]
    fn lightmap_overbright_shift_matches_engine() {
        assert_eq!(color_shift_lighting_bytes([0, 0, 0]), [0, 0, 0]);
        assert_eq!(color_shift_lighting_bytes([64, 32, 16]), [128, 64, 32]);
        assert_eq!(color_shift_lighting_bytes([128, 64, 32]), [255, 127, 63]);
        assert_eq!(color_shift_lighting_bytes([255, 128, 0]), [255, 128, 0]);
    }
}
