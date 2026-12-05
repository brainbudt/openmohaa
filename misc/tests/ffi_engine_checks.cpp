
#include "code/qcommon/q_shared.h"
#include "code/qcommon/qcommon.h"
#include <climits>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#ifdef MOHAA_FFI_STANDALONE_TEST
#include <cmath>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <string>
#include <vector>
#ifdef _WIN32
#include <process.h>
#else
#include <unistd.h>
#endif
#ifdef USE_RUST_CORE
#include "mohaa_rust.h"
#endif
#endif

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

#ifndef MOHAA_FFI_STANDALONE_TEST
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
#else

static cvar_t s_shownet_cvar{};
static cvar_t s_protocol_cvar{};
extern "C" {
cvar_t *cl_shownet   = &s_shownet_cvar;
cvar_t *com_protocol = &s_protocol_cvar;
}

static void check_msg_spans_and_adaptive() {
    byte payload[320];
    for (size_t i = 0; i < sizeof(payload); ++i) {
        payload[i] = static_cast<byte>((i * 73 + 19) & 0xff);
    }

    // Huffman-encoded and OOB span round-trips at every bit alignment
    for (int oob = 0; oob <= 1; ++oob) {
        for (int prefix = 0; prefix < 8; ++prefix) {
            byte wire[1024]{};
            msg_t msg;
            if (oob) {
                MSG_InitOOB(&msg, wire, sizeof(wire));
            } else {
                MSG_Init(&msg, wire, sizeof(wire));
            }
            if (prefix && !oob) {
                MSG_WriteBits(&msg, (1 << prefix) - 1, prefix);
            }
            MSG_WriteData(&msg, payload, sizeof(payload));
            require(!msg.overflowed, "span write overflow");

            MSG_BeginReading(&msg);
            if (oob) {
                MSG_BeginReadingOOB(&msg);
            } else if (prefix) {
                require(MSG_ReadBits(&msg, prefix) == (1 << prefix) - 1, "span prefix");
            }
            byte decoded[sizeof(payload)]{};
            MSG_ReadData(&msg, decoded, static_cast<int>(sizeof(decoded)));
            require(!memcmp(decoded, payload, sizeof(payload)), "span round-trip");
        }
    }

    // Adaptive Huffman packet compression round-trip (offset = 12, SV_ENCODE_START)
    constexpr int kOffset = 12;
    byte packet[1024]{};
    for (int i = 0; i < kOffset; ++i) {
        packet[i] = static_cast<byte>(0xa0 + i);
    }
    const char *text = "OpenMoHAA Rust FFI adaptive Huffman round-trip verification payload! ";
    const size_t textLen = std::strlen(text);
    size_t bodyLen = 0;
    for (int rep = 0; rep < 6; ++rep) {
        std::memcpy(packet + kOffset + bodyLen, text, textLen);
        bodyLen += textLen;
    }
    std::vector<byte> original(packet, packet + kOffset + bodyLen);

    msg_t msg;
    MSG_Init(&msg, packet, sizeof(packet));
    msg.cursize = static_cast<int>(original.size());
    Huff_Compress(&msg, kOffset);
    require(msg.cursize > kOffset && msg.cursize < static_cast<int>(original.size()), "adaptive compression shrank body");
    Huff_Decompress(&msg, kOffset);
    require(msg.cursize == static_cast<int>(original.size()), "adaptive decompressed length");
    require(!memcmp(packet, original.data(), original.size()), "adaptive decompressed bytes");
    std::fprintf(stderr, "MSG span & adaptive Huffman checks passed\n");
}

