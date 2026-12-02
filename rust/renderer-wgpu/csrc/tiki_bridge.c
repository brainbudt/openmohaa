#include "tiki_bridge.h"
#include "skeletor/skeletor.h"
#include "renderercommon/tr_skel_transform.h"
#include "tiki/tiki_mesh.h"
#include <math.h>
#include <string.h>

typedef char wgt_check_max_bones[WGT_MAX_BONES == MAX_GLOBAL_FROM_LOCAL ? 1 : -1];
typedef char wgt_check_max_shaders[WGT_MAX_TIKI_SHADERS == MAX_TIKI_SHADER ? 1 : -1];

#if defined(_MSC_VER)
#define WGT_THREAD_LOCAL __declspec(thread)
#elif defined(__GNUC__) || defined(__clang__)
#define WGT_THREAD_LOCAL __thread
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L && !defined(__STDC_NO_THREADS__)
#define WGT_THREAD_LOCAL _Thread_local
#else
#define WGT_THREAD_LOCAL
#endif

#define WGT_FRAME_SCRATCH_BYTES (sizeof(skelAnimFrame_t) + (size_t)(MAX_GLOBAL_FROM_LOCAL - 1) * sizeof(SkelMat4))

typedef union {
    skelAnimFrame_t frame;
    unsigned char   bytes[WGT_FRAME_SCRATCH_BYTES];
} wgt_frame_scratch_t;

static WGT_THREAD_LOCAL wgt_frame_scratch_t wgt_frame_scratch;
static WGT_THREAD_LOCAL int                 wgt_morph_scratch[MAX_SKELMORPH];

dtiki_t *wgt_register(const refimport_t *ri, const char *name, qboolean use)
{
    return ri && ri->TIKI_RegisterTikiFlags && name && *name ? ri->TIKI_RegisterTikiFlags(name, use) : NULL;
}

dtiki_t *wgt_find(const refimport_t *ri, const char *name)
{
    return ri && ri->TIKI_FindTiki && name && *name ? ri->TIKI_FindTiki(name) : NULL;
}

int wgt_surface_count(const dtiki_t *tiki)
{
    return tiki && tiki->surfaces && tiki->num_surfaces > 0 ? tiki->num_surfaces : 0;
}

const char *wgt_surface_shader(const dtiki_t *tiki, int surface, int skin, int *flags)
{
    if (surface < 0 || surface >= wgt_surface_count(tiki)) {
        return NULL;
    }
    const dtikisurface_t *s = &tiki->surfaces[surface];
    if (flags) {
        *flags = s->flags;
    }
    if (s->numskins < 0 || s->numskins > MAX_TIKI_SHADER) {
        return NULL;
    }
    if (!s->numskins) {
        return "";
    }
    if (skin < 0 || skin >= s->numskins) {
        skin = 0;
    }
    return memchr(s->shader[skin], 0, sizeof(s->shader[skin])) ? s->shader[skin] : NULL;
}

void wgt_bounds(const refimport_t *ri, dtiki_t *tiki, vec3_t mins, vec3_t maxs)
{
    if (ri && ri->TIKI_CalculateBounds && tiki) {
        ri->TIKI_CalculateBounds(tiki, 1.f, mins, maxs);
    } else {
        memset(mins, 0, sizeof(vec3_t));
        memset(maxs, 0, sizeof(vec3_t));
    }
}

float wgt_radius(const refimport_t *ri, dtiki_t *tiki)
{
    return ri && ri->TIKI_GlobalRadius && tiki ? ri->TIKI_GlobalRadius(tiki) : 0.f;
}

float wgt_load_scale(const dtiki_t *tiki)
{
    return tiki && isfinite(tiki->load_scale) ? tiki->load_scale : 1.f;
}

static void *set_pose(const refimport_t *ri, const refEntity_t *e)
{
    if (!e || !e->tiki || e->entityNumber < 0 || !ri || !ri->TIKI_GetSkeletor || !ri->TIKI_SetPoseInternal) {
        return NULL;
    }
    void *skel = ri->TIKI_GetSkeletor(e->tiki, e->entityNumber);
    if (skel) {
        ri->TIKI_SetPoseInternal(skel, e->frameInfo, e->bone_tag, e->bone_quat, e->actionWeight);
    }
    return skel;
}

