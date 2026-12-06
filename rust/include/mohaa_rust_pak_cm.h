#ifndef MOHAA_RUST_PAK_CM_H
#define MOHAA_RUST_PAK_CM_H

#include "mohaa_rust.h"
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Collision load publishes verified bytes. mohaa_pak_read_all consumes them
 * once for the same archive and ordinal. Clear at each map transition. */
mohaa_status_t mohaa_pak_bsp_cache_store(const mohaa_pak_t *pak, size_t ordinal,
                                         uint8_t *dst, size_t len, size_t *written);
void mohaa_pak_bsp_cache_clear(void);

typedef struct {
    void *data;
    int length;
} mohaa_bsp_file_t;

/* Checked range for the C lump loaders, which require aligned scratch copies. */
static inline const uint8_t *mohaa_bsp_lump(mohaa_bsp_file_t file, int offset, int length) {
    if (offset < 0 || length < 0 || length > file.length || offset > file.length - length)
        return NULL;
    return (const uint8_t *)file.data + offset;
}

/* During exclusive map setup, copy one shader's LSB-first FCM opacity bits. */
mohaa_status_t mohaa_cm_set_fence_mask(mohaa_cm_t *map, size_t shader, size_t width, size_t height,
                                      const uint8_t *bits, size_t len);

/* capsule_offset may be NULL for boxes (radius is ignored). For capsules it
 * points to three model-local floats from the center to one endcap center. */
float mohaa_cm_plane_offset(const mohaa_cm_t *map, size_t node, const float start[3], const float end[3], const float extents[3],
                            float radius, const float capsule_offset[3]);
int32_t mohaa_cm_patch_bounds_reject(const float sweep[2][3], const float patch[2][3]);

/* Oriented capsule traces matching mohaa_cm_box_trace / mohaa_cm_sight_trace.
 * capsule_offset points to three model-local floats from center to one endcap. */
mohaa_status_t mohaa_cm_oriented_capsule_trace(const mohaa_cm_t *map, const float start[3],
                                               const float end[3], const float mins[3],
                                               const float maxs[3], size_t model,
                                               int32_t brushmask, float radius,
                                               const float capsule_offset[3],
                                               mohaa_cm_trace_t *out_trace);
mohaa_status_t mohaa_cm_oriented_capsule_sight_trace(const mohaa_cm_t *map, const float start[3],
                                                     const float end[3], const float mins[3],
                                                     const float maxs[3], size_t model,
                                                     int32_t brushmask, float radius,
                                                     const float capsule_offset[3],
                                                     int32_t *out_visible);

#ifdef __cplusplus
}
#endif

#endif /* MOHAA_RUST_PAK_CM_H */