static void check_entity_delta() {
    for (const int protocol : {6, static_cast<int>(protocol_e::PROTOCOL_MOH), static_cast<int>(protocol_e::PROTOCOL_MOHTA_MIN)}) {
        s_protocol_cvar.integer = protocol;

        entityState_t from{};
        entityState_t to{};
        from.number    = 17;
        to.number      = 17;
        to.eType       = 3;
        to.eFlags      = 0x15;
        to.modelindex  = 42;
        to.solid       = 0x00102030;
        to.scale       = 1.25f;
        to.netorigin[0] = 128.5f;
        to.netorigin[1] = -256.25f;
        to.netorigin[2] = 64.0f;
        to.netangles[0] = 15.0f;
        to.netangles[1] = 90.0f;
        to.netangles[2] = 0.0f;
        to.frameInfo[0].index  = 7;
        to.frameInfo[0].time   = 0.5f;
        to.frameInfo[0].weight = 1.0f;

        // No-change delta (force = qfalse) emits nothing
        byte emptyBuf[256]{};
        msg_t emptyMsg;
        MSG_Init(&emptyMsg, emptyBuf, sizeof(emptyBuf));
        MSG_WriteDeltaEntity(&emptyMsg, &from, &from, qfalse, 0.05f);
        require(!emptyMsg.overflowed && emptyMsg.bit == 0 && emptyMsg.cursize == 0, "no-change entity delta");

        // Compare Rust delta path (force = qfalse) vs C reference path (force = qtrue)
        byte rustWire[1024]{};
        byte cWire[1024]{};
        msg_t rustMsg, cMsg;
        MSG_Init(&rustMsg, rustWire, sizeof(rustWire));
        MSG_Init(&cMsg, cWire, sizeof(cWire));
        MSG_WriteDeltaEntity(&rustMsg, &from, &to, qfalse, 0.05f);
        MSG_WriteDeltaEntity(&cMsg, &from, &to, qtrue, 0.05f);
        require(!rustMsg.overflowed && !cMsg.overflowed, "entity delta overflow");
        require(rustMsg.bit == cMsg.bit && rustMsg.cursize == cMsg.cursize, "entity delta bit/size parity");
        require(!memcmp(rustWire, cWire, (rustMsg.bit + 7) / 8), "entity delta wire parity");

        // Decode round-trip
        MSG_BeginReading(&rustMsg);
        const int readNum = MSG_ReadEntityNum(&rustMsg);
        require(readNum == to.number, "entity delta number");
        entityState_t decoded{};
        MSG_ReadDeltaEntity(&rustMsg, &from, &decoded, readNum, 0.05f);
        require(decoded.number == to.number && decoded.eType == to.eType && decoded.modelindex == to.modelindex,
                "entity delta core fields");
        require(decoded.solid == to.solid && decoded.eFlags == to.eFlags, "entity delta flags/solid");
        require(std::fabs(decoded.netorigin[0] - to.netorigin[0]) < 0.25f &&
                std::fabs(decoded.netorigin[1] - to.netorigin[1]) < 0.25f &&
                std::fabs(decoded.netorigin[2] - to.netorigin[2]) < 0.25f, "entity delta netorigin");
        require(std::fabs(decoded.origin[0] - to.netorigin[0]) < 0.25f &&
                std::fabs(decoded.origin[1] - to.netorigin[1]) < 0.25f &&
                std::fabs(decoded.origin[2] - to.netorigin[2]) < 0.25f, "entity delta origin");
    }
    std::fprintf(stderr, "Entity delta parity (protocols 6, 8, 15) passed\n");
}

