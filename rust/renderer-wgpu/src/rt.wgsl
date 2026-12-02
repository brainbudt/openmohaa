struct BvhNode {
    bmin: vec3<f32>,
    first_or_right: u32,
    bmax: vec3<f32>,
    count: u32,
}

struct BvhTri {
    v0: vec3<f32>,
    flags: u32,
    e1: vec3<f32>,
    _pad0: u32,
    e2: vec3<f32>,
    _pad1: u32,
    color: vec3<f32>,
    _pad2: u32,
}

struct RtPoint { position_radius: vec4<f32>, color: vec4<f32> }

struct RtUniform {
    camera_pos: vec4<f32>,
    sun_dir: vec4<f32>,
    sun_color: vec4<f32>,
    sky_zenith: vec4<f32>,
    sky_horizon: vec4<f32>,
    params: vec4<f32>,
    counts: vec4<u32>,
    effects: vec4<f32>,
    points: array<RtPoint, 8>,
    cones: array<vec4<f32>, 8>,
}

@group(3) @binding(0) var<storage, read> rt_nodes: array<BvhNode>;
@group(3) @binding(1) var<storage, read> rt_tris: array<BvhTri>;
@group(3) @binding(2) var<uniform> rt: RtUniform;
@group(3) @binding(3) var rt_sky: texture_2d<f32>;
@group(3) @binding(4) var rt_sky_sampler: sampler;

struct RtHit {
    hit: bool,
    t: f32,
    color: vec3<f32>,
    index: u32,
}

const RT_PI = 3.14159265;
const RT_PARALLEL = 1e30f;

fn rt_unit(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len2 = dot(v, v);
    if len2 <= 1e-20 { return fallback; }
    return v * inverseSqrt(len2);
}

fn rt_inv_dir(d: vec3<f32>) -> vec3<f32> {
    let parallel = abs(d) < vec3<f32>(1e-8);
    let negative = bitcast<vec3<i32>>(d) < vec3<i32>(0);
    let sentinel = select(vec3<f32>(RT_PARALLEL), vec3<f32>(-RT_PARALLEL), negative);
    return select(1.0 / select(d, vec3<f32>(1.0), parallel), sentinel, parallel);
}

// Finite signed reciprocals keep parallel slab faces well defined (zero times
// infinity would be NaN). Test from t=0 conservatively; triangles apply t_min.
fn rt_intersect_aabb(origin: vec3<f32>, inv_dir: vec3<f32>, bmin: vec3<f32>,
                     bmax: vec3<f32>, t_max: f32) -> f32 {
    // A parallel ray exactly on a slab face may enter through another axis later.
    let pad = select(vec3<f32>(0), vec3<f32>(0.001), abs(inv_dir) == vec3<f32>(RT_PARALLEL));
    let a = ((bmin - origin) - pad) * inv_dir;
    let b = ((bmax - origin) + pad) * inv_dir;
    let lo = min(a, b);
    let hi = max(a, b);
    let entry = max(0.0, max(lo.x, max(lo.y, lo.z)));
    return select(-1.0, entry, entry <= min(t_max, min(hi.x, min(hi.y, hi.z))));
}

fn rt_intersect_tri(origin: vec3<f32>, dir: vec3<f32>, tri: BvhTri,
                    t_min: f32, t_max: f32) -> f32 {
    let p = cross(dir, tri.e2);
    let det = dot(tri.e1, p);
    if abs(det) <= 1e-7 { return -1.0; }
    let inv_det = 1.0 / det;
    let s = origin - tri.v0;
    let u = dot(s, p) * inv_det;
    if u < 0.0 || u > 1.0 { return -1.0; }
    let q = cross(s, tri.e1);
    let v = dot(dir, q) * inv_det;
    if v < 0.0 || u + v > 1.0 { return -1.0; }
    let t = dot(tri.e2, q) * inv_det;
    return select(-1.0, t, t >= t_min && t <= t_max);
}

fn rt_node_entry(idx: u32, node_count: u32, origin: vec3<f32>, inv_dir: vec3<f32>,
                 t_max: f32) -> f32 {
    if idx >= node_count { return -1.0; }
    let node = rt_nodes[idx];
    return rt_intersect_aabb(origin, inv_dir, node.bmin, node.bmax, t_max);
}