int wgt_pose(const refimport_t *ri, const refEntity_t *entity)
{
    return set_pose(ri, entity) != NULL;
}

orientation_t wgt_orientation(const refimport_t *ri, const refEntity_t *e, int tag)
{
    if (ri && ri->TIKI_OrientationInternal && wgt_pose(ri, e)) {
        return ri->TIKI_OrientationInternal(e->tiki, e->entityNumber, tag, e->scale);
    }
    return (orientation_t) {0};
}

qboolean wgt_on_ground(const refimport_t *ri, const refEntity_t *e, int tag, float threshold)
{
    return ri && ri->TIKI_IsOnGroundInternal && wgt_pose(ri, e)
             ? ri->TIKI_IsOnGroundInternal(e->tiki, e->entityNumber, tag, threshold)
             : qfalse;
}

int wgt_measure(const refimport_t *ri, dtiki_t *t, wgt_counts *out)
{
    if (!out || !ri || !ri->TIKI_GetSkel || !t || !t->a || !t->surfaces || t->numMeshes < 1
        || t->numMeshes > MAX_SKELMODELS || t->num_surfaces < 0) {
        return 0;
    }
    wgt_counts n    = {0};
    int        seen = 0;
    for (int m = 0; m < t->numMeshes; ++m) {
        const skelHeaderGame_t *mesh = ri->TIKI_GetSkel(t->mesh[m]);
        if (!mesh || mesh->numSurfaces < 0 || mesh->numSurfaces > t->num_surfaces - seen) {
            return 0;
        }
        const skelSurfaceGame_t *s = mesh->pSurfaces;
        for (int i = 0; i < mesh->numSurfaces; ++i, s = s->pNext) {
            if (!s || s->numVerts < 0 || s->numTriangles < 0 || (unsigned)s->numVerts > UINT32_MAX - n.vertices
                || (unsigned)s->numTriangles > (UINT32_MAX - n.indices) / 3 || n.surfaces > UINT32_MAX - 3) {
                return 0;
            }
            n.vertices += (unsigned)s->numVerts;
            n.indices += (unsigned)s->numTriangles * 3;
            n.surfaces += 3; /* up to two crossfade passes plus a custom pass */
        }
        seen += mesh->numSurfaces;
    }
    if (seen != t->num_surfaces) {
        return 0;
    }
    *out = n;
    return 1;
}

typedef struct {
    skelBoneCache_t bones[MAX_GLOBAL_FROM_LOCAL];
    int             count;
    const int      *morphs;
    int             morph_count;
    int             has_active_morphs;
    float           radius;
    vec3_t          mins;
    vec3_t          maxs;
} pose_t;

static WGT_THREAD_LOCAL pose_t wgt_pose_scratch;