static void check_signed_bits_and_playerstate_delta() {
    for (const int protocol : {6, static_cast<int>(protocol_e::PROTOCOL_MOH), static_cast<int>(protocol_e::PROTOCOL_MOHTA_MIN)}) {
        s_protocol_cvar.integer = protocol;

        // Signed MSG_WriteBits / MSG_ReadBits round-trips across byte-aligned and unaligned bit widths.
        struct SignedCase {
            int bits;
            int value;
        };
        const SignedCase cases[] = {
            {-8, 0},
            {-8, 1},
            {-8, -1},
            {-8, 127},
            {-8, -128},
            {-13, 0},
            {-13, 1},
            {-13, -1},
            {-13, 45},
            {-13, -45},
            {-13, 4095},
            {-13, -4096},
            {-16, -32768},
            {-16, 32767},
            {-16, -135},
        };
        byte bitsBuf[256]{};
        msg_t bitsMsg;
        MSG_Init(&bitsMsg, bitsBuf, sizeof(bitsBuf));
        for (const auto &c : cases) {
            MSG_WriteBits(&bitsMsg, c.value, c.bits);
        }
        require(!bitsMsg.overflowed, "signed bits overflow");
        MSG_BeginReading(&bitsMsg);
        for (const auto &c : cases) {
            const int got = MSG_ReadBits(&bitsMsg, c.bits);
            require(got == c.value, "signed bits round-trip");
        }

        // Playerstate delta round-trip for negative/positive integer and fractional fLeanAngle and viewangles.
        const float leanSamples[] = {-45.0f, -44.25f, -1.0f, 0.0f, 1.0f, 44.25f, 45.0f};
        for (const float lean : leanSamples) {
            playerState_t from{};
            playerState_t to{};
            to.commandTime   = 12345;
            to.fLeanAngle    = lean;
            to.viewangles[0] = -15.0f;
            to.viewangles[1] = -135.0f;
            to.viewangles[2] = -0.25f;
            to.viewheight    = 82;

            byte psBuf[1024]{};
            msg_t psMsg;
            MSG_Init(&psMsg, psBuf, sizeof(psBuf));
            MSG_WriteDeltaPlayerstate(&psMsg, &from, &to, 0.05f);
            require(!psMsg.overflowed, "playerstate delta overflow");

            MSG_BeginReading(&psMsg);
            playerState_t decoded{};
            MSG_ReadDeltaPlayerstate(&psMsg, &from, &decoded, 0.05f);
            require(decoded.fLeanAngle == lean, "playerstate fLeanAngle round-trip");
            require(decoded.viewangles[0] == to.viewangles[0], "playerstate viewangles[0] round-trip");
            require(decoded.viewangles[1] == to.viewangles[1], "playerstate viewangles[1] round-trip");
            require(decoded.viewangles[2] == to.viewangles[2], "playerstate viewangles[2] round-trip");
            require(decoded.viewheight == to.viewheight, "playerstate viewheight round-trip");
        }

        // Negative bone_tag (-8 signed bits) entity delta round-trip.
        entityState_t eFrom{};
        entityState_t eTo{};
        eFrom.number = 9;
        eTo.number   = 9;
        eTo.bone_tag[0] = -1;
        eTo.bone_tag[1] = -42;
        eTo.bone_tag[2] = 17;
        byte entBuf[512]{};
        msg_t entMsg;
        MSG_Init(&entMsg, entBuf, sizeof(entBuf));
        MSG_WriteDeltaEntity(&entMsg, &eFrom, &eTo, qfalse, 0.05f);
        require(!entMsg.overflowed, "negative bone_tag overflow");
        MSG_BeginReading(&entMsg);
        const int entNum = MSG_ReadEntityNum(&entMsg);
        require(entNum == 9, "negative bone_tag entNum");
        entityState_t eDecoded{};
        MSG_ReadDeltaEntity(&entMsg, &eFrom, &eDecoded, entNum, 0.05f);
        require(eDecoded.bone_tag[0] == -1 && eDecoded.bone_tag[1] == -42 && eDecoded.bone_tag[2] == 17,
                "negative bone_tag round-trip");
    }
    std::fprintf(stderr, "Signed bits & playerstate lean delta (protocols 6, 8, 15) passed\n");
}

#ifdef USE_RUST_CORE
static uint32_t crc32_ieee(const uint8_t *data, size_t len) {
    uint32_t crc = 0xffffffffu;
    for (size_t i = 0; i < len; ++i) {
        crc ^= data[i];
        for (int b = 0; b < 8; ++b) {
            crc = (crc & 1u) ? ((crc >> 1) ^ 0xedb88320u) : (crc >> 1);
        }
    }
    return ~crc;
}

static void push_u16(std::vector<uint8_t> &out, uint16_t v) {
    out.push_back(static_cast<uint8_t>(v & 0xffu));
    out.push_back(static_cast<uint8_t>((v >> 8) & 0xffu));
}

static void push_u32(std::vector<uint8_t> &out, uint32_t v) {
    out.push_back(static_cast<uint8_t>(v & 0xffu));
    out.push_back(static_cast<uint8_t>((v >> 8) & 0xffu));
    out.push_back(static_cast<uint8_t>((v >> 16) & 0xffu));
    out.push_back(static_cast<uint8_t>((v >> 24) & 0xffu));
}

