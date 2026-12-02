
#include "code/qcommon/q_shared.h"
#include "code/qcommon/qcommon.h"
#include <climits>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>

extern int msg_hData[];

static void require(bool success, const char *message) {
    if (!success) {
        std::fprintf(stderr, "FFI CHECK FAILED: %s\n", message);
        std::exit(3);
    }
}

static void check_huff() {
    huffman_t reference{};
    Huff_Init(&reference);
    for (int symbol = 0; symbol < 256; ++symbol)
        for (int i = 0; i < msg_hData[symbol]; ++i)
            Huff_addRef(&reference.compressor, symbol);
    for (int prefix = 0; prefix < 8; ++prefix) {
        for (int symbol = 0; symbol < 256; ++symbol) {
            byte actual[32], expected[32]{};
            memset(actual, 0xab, sizeof(actual));
            msg_t msg;
            MSG_Init(&msg, actual, sizeof(actual));
            if (prefix) MSG_WriteBits(&msg, (1 << prefix) - 1, prefix);
            int referenceBit = 0;
            for (int i = 0; i < prefix; ++i) Huff_putBit(1, expected, &referenceBit);
            for (int bytes = 1; bytes <= 4; ++bytes) {
                uint32_t word = 0;
                for (int i = 0; i < bytes; ++i) {
                    const unsigned int sample = (symbol + i * 31) & 255;
                    word |= sample << (i * 8);
                    Huff_offsetTransmit(&reference.compressor, sample, expected, &referenceBit, sizeof(expected) * 8);
                }
                MSG_WriteBits(&msg, word, bytes * 8);
            }
            require(!msg.overflowed && msg.bit == referenceBit, "offset");
            require(msg.cursize == referenceBit / 8 + 1, "cursor byte");
            require(!memcmp(actual, expected, (referenceBit + 7) / 8), "wire bytes");
#ifdef USE_RUST_CORE
            if ((referenceBit & 7) == 0) require(actual[referenceBit / 8] == 0, "aligned cursor padding");
#endif
            MSG_BeginReading(&msg);
            if (prefix) require(MSG_ReadBits(&msg, prefix) == (1 << prefix) - 1, "raw prefix");
            for (int bytes = 1; bytes <= 4; ++bytes) {
                uint32_t word = 0;
                for (int i = 0; i < bytes; ++i) word |= ((symbol + i * 31) & 255u) << (i * 8);
                require(static_cast<uint32_t>(MSG_ReadBits(&msg, bytes * 8)) == word, "decoded value");
            }
            require(msg.bit == referenceBit, "decode offset");
        }
    }
    byte tiny[1] = {};
    msg_t msg;
    MSG_Init(&msg, tiny, sizeof(tiny));
    MSG_WriteBits(&msg, 0xabcdef, 24);
    require(msg.overflowed, "write overflow");
    MSG_BeginReading(&msg);
    msg.cursize = 1;
    require(MSG_ReadBits(&msg, 32) == 0 && msg.readcount == 2, "truncated field");
    std::fprintf(stderr, "Huffman parity: all 256 symbols at offsets 0–7, fields of 1–4 bytes\n");
}

static void check_pk3() {
    const char *path = Cmd_Argv(1);
    byte *whole = nullptr;
    const long length = FS_ReadFileEx(path, reinterpret_cast<void **>(&whole), qfalse);
    require(length > 1000000 && whole && whole[length] == 0, "whole read and trailing NUL");
    fileHandle_t handle;
    require(FS_FOpenFileRead(path, &handle, qtrue, qfalse) == length, "streaming open length");
    for (const long offset : {750000L, 2000L, 900000L, 15L, length - 32}) {
        require(FS_Seek(handle, offset, FS_SEEK_SET) == offset && FS_FTell(handle) == offset, "absolute seek");
        byte part[32];
        require(FS_Read(part, sizeof(part), handle) == sizeof(part), "read after seek");
        require(!memcmp(part, whole + offset, sizeof(part)), "read matches whole file");
    }
    require(FS_Seek(handle, -16, FS_SEEK_END) == -16 && FS_FTell(handle) == length - 16, "negative from end");
    require(FS_Seek(handle, -48, FS_SEEK_CUR) == -48 && FS_FTell(handle) == length - 64, "negative from cursor");
    require(FS_Seek(handle, -800, FS_SEEK_SET) == -800 && FS_FTell(handle) == 0, "clamp below start");
    require(FS_Seek(handle, length + 10, FS_SEEK_SET) == length + 10 && FS_FTell(handle) == length, "clamp past EOF");
#ifdef USE_RUST_CORE
    FS_Seek(handle, LONG_MIN, FS_SEEK_CUR);
    require(FS_FTell(handle) == 0, "LONG_MIN clamp");
    FS_Seek(handle, LONG_MAX, FS_SEEK_CUR);
    require(FS_FTell(handle) == length, "LONG_MAX clamp");
    fileHandle_t another;
    require(FS_FOpenFileRead(path, &another, qfalse, qfalse) == length && FS_FTell(another) == 0 &&
            FS_FTell(handle) == length, "independent cursors");
    FS_FCloseFile(another);
#endif
    FS_FCloseFile(handle);
    FS_FreeFile(whole);

    int pure;
    require(FS_FileIsInPAK(path, &pure) == 1, "in PK3");
    std::fprintf(stderr, "PACK DATA %ld %d\n", length, pure);
    std::fprintf(stderr, "PACK CHECKSUMS %s\n", FS_LoadedPakChecksums());
    std::fprintf(stderr, "PACK PURE %s\n", FS_LoadedPakPureChecksums());
    std::fprintf(stderr, "PACK REF %s\n", FS_ReferencedPakChecksums());
    std::fprintf(stderr, "PK3 whole reads, seek offsets and cursor checks passed\n");
}

extern "C" void run_ffi_engine_checks() {
    check_huff();
    check_pk3();
}
