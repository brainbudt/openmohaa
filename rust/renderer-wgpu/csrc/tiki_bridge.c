#include "tiki_bridge.h"
#include "skeletor/skeletor.h"
#include "renderercommon/tr_skel_transform.h"
#include "tiki/tiki_mesh.h"
#include <math.h>
#include <string.h>

typedef char wgt_check_max_bones[WGT_MAX_BONES == MAX_GLOBAL_FROM_LOCAL ? 1 : -1];
typedef char wgt_check_max_shaders[WGT_MAX_TIKI_SHADERS == MAX_TIKI_SHADER ? 1 : -1];
typedef char wgt_check_frameinfos[MAX_FRAMEINFOS == 16 ? 1 : -1];
typedef char wgt_check_bone_controllers[NUM_BONE_CONTROLLERS == 5 ? 1 : -1];
typedef char wgt_check_morph_delta_size[sizeof(wgt_morph_delta) == 16 ? 1 : -1];
typedef char wgt_check_extra_weight_size[sizeof(wgt_extra_weight) == 32 ? 1 : -1];
typedef char wgt_check_skinned_vertex_full_size[sizeof(wgt_skinned_vertex_full) == 108 ? 1 : -1];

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
#define WGT_POSE_CACHE_SIZE     2048
#define WGT_REST_CACHE_SIZE     512 /* power of two */

typedef union {
    skelAnimFrame_t frame;
    unsigned char   bytes[WGT_FRAME_SCRATCH_BYTES];
} wgt_frame_scratch_t;

typedef struct {
    uint32_t     gen;
    int          frame_number;
    const void  *tiki;
    const void  *skel;
    const void  *bone_quat_ptr;
    uint64_t     pose_hash;
    int          bones_valid;
    int          morphs_valid;
    uint32_t     bone_count;
    float        radius;
    float        mins[3];
    float        maxs[3];
    int          morph_count;
    int          has_active_morphs;
    int          morphs_full_scan;
    int          morph_anim_index;
    float        morph_anim_time;
    wgt_bone_mat gpu_bones[WGT_MAX_BONES];
} wgt_pose_cache_entry;

typedef struct {
    uint32_t        gen;
    const void     *tiki;
    int             bone_count;
    float           radius;
    vec3_t          mins;
    vec3_t          maxs;
    skelBoneCache_t bones[MAX_GLOBAL_FROM_LOCAL];
    wgt_bone_mat    gpu_bones[WGT_MAX_BONES];
} wgt_rest_pose_entry;

static WGT_THREAD_LOCAL wgt_frame_scratch_t wgt_frame_scratch;
static WGT_THREAD_LOCAL int                 wgt_morph_scratch[MAX_SKELMORPH];

static int                  wgt_current_frame    = 0;
static int                  wgt_frame_number_set = 0;
static uint32_t             wgt_cache_gen        = 1;
static wgt_pose_cache_entry wgt_pose_cache[WGT_POSE_CACHE_SIZE];
static wgt_rest_pose_entry  wgt_rest_cache[WGT_REST_CACHE_SIZE];
static uint16_t             wgt_morph_slot_map[MAX_SKELMORPH];

void wgt_set_frame_number(int frame_number)
{
    wgt_current_frame    = frame_number;
    wgt_frame_number_set = 1;
}

void wgt_invalidate_pose_cache(void)
{
    wgt_cache_gen++;
    if (wgt_cache_gen == 0) {
        memset(wgt_pose_cache, 0, sizeof(wgt_pose_cache));
        memset(wgt_rest_cache, 0, sizeof(wgt_rest_cache));
        wgt_cache_gen = 1;
    }
}

static uint64_t wgt_fnv1a(uint64_t h, const void *data, size_t len)
{
    const uint8_t *p = (const uint8_t *)data;
    for (size_t i = 0; i < len; ++i) {
        h ^= (uint64_t)p[i];
        h *= 1099511628211ULL;
    }
    return h;
}

static uint32_t wgt_hash_ptr(const void *ptr)
{
    uint64_t x = (uint64_t)(uintptr_t)ptr;
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 33;
    return (uint32_t)x;
}