static std::vector<uint8_t> build_stored_zip(const std::vector<std::pair<std::string, std::vector<uint8_t>>> &entries) {
    std::vector<uint8_t> zip;
    struct CentralEntry {
        std::string name;
        uint32_t crc;
        uint32_t size;
        uint32_t offset;
    };
    std::vector<CentralEntry> central;
    for (const auto &entry : entries) {
        const uint32_t offset = static_cast<uint32_t>(zip.size());
        const uint32_t size   = static_cast<uint32_t>(entry.second.size());
        const uint32_t crc    = crc32_ieee(entry.second.data(), entry.second.size());
        push_u32(zip, 0x04034b50u); // local file header
        push_u16(zip, 20);          // version needed
        push_u16(zip, 0);           // flags
        push_u16(zip, 0);           // method = STORED
        push_u16(zip, 0);           // mod time
        push_u16(zip, 0);           // mod date
        push_u32(zip, crc);
        push_u32(zip, size);
        push_u32(zip, size);
        push_u16(zip, static_cast<uint16_t>(entry.first.size()));
        push_u16(zip, 0);           // extra len
        zip.insert(zip.end(), entry.first.begin(), entry.first.end());
        zip.insert(zip.end(), entry.second.begin(), entry.second.end());
        central.push_back({entry.first, crc, size, offset});
    }

    const uint32_t cdOffset = static_cast<uint32_t>(zip.size());
    for (const auto &c : central) {
        push_u32(zip, 0x02014b50u); // central directory header
        push_u16(zip, 20);
        push_u16(zip, 20);
        push_u16(zip, 0);
        push_u16(zip, 0);
        push_u16(zip, 0);
        push_u16(zip, 0);
        push_u32(zip, c.crc);
        push_u32(zip, c.size);
        push_u32(zip, c.size);
        push_u16(zip, static_cast<uint16_t>(c.name.size()));
        push_u16(zip, 0);
        push_u16(zip, 0);
        push_u16(zip, 0);
        push_u16(zip, 0);
        push_u32(zip, 0);
        push_u32(zip, c.offset);
        zip.insert(zip.end(), c.name.begin(), c.name.end());
    }

    const uint32_t cdSize = static_cast<uint32_t>(zip.size()) - cdOffset;
    push_u32(zip, 0x06054b50u); // end of central directory
    push_u16(zip, 0);
    push_u16(zip, 0);
    push_u16(zip, static_cast<uint16_t>(central.size()));
    push_u16(zip, static_cast<uint16_t>(central.size()));
    push_u32(zip, cdSize);
    push_u32(zip, cdOffset);
    push_u16(zip, 0);
    return zip;
}

static void check_synthetic_pk3_ffi() {
    std::vector<uint8_t> mapBytes(65536);
    uint32_t state = 0x51a9c3u;
    for (size_t i = 0; i < mapBytes.size(); ++i) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        mapBytes[i] = static_cast<uint8_t>(state & 0xffu);
    }
    const std::string shaderText = "textures/test/brick\n{\n\tmap textures/test/brick.tga\n}\n";
    const std::vector<uint8_t> shaderBytes(shaderText.begin(), shaderText.end());
    const std::vector<uint8_t> zipBytes = build_stored_zip({
        {"maps/test_level.bsp", mapBytes},
        {"scripts/test.shader", shaderBytes},
    });

#ifdef _WIN32
    const unsigned long pid = static_cast<unsigned long>(_getpid());
#else
    const unsigned long pid = static_cast<unsigned long>(getpid());
#endif
    const std::filesystem::path pk3Path =
        std::filesystem::temp_directory_path() / ("mohaa_ffi_check_" + std::to_string(pid) + ".pk3");
    struct TempGuard {
        std::filesystem::path path;
        ~TempGuard() {
            std::error_code ec;
            std::filesystem::remove(path, ec);
        }
    } guard{pk3Path};

    {
        std::ofstream out(pk3Path, std::ios::binary | std::ios::trunc);
        require(out.good(), "create synthetic pk3");
        out.write(reinterpret_cast<const char *>(zipBytes.data()), static_cast<std::streamsize>(zipBytes.size()));
        require(out.good(), "write synthetic pk3");
    }

#ifdef _WIN32
    const std::string pathStr = pk3Path.u8string();
#else
    const std::string pathStr = pk3Path.string();
