#include "tiki_bridge.h"
#include "skeletor/skeletor.h"
#include "renderercommon/tr_skel_transform.h"
#include "tiki/tiki_mesh.h"
#include <math.h>
#include <stdlib.h>
#include <string.h>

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
    int            *morphs;
    int             morph_count;
} pose_t;

static int evaluate(const refimport_t *ri, const refEntity_t *e, int is_static, pose_t *p)
{
    dtiki_t *t = e->tiki;
    p->count   = ri->TIKI_GetNumChannels(t);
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
        vec3_t mins, maxs;
        if (!ri->TIKI_GetSkelAnimFrame || !t->a->m_aliases || t->a->num_anims <= 0) {
            return 0;
        }
        ri->TIKI_GetSkelAnimFrame(t, p->bones, &radius, &mins, &maxs);
        return radius >= 0.f;
    }
    void *skel = set_pose(ri, e);
    if (!ri->GetFrameInternal || !skel) {
        return 0;
    }
    skelAnimFrame_t *frame = malloc(sizeof(*frame) + (p->count - 1) * sizeof(SkelMat4));
    if (!frame) {
        return 0;
    }
    ri->GetFrameInternal(t, e->entityNumber, frame);
    for (int i = 0; i < p->count; ++i) {
        const SkelMat4 *mat = &frame->bones[i];
        for (int a = 0; a < 3; ++a) {
            memcpy(p->bones[i].matrix[a], mat->val[a], sizeof(vec3_t));
        }
        memcpy(p->bones[i].offset, mat->val[3], sizeof(vec3_t));
    }
    free(frame);
    if (ri->SKEL_GetMorphWeightFrame) {
        const frameInfo_t *anim = &e->frameInfo[0];
        p->morph_count          = ri->SKEL_GetMorphWeightFrame(skel, anim->index, anim->time, NULL);
        if (p->morph_count < 0 || p->morph_count > MAX_SKELMORPH) {
            return 0;
        }
        if (p->morph_count) {
            p->morphs = malloc((size_t)p->morph_count * sizeof(*p->morphs));
            if (!p->morphs
                || ri->SKEL_GetMorphWeightFrame(skel, anim->index, anim->time, p->morphs) != p->morph_count) {
                return 0;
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
    const refimport_t *ri,
    const refEntity_t *e,
    int                is_static,
    pose_t            *p,
    const byte        *rgb,
    size_t             rgb_bytes,
    const wgt_lighting *ambient,
    wgt_output        *o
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
    const refimport_t *ri,
    const refEntity_t *e,
    int                is_static,
    const byte        *rgb,
    size_t             rgb_bytes,
    const wgt_lighting *ambient,
    wgt_output        *out
)
{
    if (!out || !ri || !ri->TIKI_GetNumChannels || !ri->TIKI_GetSkel || !e || !e->tiki || !e->tiki->a
        || !e->tiki->surfaces || e->tiki->numMeshes < 1 || e->tiki->numMeshes > MAX_SKELMODELS
        || e->tiki->num_surfaces < 0) {
        return 0;
    }
    out->used   = (wgt_counts) {0};
    pose_t pose = {0};
    int    ok   = evaluate(ri, e, is_static, &pose) && emit(ri, e, is_static, &pose, rgb, rgb_bytes, ambient, out);
    free(pose.morphs);
    if (!ok) {
        out->used = (wgt_counts) {0};
    }
    return ok;
}

int wgt_skin(const refimport_t *ri, const refEntity_t *entity, const wgt_lighting *ambient, wgt_output *out)
{
    return entity && entity->reType == RT_MODEL && build(ri, entity, 0, NULL, 0, ambient, out);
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
    return build(ri, &e, 1, rgb, bytes, NULL, out);
}
