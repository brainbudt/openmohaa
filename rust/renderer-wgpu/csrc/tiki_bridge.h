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

#ifdef __cplusplus
}
#endif