fn rt_trace(origin: vec3<f32>, dir: vec3<f32>, t_min: f32, t_max: f32,
            any_hit: bool, max_steps: u32) -> RtHit {
    var result = RtHit(false, t_max, vec3<f32>(0.0), 0u);
    let node_count = min(rt.counts.y, arrayLength(&rt_nodes));
    let tri_count = min(rt.counts.z, arrayLength(&rt_tris));
    if tri_count == 0u || all(abs(dir) < vec3<f32>(1e-8)) { return result; }
    let inv_dir = rt_inv_dir(dir);
    var node_idx = 0u;
    if rt_node_entry(node_idx, node_count, origin, inv_dir, t_max) < 0.0 { return result; }

    var stack: array<u32, 20>;
    var sp: u32 = 0u;
    var best_tri = 0u;
    var steps = 0u;
    while node_idx < node_count && steps < max_steps {
        steps++;
        let node = rt_nodes[node_idx];
        if node.count > 0u {
            let first = min(node.first_or_right, tri_count);
            let end = first + min(node.count, tri_count - first);
            for (var i = first; i < end; i++) {
                let t = rt_intersect_tri(origin, dir, rt_tris[i], t_min, result.t);
                if t >= 0.0 {
                    result.hit = true;
                    result.t = t;
                    if any_hit { return result; }
                    best_tri = i;
                }
            }
        } else {
            let left = node_idx + 1u;
            let right = node.first_or_right;
            let a = rt_node_entry(left, node_count, origin, inv_dir, result.t);
            let b = rt_node_entry(right, node_count, origin, inv_dir, result.t);
            if a >= 0.0 || b >= 0.0 {
                let left_first = b < 0.0 || (a >= 0.0 && a <= b);
                if a >= 0.0 && b >= 0.0 && sp < 20u {
                    stack[sp] = select(left, right, left_first);
                    sp++;
                }
                node_idx = select(right, left, left_first);
                continue;
            }
        }

        if sp == 0u { break; }
        sp--;
        node_idx = stack[sp];
    }

    if result.hit {
        let tri = rt_tris[best_tri];
        result.index = best_tri;
        result.color = tri.color;
    }
    return result;
}

fn rt_trace_any(origin: vec3<f32>, dir: vec3<f32>, t_min: f32, t_max: f32) -> bool {
    return rt_trace(origin, dir, t_min, t_max, true, 96u).hit;
}

fn rt_trace_closest(origin: vec3<f32>, dir: vec3<f32>, t_min: f32, t_max: f32) -> RtHit {
    return rt_trace(origin, dir, t_min, t_max, false, 128u);
}

// Call unconditionally in the fragment shader before branches or discard.
fn rt_geom_normal(pos: vec3<f32>, view_dir: vec3<f32>) -> vec3<f32> {
    let n = rt_unit(cross(dpdx(pos), dpdy(pos)), vec3<f32>(0.0, 0.0, 1.0));
    return select(n, -n, dot(n, view_dir) < 0.0);
}

// The visibility seed uses 8 bits per XY component and one Z sign bit.
fn rt_guide_normal(packed: u32) -> vec3<f32> {
    let xy = vec2<f32>(f32(packed & 255u),f32((packed>>8u)&255u))*(2.0/255.0)-1.0;
    let nz = sqrt(max(0.0,1.0-dot(xy,xy)));
    return vec3<f32>(xy,select(-nz,nz,(packed & (1u<<16u))!=0u));
}

fn rt_ray_bias(pos: vec3<f32>) -> f32 {
    return max(0.4, 0.0018 * distance(rt.camera_pos.xyz, pos));
}

fn rt_ign(pixel: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(pixel, vec2<f32>(0.06711056, 0.00583715))));
}

// Duff's sign-stable form of the Frisvad basis also handles the south pole.
fn rt_tangent_basis(n: vec3<f32>) -> mat3x3<f32> {
    let s = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (s + n.z);
    let b = n.x * n.y * a;
    return mat3x3<f32>(vec3<f32>(1.0 + s * n.x * n.x * a, s * b, -s * n.x),
                       vec3<f32>(b, s + n.y * n.y * a, -n.y), n);
}