static uint64_t wgt_hash_pose(const refEntity_t *e, const void **bone_quat_ptr_out)
{
    uint64_t h = 14695981039346656037ULL;
    for (int i = 0; i < MAX_FRAMEINFOS; ++i) {
        h = wgt_fnv1a(h, &e->frameInfo[i].index, sizeof(e->frameInfo[i].index));
        h = wgt_fnv1a(h, &e->frameInfo[i].time, sizeof(e->frameInfo[i].time));
        h = wgt_fnv1a(h, &e->frameInfo[i].weight, sizeof(e->frameInfo[i].weight));
    }
    h                    = wgt_fnv1a(h, &e->actionWeight, sizeof(e->actionWeight));
    h                    = wgt_fnv1a(h, &e->scale, sizeof(e->scale));
    const void *quat_ptr = NULL;
    if (e->bone_tag && e->bone_quat) {
        uint8_t present = 1;
        h               = wgt_fnv1a(h, &present, sizeof(present));
        h               = wgt_fnv1a(h, e->bone_tag, (size_t)NUM_BONE_CONTROLLERS * sizeof(int));
        h               = wgt_fnv1a(h, e->bone_quat, (size_t)NUM_BONE_CONTROLLERS * sizeof(vec4_t));
        /* skeletor_c::SetPose retains raw pointers to bone_quat for active controllers,
         * so require the pointer to match when any controller tag is active. */
        for (int c = 0; c < NUM_BONE_CONTROLLERS; ++c) {
            if (e->bone_tag[c] >= 0) {
                quat_ptr = (const void *)e->bone_quat;
                break;
            }
        }
    } else {
        uint8_t present = 0;
        h               = wgt_fnv1a(h, &present, sizeof(present));
    }
    *bone_quat_ptr_out = quat_ptr;
    return h;
}

static void transpose_skel_mat4(const SkelMat4 *mat, wgt_bone_mat *d)
{
    d->row0[0] = mat->val[0][0];
    d->row0[1] = mat->val[1][0];
    d->row0[2] = mat->val[2][0];
    d->row0[3] = mat->val[3][0];
    d->row1[0] = mat->val[0][1];
    d->row1[1] = mat->val[1][1];
    d->row1[2] = mat->val[2][1];
    d->row1[3] = mat->val[3][1];
    d->row2[0] = mat->val[0][2];
    d->row2[1] = mat->val[1][2];
    d->row2[2] = mat->val[2][2];
    d->row2[3] = mat->val[3][2];
}

static void transpose_bone_cache(const skelBoneCache_t *b, wgt_bone_mat *d)
{
    d->row0[0] = b->matrix[0][0];
    d->row0[1] = b->matrix[1][0];
    d->row0[2] = b->matrix[2][0];
    d->row0[3] = b->offset[0];
    d->row1[0] = b->matrix[0][1];
    d->row1[1] = b->matrix[1][1];
    d->row1[2] = b->matrix[2][1];
    d->row1[3] = b->offset[1];
    d->row2[0] = b->matrix[0][2];
    d->row2[1] = b->matrix[1][2];
    d->row2[2] = b->matrix[2][2];
    d->row2[3] = b->offset[2];
}

static void untranspose_to_bone_cache(const wgt_bone_mat *s, skelBoneCache_t *b)
{
    b->matrix[0][0] = s->row0[0];
    b->matrix[1][0] = s->row0[1];
    b->matrix[2][0] = s->row0[2];
    b->offset[0]    = s->row0[3];
    b->matrix[0][1] = s->row1[0];
    b->matrix[1][1] = s->row1[1];
    b->matrix[2][1] = s->row1[2];
    b->offset[1]    = s->row1[3];
    b->matrix[0][2] = s->row2[0];
    b->matrix[1][2] = s->row2[1];
    b->matrix[2][2] = s->row2[2];
    b->offset[2]    = s->row2[3];
    b->matrix[0][3] = 0.f;
    b->matrix[1][3] = 0.f;
    b->matrix[2][3] = 0.f;
    b->offset[3]    = 0.f;
}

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

