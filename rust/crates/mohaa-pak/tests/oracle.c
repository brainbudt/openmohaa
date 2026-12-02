/* Test-only driver for the engine's checksum and minizip code. */
#include "unzip.h"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

extern unsigned Com_BlockChecksum(const void *, int);

/* The engine normally supplies these through its zone allocator. */
void *Z_Malloc(int size)
{
    return calloc(1, (size_t)size);
}

void Z_Free(void *ptr)
{
    free(ptr);
}

static void check(int ok, const char *operation)
{
    if (!ok) {
        fprintf(stderr, "oracle: %s failed\n", operation);
        exit(1);
    }
}

static void put_le32(unsigned char *out, uint32_t word)
{
    for (int i = 0; i < 4; ++i)
        out[i] = (unsigned char)(word >> (8 * i));
}

static uint32_t get_le32(const unsigned char *in)
{
    return (uint32_t)in[0] | ((uint32_t)in[1] << 8) |
           ((uint32_t)in[2] << 16) | ((uint32_t)in[3] << 24);
}

static void checksum(unzFile zip, uint32_t feed)
{
    unz_global_info global;
    check(unzGetGlobalInfo(zip, &global) == UNZ_OK, "unzGetGlobalInfo");
    unsigned char *words = malloc(4 * (global.number_entry + 1));
    check(words != NULL, "malloc");
    put_le32(words, feed);
    int used = 4;

    if (global.number_entry)
        check(unzGoToFirstFile(zip) == UNZ_OK, "unzGoToFirstFile");
    for (uLong i = 0; i < global.number_entry; ++i) {
        unz_file_info info;
        check(unzGetCurrentFileInfo(zip, &info, NULL, 0, NULL, 0, NULL, 0) == UNZ_OK,
              "unzGetCurrentFileInfo");
        if (info.uncompressed_size > 0) {
            put_le32(words + used, info.crc);
            used += 4;
        }
        if (i + 1 < global.number_entry)
            check(unzGoToNextFile(zip) == UNZ_OK, "unzGoToNextFile");
    }
    printf("%u %u\n", Com_BlockChecksum(words + 4, used - 4),
           Com_BlockChecksum(words, used));
    free(words);
}

static void read_exact(unzFile zip, void *buffer, unsigned size)
{
    check(unzReadCurrentFile(zip, buffer, size) == (int)size, "unzReadCurrentFile");
}

/* files.cpp FS_Seek's PK3 FS_SEEK_SET branch, using the original minizip. */
static void seek_set(unzFile zip, uLong entry, unsigned offset)
{
    unsigned char discard[65536];
    if ((z_off_t)offset == unztell(zip))
        return;

    check(unzSetOffset(zip, entry) == UNZ_OK, "unzSetOffset");
    check(unzOpenCurrentFile(zip) == UNZ_OK, "unzOpenCurrentFile");
    while (offset > sizeof(discard)) {
        read_exact(zip, discard, sizeof(discard));
        offset -= sizeof(discard);
    }
    read_exact(zip, discard, offset);
}

static uint64_t nanos(void)
{
    struct timespec now;
    check(clock_gettime(CLOCK_MONOTONIC, &now) == 0, "clock_gettime");
    return (uint64_t)now.tv_sec * UINT64_C(1000000000) + now.tv_nsec;
}

static void replay(unzFile zip, const char *name, int runs, int count, char **indices)
{
    check(unzLocateFile(zip, name, 1) == UNZ_OK, "unzLocateFile");
    uLong entry = unzGetOffset(zip);
    unz_file_info info;
    check(unzGetCurrentFileInfo(zip, &info, NULL, 0, NULL, 0, NULL, 0) == UNZ_OK,
          "unzGetCurrentFileInfo");
    unsigned char *buffer = malloc(info.uncompressed_size);
    check(buffer != NULL, "malloc");

    /* First replay warms the archive and emits an independent byte check. */
    for (int run = -1; run < runs; ++run) {
        uint64_t start = nanos();
        check(unzSetOffset(zip, entry) == UNZ_OK, "unzSetOffset");
        check(unzOpenCurrentFile(zip) == UNZ_OK, "unzOpenCurrentFile");
        unsigned char header[12 + 28 * 8];
        read_exact(zip, header, sizeof(header));
        check(memcmp(header, "EALA", 4) == 0 && get_le32(header + 4) == 21, "BSP header");

        uLong crc = crc32(0, NULL, 0);
        for (int i = 0; i < count; ++i) {
            int index = atoi(indices[i]);
            check(index >= 0 && index < 28, "lump index");
            uint32_t offset = get_le32(header + 12 + index * 8);
            uint32_t size = get_le32(header + 16 + index * 8);
            if (size) {
                check(offset <= info.uncompressed_size && size <= info.uncompressed_size - offset,
                      "lump range");
                seek_set(zip, entry, offset);
                read_exact(zip, buffer, size);
                if (run == -1)
                    crc = crc32(crc, buffer, size);
            }
        }
        check(unzCloseCurrentFile(zip) == UNZ_OK, "unzCloseCurrentFile");
        uint64_t elapsed = nanos() - start;
        if (run == -1)
            printf("%lu\n", crc);
        else
            printf("%llu\n", (unsigned long long)elapsed);
    }
    free(buffer);
}

int main(int argc, char **argv)
{
    check(argc >= 4, "arguments");
    unzFile zip = unzOpen(argv[2]);
    check(zip != NULL, "unzOpen");
    if (strcmp(argv[1], "checksum") == 0 && argc == 4)
        checksum(zip, (uint32_t)strtoul(argv[3], NULL, 10));
    else if (strcmp(argv[1], "replay") == 0 && argc >= 6)
        replay(zip, argv[3], atoi(argv[4]), argc - 5, argv + 5);
    else
        check(0, "arguments");
    check(unzClose(zip) == UNZ_OK, "unzClose");
    return 0;
}
