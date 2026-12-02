#ifndef MOHAA_RUST_RENDER_H
#define MOHAA_RUST_RENDER_H
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Engine-owned spans must remain live for each call. Registration/free are
 * serialized with renderer resource loading. Returned arrays are borrowed
 * until the next mutation of that cache on the same renderer thread. */
void mohaa_render_models_reset(void);
void mohaa_render_model_forget(uintptr_t tiki);
void mohaa_render_model_surface(uintptr_t tiki, uintptr_t surface, int mesh,
    uintptr_t header, const void *vertices, size_t bytes, int count);
int mohaa_render_mesh(uintptr_t tiki, uintptr_t surface, int *mesh, uintptr_t *header);

typedef struct { float origin[3], axis[3][3]; } mohaa_render_bone;
typedef void (*mohaa_render_get_bone)(void *entity, int index, mohaa_render_bone *out);
int mohaa_render_sphere_out(const float planes[4][4], const float center[3], float radius);
int mohaa_render_box_out(const float planes[4][4], const float origin[3],
    const float axes[3][3], const float extent[3]);
int mohaa_render_pose_out(uintptr_t tiki, const float planes[4][4], const float origin[3],
    const float axes[3][3], float scale, const float load_origin[3], int bones, void *entity, mohaa_render_get_bone get);

void mohaa_render_map_begin(size_t prop_count);
void mohaa_render_prop_reference(size_t id);
void mohaa_render_map_ready(void);
void mohaa_render_view_begin(void);
void mohaa_render_prop_mark(size_t id);
const uint32_t *mohaa_render_visible(size_t *count);
int mohaa_render_pose_get(uintptr_t tiki, float *radius);
void mohaa_render_pose_store(uintptr_t tiki, float radius);

typedef struct { float origin[3], radius; } mohaa_render_light;
typedef struct { size_t surface_index; uintptr_t leaf; uint32_t mask; } mohaa_render_face;
void mohaa_render_light_split(const mohaa_render_light *lights, size_t n, uint32_t mask,
    const float normal[3], float dist, uint32_t children[2]);
void mohaa_render_leaf_faces(uintptr_t leaf, const void *const *surfaces, size_t count);
void mohaa_render_faces_prepare(uintptr_t base, size_t stride, size_t count);
void mohaa_render_face_mark(size_t surface_index, uintptr_t leaf, uint32_t mask);
const mohaa_render_face *mohaa_render_faces(size_t *count, uint32_t shared_lightmap_mask);

typedef struct { float xyz[3], uv[2], lm[2]; } mohaa_render_vertex;
typedef struct {
    uint16_t v_head, t_head;
    int nv, nt, lightmap;
    float lm_scale, lm_x, lm_y;
} mohaa_render_patch;
typedef struct {
    size_t vert_stride, vert_next, vert_xyz, vert_uv;
    size_t tri_stride, tri_next, tri_points, tri_flags;
} mohaa_render_pool_layout;
typedef struct {
    const mohaa_render_vertex *vertices;
    const uint32_t *indices;
    size_t index_count;
} mohaa_render_geometry;
/* Pool lengths count slots including slot zero. Returns 1 on success and 0
 * for invalid geometry. On failure out is unused and the patch must be dropped. */
int mohaa_render_terrain(const mohaa_render_patch *patch,
    const mohaa_render_pool_layout *layout, const void *vertices, size_t vertex_count,
    const void *triangles, size_t triangle_count,
    mohaa_render_geometry *out);

void mohaa_render_atlas_uv(float uv[2], int lightmap, int cols, int rows, int deluxe);
/* Returns 1 on wrap, 0 on ordinary allocation and -1 on invalid input. */
int mohaa_render_ring_reserve(size_t *cursor, size_t capacity, size_t bytes, size_t alignment, size_t *offset);

int mohaa_render_shader_assemble(char *const *files, const size_t *sizes, size_t n,
    char *dst, size_t capacity);
#ifdef __cplusplus
}
#endif
#endif
