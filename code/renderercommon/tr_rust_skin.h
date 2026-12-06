#pragma once

#include <climits>
#include <vector>

// Entity draw commands retain offsets until R_InitNextFrame resets used. Most frames
// fit in the original static arena. Extra scenes grow reusable storage on demand.
template<typename T, int Capacity>
struct R_FrameArena {
    T *fixed;
    int &used;
    std::vector<T> overflow;

    T *at(int start) {
        return start < Capacity ? fixed + start : overflow.data() + (start - Capacity);
    }

    bool contains(int start, int count) const {
        if (start < 0 || count <= 0 || start > used || count > used - start) {
            return false;
        }
        return start >= Capacity ? size_t(start - Capacity + count) <= overflow.size()
                                 : count <= Capacity - start;
    }

    T *reserve(int count, int &start) {
        start = 0;
        if (count <= 0 || count > Capacity) {
            return nullptr;
        }
        int next = used;
        if (next < Capacity && count > Capacity - next) {
            next = Capacity; // Keep each entity's span contiguous.
        }
        if (count > INT_MAX - next) {
            return nullptr;
        }
        if (next >= Capacity) {
            size_t needed = size_t(next - Capacity) + count;
            if (needed > overflow.size()) {
                overflow.resize(needed);
            }
        }
        start = next;
        used = next + count;
        return at(start);
    }
};

static R_FrameArena<skelBoneCache_t, MAX_SKELBONES> frameBones{TIKI_Skel_Bones, TIKI_Skel_Bones_Index, {}};
static R_FrameArena<int, MAX_SKELMORPH> frameMorphs{skeletorMorphCache, skeletorMorphCacheIndex, {}};

static void R_StoreMorphFrame(trRefEntity_t &entity)
{
    void *skeletor = ri.TIKI_GetSkeletor(entity.e.tiki, entity.e.entityNumber);
    const auto &anim = entity.e.frameInfo[0];
    const int targets = ri.SKEL_GetMorphWeightFrame(skeletor, anim.index, anim.time, nullptr);
    int *weights = frameMorphs.reserve(targets, entity.e.morphstart);
    const int written = weights ? ri.SKEL_GetMorphWeightFrame(skeletor, anim.index, anim.time, weights) : 0;
    entity.e.hasMorph = written > 0 && written == targets ? qtrue : qfalse;
#ifdef USE_RUST_CORE
    entity.morphCount = entity.e.hasMorph ? written : 0;
#endif
}

#ifdef USE_RUST_CORE
#include "mohaa_rust.h"

struct R_CullPose {
    const skelAnimFrame_t *frame;
    const dtiki_t *tiki;
    float scale;
};

static void R_ReadCullBone(void *context, int index, mohaa_render_bone *out)
{
    const auto &pose = *static_cast<const R_CullPose *>(context);
    const auto &matrix = pose.frame->bones[index].val;
    // Match TIKI_OrientationInternal, including the model load origin.
    for (int axis = 0; axis < 3; ++axis) {
        out->origin[axis] = (matrix[3][axis] + pose.tiki->load_origin[axis]) * pose.scale;
    }
    memcpy(out->axis, matrix, sizeof(out->axis));
}

enum class RB_RustSkinResult {
    Ok,
    Unsupported,
    Invalid,
};