static int evaluate(const refimport_t *ri, const refEntity_t *e, int is_static, pose_t *p)
{
    dtiki_t *t           = e->tiki;
    p->morphs            = NULL;
    p->morph_count       = 0;
    p->has_active_morphs = 0;
    p->radius            = 0.f;
    memset(p->mins, 0, sizeof(p->mins));
    memset(p->maxs, 0, sizeof(p->maxs));
    p->count = ri->TIKI_GetNumChannels(t);
    if (p->count <= 0 || p->count > MAX_GLOBAL_FROM_LOCAL) {
        return 0;
    }
    /* Unanimated RT_MODEL submissions can still have a first animation frame
     * defining the rest pose (particularly rigid weapon and item models). */
    if (!is_static && !(e->bone_tag && e->bone_quat) && ri->TIKI_GetSkelAnimFrame && t->a->num_anims > 0
        && t->a->m_aliases && t->a->m_aliases[0] >= 0) {
        is_static = 1;
        for (int i = 0; i < MAX_FRAMEINFOS; ++i) {
            if (e->frameInfo[i].weight > 0 && e->frameInfo[i].index >= 0 && e->frameInfo[i].index < t->a->num_anims) {
                is_static = 0;
                break;
            }
        }
    }
    if (is_static) {
        float  radius = -1.f;
        vec3_t mins   = {0};
        vec3_t maxs   = {0};
        if (!ri->TIKI_GetSkelAnimFrame || !t->a->m_aliases || t->a->num_anims <= 0) {
            return 0;
        }
        ri->TIKI_GetSkelAnimFrame(t, p->bones, &radius, &mins, &maxs);
        if (radius < 0.f) {
            return 0;
        }
        p->radius = radius;
        memcpy(p->mins, mins, sizeof(p->mins));
        memcpy(p->maxs, maxs, sizeof(p->maxs));
        return 1;
    }
    void *skel = set_pose(ri, e);
    if (!ri->GetFrameInternal || !skel) {
        return 0;
    }
    skelAnimFrame_t *frame = &wgt_frame_scratch.frame;
    ri->GetFrameInternal(t, e->entityNumber, frame);
    p->radius = frame->radius;
    memcpy(p->mins, frame->bounds[0].val, sizeof(p->mins));
    memcpy(p->maxs, frame->bounds[1].val, sizeof(p->maxs));
    for (int i = 0; i < p->count; ++i) {
        const SkelMat4 *mat = &frame->bones[i];
        for (int a = 0; a < 3; ++a) {
            memcpy(p->bones[i].matrix[a], mat->val[a], sizeof(vec3_t));
            p->bones[i].matrix[a][3] = 0.f;
        }
        memcpy(p->bones[i].offset, mat->val[3], sizeof(vec3_t));
        p->bones[i].offset[3] = 0.f;
    }
    if (ri->SKEL_GetMorphWeightFrame) {
        const frameInfo_t *anim = &e->frameInfo[0];
        p->morph_count          = ri->SKEL_GetMorphWeightFrame(skel, anim->index, anim->time, NULL);
        if (p->morph_count < 0 || p->morph_count > MAX_SKELMORPH) {
            return 0;
        }
        if (p->morph_count) {
            if (ri->SKEL_GetMorphWeightFrame(skel, anim->index, anim->time, wgt_morph_scratch) != p->morph_count) {
                return 0;
            }
            p->morphs = wgt_morph_scratch;
            for (int i = 0; i < p->morph_count; ++i) {
                if (wgt_morph_scratch[i] != 0) {
                    p->has_active_morphs = 1;
                    break;
                }
            }
        }
    }
    return 1;
}