fn rt_sample_sky(dir: vec3<f32>) -> vec3<f32> {
    var sky = mix(rt.sky_horizon.rgb, rt.sky_zenith.rgb, smoothstep(0.0, 1.0, dir.z));
    if rt.params.w > 0.5 {
        // Longitude is arbitrary at the poles. Keep atan2's arguments defined.
        let x = select(dir.x, 1.0, dir.x == 0.0 && dir.y == 0.0);
        let u = fract(atan2(dir.y, x) * (0.5 / RT_PI) + 0.5);
        let v = clamp(acos(clamp(dir.z, -1.0, 1.0)) / RT_PI, 0.002, 0.998);
        sky = textureSampleLevel(rt_sky, rt_sky_sampler, vec2<f32>(u, v), 0.0).rgb;
    }
    sky *= rt.sun_color.w;
    if rt.sun_dir.w > 0.05 {
        sky += pow(max(dot(dir, rt.sun_dir.xyz), 0.0), 96.0) * rt.sun_color.rgb * rt.sun_dir.w * rt.effects.z * 0.35;
    }
    return sky;
}

fn rt_gain() -> f32 {
    return select(1.0, 1.35, rt.counts.x >= 2u);
}

// Surface gradient in world space, stable across UV seams and grazing views.
fn rt_bump(pos: vec3<f32>, n: vec3<f32>, color: vec3<f32>) -> vec3<f32> {
    let luma = dot(color, vec3<f32>(0.299, 0.587, 0.114));
    let dx = dpdx(pos);
    let dy = dpdy(pos);
    let tx = cross(dy, n);
    let ty = cross(n, dx);
    let det = dot(dx, tx);
    let slope = (dpdx(luma)*tx + dpdy(luma)*ty) * sign(det) / max(abs(det), 1e-5);
    return rt_unit(n - slope * (rt.effects.y * rt_gain() * 5.0 / max(1.0, length(slope)*5.0)), n);
}

fn rt_ggx(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, mat: vec4<f32>) -> f32 {
    let h = rt_unit(v + l, n);
    let nv = max(dot(n,v), 0.02);
    let nl = max(dot(n,l), 0.0);
    let nh = max(dot(n,h), 0.0);
    let om = clamp(1.0 - dot(v, h), 0.0, 1.0);
    let om2 = om * om;
    let f = mat.y + (1.0 - mat.y) * (om2 * om2 * om);
    let roughness = select(0.52, 0.32, mat.x > 0.01);
    let a2 = pow(roughness, 4.0);
    let d = 1.0 + nh*nh*(a2-1.0);
    let k = 0.125*(roughness+1.0)*(roughness+1.0);
    let vis = 1.0 / (mix(nv,1.0,k)*mix(nl,1.0,k));
    return min(1.5, (a2/(4.0*RT_PI*d*d))*vis*f*nl);
}