static void *set_pose_impl(
    const refimport_t     *ri,
    const refEntity_t     *e,
    int                    force,
    wgt_pose_cache_entry **entry_out
)
{
    if (entry_out) {
        *entry_out = NULL;
    }
    if (!e || !e->tiki || e->entityNumber < 0 || !ri || !ri->TIKI_GetSkeletor || !ri->TIKI_SetPoseInternal) {
        return NULL;
    }
    void *skel = ri->TIKI_GetSkeletor(e->tiki, e->entityNumber);
    if (!skel) {
        return NULL;
    }
    int cacheable = (e->entityNumber >= 0 && e->entityNumber < WGT_POSE_CACHE_SIZE
                     && e->entityNumber != ENTITYNUM_NONE);
    if (!cacheable) {
        ri->TIKI_SetPoseInternal(skel, e->frameInfo, e->bone_tag, e->bone_quat, e->actionWeight);
        return skel;
    }
    const void           *quat_ptr = NULL;
    uint64_t              phash    = wgt_hash_pose(e, &quat_ptr);
    wgt_pose_cache_entry *entry    = &wgt_pose_cache[e->entityNumber];
    if (wgt_frame_number_set && !force && entry->gen == wgt_cache_gen && entry->frame_number == wgt_current_frame
        && entry->tiki == (const void *)e->tiki && entry->skel == skel && entry->pose_hash == phash
        && entry->bone_quat_ptr == quat_ptr) {
        if (entry_out) {
            *entry_out = entry;
        }
        return skel;
    }
    ri->TIKI_SetPoseInternal(skel, e->frameInfo, e->bone_tag, e->bone_quat, e->actionWeight);
    entry->gen           = wgt_cache_gen;
    entry->frame_number  = wgt_current_frame;
    entry->tiki          = (const void *)e->tiki;
    entry->skel          = skel;
    entry->bone_quat_ptr = quat_ptr;
    entry->pose_hash     = phash;
    entry->bones_valid   = 0;
    entry->morphs_valid  = 0;
    if (entry_out) {
        *entry_out = entry;
    }
    return skel;
}

int wgt_pose(const refimport_t *ri, const refEntity_t *entity)
{
    /* ForceUpdatePose: always call TIKI_SetPoseInternal and refresh the cache slot. */
    return set_pose_impl(ri, entity, 1, NULL) != NULL;
}

orientation_t wgt_orientation(const refimport_t *ri, const refEntity_t *e, int tag)
{
    if (ri && ri->TIKI_OrientationInternal && set_pose_impl(ri, e, 0, NULL) != NULL) {
        return ri->TIKI_OrientationInternal(e->tiki, e->entityNumber, tag, e->scale);
    }
    return (orientation_t) {0};
}

qboolean wgt_on_ground(const refimport_t *ri, const refEntity_t *e, int tag, float threshold)
{
    return ri && ri->TIKI_IsOnGroundInternal && set_pose_impl(ri, e, 0, NULL) != NULL
             ? ri->TIKI_IsOnGroundInternal(e->tiki, e->entityNumber, tag, threshold)
             : qfalse;
}

static wgt_rest_pose_entry *get_rest_pose(const refimport_t *ri, dtiki_t *t, int num_channels)
{
    if (!ri || !ri->TIKI_GetSkelAnimFrame || !t || !t->a || !t->a->m_aliases || t->a->num_anims <= 0
        || num_channels <= 0 || num_channels > MAX_GLOBAL_FROM_LOCAL) {
        return NULL;
    }
    uint32_t             mask       = WGT_REST_CACHE_SIZE - 1;
    uint32_t             base_slot  = wgt_hash_ptr(t) & mask;
    wgt_rest_pose_entry *free_entry = NULL;
    for (uint32_t probe = 0; probe < 16; ++probe) {
        wgt_rest_pose_entry *slot = &wgt_rest_cache[(base_slot + probe) & mask];
        if (slot->gen == wgt_cache_gen) {
            if (slot->tiki == (const void *)t && slot->bone_count == num_channels) {
                return slot;
            }
        } else if (!free_entry) {
            free_entry = slot;
        }
    }
    wgt_rest_pose_entry *dst = free_entry ? free_entry : &wgt_rest_cache[base_slot];
    float                radius = -1.f;
    vec3_t               mins   = {0};
    vec3_t               maxs   = {0};
    skelBoneCache_t      tmp_bones[MAX_GLOBAL_FROM_LOCAL];
    ri->TIKI_GetSkelAnimFrame(t, tmp_bones, &radius, &mins, &maxs);
    if (radius < 0.f) {
        return NULL;
    }
    dst->gen        = wgt_cache_gen;
    dst->tiki       = (const void *)t;
    dst->bone_count = num_channels;
    dst->radius     = radius;
    memcpy(dst->mins, mins, sizeof(dst->mins));
    memcpy(dst->maxs, maxs, sizeof(dst->maxs));
    memcpy(dst->bones, tmp_bones, (size_t)num_channels * sizeof(skelBoneCache_t));
    for (int i = 0; i < num_channels; ++i) {
        transpose_bone_cache(&dst->bones[i], &dst->gpu_bones[i]);
    }
    return dst;
}