static int skin_vertices(
    const skelSurfaceGame_t *s,
    const refEntity_t       *e,
    pose_t                  *p,
    const int               *channels,
    int                      channel_count,
    const byte              *rgb,
    const wgt_lighting *ambient,
    wgt_vertex              *out
)
{
    const byte *src       = (const byte *)s->pVerts;
    size_t      remaining = s->vertexBytes;
    float       scale     = e->tiki->load_scale * e->scale;
    for (int i = 0; i < s->numVerts; ++i, ++out) {
        if (!src || remaining < sizeof(skeletorVertex_t)) {
            return 0;
        }
        const skeletorVertex_t *v = (const skeletorVertex_t *)src;
        src += sizeof(*v);
        remaining -= sizeof(*v);
        if (v->numMorphs < 0 || (size_t)v->numMorphs > remaining / sizeof(skeletorMorph_t)) {
            return 0;
        }
        const skeletorMorph_t *morph = (const skeletorMorph_t *)src;
        size_t                 bytes = (size_t)v->numMorphs * sizeof(*morph);
        src += bytes;
        remaining -= bytes;
        if (v->numWeights <= 0 || (size_t)v->numWeights > remaining / sizeof(skelWeight_t)) {
            return 0;
        }
        const skelWeight_t *weights = (const skelWeight_t *)src;
        bytes                       = (size_t)v->numWeights * sizeof(*weights);
        src += bytes;
        remaining -= bytes;

        vec3_t delta = {0}, xyz = {0};
        for (int m = 0; p->morphs && m < v->numMorphs; ++m) {
            int slot = morph[m].morphIndex; /* remapped by tiki_skel.cpp on load */
            if (slot < 0 || slot >= p->morph_count) {
                return 0;
            }
            for (int a = 0; a < 3; ++a) {
                delta[a] += morph[m].offset[a] * p->morphs[slot];
            }
        }
        vec3_t normal = {0};
        for (int w = 0; w < v->numWeights; ++w) {
            skelWeight_t weight = weights[w];
            int          b      = weight.boneIndex;
            if (b < 0 || b >= channel_count) {
                return 0;
            }
            if (channels) {
                b = channels[b];
            }
            if (b < 0 || b >= p->count) {
                return 0;
            }
            if (!w) {
                if (ambient && ambient->count) {
                    vec3_t local;
                    SkelVertGetNormal((skeletorVertex_t *)v, &p->bones[b], local);
                    for (int a = 0; a < 3; ++a)
                        normal[a] = local[0]*e->axis[0][a] + local[1]*e->axis[1][a] + local[2]*e->axis[2][a];
                }
                for (int a = 0; a < 3; ++a) {
                    weight.offset[a] += delta[a];
                }
            }
            SkelWeightGetXyz(&weight, &p->bones[b], xyz);
        }
        for (int a = 0; a < 3; ++a) {
            xyz[a] *= scale; /* GL uses load_origin for tags and culling, not vertex positions. */
        }
        vec3_t light = {255.f, 255.f, 255.f};
        if (ambient) {
            memcpy(light, ambient->ambient, sizeof(light));
            for (uint32_t j = 0; j < ambient->count; ++j) {
                const wgt_light *source = &ambient->lights[j];
                float strength = fmaxf(0.f, DotProduct(normal, source->axis));
                for (int a = 0; a < 3; ++a) light[a] += strength * source->color[a];
            }
        }
        for (int a = 0; a < 3; ++a) {
            out->xyz[a] = e->origin[a] + xyz[0] * e->axis[0][a] + xyz[1] * e->axis[1][a] + xyz[2] * e->axis[2][a];
            if (!isfinite(out->xyz[a])) {
                return 0;
            }
            out->color[a] =
                rgb ? rgb[3 * (size_t)i + a] : (byte)(e->shaderRGBA[a] * fminf(255.f, fmaxf(0.f, light[a])) / 255.f);
        }
        out->color[3] = e->shaderRGBA[3];
        memcpy(out->uv, v->texCoords, sizeof(out->uv));
        if (!isfinite(out->uv[0]) || !isfinite(out->uv[1])) {
            return 0;
        }
        out->lm[0] = out->lm[1] = 0;
    }
    return 1;
}

static int
add_pass(wgt_output *o, const refEntity_t *e, int surface, int64_t skin, int handle, uint32_t first, uint32_t count)
{
    if (!o->surfaces || o->used.surfaces >= o->capacity.surfaces) {
        return 0;
    }
    const char *shader = NULL;
    if (!handle) {
        shader = wgt_surface_shader(e->tiki, surface, skin >= 0 && skin < MAX_TIKI_SHADER ? (int)skin : 0, NULL);
        if (!shader) {
            return 0;
        }
    }
    o->surfaces[o->used.surfaces++] = (wgt_surface) {first, count, shader, handle};
    return 1;
}

