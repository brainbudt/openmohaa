#ifndef MOHAA_RUST_H
#define MOHAA_RUST_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef int32_t mohaa_status_t;

enum mohaa_status {
    MOHAA_OK = 0,
    MOHAA_ERR_INVALID_ARG = -1,
    MOHAA_ERR_CAPACITY = -2,
    MOHAA_ERR_INVALID_DATA = -3,
    MOHAA_ERR_IO = -4,
    MOHAA_ERR_CRC = -5,
    MOHAA_ERR_NOT_FOUND = -6,
    MOHAA_ERR_ALLOC = -7,
    MOHAA_ERR_INTERNAL = -8
};

typedef struct mohaa_lz mohaa_lz_t;
typedef struct mohaa_pak mohaa_pak_t;
typedef struct mohaa_pak_reader mohaa_pak_reader_t;
typedef struct mohaa_cm mohaa_cm_t;

/* Pass live handles from this API and release each handle once. A release
 * requires exclusive access. Serialize calls on a given LZ encoder or PK3
 * reader. The archive and map query APIs support concurrent reads.
 *
 * Supply aligned, readable input and writable output storage for the given
 * sizes. Writable storage must be disjoint from all other arguments. A byte
 * span may be NULL at length/capacity zero. All other pointers are required
 * unless explicitly documented. Initialize input bytes before each call.
 *
 * Result parameters are written on MOHAA_OK. Byte sinks may change on an
 * error, and only the reported output length is usable on success.
 */

/* Use one encoder per ordered stream. Reset for a fresh dictionary.
 * Decompression is stateless and consumes exactly one block.
 */
mohaa_status_t mohaa_lz_create(mohaa_lz_t **out_lz);
mohaa_status_t mohaa_lz_free(mohaa_lz_t *lz);
mohaa_status_t mohaa_lz_reset(mohaa_lz_t *lz);
mohaa_status_t mohaa_lz_compress(mohaa_lz_t *lz, const uint8_t *src, size_t src_len,
                                 uint8_t *dst, size_t dst_capacity, size_t *out_written);
mohaa_status_t mohaa_lz_decompress(const uint8_t *src, size_t src_len,
                                   uint8_t *dst, size_t dst_capacity, size_t *out_written);

/* Huffman capacity is measured in bytes (at most INT32_MAX / 8). Offsets
 * advance only on success. Initialize the encode buffer before use. When
 * starting within a partial byte, its unwritten high bits must be zero.
 * Encode and decode use the static message codebook and LSB-first bit order.
 * The bulk decoder reads exactly dst_len symbols.
 */
mohaa_status_t mohaa_huff_encode_byte_at(uint8_t *buffer, size_t capacity,
                                         int32_t *bit_offset, uint8_t value);
mohaa_status_t mohaa_huff_decode_byte_at(const uint8_t *buffer, size_t capacity,
                                         int32_t *bit_offset, uint8_t *out_value);
mohaa_status_t mohaa_huff_encode_bytes_at(uint8_t *buffer, size_t capacity,
                                          int32_t *bit_offset, const uint8_t *src, size_t src_len);
mohaa_status_t mohaa_huff_decode_bytes_at(const uint8_t *buffer, size_t capacity,
                                          int32_t *bit_offset, uint8_t *dst, size_t dst_len);

enum mohaa_pak_method {
    MOHAA_PAK_STORED = 0,
    MOHAA_PAK_DEFLATE = 8
};

typedef struct mohaa_pak_entry {
    const char *name;  /* Canonical NUL-terminated bytes. Valid until mohaa_pak_free. */
    size_t name_len;
    size_t uncompressed_size;
    size_t compressed_size;
    uint32_t crc32;
    uint32_t method;  /* enum mohaa_pak_method */
    int32_t is_dir;
} mohaa_pak_entry_t;

typedef struct mohaa_pak_path {
    const char *path;
    size_t path_len;
} mohaa_pak_path_t;

typedef struct mohaa_pak_summary {
    size_t entry_count;
    uint32_t checksum;
    uint32_t pure_checksum;
    uint32_t max_name_len;
    uint32_t max_uncompressed_size;
} mohaa_pak_summary_t;