#endif

    mohaa_pak_t *pak = nullptr;
    require(mohaa_pak_open(pathStr.c_str(), pathStr.size(), &pak) == MOHAA_OK && pak != nullptr, "mohaa_pak_open");

    size_t count = 0;
    require(mohaa_pak_entry_count(pak, &count) == MOHAA_OK && count == 2, "mohaa_pak_entry_count");

    size_t mapOrdinal = 999;
    const char *mixedQuery = "/MaPs\\Test_Level.BSP";
    require(mohaa_pak_find(pak, mixedQuery, std::strlen(mixedQuery), &mapOrdinal) == MOHAA_OK && mapOrdinal == 0,
            "mohaa_pak_find normalized");

    mohaa_pak_entry_t info{};
    require(mohaa_pak_entry_info(pak, mapOrdinal, &info) == MOHAA_OK, "mohaa_pak_entry_info");
    require(info.uncompressed_size == mapBytes.size() && info.compressed_size == mapBytes.size(), "entry sizes");
    require(info.method == MOHAA_PAK_STORED && info.is_dir == 0, "entry method/dir");
    require(info.crc32 == crc32_ieee(mapBytes.data(), mapBytes.size()), "entry crc32");

    uint32_t checksum = 0, pureChecksum = 0;
    require(mohaa_pak_checksum(pak, &checksum) == MOHAA_OK && checksum != 0, "mohaa_pak_checksum");
    require(mohaa_pak_pure_checksum(pak, 0x12345678u, &pureChecksum) == MOHAA_OK && pureChecksum != 0,
            "mohaa_pak_pure_checksum");

    std::vector<uint8_t> smallBuf(16);
    size_t written = 0;
    require(mohaa_pak_read_all(pak, mapOrdinal, smallBuf.data(), smallBuf.size(), &written) == MOHAA_ERR_CAPACITY,
            "mohaa_pak_read_all capacity error");

    std::vector<uint8_t> whole(mapBytes.size());
    require(mohaa_pak_read_all(pak, mapOrdinal, whole.data(), whole.size(), &written) == MOHAA_OK &&
            written == mapBytes.size() && whole == mapBytes, "mohaa_pak_read_all match");

    mohaa_pak_reader_t *r1 = nullptr;
    mohaa_pak_reader_t *r2 = nullptr;
    require(mohaa_pak_reader_open(pak, mapOrdinal, &r1) == MOHAA_OK && r1 != nullptr, "reader_open r1");
    require(mohaa_pak_reader_open(pak, mapOrdinal, &r2) == MOHAA_OK && r2 != nullptr, "reader_open r2");

    // Verify readers retain the archive mapping after mohaa_pak_free
    require(mohaa_pak_free(pak) == MOHAA_OK, "mohaa_pak_free");
    pak = nullptr;

    uint64_t rlen = 0;
    require(mohaa_pak_reader_len(r1, &rlen) == MOHAA_OK && rlen == mapBytes.size(), "reader_len");

    const uint64_t offsets[] = {
        40000u, 1024u, 60000u, 15u, static_cast<uint64_t>(mapBytes.size() - 32),
    };
    for (const uint64_t offset : offsets) {
        uint64_t pos = 0;
        require(mohaa_pak_reader_seek_abs(r1, offset) == MOHAA_OK, "reader seek");
        require(mohaa_pak_reader_tell(r1, &pos) == MOHAA_OK && pos == offset, "reader tell");
        uint8_t chunk[32]{};
        size_t nread = 0;
        require(mohaa_pak_reader_read(r1, chunk, sizeof(chunk), &nread) == MOHAA_OK && nread == sizeof(chunk),
                "reader read");
        require(!memcmp(chunk, mapBytes.data() + offset, sizeof(chunk)), "reader bytes match");
    }

    // Independent cursor check on r2
    uint64_t pos1 = 0, pos2 = 0;
    require(mohaa_pak_reader_tell(r1, &pos1) == MOHAA_OK && pos1 == mapBytes.size(), "r1 at EOF");
    require(mohaa_pak_reader_tell(r2, &pos2) == MOHAA_OK && pos2 == 0, "r2 still at 0");
    uint8_t eofProbe[8]{};
    size_t eofRead = 99;
    require(mohaa_pak_reader_read(r1, eofProbe, sizeof(eofProbe), &eofRead) == MOHAA_OK && eofRead == 0, "r1 EOF");

    require(mohaa_pak_reader_close(r1) == MOHAA_OK, "close r1");
    require(mohaa_pak_reader_close(r2) == MOHAA_OK, "close r2");
    std::fprintf(stderr, "Synthetic PK3 FFI checks passed\n");
}
#endif

int main() {
    check_huff();
    check_msg_spans_and_adaptive();
    check_entity_delta();
    check_signed_bits_and_playerstate_delta();
#ifdef USE_RUST_CORE
    check_synthetic_pk3_ffi();
#endif
    return 0;
}
#endif