static int emit(
    const refimport_t  *ri,
    const refEntity_t  *e,
    int                 is_static,
    pose_t             *p,
    const byte         *rgb,
    size_t              rgb_bytes,
    const wgt_lighting *ambient,
    int                 preserve_vertex_slots,
    wgt_output         *o
)
{
    dtiki_t *t       = e->tiki;
    int      surface = 0;
    for (int m = 0; m < t->numMeshes; ++m) {
        skelHeaderGame_t *mesh = ri->TIKI_GetSkel(t->mesh[m]);
        if (!mesh || mesh->numSurfaces < 0 || mesh->numSurfaces > t->num_surfaces - surface) {
            return 0;
        }
        int remap[MAX_GLOBAL_FROM_LOCAL];
        if (m) {
            if (!ri->TIKI_GetLocalFromGlobal || !mesh->pBones || mesh->numBones < 0
                || mesh->numBones > MAX_GLOBAL_FROM_LOCAL) {
                return 0;
            }
            for (int b = 0; b < mesh->numBones; ++b) {
                remap[b] = ri->TIKI_GetLocalFromGlobal(t, mesh->pBones[b].channel);
            }
        }
        skelSurfaceGame_t *s = mesh->pSurfaces;
        for (int i = 0; i < mesh->numSurfaces; ++i, ++surface, s = s->pNext) {
            if (!s || s->numVerts < 0 || s->numTriangles < 0) {
                return 0;
            }
            const byte *colors = rgb;
            if (rgb) {
                if ((size_t)s->numVerts > rgb_bytes / 3) {
                    return 0;
                }
                size_t bytes = 3 * (size_t)s->numVerts;
                rgb += bytes;
                rgb_bytes -= bytes;
            }
            int flags = !is_static && surface < MAX_MODEL_SURFACES ? e->surfaces[surface] : t->surfaces[surface].flags;
            if ((flags & TIKI_SURF_NODRAW) || !s->numTriangles) {
                if (preserve_vertex_slots && s->numVerts > 0) {
                    uint32_t base = o->used.vertices;
                    if (!o->vertices || (unsigned)s->numVerts > o->capacity.vertices - base) {
                        return 0;
                    }
                    memset(o->vertices + base, 0, (size_t)s->numVerts * sizeof(*o->vertices));
                    o->used.vertices += (unsigned)s->numVerts;
                }
                continue;
            }
            uint32_t base = o->used.vertices, first = o->used.indices;
            if (!o->vertices || !o->indices || !s->pTriangles || (unsigned)s->numVerts > o->capacity.vertices - base
                || (unsigned)s->numTriangles > (o->capacity.indices - first) / 3) {
                return 0;
            }
            uint32_t count = (unsigned)s->numTriangles * 3;
            if (!skin_vertices(s, e, p, m ? remap : NULL, mesh->numBones, colors, ambient, o->vertices + base)) {
                return 0;
            }
            for (uint32_t j = 0; j < count; ++j) {
                int idx = s->pTriangles[j];
                if (idx < 0 || idx >= s->numVerts) {
                    return 0;
                }
                o->indices[first + j] = base + (unsigned)idx;
            }
            o->used.vertices += (unsigned)s->numVerts;
            o->used.indices += count;
            int     custom_pass = e->customShader && (e->renderfx & RF_CUSTOMSHADERPASS);
            int64_t skin        = e->skinNum;
            if ((flags & TIKI_SURF_CROSSFADE) && t->surfaces[surface].numskins > 1) {
                skin += flags & TIKI_SURF_SKIN2;
                if (!add_pass(o, e, surface, skin, 0, first, count)
                    || !add_pass(o, e, surface, skin + 1, 0, first, count)) {
                    return 0;
                }
            } else if (!add_pass(
                           o,
                           e,
                           surface,
                           skin + (flags & TIKI_SURF_SKIN3),
                           custom_pass ? 0 : e->customShader,
                           first,
                           count
                       )) {
                return 0;
            }
            if (custom_pass && !add_pass(o, e, surface, 0, e->customShader, first, count)) {
                return 0;
            }
        }
    }
    return surface == t->num_surfaces;
}

static int build(
    const refimport_t  *ri,
    const refEntity_t  *e,
    int                 is_static,
    const byte         *rgb,
    size_t              rgb_bytes,
    const wgt_lighting *ambient,
    int                 preserve_vertex_slots,
    wgt_output         *out
)
{
    if (!out || !ri || !ri->TIKI_GetNumChannels || !ri->TIKI_GetSkel || !e || !e->tiki || !e->tiki->a
        || !e->tiki->surfaces || e->tiki->numMeshes < 1 || e->tiki->numMeshes > MAX_SKELMODELS
        || e->tiki->num_surfaces < 0) {
        return 0;
    }
    out->used = (wgt_counts) {0};
    int ok    = evaluate(ri, e, is_static, &wgt_pose_scratch)
             && emit(ri, e, is_static, &wgt_pose_scratch, rgb, rgb_bytes, ambient, preserve_vertex_slots, out);
    if (!ok) {
        out->used = (wgt_counts) {0};
    }
    return ok;
}

int wgt_skin(const refimport_t *ri, const refEntity_t *entity, const wgt_lighting *ambient, wgt_output *out)
{
    return entity && entity->reType == RT_MODEL && build(ri, entity, 0, NULL, 0, ambient, 0, out);
}