typedef struct mohaa_pak_dir_entry {
    const char *name;  /* Canonical NUL-terminated bytes. Valid until mohaa_pak_free. */
    size_t name_len;
    size_t ordinal;
    int32_t is_dir;
} mohaa_pak_dir_entry_t;

/* Paths are counted byte strings without the terminating NUL. The archive
 * path is native bytes on Unix and UTF-8 elsewhere. Keep the underlying file
 * unchanged while any archive or reader handle refers to it.
 */
mohaa_status_t mohaa_pak_open(const char *path, size_t path_len, mohaa_pak_t **out_pak);
/* Mount a PK3 using persistent mmap'd .pakidx cache (under cache_dir/v1/pak)
 * and lazy local-header validation. Pass cache_dir == NULL or cache_dir_len == 0
 * to disable on-disk caching.
 */
mohaa_status_t mohaa_pak_open_indexed(const char *path, size_t path_len,
                                      const char *cache_dir, size_t cache_dir_len,
                                      mohaa_pak_t **out_pak);
/* Mount count PK3 archives in parallel. Each out_paks[i] is set to a live
 * handle on success or NULL on failure. out_statuses may be NULL.
 */
mohaa_status_t mohaa_pak_open_indexed_batch(const mohaa_pak_path_t *paths, size_t count,
                                            const char *cache_dir, size_t cache_dir_len,
                                            mohaa_pak_t **out_paks,
                                            mohaa_status_t *out_statuses);
mohaa_status_t mohaa_pak_free(mohaa_pak_t *pak);
mohaa_status_t mohaa_pak_summary(const mohaa_pak_t *pak, uint32_t feed,
                                 mohaa_pak_summary_t *out_summary);
/* Ordinals follow on-disk directory order and include directory records. */
mohaa_status_t mohaa_pak_entry_count(const mohaa_pak_t *pak, size_t *out_count);
mohaa_status_t mohaa_pak_entry_info(const mohaa_pak_t *pak, size_t ordinal,
                                    mohaa_pak_entry_t *out_entry);
mohaa_status_t mohaa_pak_find(const mohaa_pak_t *pak, const char *qpath, size_t qpath_len,
                              size_t *out_ordinal);
/* Lookup a pre-canonicalized qpath (lowercase, '/' separators, no leading '/',
 * no ".." / "::" / NUL) using its precomputed FNV-1a 64-bit hash.
 * out_uncompressed_size may be NULL.
 */
mohaa_status_t mohaa_pak_find_hashed(const mohaa_pak_t *pak,
                                     const char *canon_qpath, size_t canon_len,
                                     uint64_t fnv1a64_hash,
                                     size_t *out_ordinal,
                                     size_t *out_uncompressed_size);
/* Enumerate entries under dir in O(log D + K) via sorted directory buckets.
 * Writes total matching count to *out_count on both MOHAA_OK and
 * MOHAA_ERR_CAPACITY, filling up to min(total, capacity) slots in out_entries.
 */
mohaa_status_t mohaa_pak_list_dir(const mohaa_pak_t *pak,
                                  const char *dir, size_t dir_len,
                                  int32_t allow_subdirs,
                                  mohaa_pak_dir_entry_t *out_entries,
                                  size_t capacity,
                                  size_t *out_count);
mohaa_status_t mohaa_pak_checksum(const mohaa_pak_t *pak, uint32_t *out_checksum);
mohaa_status_t mohaa_pak_pure_checksum(const mohaa_pak_t *pak, uint32_t feed,
                                       uint32_t *out_checksum);
/* Read and verify the entire entry. Use entry_info for the required capacity. */
mohaa_status_t mohaa_pak_read_all(const mohaa_pak_t *pak, size_t ordinal, uint8_t *dst,
                                  size_t dst_capacity, size_t *out_written);
/* Readers retain the archive mapping after mohaa_pak_free. Deflate readers
 * verify CRC at EOF or on backward seeks. Use read_all to verify stored data.
 */
