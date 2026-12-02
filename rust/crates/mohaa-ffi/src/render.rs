//! Renderer C ABI. Pointer lifetimes and pool invariants are specified in mohaa_rust_render.h.
use mohaa_render::{cull::*, terrain::*, *};
use std::{
    cell::RefCell,
    ffi::c_void,
    mem::MaybeUninit,
    slice,
    sync::{LazyLock, Mutex},
};

static MODELS: LazyLock<Mutex<Models>> = LazyLock::new(Default::default);
thread_local! {
    static PROPS: RefCell<VisibleProps> = RefCell::default();
    static POSES: RefCell<Poses> = RefCell::default();
    static LEAF_REFERENCES: RefCell<Option<Vec<(usize, usize)>>> = RefCell::default();
    static FACES: RefCell<WorldFaces> = RefCell::default();
    static TERRAIN: RefCell<Geometry> = RefCell::default();
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_models_reset() {
    *MODELS.lock().unwrap() = Models::default();
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_model_forget(tiki: usize) {
    MODELS.lock().unwrap().forget(tiki);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_model_surface(
    tiki: usize,
    surface: usize,
    mesh: i32,
    header: usize,
    vertices: *const u8,
    bytes: usize,
    count: i32,
) {
    let bound = unsafe { super::input(vertices, bytes) }
        .ok()
        .and_then(|b| offset_bound(b, count.try_into().ok()?));
    MODELS
        .lock()
        .unwrap()
        .record(tiki, surface, mesh, header, bound);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_mesh(
    tiki: usize,
    surface: usize,
    mesh: *mut i32,
    header: *mut usize,
) -> i32 {
    if let Some((index, ptr)) = MODELS.lock().unwrap().owner(tiki, surface) {
        unsafe {
            mesh.write(index);
            header.write(ptr);
        }
        1
    } else {
        0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_sphere_out(p: *const Planes, c: *const Vec3, r: f32) -> i32 {
    unsafe { sphere_out(&*p, *c, r) as i32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_box_out(
    p: *const Planes,
    o: *const Vec3,
    a: *const [Vec3; 3],
    e: *const Vec3,
) -> i32 {
    unsafe { box_out(&*p, *o, *a, (*e).map(f64::from)) as i32 }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_pose_out(
    tiki: usize,
    p: *const Planes,
    o: *const Vec3,
    a: *const [Vec3; 3],
    scale: f32,
    load_origin: *const Vec3,
    bones: i32,
    entity: *mut c_void,
    get: extern "C" fn(*mut c_void, i32, *mut Bone),
) -> i32 {
    let Some(offset) = MODELS.lock().unwrap().bound(tiki) else {
        return 0;
    };
    let transforms = (0..bones).map(|i| {
        let mut b = Bone::default();
        get(entity, i, &mut b);
        b
    });
    unsafe { posed_box_out(&*p, *o, *a, scale, offset, *load_origin, transforms) as i32 }
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_map_begin(count: usize) {
    LEAF_REFERENCES.with_borrow_mut(|r| *r = Some(Vec::new()));
    FACES.with_borrow_mut(|f| *f = WorldFaces::default());
    PROPS.with_borrow_mut(|p| *p = VisibleProps::new(count));
    POSES.with_borrow_mut(|p| *p = Poses::default());
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_prop_reference(id: usize) {
    PROPS.with_borrow_mut(|p| p.reference(id));
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_map_ready() {
    PROPS.with_borrow_mut(VisibleProps::finish_map);
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_view_begin() {
    PROPS.with_borrow_mut(VisibleProps::begin_view);
    FACES.with_borrow_mut(WorldFaces::clear);
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_prop_mark(id: usize) {
    PROPS.with_borrow_mut(|p| p.mark(id));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_visible(n: *mut usize) -> *const u32 {
    PROPS.with_borrow_mut(|p| {
        let ids = p.finish_view();
        unsafe { n.write(ids.len()) };
        ids.as_ptr()
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_pose_get(tiki: usize, out: *mut f32) -> i32 {
    POSES.with_borrow(|p| match p.prepared(tiki) {
        Some(r) => {
            unsafe { out.write(r) };
            1
        }
        None => 0,
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_pose_store(tiki: usize, r: f32) {
    POSES.with_borrow_mut(|p| p.store(tiki, r));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_light_split(
    l: *const Light,
    n: usize,
    mask: u32,
    norm: *const Vec3,
    d: f32,
    out: *mut [u32; 2],
) {
    unsafe { out.write(split(slice::from_raw_parts(l, n), mask, *norm, d)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_leaf_faces(
    leaf: usize,
    surfaces: *const *const c_void,
    count: usize,
) {
    if count == 0 {
        return;
    }
    let surfaces = unsafe { slice::from_raw_parts(surfaces, count) };
    LEAF_REFERENCES.with_borrow_mut(|refs| {
        if let Some(refs) = refs {
            refs.extend(surfaces.iter().map(|&surface| (surface as usize, leaf)));
        }
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_faces_prepare(base: usize, stride: usize, count: usize) {
    if let Some(refs) = LEAF_REFERENCES.with_borrow_mut(Option::take) {
        let mut faces = WorldFaces::new(count);
        for (address, leaf) in refs {
            if let Some(offset) = address.checked_sub(base)
                && stride != 0
                && offset.is_multiple_of(stride)
                && offset / stride < count
            {
                faces.reference(offset / stride, leaf);
            }
        }
        FACES.with_borrow_mut(|f| *f = faces);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn mohaa_render_face_mark(surface: usize, leaf: usize, mask: u32) {
    FACES.with_borrow_mut(|f| {
        f.mark(LitFace {
            surface,
            leaf,
            mask,
        })
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_faces(
    n: *mut usize,
    shared_lightmap_mask: u32,
) -> *const LitFace {
    FACES.with_borrow_mut(|f| {
        let faces = f.finish(shared_lightmap_mask);
        unsafe { n.write(faces.len()) };
        faces.as_ptr()
    })
}
#[repr(C)]
pub struct PoolLayout {
    vert_stride: usize,
    vert_next: usize,
    vert_xyz: usize,
    vert_uv: usize,
    tri_stride: usize,
    tri_next: usize,
    tri_points: usize,
    tri_flags: usize,
}
#[repr(C)]
pub struct GeometryView {
    vertices: *const Vertex,
    indices: *const u32,
    index_count: usize,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_terrain(
    p: *const Patch,
    layout: *const PoolLayout,
    verts: *const u8,
    vertex_count: usize,
    tris: *const u8,
    triangle_count: usize,
    out: *mut GeometryView,
) -> i32 {
    if p.is_null() || layout.is_null() || out.is_null() {
        return 0;
    }
    let (p, l) = unsafe { (*p, &*layout) };
    let valid_pool = |ptr: *const u8, count: usize, stride: usize, fields: &[(usize, usize)]| {
        (count == 0 || !ptr.is_null())
            && stride > 0
            && count <= isize::MAX as usize / stride
            && fields
                .iter()
                .all(|&(off, size)| off <= stride && size <= stride - off)
    };
    if !valid_pool(
        verts,
        vertex_count,
        l.vert_stride,
        &[(l.vert_next, 2), (l.vert_xyz, 12), (l.vert_uv, 16)],
    ) || !valid_pool(
        tris,
        triangle_count,
        l.tri_stride,
        &[(l.tri_next, 2), (l.tri_points, 6), (l.tri_flags, 1)],
    ) {
        return 0;
    }
    // Read only initialized fields. Never form a slice spanning C struct padding.
    let vertex = |slot: u16| unsafe {
        let v = verts.add(slot as usize * l.vert_stride);
        let uv = v.add(l.vert_uv).cast::<[f32; 2]>();
        let vertex = Vertex {
            xyz: v.add(l.vert_xyz).cast::<[f32; 3]>().read_unaligned(),
            uv: uv.read_unaligned(),
            lm: uv.add(1).read_unaligned(),
        };
        (v.add(l.vert_next).cast::<u16>().read_unaligned(), vertex)
    };
    let triangle = |slot: u16| unsafe {
        let t = tris.add(slot as usize * l.tri_stride);
        (
            t.add(l.tri_next).cast::<u16>().read_unaligned(),
            t.add(l.tri_points).cast::<[u16; 3]>().read_unaligned(),
            *t.add(l.tri_flags) & 4 != 0,
        )
    };
    TERRAIN.with_borrow_mut(|g| {
        if g.prepare(p, vertex_count, triangle_count, vertex, triangle)
            .is_none()
        {
            return 0;
        }
        unsafe {
            out.write(GeometryView {
                vertices: g.packed.as_ptr(),
                indices: g.indices.as_ptr(),
                index_count: g.indices.len(),
            })
        };
        1
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_shader_assemble(
    files: *const *const u8,
    sizes: *const usize,
    n: usize,
    dst: *mut MaybeUninit<u8>,
    cap: usize,
) -> i32 {
    let files = unsafe { slice::from_raw_parts(files, n) };
    let sizes = unsafe { slice::from_raw_parts(sizes, n) };
    let chunks = files
        .iter()
        .zip(sizes)
        .map(|(&f, &s)| unsafe { slice::from_raw_parts(f, s) });
    assemble(chunks, unsafe { slice::from_raw_parts_mut(dst, cap) }).is_some() as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_atlas_uv(
    uv: *mut [f32; 2],
    map: i32,
    cols: i32,
    rows: i32,
    deluxe: i32,
) {
    unsafe {
        *uv = atlas_uv(*uv, map, cols, rows, deluxe != 0);
    }
}

// -1 rejects the request without modifying either output, 1 requests an orphan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mohaa_render_ring_reserve(
    cursor: *mut usize,
    capacity: usize,
    bytes: usize,
    align: usize,
    offset: *mut usize,
) -> i32 {
    let Some((start, wrapped)) = vbo_ring::reserve(unsafe { &mut *cursor }, capacity, bytes, align)
    else {
        return -1;
    };
    unsafe {
        *offset = start;
    }
    i32::from(wrapped)
}