int wgt_bake(
    const refimport_t *ri,
    dtiki_t           *t,
    const vec3_t       origin,
    const vec3_t       angles,
    float              scale,
    const byte        *rgb,
    size_t             bytes,
    wgt_output        *out
)
{
    if (!origin || !angles || (!rgb && bytes) || bytes % 3) {
        return 0;
    }
    /* AngleVectorsLeft, without a link-time dependency on engine globals. */
    const float rad = 0.01745329251994329577f;
    float       sp = sinf(angles[0] * rad), cp = cosf(angles[0] * rad);
    float       sy = sinf(angles[1] * rad), cy = cosf(angles[1] * rad);
    float       sr = sinf(angles[2] * rad), cr = cosf(angles[2] * rad);
    refEntity_t e       = {0};
    vec3_t      axis[3] = {
        {cp * cy,                cp * sy,                -sp    },
        {sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, sr * cp},
        {cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp}
    };
    memcpy(e.axis, axis, sizeof(axis));
    memcpy(e.origin, origin, sizeof(e.origin));
    memset(e.shaderRGBA, 255, sizeof(e.shaderRGBA));
    e.scale = scale;
    e.tiki  = t;
    return build(ri, &e, 1, rgb, bytes, NULL, 0, out);
}

int wgt_bake_local(const refimport_t *ri, dtiki_t *t, wgt_output *out)
{
    refEntity_t e = {0};
    e.axis[0][0]  = 1.f;
    e.axis[1][1]  = 1.f;
    e.axis[2][2]  = 1.f;
    memset(e.shaderRGBA, 255, sizeof(e.shaderRGBA));
    e.scale = 1.f;
    e.tiki  = t;
    return build(ri, &e, 1, NULL, 0, NULL, 1, out);
}