static int entity_is_static(const refimport_t *ri, const refEntity_t *e, const dtiki_t *t)
{
    /* Unanimated RT_MODEL submissions can still have a first animation frame
     * defining the rest pose (particularly rigid weapon and item models). */
    if (!(e->bone_tag && e->bone_quat) && ri->TIKI_GetSkelAnimFrame && t->a->num_anims > 0 && t->a->m_aliases
        && t->a->m_aliases[0] >= 0) {
        for (int i = 0; i < MAX_FRAMEINFOS; ++i) {
            if (e->frameInfo[i].weight > 0 && e->frameInfo[i].index >= 0 && e->frameInfo[i].index < t->a->num_anims) {
                return 0;
            }
        }
        return 1;
    }
    return 0;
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
    skelBoneCache_t  bones[MAX_GLOBAL_FROM_LOCAL];
    skelBoneCache_t *bones_ptr;
    int              count;
    const int       *morphs;
    int              morph_count;
    int              has_active_morphs;
    float            radius;
    vec3_t           mins;
    vec3_t           maxs;
} pose_t;

static WGT_THREAD_LOCAL pose_t wgt_pose_scratch;

static int evaluate(const refimport_t *ri, const refEntity_t *e, int is_static, pose_t *p)
{
    dtiki_t *t           = e->tiki;
    p->bones_ptr         = p->bones;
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
    if (!is_static && entity_is_static(ri, e, t)) {
        is_static = 1;
    }
    if (is_static) {
        wgt_rest_pose_entry *rest = get_rest_pose(ri, t, p->count);
        if (!rest) {
            return 0;
        }
        p->bones_ptr = rest->bones;
        p->radius    = rest->radius;
        memcpy(p->mins, rest->mins, sizeof(p->mins));
        memcpy(p->maxs, rest->maxs, sizeof(p->maxs));
        return 1;
    }
    wgt_pose_cache_entry *cache_entry = NULL;
    void                 *skel        = set_pose_impl(ri, e, 0, &cache_entry);
    if (!ri->GetFrameInternal || !skel) {
        return 0;
    }
    if (cache_entry && cache_entry->bones_valid && cache_entry->bone_count == (uint32_t)p->count) {
        p->radius = cache_entry->radius;
        memcpy(p->mins, cache_entry->mins, sizeof(p->mins));
        memcpy(p->maxs, cache_entry->maxs, sizeof(p->maxs));
        for (int i = 0; i < p->count; ++i) {
            untranspose_to_bone_cache(&cache_entry->gpu_bones[i], &p->bones[i]);
        }
    } else {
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
            if (cache_entry) {
                transpose_skel_mat4(mat, &cache_entry->gpu_bones[i]);
            }
        }
        if (cache_entry) {
            cache_entry->bone_count = (uint32_t)p->count;
            cache_entry->radius     = frame->radius;
            memcpy(cache_entry->mins, frame->bounds[0].val, sizeof(cache_entry->mins));
            memcpy(cache_entry->maxs, frame->bounds[1].val, sizeof(cache_entry->maxs));
            cache_entry->bones_valid = 1;
        }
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
                    SkelVertGetNormal((skeletorVertex_t *)v, &p->bones_ptr[b], local);
                    for (int a = 0; a < 3; ++a)
                        normal[a] = local[0]*e->axis[0][a] + local[1]*e->axis[1][a] + local[2]*e->axis[2][a];
                }
                for (int a = 0; a < 3; ++a) {
                    weight.offset[a] += delta[a];
                }
            }
            SkelWeightGetXyz(&weight, &p->bones_ptr[b], xyz);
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