template<int GL2>
static RB_RustSkinResult RB_RustSkin(const skelSurfaceGame_t *surface, unsigned int count, unsigned int baseVertex,
                                     dtiki_t *tiki, const skelHeaderGame_t *model, int mesh, float scale)
{
#ifdef Q3_BIG_ENDIAN
    // The loader stores vertices in native order and the FFI reads little-endian.
    return RB_RustSkinResult::Unsupported;
#else
    static_assert(sizeof(float) == 4 && sizeof(int) == 4);
    static_assert(sizeof(skeletorVertex_t) == 28 && offsetof(skeletorVertex_t, normal) == 0 &&
                  offsetof(skeletorVertex_t, texCoords) == 12 && offsetof(skeletorVertex_t, numWeights) == 20 &&
                  offsetof(skeletorVertex_t, numMorphs) == 24);
    static_assert(sizeof(skeletorMorph_t) == 16 && offsetof(skeletorMorph_t, morphIndex) == 0 &&
                  offsetof(skeletorMorph_t, offset) == 4);
    static_assert(sizeof(skelWeight_t) == 20 && offsetof(skelWeight_t, boneIndex) == 0 &&
                  offsetof(skelWeight_t, boneWeight) == 4 && offsetof(skelWeight_t, offset) == 8);
    static_assert(sizeof(skelBoneCache_t) == 64 && offsetof(skelBoneCache_t, offset) == 0 &&
                  offsetof(skelBoneCache_t, matrix) == 16);
    static_assert(sizeof(tess.xyz[0]) == 16 && sizeof(tess.normal[0]) == (GL2 ? 8 : 16) &&
                  sizeof(tess.texCoords[0]) == (GL2 ? 8 : 16));
    static_assert(ARRAY_LEN(tess.xyz) == ARRAY_LEN(tess.normal) &&
                  ARRAY_LEN(tess.xyz) == ARRAY_LEN(tess.texCoords));

    if (!count) {
        return RB_RustSkinResult::Ok;
    }
    if (surface->numVerts < 0 || count > static_cast<unsigned int>(surface->numVerts) ||
        !surface->pVerts || count > surface->vertexBytes / sizeof(skeletorVertex_t) ||
        baseVertex >= ARRAY_LEN(tess.xyz) || count > ARRAY_LEN(tess.xyz) - baseVertex) {
        return RB_RustSkinResult::Invalid;
    }

    const auto &entity = *backEnd.currentEntity;
    const int boneStart = entity.e.bonestart;
    const int boneCount = ri.TIKI_GetNumChannels(tiki);
    if (!frameBones.contains(boneStart, boneCount)) {
        return RB_RustSkinResult::Invalid;
    }

    uint32_t remap[TIKI_MAX_BONES];
    int remapCount = 0;
    if (mesh > 0) {
        if (!model->pBones || model->numBones <= 0 || model->numBones > TIKI_MAX_BONES ||
            static_cast<unsigned>(boneCount) > ARRAY_LEN(tiki->m_boneList.m_chanGlobalFromLocal)) {
            return RB_RustSkinResult::Invalid;
        }
        remapCount = model->numBones;
        if (!mohaa_skeletor_remap_cached(tiki, model, tiki->m_boneList.m_chanGlobalFromLocal, boneCount,
                                        &model->pBones[0].channel, sizeof(*model->pBones), remapCount, remap)) {
            return RB_RustSkinResult::Invalid;
        }
    }

    const int32_t *morphs = nullptr;
    int morphCount = 0;
    if (entity.e.hasMorph) {
        const int start = entity.e.morphstart;
        morphCount = entity.morphCount;
        if (!frameMorphs.contains(start, morphCount)) {
            return RB_RustSkinResult::Invalid;
        }
        morphs = frameMorphs.at(start);
    }

    // Keep content-verified caching: tr.frame_skel_index tracks com_frameNumber
    // (bumping every frame, which would defeat cross-frame cache hits on idle poses)
    // and can still see in-frame pose mutations via RE_ForceUpdatePose / TIKI_SetEyeTargetPos
    // or shared ENTITYNUM_NONE draws.
    return mohaa_skeletor_skin_cached(surface->pVerts, surface->vertexBytes, count,
                                  frameBones.at(boneStart), boneCount, remapCount ? remap : nullptr, remapCount,
                                  morphs, morphCount, scale, tess.xyz[baseVertex], tess.normal[baseVertex],
                                  reinterpret_cast<float *>(tess.texCoords[baseVertex]), GL2) == 1
        ? RB_RustSkinResult::Ok
        : RB_RustSkinResult::Invalid;
#endif
}
#endif