int wgt_extract_skinned(const refimport_t *ri, dtiki_t *t, wgt_skinned_output *out)
{
    if (!out || !ri || !ri->TIKI_GetNumChannels || !ri->TIKI_GetSkel || !t || !t->a || !t->surfaces
        || t->numMeshes < 1 || t->numMeshes > MAX_SKELMODELS || t->num_surfaces < 0) {
        return 0;
    }
    out->used              = (wgt_counts) {0};
    out->load_scale        = isfinite(t->load_scale) ? t->load_scale : 1.f;
    out->bone_count        = 0;
    out->all_gpu_skinnable = 0;
    out->has_any_morphs    = 0;

    int num_channels = ri->TIKI_GetNumChannels(t);
    if (num_channels <= 0 || num_channels > MAX_GLOBAL_FROM_LOCAL) {
        return 0;
    }
    if ((unsigned)t->num_surfaces > out->capacity.surfaces || (t->num_surfaces > 0 && !out->surfaces)) {
        return 0;
    }
    out->bone_count        = (uint32_t)num_channels;
    out->all_gpu_skinnable = 1;

    int surface = 0;
    for (int m = 0; m < t->numMeshes; ++m) {
        skelHeaderGame_t *mesh = ri->TIKI_GetSkel(t->mesh[m]);
        if (!mesh || mesh->numSurfaces < 0 || mesh->numSurfaces > t->num_surfaces - surface) {
            goto fail;
        }
        int remap[MAX_GLOBAL_FROM_LOCAL];
        if (m) {
            if (!ri->TIKI_GetLocalFromGlobal || !mesh->pBones || mesh->numBones < 0
                || mesh->numBones > MAX_GLOBAL_FROM_LOCAL) {
                goto fail;
            }
            for (int b = 0; b < mesh->numBones; ++b) {
                remap[b] = ri->TIKI_GetLocalFromGlobal(t, mesh->pBones[b].channel);
            }
        }
        const skelSurfaceGame_t *s = mesh->pSurfaces;
        for (int i = 0; i < mesh->numSurfaces; ++i, ++surface, s = s->pNext) {
            if (!s || s->numVerts < 0 || s->numTriangles < 0) {
                goto fail;
            }
            const dtikisurface_t *ts   = &t->surfaces[surface];
            wgt_skinned_surface  *surf = &out->surfaces[out->used.surfaces++];
            memset(surf, 0, sizeof(*surf));
            if (ts->numskins < 0 || ts->numskins > MAX_TIKI_SHADER) {
                goto fail;
            }
            surf->num_skins     = ts->numskins;
            surf->default_flags = ts->flags;
            surf->gpu_skinnable = 1;
            if (ts->numskins == 0) {
                surf->shaders[0] = "";
            } else {
                for (int k = 0; k < ts->numskins; ++k) {
                    if (!memchr(ts->shader[k], 0, sizeof(ts->shader[k]))) {
                        goto fail;
                    }
                    surf->shaders[k] = ts->shader[k];
                }
            }
            if (!s->numTriangles || !s->numVerts) {
                continue;
            }
            uint32_t base  = out->used.vertices;
            uint32_t first = out->used.indices;
            uint32_t count = (unsigned)s->numTriangles * 3;
            if (!out->vertices || !out->indices || !s->pTriangles || (unsigned)s->numVerts > out->capacity.vertices - base
                || (unsigned)s->numTriangles > (out->capacity.indices - first) / 3) {
                goto fail;
            }
            const byte *src       = (const byte *)s->pVerts;
            size_t      remaining = s->vertexBytes;
            for (int vi = 0; vi < s->numVerts; ++vi) {
                if (!src || remaining < sizeof(skeletorVertex_t)) {
                    goto fail;
                }
                const skeletorVertex_t *v = (const skeletorVertex_t *)src;
                src += sizeof(*v);
                remaining -= sizeof(*v);
                if (v->numMorphs < 0 || (size_t)v->numMorphs > remaining / sizeof(skeletorMorph_t)) {
                    goto fail;
                }
                size_t morph_bytes = (size_t)v->numMorphs * sizeof(skeletorMorph_t);
                src += morph_bytes;
                remaining -= morph_bytes;
                if (v->numMorphs > 0) {
                    surf->has_morphs    = 1;
                    out->has_any_morphs = 1;
                }
                if (v->numWeights <= 0 || (size_t)v->numWeights > remaining / sizeof(skelWeight_t)) {
                    goto fail;
                }
                const skelWeight_t *weights      = (const skelWeight_t *)src;
                size_t              weight_bytes = (size_t)v->numWeights * sizeof(skelWeight_t);
                src += weight_bytes;
                remaining -= weight_bytes;
                if (v->numWeights > 4) {
                    surf->gpu_skinnable    = 0;
                    out->all_gpu_skinnable = 0;
                }
                if (!isfinite(v->normal[0]) || !isfinite(v->normal[1]) || !isfinite(v->normal[2])
                    || !isfinite(v->texCoords[0]) || !isfinite(v->texCoords[1])) {
                    goto fail;
                }
                wgt_skinned_vertex *dst = &out->vertices[base + (unsigned)vi];
                memset(dst, 0, sizeof(*dst));
                memcpy(dst->normal, v->normal, sizeof(dst->normal));
                memcpy(dst->uv, v->texCoords, sizeof(dst->uv));
                for (int w = 0; w < v->numWeights; ++w) {
                    const skelWeight_t *wt = &weights[w];
                    int                 b  = wt->boneIndex;
                    if (b < 0 || b >= mesh->numBones) {
                        goto fail;
                    }
                    if (m) {
                        b = remap[b];
                    }
                    if (b < 0 || b >= num_channels) {
                        goto fail;
                    }
                    if (!isfinite(wt->boneWeight) || !isfinite(wt->offset[0]) || !isfinite(wt->offset[1])
                        || !isfinite(wt->offset[2])) {
                        goto fail;
                    }
                    if (w < 4) {
                        dst->offsets[w][0] = wt->offset[0];
                        dst->offsets[w][1] = wt->offset[1];
                        dst->offsets[w][2] = wt->offset[2];
                        dst->offsets[w][3] = wt->boneWeight;
                        dst->bones[w]      = (uint32_t)b;
                    }
                }
                for (int w = v->numWeights; w < 4; ++w) {
                    dst->bones[w] = dst->bones[0];
                }
            }
            for (uint32_t j = 0; j < count; ++j) {
                int idx = s->pTriangles[j];
                if (idx < 0 || idx >= s->numVerts) {
                    goto fail;
                }
                out->indices[first + j] = base + (unsigned)idx;
            }
            out->used.vertices += (unsigned)s->numVerts;
            out->used.indices += count;
            surf->first = first;
            surf->count = count;
        }
    }
    if (surface != t->num_surfaces) {
        goto fail;
    }
    return 1;

fail:
    out->used              = (wgt_counts) {0};
    out->all_gpu_skinnable = 0;
    return 0;
}