int wgt_measure_skinned_full(const refimport_t *ri, dtiki_t *t, wgt_skinned_counts *out)
{
    if (!out || !ri || !ri->TIKI_GetSkel || !t || !t->a || !t->surfaces || t->numMeshes < 1
        || t->numMeshes > MAX_SKELMODELS || t->num_surfaces < 0) {
        return 0;
    }
    wgt_skinned_counts n = {{0, 0, 0}, 0, 0, 0};
    uint64_t           seen_morphs[(MAX_SKELMORPH + 63) / 64];
    memset(seen_morphs, 0, sizeof(seen_morphs));
    int seen = 0;
    for (int m = 0; m < t->numMeshes; ++m) {
        const skelHeaderGame_t *mesh = ri->TIKI_GetSkel(t->mesh[m]);
        if (!mesh || mesh->numSurfaces < 0 || mesh->numSurfaces > t->num_surfaces - seen) {
            return 0;
        }
        const skelSurfaceGame_t *s = mesh->pSurfaces;
        for (int i = 0; i < mesh->numSurfaces; ++i, s = s->pNext) {
            if (!s || s->numVerts < 0 || s->numTriangles < 0) {
                return 0;
            }
            if (n.base.surfaces == UINT32_MAX) {
                return 0;
            }
            n.base.surfaces += 1;
            if (!s->numTriangles || !s->numVerts) {
                continue;
            }
            if ((unsigned)s->numVerts > UINT32_MAX - n.base.vertices
                || (unsigned)s->numTriangles > (UINT32_MAX - n.base.indices) / 3) {
                return 0;
            }
            const byte *src       = (const byte *)s->pVerts;
            size_t      remaining = s->vertexBytes;
            for (int vi = 0; vi < s->numVerts; ++vi) {
                if (!src || remaining < sizeof(skeletorVertex_t)) {
                    return 0;
                }
                const skeletorVertex_t *v = (const skeletorVertex_t *)src;
                src += sizeof(*v);
                remaining -= sizeof(*v);
                if (v->numMorphs < 0 || (size_t)v->numMorphs > remaining / sizeof(skeletorMorph_t)) {
                    return 0;
                }
                const skeletorMorph_t *morph       = (const skeletorMorph_t *)src;
                size_t                 morph_bytes = (size_t)v->numMorphs * sizeof(skeletorMorph_t);
                src += morph_bytes;
                remaining -= morph_bytes;
                if ((unsigned)v->numMorphs > UINT32_MAX - n.morph_deltas) {
                    return 0;
                }
                n.morph_deltas += (unsigned)v->numMorphs;
                for (int mi = 0; mi < v->numMorphs; ++mi) {
                    int slot = morph[mi].morphIndex;
                    if (slot < 0 || slot >= MAX_SKELMORPH || slot > UINT16_MAX) {
                        return 0;
                    }
                    uint64_t bit = 1ULL << ((unsigned)slot & 63u);
                    if ((seen_morphs[(unsigned)slot >> 6] & bit) == 0) {
                        seen_morphs[(unsigned)slot >> 6] |= bit;
                        n.morph_slots += 1;
                    }
                }
                if (v->numWeights <= 0 || (size_t)v->numWeights > remaining / sizeof(skelWeight_t)) {
                    return 0;
                }
                size_t weight_bytes = (size_t)v->numWeights * sizeof(skelWeight_t);
                src += weight_bytes;
                remaining -= weight_bytes;
                if (v->numWeights > 4) {
                    uint32_t extra = (uint32_t)(v->numWeights - 4);
                    if (extra > UINT32_MAX - n.extra_weights) {
                        return 0;
                    }
                    n.extra_weights += extra;
                }
            }
            n.base.vertices += (unsigned)s->numVerts;
            n.base.indices += (unsigned)s->numTriangles * 3;
        }
        seen += mesh->numSurfaces;
    }
    if (seen != t->num_surfaces) {
        return 0;
    }
    *out = n;
    return 1;
}

