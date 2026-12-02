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

typedef struct {
    int32_t rate;
    int32_t channels;
    int32_t bits;        /* 8 or 16 for PCM, 4 for IMA ADPCM. */
    int32_t format;      /* 1 = PCM, 17 = IMA ADPCM. */
    int32_t block_align; /* nBlockAlign in bytes. */
    int32_t dataalign;   /* Frames per block (1 for PCM, 1 + (block_align / channels - 4) * 2 for IMA). */
    int32_t samples;     /* Total sample frames. */
    int32_t size;        /* Data chunk payload size in bytes. */
    int32_t data_offset; /* Byte offset of data payload from start of file. */
    int32_t loop_start;  /* smpl loop start frame, or -1 if absent. */
    int32_t loop_end;    /* smpl loop end frame, or -1 if absent. */
} mohaa_wav_info;

/* Incremental RIFF/WAVE header scanner. Keep VFS reads/seeks in C so Com_Error
 * cannot longjmp across Rust frames. Initialize with mohaa_audio_wav_scanner_init
 * and loop until *next_read == 0; info is then valid and the file sits at data_offset. */
typedef struct {
    mohaa_wav_info info;
    uint32_t file_len;
    uint32_t file_pos;
    uint32_t remaining;
    uint32_t chunk_size;
    uint32_t fact_samples;
    int32_t raw_loop_start;
    int32_t raw_loop_end;
    uint8_t state;
    uint8_t has_fmt;
    uint8_t has_fact;
    uint8_t has_loop;
} mohaa_wav_scanner;

int32_t mohaa_audio_wav_scanner_init(mohaa_wav_scanner *state, int32_t file_length,
                                     uint32_t *next_read, uint32_t *next_skip);
int32_t mohaa_audio_wav_scanner_step(mohaa_wav_scanner *state, const uint8_t *data, size_t size,
                                     uint32_t *next_read, uint32_t *next_skip);
int32_t mohaa_audio_wav_parse_header(const uint8_t *data, size_t size, mohaa_wav_info *out);
int32_t mohaa_audio_wav_decode_ima_block(const uint8_t *block, size_t block_size, int32_t channels,
                                         int16_t *out, size_t out_capacity, size_t *out_written);

#ifdef __cplusplus
}
#endif
#endif /* MOHAA_RUST_AUDIO_H */
