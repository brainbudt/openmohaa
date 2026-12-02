#ifndef MOHAA_RUST_AUDIO_H
#define MOHAA_RUST_AUDIO_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Names are NUL-terminated. Status is zero on success. Outputs must be
 * writable and disjoint from inputs. The engine serializes slot lifetime
 * changes with access to its s_knownSfx array. */
void mohaa_audio_reset(void);
int32_t mohaa_audio_normalize(const char *name, char *out, size_t capacity);
int32_t mohaa_audio_contains(const char *exact_name);
int32_t mohaa_audio_acquire(const char *exact_name, int32_t limit, int32_t *slot, int32_t *fresh);
int32_t mohaa_audio_evict(const char *exact_name, int32_t sequence, int32_t current_sequence);

typedef struct {
    int32_t rate, channels, width, samples, size, dataofs;
    int32_t audio_start; /* Encoded offset past ID3, separate from PCM dataofs. */
} mohaa_mp3_metadata;

/* Zero-initialize once per scan and supply consecutive file blocks.
 * info is valid after a successful block ending at length. */
typedef struct {
    mohaa_mp3_metadata info;
    int32_t next;
    uint8_t header[10];
} mohaa_mp3_scanner;
int32_t mohaa_audio_mp3_scan_block(mohaa_mp3_scanner *state, const uint8_t *block, size_t size,
                                   int32_t start, int32_t length);
int32_t mohaa_audio_mp3_lookup(const char *path, int32_t length, uint64_t fingerprint, mohaa_mp3_metadata *out);
int32_t mohaa_audio_mp3_store(const char *path, int32_t length, uint64_t fingerprint, const mohaa_mp3_metadata *info);

#ifdef __cplusplus
}
#endif
#endif /* MOHAA_RUST_AUDIO_H */
