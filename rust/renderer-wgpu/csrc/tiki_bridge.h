/* Engine objects stay on the renderer thread. The bridge retains no pointers. */
#pragma once
/* q_shared.h declares file-local command helpers for the client. */
#if defined(__GNUC__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-function"
#endif
#include "interface.h"
#if defined(__GNUC__)
#pragma GCC diagnostic pop
#endif
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

    typedef struct {
        float   xyz[3], uv[2], lm[2];
        uint8_t color[4];
    } wgt_vertex;

    typedef struct {
        uint32_t    first, count;
        const char *shader; /* borrowed from the live TIKI; NULL for customShader */
        int         override_handle;
    } wgt_surface;

    typedef struct { float axis[3], color[3]; } wgt_light;
    typedef struct { float ambient[3]; wgt_light lights[8]; uint32_t count; } wgt_lighting;

    typedef struct {
        uint32_t vertices, indices, surfaces;
    } wgt_counts;

    typedef struct {
        wgt_vertex  *vertices;
        uint32_t    *indices;
        wgt_surface *surfaces;
        wgt_counts   capacity, used;
    } wgt_output;

    dtiki_t      *wgt_register(const refimport_t *ri, const char *name, qboolean use);
    dtiki_t      *wgt_find(const refimport_t *ri, const char *name);
    int           wgt_surface_count(const dtiki_t *tiki);
    const char   *wgt_surface_shader(const dtiki_t *tiki, int surface, int skin, int *flags);
    void          wgt_bounds(const refimport_t *ri, dtiki_t *tiki, vec3_t mins, vec3_t maxs);
    float         wgt_radius(const refimport_t *ri, dtiki_t *tiki);
    int           wgt_pose(const refimport_t *ri, const refEntity_t *entity);
    orientation_t wgt_orientation(const refimport_t *ri, const refEntity_t *entity, int tag);
    qboolean      wgt_on_ground(const refimport_t *ri, const refEntity_t *entity, int tag, float threshold);

    /* Allocate this upper bound once. On failure discard the entire output. */
    int wgt_measure(const refimport_t *ri, dtiki_t *tiki, wgt_counts *out);
    int wgt_skin(const refimport_t *ri, const refEntity_t *entity, const wgt_lighting *ambient, wgt_output *out);
    /* rgb points at the checked placement slice of the BSP's packed RGB lump.
 * A NULL pointer with zero bytes requests unlit white, as in GL. */
    int wgt_bake(
        const refimport_t *ri,
        dtiki_t           *tiki,
        const vec3_t       origin,
        const vec3_t       angles,
        float              scale,
        const uint8_t     *rgb,
        size_t             rgb_bytes,
        wgt_output        *out
    );

