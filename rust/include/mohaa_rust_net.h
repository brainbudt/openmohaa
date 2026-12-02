#ifndef MOHAA_RUST_NET_H
#define MOHAA_RUST_NET_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Adaptive connectionless packet body. Only the first *size bytes must be
 * initialized. Size and packet are disjoint and both are preserved on error.
 * compress selects encoding (1) or decoding (0). */
int32_t mohaa_huff_adaptive_packet(uint8_t *packet, size_t capacity, size_t *size,
                                   int32_t compress);

/* Engine byte-span helpers. Return 1 on completion, or 0 to replay bytewise
 * with the original cursors. On replay, disjoint output bytes may be dirty.
 * histogram is NULL or a writable 256-entry counter array. */
int32_t mohaa_msg_try_write_span(uint8_t *packet, size_t capacity, size_t *size,
                                 int32_t *cursor, int32_t oob, const uint8_t *src,
                                 size_t len, int32_t signed_chars, int32_t *histogram);
int32_t mohaa_msg_try_read_span(const uint8_t *packet, size_t size, int32_t *readcount,
                                int32_t *cursor, int32_t oob, uint8_t *dst, size_t len);

struct entityState_s;
typedef struct { uint64_t bits[3]; } mohaa_entity_delta_mask;

/* Check the native engine field tables once before using the mask. */
int32_t mohaa_net_entity_field_matches(int32_t version, size_t index, size_t offset,
                                       size_t width, int32_t bits, int32_t kind);

/* Both entities use the engine's 612-byte layout. Only fields sent by the
 * selected protocol need initialized storage. Outputs are disjoint. */
int32_t mohaa_net_entity_delta(const struct entityState_s *old_state,
                               const struct entityState_s *new_state, int32_t version,
                               mohaa_entity_delta_mask *mask, int32_t *lc);

/* saved and packet are separate caller-owned allocations. Their valid data
 * occupies the first *prefix and received bytes respectively. Complete is
 * zero while waiting and otherwise includes the four-byte sequence header. */
int32_t mohaa_net_assemble_fragment(uint8_t *saved, size_t saved_capacity, int32_t *prefix,
                                    uint8_t *packet, size_t capacity, size_t received,
                                    int32_t readcount, int32_t sequence, int32_t offset,
                                    int32_t length, size_t fragment_size, size_t *complete);

#ifdef __cplusplus
}
#endif

#endif /* MOHAA_RUST_NET_H */