int wgt_extract_skinned_full(const refimport_t *ri, dtiki_t *t, wgt_skinned_full_output *out)
{
    if (!out || !ri || !ri->TIKI_GetNumChannels || !ri->TIKI_GetSkel || !t || !t->a || !t->surfaces
        || t->numMeshes < 1 || t->numMeshes > MAX_SKELMODELS || t->num_surfaces < 0) {
        return 0;
    }
    out->used              = (wgt_skinned_counts) {{0, 0, 0}, 0, 0, 0};
    out->load_scale        = isfinite(t->load_scale) ? t->load_scale : 1.f;
    out->bone_count        = 0;
    out->all_gpu_skinnable = 0;
    out->has_any_morphs    = 0;
    out->has_extra_weights = 0;

    int num_channels = ri->TIKI_GetNumChannels(t);
    if (num_channels <= 0 || num_channels > MAX_GLOBAL_FROM_LOCAL) {
        return 0;
    }
    if ((unsigned)t->num_surfaces > out->capacity.base.surfaces || (t->num_surfaces > 0 && !out->surfaces)) {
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
            wgt_skinned_surface  *surf = &out->surfaces[out->used.base.surfaces++];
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
            uint32_t base  = out->used.base.vertices;
            uint32_t first = out->used.base.indices;
            uint32_t count = (unsigned)s->numTriangles * 3;
            if (!out->vertices || !out->indices || !s->pTriangles
                || (unsigned)s->numVerts > out->capacity.base.vertices - base
                || (unsigned)s->numTriangles > (out->capacity.base.indices - first) / 3) {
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
                const skeletorMorph_t *morphs      = (const skeletorMorph_t *)src;
                size_t                 morph_bytes = (size_t)v->numMorphs * sizeof(skeletorMorph_t);
                src += morph_bytes;
                remaining -= morph_bytes;
                if (v->numWeights <= 0 || (size_t)v->numWeights > remaining / sizeof(skelWeight_t)) {
                    goto fail;
                }
                const skelWeight_t *weights      = (const skelWeight_t *)src;
                size_t              weight_bytes = (size_t)v->numWeights * sizeof(skelWeight_t);
                src += weight_bytes;
                remaining -= weight_bytes;
                if (!isfinite(v->normal[0]) || !isfinite(v->normal[1]) || !isfinite(v->normal[2])
                    || !isfinite(v->texCoords[0]) || !isfinite(v->texCoords[1])) {
                    goto fail;
                }
                wgt_skinned_vertex_full *dst = &out->vertices[base + (unsigned)vi];
                memset(dst, 0, sizeof(*dst));
                memcpy(dst->normal, v->normal, sizeof(dst->normal));
                memcpy(dst->uv, v->texCoords, sizeof(dst->uv));

                if (v->numMorphs > 0) {
                    surf->has_morphs    = 1;
                    out->has_any_morphs = 1;
                    uint32_t m_start    = out->used.morph_deltas;
                    uint32_t m_count    = (uint32_t)v->numMorphs;
                    if (!out->morph_deltas || m_count > out->capacity.morph_deltas - m_start) {
                        goto fail;
                    }
                    if (m_start > 0xFFFFFFu || m_count > 0xFFu) {
                        surf->gpu_skinnable    = 0;
                        out->all_gpu_skinnable = 0;
                    } else {
                        dst->morph_span = (m_start << 8) | m_count;
                    }
                    for (int mi = 0; mi < v->numMorphs; ++mi) {
                        int gslot = morphs[mi].morphIndex;
                        if (gslot < 0 || gslot >= MAX_SKELMORPH || gslot > UINT16_MAX
                            || !isfinite(morphs[mi].offset[0]) || !isfinite(morphs[mi].offset[1])
                            || !isfinite(morphs[mi].offset[2])) {
                            goto fail;
                        }
                        uint16_t mapped = wgt_morph_slot_map[gslot];
                        uint32_t lslot;
                        if (mapped == 0) {
                            if (!out->morph_slots || out->used.morph_slots >= out->capacity.morph_slots) {
                                goto fail;
                            }
                            lslot                                     = out->used.morph_slots;
                            out->morph_slots[out->used.morph_slots++] = (uint16_t)gslot;
                            wgt_morph_slot_map[gslot]                 = (uint16_t)(lslot + 1u);
                        } else {
                            lslot = (uint32_t)(mapped - 1u);
                        }
                        wgt_morph_delta *md = &out->morph_deltas[out->used.morph_deltas++];
                        md->offset[0]       = morphs[mi].offset[0];
                        md->offset[1]       = morphs[mi].offset[1];
                        md->offset[2]       = morphs[mi].offset[2];
                        md->slot            = lslot;
                    }
                }

                uint32_t extra_start = out->used.extra_weights;
                uint32_t extra_count = v->numWeights > 4 ? (uint32_t)(v->numWeights - 4) : 0u;
                if (extra_count > 0) {
                    out->has_extra_weights = 1;
                    if (!out->extra_weights || extra_count > out->capacity.extra_weights - extra_start) {
                        goto fail;
                    }
                    if (extra_start > 0xFFFFFFu || extra_count > 0xFFu) {
                        surf->gpu_skinnable    = 0;
                        out->all_gpu_skinnable = 0;
                    } else {
                        dst->extra_weight_span = (extra_start << 8) | extra_count;
                    }
                }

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
                    } else {
                        wgt_extra_weight *ew = &out->extra_weights[out->used.extra_weights++];
                        ew->offset[0]        = wt->offset[0];
                        ew->offset[1]        = wt->offset[1];
                        ew->offset[2]        = wt->offset[2];
                        ew->weight           = wt->boneWeight;
                        ew->bone             = (uint32_t)b;
                        ew->pad[0]           = 0;
                        ew->pad[1]           = 0;
                        ew->pad[2]           = 0;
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
            out->used.base.vertices += (unsigned)s->numVerts;
            out->used.base.indices += count;
            surf->first = first;
            surf->count = count;
        }
    }
    if (surface != t->num_surfaces) {
        goto fail;
    }
    for (uint32_t k = 0; k < out->used.morph_slots; ++k) {
        wgt_morph_slot_map[out->morph_slots[k]] = 0;
    }
    return 1;

fail:
    for (uint32_t k = 0; k < out->used.morph_slots; ++k) {
        wgt_morph_slot_map[out->morph_slots[k]] = 0;
    }
    out->used              = (wgt_skinned_counts) {{0, 0, 0}, 0, 0, 0};
    out->all_gpu_skinnable = 0;
    return 0;
}