int wgt_eval_pose(
    const refimport_t *ri,
    const refEntity_t *entity,
    wgt_bone_mat      *bones_out,
    uint32_t           bones_capacity,
    wgt_pose_result   *result
)
{
    if (!ri || !ri->TIKI_GetNumChannels || !entity || entity->reType != RT_MODEL || !entity->tiki || !entity->tiki->a
        || !bones_out || !result) {
        return 0;
    }
    if (!evaluate(ri, entity, 0, &wgt_pose_scratch)) {
        return 0;
    }
    if ((uint32_t)wgt_pose_scratch.count > bones_capacity) {
        return 0;
    }
    for (int i = 0; i < wgt_pose_scratch.count; ++i) {
        const skelBoneCache_t *b = &wgt_pose_scratch.bones[i];
        wgt_bone_mat          *d = &bones_out[i];
        d->row0[0]               = b->matrix[0][0];
        d->row0[1]               = b->matrix[1][0];
        d->row0[2]               = b->matrix[2][0];
        d->row0[3]               = b->offset[0];
        d->row1[0]               = b->matrix[0][1];
        d->row1[1]               = b->matrix[1][1];
        d->row1[2]               = b->matrix[2][1];
        d->row1[3]               = b->offset[1];
        d->row2[0]               = b->matrix[0][2];
        d->row2[1]               = b->matrix[1][2];
        d->row2[2]               = b->matrix[2][2];
        d->row2[3]               = b->offset[2];
    }
    result->bone_count        = (uint32_t)wgt_pose_scratch.count;
    result->has_active_morphs = wgt_pose_scratch.has_active_morphs;
    result->load_scale        = isfinite(entity->tiki->load_scale) ? entity->tiki->load_scale : 1.f;
    result->radius            = wgt_pose_scratch.radius;
    memcpy(result->mins, wgt_pose_scratch.mins, sizeof(result->mins));
    memcpy(result->maxs, wgt_pose_scratch.maxs, sizeof(result->maxs));
    return 1;
}

void wgt_pack_lighting(const wgt_lighting *src, const uint8_t rgba[4], wgt_gpu_lighting *dst)
{
    if (!dst) {
        return;
    }
    memset(dst, 0, sizeof(*dst));
    if (rgba) {
        for (int a = 0; a < 4; ++a) {
            dst->shader_rgba[a] = (float)rgba[a] * (1.f / 255.f);
        }
    } else {
        dst->shader_rgba[0] = dst->shader_rgba[1] = dst->shader_rgba[2] = dst->shader_rgba[3] = 1.f;
    }
    if (!src) {
        dst->ambient_count[0] = 255.f;
        dst->ambient_count[1] = 255.f;
        dst->ambient_count[2] = 255.f;
        dst->ambient_count[3] = 0.f;
        return;
    }
    uint32_t count        = src->count > 8u ? 8u : src->count;
    dst->ambient_count[0] = src->ambient[0];
    dst->ambient_count[1] = src->ambient[1];
    dst->ambient_count[2] = src->ambient[2];
    dst->ambient_count[3] = (float)count;
    for (uint32_t j = 0; j < count; ++j) {
        dst->light_axis[j][0]  = src->lights[j].axis[0];
        dst->light_axis[j][1]  = src->lights[j].axis[1];
        dst->light_axis[j][2]  = src->lights[j].axis[2];
        dst->light_color[j][0] = src->lights[j].color[0];
        dst->light_color[j][1] = src->lights[j].color[1];
        dst->light_color[j][2] = src->lights[j].color[2];
    }
}