mohaa_status_t mohaa_pak_reader_open(const mohaa_pak_t *pak, size_t ordinal,
                                     mohaa_pak_reader_t **out_reader);
/* With positive capacity, a zero-length successful read signals EOF. */
mohaa_status_t mohaa_pak_reader_read(mohaa_pak_reader_t *reader, uint8_t *dst,
                                     size_t dst_capacity, size_t *out_read);
/* Seeks past EOF are allowed. */
mohaa_status_t mohaa_pak_reader_seek_abs(mohaa_pak_reader_t *reader, uint64_t offset);
mohaa_status_t mohaa_pak_reader_tell(mohaa_pak_reader_t *reader, uint64_t *out_offset);
mohaa_status_t mohaa_pak_reader_len(const mohaa_pak_reader_t *reader, uint64_t *out_len);
mohaa_status_t mohaa_pak_reader_close(mohaa_pak_reader_t *reader);

typedef struct mohaa_cm_plane {
    float normal[3];
    float dist;
    uint8_t plane_type;
    uint8_t signbits;
    uint8_t reserved[2];
} mohaa_cm_plane_t;

typedef struct mohaa_cm_trace {
    float fraction;
    float endpos[3];
    mohaa_cm_plane_t plane;
    int32_t surface_flags;
    int32_t shader_num;
    int32_t contents;
    int32_t startsolid;
    int32_t allsolid;
} mohaa_cm_trace_t;

/* The BSP bytes are needed only during load. Query vectors are finite,
 * model-local coordinates with ordered mins/maxs. Model 0 selects the world.
 * Pass zero vectors for ray bounds. Capsule and boolean results use 0 or 1.
 */
mohaa_status_t mohaa_cm_load_bsp(const uint8_t *bytes, size_t len, mohaa_cm_t **out_map);
mohaa_status_t mohaa_cm_free(mohaa_cm_t *map);
mohaa_status_t mohaa_cm_point_contents(const mohaa_cm_t *map, const float point[3], size_t model,
                                       int32_t *out_contents);
mohaa_status_t mohaa_cm_box_trace(const mohaa_cm_t *map, const float start[3], const float end[3],
                                  const float mins[3], const float maxs[3], size_t model,
                                  int32_t brushmask, int32_t capsule, mohaa_cm_trace_t *out_trace);
mohaa_status_t mohaa_cm_sight_trace(const mohaa_cm_t *map, const float start[3], const float end[3],
                                    const float mins[3], const float maxs[3], size_t model,
                                    int32_t brushmask, int32_t *out_visible);
/* The borrowed row is valid until mohaa_cm_free. An out-of-range cluster uses
 * the fallback row. Maps with no row return a NULL pointer and zero length.
 */
mohaa_status_t mohaa_cm_cluster_pvs(const mohaa_cm_t *map, int32_t cluster,
                                    const uint8_t **out_data, size_t *out_len);

/* Skin a prefix of the little-endian sf->pVerts stream in one call.
 * bones points to skelBoneCache_t[bone_count]. NULL remap selects mesh 0.
 * NULL morphs disables morphs. xyz, normal and uv each have render_count
 * writable rows in tess layout: xyz[4], GL1 float normal[4], uv[2][2],
 * or GL2 int16_t normal[4], uv[2]. Unused float lanes are preserved.
 * Buffers must be aligned, disjoint, and valid for the supplied sizes.
 * Skeletor returns 1 on success and 0 on error. It can write a valid prefix
 * before returning an error.
 */
int32_t mohaa_skeletor_skin_raw(const void *vertices, size_t vertex_bytes, size_t render_count,
                               const void *bones, size_t bone_count,
                               const uint32_t *remap, size_t remap_count,
                               const int32_t *morphs, size_t morph_count, float scale,
                               float *xyz, void *normal, float *uv, int32_t gl2);

#ifdef __cplusplus
}
#endif

#include "mohaa_rust_net.h"
#include "mohaa_rust_skeletor.h"
#include "mohaa_rust_render.h"
#include "mohaa_rust_pak_cm.h"
#include "mohaa_rust_sim.h"
#include "mohaa_rust_audio.h"

#endif /* MOHAA_RUST_H */