// Gradient of smooth two-dimensional value noise. Adjacent wave patches
// share corner heights, so both slope components join continuously.
fn wave_hash(cell: vec2<f32>) -> f32 {
    let v = fract(vec3<f32>(cell.xyx)*vec3<f32>(0.1031,0.1030,0.0973));
    let q = v+dot(v,v.yzx+33.33);
    return fract((q.x+q.y)*q.z);
}
fn wave_slope(p: vec2<f32>) -> vec2<f32> {
    let c = floor(p);
    let f = fract(p);
    let t = f*f*(3.0-2.0*f);
    let a = wave_hash(c);
    let b = wave_hash(c+vec2<f32>(1,0));
    let d = wave_hash(c+vec2<f32>(0,1));
    let e = wave_hash(c+1.0);
    return 6.0*f*(1.0-f)*vec2<f32>(mix(b-a,e-d,t.y),mix(d-a,e-b,t.x));
}
fn rt_reflected_direction(pos: vec3<f32>, geom_n: vec3<f32>, bump_n: vec3<f32>, view: vec3<f32>, rt_mat: vec4<f32>) -> vec4<f32> {
    var n = rt_unit(mix(geom_n,bump_n,0.22),geom_n);
    if rt_mat.z > 0.5 && rt_mat.z < 1.5 {
        let time = rt.camera_pos.w;
        let swell = mat2x2<f32>(vec2<f32>(0.83,0.55),vec2<f32>(-0.55,0.83));
        let chop = mat2x2<f32>(vec2<f32>(0.38,-0.92),vec2<f32>(0.92,0.38));
        let p = swell*pos.xy*vec2<f32>(0.008,0.014)+time*vec2<f32>(0.13,0.08);
        let q = chop*pos.xy*vec2<f32>(0.019,0.032)-time*vec2<f32>(0.18,0.12);
        let tilt = transpose(swell)*wave_slope(p)*0.10 +
                   transpose(chop)*wave_slope(q)*0.055 +
                   wave_slope(swell*q*2.7+vec2<f32>(13.3,1.4))*0.018;
        n = rt_unit(rt_tangent_basis(geom_n) * vec3<f32>(tilt, 1.0), geom_n);
    }
    var refl_dir = reflect(-view, n);
    let height = dot(refl_dir, geom_n);
    if height < 0.02 {
        refl_dir = rt_unit(refl_dir + geom_n * (max(-height, 0.02) - height), geom_n);
    }
    // A rough water footprint integrates many small facets at grazing angles.
    let cosine = select(dot(n,view),mix(dot(geom_n,view),dot(n,view),0.2),rt_mat.z==1.0);
    return vec4<f32>(refl_dir,clamp(cosine,0.0,1.0));
}
struct ReflectionFootprint {
    candidate: u32,
    coverage: f32,
    radiance: vec3<f32>,
}
fn rt_apply_reflection(pos: vec3<f32>, geom_n: vec3<f32>, reflected: vec4<f32>,
                       base_rgb: vec3<f32>, lit_rgb: vec3<f32>, rt_mat: vec4<f32>,
                       fog_color: vec3<f32>, fog_amount: f32, footprint: ReflectionFootprint, cached: bool, rough_cache: bool) -> vec3<f32> {
    if rt.counts.x == 0u || rt.params.z <= 0.001 || rt_mat.x <= 0.01 || fog_amount >= 1.0 { return lit_rgb; }
    let refl_dir = reflected.xyz;
    var hit = RtHit(false,6144.0,vec3<f32>(0),0u);
    if !rough_cache && footprint.candidate != 1u && rt.counts.z > 0u {
        let origin = pos + geom_n*rt_ray_bias(pos);
        let id = footprint.candidate-2u;
        if id < min(rt.counts.z,arrayLength(&rt_tris)) {
            let tri = rt_tris[id];
            let t = rt_intersect_tri(origin,refl_dir,tri,0.01,6144.0);
            if t >= 0.0 { hit = RtHit(true,t,tri.color,id); }
        }
        // The traced neighbors already cover a pixel on a triangle seam.
        // Fall back to their filtered radiance if the preferred triangle misses.
        if !cached && !hit.hit { hit = rt_trace_closest(origin,refl_dir,0.01,6144.0); }
    }
    let fog = clamp(fog_amount, 0.0, 1.0);
    var refl_col: vec3<f32>;
    if hit.hit {
        refl_col = mix(hit.color, fog_color, fog * smoothstep(0.0, 6144.0, hit.t) * 0.35);
    } else {
        let horizon = 1.0 - smoothstep(0.0, 0.45, abs(refl_dir.z));
        let environment = mix(rt_sample_sky(refl_dir), footprint.radiance, footprint.coverage);
        refl_col = mix(environment, fog_color, fog * horizon * 0.25);
    }
    let om = clamp(1.0 - reflected.w, 0.0, 1.0);
    let om2 = om * om;
    let fresnel = rt_mat.y + (1.0 - rt_mat.y) * (om2 * om2 * om);
    var strength = rt.params.z * rt_gain() * (1.0-fog);
    if rt_mat.z >= 1.5 {
        refl_col *= mix(vec3<f32>(0.35), base_rgb, 0.75);
        strength *= clamp(dot(lit_rgb,vec3<f32>(0.299,0.587,0.114))*1.5+0.15,0.2,1.0);
    }
    var body = lit_rgb;
    if rt_mat.z == 1.0 {
        body *= mix(vec3<f32>(1.0), vec3<f32>(0.24,0.39,0.43), min(1.0,strength));
    }
    let limit = select(0.98,0.48,rt_mat.z==1.0);
    return mix(body,refl_col,min(limit,fresnel*rt_mat.x*strength));
}
