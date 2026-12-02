#ifndef MOHAA_RUST_SKELETOR_H
#define MOHAA_RUST_SKELETOR_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Clear on model reset/free before vertex addresses can be reused. Remap and skin return 1 on success, 0 on error. */
void mohaa_skeletor_clear_caches(void);

/* local[i] is the global channel for TIKI-local bone i. first_channel points
 * to the int16_t channel member of the first of mesh_count records, stride
 * bytes apart. out receives mesh_count indices (UINT32_MAX if unmapped). */
int32_t mohaa_skeletor_remap_cached(const void *tiki_key, const void *mesh_key,
                                   const int16_t *local, size_t local_count,
                                   const int16_t *first_channel, size_t stride,
                                   size_t mesh_count, uint32_t *out);

/* Identical buffers and layout to mohaa_skeletor_skin_raw. All render_count
 * rows are written only after validation. Geometry at (vertices, vertex_bytes)
 * must stay immutable until clear. Position, normal and uv pointers are never retained. */
int32_t mohaa_skeletor_skin_cached(const void *vertices, size_t vertex_bytes, size_t render_count,
                                  const void *bones, size_t bone_count,
                                  const uint32_t *remap, size_t remap_count,
                                  const int32_t *morphs, size_t morph_count, float scale,
                                  float *xyz, void *normal, float *uv, int32_t gl2);

/* Owner and revision must identify immutable pose data until cache reset.
 * Increment revision on bone/morph changes and when recycling an owner. */
int32_t mohaa_skeletor_skin_cached_revision(const void *vertices, size_t vertex_bytes, size_t render_count,
                                  const void *bones, size_t bone_count,
                                  const uint32_t *remap, size_t remap_count,
                                  const int32_t *morphs, size_t morph_count, float scale,
                                  float *xyz, void *normal, float *uv, int32_t gl2, uintptr_t owner, uint64_t revision);

/* Native-order sorted records, each with two int16_t fields then 1, 3 or 4
 * floats. Returns a borrowed payload or NULL on invalid input. A request
 * beyond the last key holds that key. Gaps select the stored previous index. */
float *mohaa_skeletor_decode_frame(void *frames, int32_t count, int32_t components, int32_t desired);

#ifdef __cplusplus
}
#endif

#endif /* MOHAA_RUST_SKELETOR_H */