#define WGT_MAX_BONES        200
#define WGT_MAX_TIKI_SHADERS 4

    typedef struct {
        float row0[4];
        float row1[4];
        float row2[4];
    } wgt_bone_mat;

    typedef struct {
        float    offsets[4][4]; /* each weight: { offset.x, offset.y, offset.z, boneWeight } */
        uint32_t bones[4];      /* remapped local channel indices (0..num_channels) */
        float    normal[3];
        float    uv[2];
    } wgt_skinned_vertex;

    typedef struct {
        uint32_t    first, count;
        int32_t     num_skins;
        int32_t     default_flags;
        const char *shaders[WGT_MAX_TIKI_SHADERS]; /* borrowed from the live TIKI; NULL if unused */
        uint8_t     has_morphs;
        uint8_t     gpu_skinnable;
        uint8_t     _pad[2];
    } wgt_skinned_surface;

    typedef struct {
        wgt_skinned_vertex  *vertices;
        uint32_t            *indices;
        wgt_skinned_surface *surfaces;
        wgt_counts           capacity, used;
        float                load_scale;
        uint32_t             bone_count;
        uint8_t              all_gpu_skinnable;
        uint8_t              has_any_morphs;
        uint8_t              _pad[2];
    } wgt_skinned_output;

    typedef struct {
        uint32_t bone_count;
        int32_t  has_active_morphs;
        float    load_scale;
        float    radius;
        float    mins[3];
        float    maxs[3];
    } wgt_pose_result;

    typedef struct {
        float ambient_count[4];  /* xyz = ambient (0..255), w = (float)count */
        float shader_rgba[4];    /* normalized 0..1 entity color */
        float light_axis[8][4];  /* xyz = world light direction */
        float light_color[8][4]; /* xyz = directional RGB (0..255) */
    } wgt_gpu_lighting;

    float wgt_load_scale(const dtiki_t *tiki);
    /* Bakes rest-pose geometry once in local model space (origin 0, identity axis,
     * scale 1, white vertex color), preserving exact vertex slot order matching
     * the BSP packed RGB lump so placements can be drawn via GPU instancing. */
    int wgt_bake_local(const refimport_t *ri, dtiki_t *tiki, wgt_output *out);
    /* Extracts an immutable per-TIKI GPU-skinning mesh. Sets out->all_gpu_skinnable
     * to 1 iff every vertex uses 1..=4 bone weights. */
    int wgt_extract_skinned(const refimport_t *ri, dtiki_t *tiki, wgt_skinned_output *out);
    /* Evaluates only the bone palette and checks for active non-zero morphs (zero malloc). */
    int wgt_eval_pose(
        const refimport_t *ri,
        const refEntity_t *entity,
        wgt_bone_mat      *bones_out,
        uint32_t           bones_capacity,
        wgt_pose_result   *result
    );
    /* Packs wgt_lighting and entity shaderRGBA into a GPU storage-buffer struct. */
    void wgt_pack_lighting(const wgt_lighting *src, const uint8_t rgba[4], wgt_gpu_lighting *dst);

    /* Per-frame pose cache and static rest-pose cache lifecycle. */
    void wgt_set_frame_number(int frame_number);
    void wgt_invalidate_pose_cache(void);

    typedef struct {
        float    offset[3];
        uint32_t slot; /* compact model-local morph slot 0..num_model_morphs */
    } wgt_morph_delta;

    typedef struct {
        float    offset[3];
        float    weight;
        uint32_t bone;
        uint32_t pad[3];
    } wgt_extra_weight;

    typedef struct {
        float    offsets[4][4];     /* weights 0..4: { offset.x, offset.y, offset.z, boneWeight } */
        uint32_t bones[4];          /* remapped local channel indices (0..num_channels) */
        float    normal[3];
        float    uv[2];
        uint32_t morph_span;        /* (start << 8) | count into morph_deltas */
        uint32_t extra_weight_span; /* (start << 8) | count into extra_weights */
    } wgt_skinned_vertex_full;

    typedef struct {
        wgt_counts base;
        uint32_t   morph_deltas;
        uint32_t   extra_weights;
        uint32_t   morph_slots;
    } wgt_skinned_counts;

    typedef struct {
        wgt_skinned_vertex_full *vertices;
        uint32_t                *indices;
        wgt_skinned_surface     *surfaces;
        wgt_morph_delta         *morph_deltas;
        wgt_extra_weight        *extra_weights;
        uint16_t                *morph_slots;
        wgt_skinned_counts       capacity;
        wgt_skinned_counts       used;
        float                    load_scale;
        uint32_t                 bone_count;
        uint8_t                  all_gpu_skinnable;
        uint8_t                  has_any_morphs;
        uint8_t                  has_extra_weights;
        uint8_t                  _pad;
    } wgt_skinned_full_output;

    /* Measures exact upper bounds for full GPU-skinning extraction including morphs and >4 weights. */
    int wgt_measure_skinned_full(const refimport_t *ri, dtiki_t *tiki, wgt_skinned_counts *out);
    /* Extracts ALL TIKI vertices for GPU skinning regardless of numWeights > 4 or morphs. */
    int wgt_extract_skinned_full(const refimport_t *ri, dtiki_t *tiki, wgt_skinned_full_output *out);
    /* Evaluates bone palette and optionally queries compact model-local morph weights.
     * When !query_morphs, SKEL_GetMorphWeightFrame is skipped completely. */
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
    );

#ifdef __cplusplus
}
#endif