int wgt_eval_pose_ex(
    const refimport_t *ri,
    const refEntity_t *entity,
    wgt_bone_mat      *bones_out,
    uint32_t           bones_capacity,
    wgt_pose_result   *result,
    int                query_morphs,
    const uint16_t    *morph_indices,
    int                num_morph_indices,
    float             *morph_weights_out,
    int               *has_active_morphs_out
)
{
    if (has_active_morphs_out) {
        *has_active_morphs_out = 0;
    }
    if (!ri || !ri->TIKI_GetNumChannels || !entity || entity->reType != RT_MODEL || !entity->tiki || !entity->tiki->a
        || !bones_out || !result) {
        return 0;
    }
    if (num_morph_indices < 0 || (query_morphs && num_morph_indices > 0 && (!morph_indices || !morph_weights_out))) {
        return 0;
    }
    dtiki_t *t            = entity->tiki;
    int      num_channels = ri->TIKI_GetNumChannels(t);
    if (num_channels <= 0 || num_channels > MAX_GLOBAL_FROM_LOCAL || (uint32_t)num_channels > bones_capacity) {
        return 0;
    }

    if (entity_is_static(ri, entity, t)) {
        wgt_rest_pose_entry *rest = get_rest_pose(ri, t, num_channels);
        if (!rest) {
            return 0;
        }
        memcpy(bones_out, rest->gpu_bones, (size_t)num_channels * sizeof(wgt_bone_mat));
        result->bone_count        = (uint32_t)num_channels;
        result->has_active_morphs = 0;
        result->load_scale        = isfinite(t->load_scale) ? t->load_scale : 1.f;
        result->radius            = rest->radius;
        memcpy(result->mins, rest->mins, sizeof(result->mins));
        memcpy(result->maxs, rest->maxs, sizeof(result->maxs));
        if (query_morphs && num_morph_indices > 0) {
            memset(morph_weights_out, 0, (size_t)num_morph_indices * sizeof(float));
        }
        return 1;
    }

    wgt_pose_cache_entry *cache_entry = NULL;
    void                 *skel        = set_pose_impl(ri, entity, 0, &cache_entry);
    if (!ri->GetFrameInternal || !skel) {
        return 0;
    }

    if (cache_entry && cache_entry->bones_valid && cache_entry->bone_count == (uint32_t)num_channels) {
        memcpy(bones_out, cache_entry->gpu_bones, (size_t)num_channels * sizeof(wgt_bone_mat));
        result->radius = cache_entry->radius;
        memcpy(result->mins, cache_entry->mins, sizeof(result->mins));
        memcpy(result->maxs, cache_entry->maxs, sizeof(result->maxs));
    } else {
        skelAnimFrame_t *frame = &wgt_frame_scratch.frame;
        ri->GetFrameInternal(t, entity->entityNumber, frame);
        /* Transpose straight from wgt_frame_scratch.frame.bones[i] into bones_out[i],
         * bypassing wgt_pose_scratch.bones completely. */
        for (int i = 0; i < num_channels; ++i) {
            transpose_skel_mat4(&frame->bones[i], &bones_out[i]);
        }
        result->radius = frame->radius;
        memcpy(result->mins, frame->bounds[0].val, sizeof(result->mins));
        memcpy(result->maxs, frame->bounds[1].val, sizeof(result->maxs));
        if (cache_entry) {
            memcpy(cache_entry->gpu_bones, bones_out, (size_t)num_channels * sizeof(wgt_bone_mat));
            cache_entry->bone_count = (uint32_t)num_channels;
            cache_entry->radius     = frame->radius;
            memcpy(cache_entry->mins, frame->bounds[0].val, sizeof(cache_entry->mins));
            memcpy(cache_entry->maxs, frame->bounds[1].val, sizeof(cache_entry->maxs));
            cache_entry->bones_valid = 1;
        }
    }

    int active_morphs = 0;
    if (query_morphs) {
        const frameInfo_t *anim            = &entity->frameInfo[0];
        int                has_morph_table = (morph_indices != NULL && num_morph_indices > 0);
        if (wgt_frame_number_set && cache_entry && cache_entry->morphs_valid
            && cache_entry->morph_anim_index == anim->index && cache_entry->morph_anim_time == anim->time
            && (cache_entry->morph_count == 0 || (!has_morph_table && cache_entry->morphs_full_scan))) {
            active_morphs = cache_entry->has_active_morphs;
            if (has_morph_table) {
                memset(morph_weights_out, 0, (size_t)num_morph_indices * sizeof(float));
            }
        } else if (ri->SKEL_GetMorphWeightFrame) {
            int morph_count = ri->SKEL_GetMorphWeightFrame(skel, anim->index, anim->time, NULL);
            if (morph_count < 0 || morph_count > MAX_SKELMORPH) {
                return 0;
            }
            if (morph_count > 0) {
                if (ri->SKEL_GetMorphWeightFrame(skel, anim->index, anim->time, wgt_morph_scratch) != morph_count) {
                    return 0;
                }
                if (has_morph_table) {
                    for (int i = 0; i < num_morph_indices; ++i) {
                        uint16_t slot        = morph_indices[i];
                        int      w           = ((int)slot < morph_count) ? wgt_morph_scratch[slot] : 0;
                        morph_weights_out[i] = (float)w;
                        if (w != 0) {
                            active_morphs = 1;
                        }
                    }
                } else {
                    for (int i = 0; i < morph_count; ++i) {
                        if (wgt_morph_scratch[i] != 0) {
                            active_morphs = 1;
                            break;
                        }
                    }
                }
            } else if (has_morph_table) {
                memset(morph_weights_out, 0, (size_t)num_morph_indices * sizeof(float));
            }
            if (wgt_frame_number_set && cache_entry) {
                cache_entry->morph_count       = morph_count;
                cache_entry->has_active_morphs = active_morphs;
                cache_entry->morphs_full_scan  = !has_morph_table;
                cache_entry->morph_anim_index  = anim->index;
                cache_entry->morph_anim_time   = anim->time;
                cache_entry->morphs_valid      = 1;
            }
        } else if (has_morph_table) {
            memset(morph_weights_out, 0, (size_t)num_morph_indices * sizeof(float));
        }
    }

    result->bone_count        = (uint32_t)num_channels;
    result->has_active_morphs = active_morphs;
    result->load_scale        = isfinite(t->load_scale) ? t->load_scale : 1.f;
    if (has_active_morphs_out) {
        *has_active_morphs_out = active_morphs;
    }
    return 1;
}

int wgt_eval_pose(
    const refimport_t *ri,
    const refEntity_t *entity,
    wgt_bone_mat      *bones_out,
    uint32_t           bones_capacity,
    wgt_pose_result   *result
)
{
    return wgt_eval_pose_ex(ri, entity, bones_out, bones_capacity, result, 1, NULL, 0, NULL, NULL);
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
