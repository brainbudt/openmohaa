/*
===========================================================================
Copyright (C) 2026 the OpenMoHAA team

This file is part of OpenMoHAA source code.

OpenMoHAA source code is free software; you can redistribute it
and/or modify it under the terms of the GNU General Public License as
published by the Free Software Foundation; either version 2 of the License,
or (at your option) any later version.

OpenMoHAA source code is distributed in the hope that it will be
useful, but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with OpenMoHAA source code; if not, write to the Free Software
Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA  02110-1301  USA
===========================================================================
*/

#pragma once

// Header-only binary ubersound compiler, on-disk cache (<fs_homestatepath>/cache/v1/uber/<key16>.uberbin),
// and in-process cache shared by both game (fgame) and cgame modules.

#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <string>
#include <unordered_map>
#include <vector>

#if defined(__aarch64__) && defined(__ARM_FEATURE_CRC32) && defined(__BYTE_ORDER__) \
    && (__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__)
#    include <arm_acle.h>
#    define UBER_CACHE_USE_ARM_CRC32 1
#else
#    define UBER_CACHE_USE_ARM_CRC32 0
#endif

#ifdef _WIN32
#    include <direct.h>
#    include <io.h>
#    include <process.h>
#    include <sys/stat.h>
#else
#    include <dirent.h>
#    include <fcntl.h>
#    include <sys/mman.h>
#    include <sys/stat.h>
#    include <unistd.h>
#endif

namespace ubersound_cache {

static constexpr char     kUberMagic[8]      = {'O', 'M', 'U', 'B', 'E', 'R', '0', '1'};
static constexpr uint32_t kUberVersion       = 1u;
static constexpr uint32_t kUberEndianMarker  = 0x01020304u;
static constexpr uint32_t kUberMaxFileBytes  = 64u * 1024u * 1024u;
static constexpr size_t   kUberMaxTokenChars = 1024u; // matches MAX_TOKEN_CHARS in q_shared.h
static constexpr size_t   kUberMaxAliasLen   = 40u;   // matches MAX_ALIAS_NAME_LENGTH in alias.h

// Header flags
static constexpr uint32_t kUberHdrFlagHasNonGlobalSettiki = 1u << 0;
static constexpr uint32_t kUberHdrFlagHasFallback         = 1u << 1;

// File descriptor flags
static constexpr uint32_t kUberFileFlagMissing = 1u << 0;

// Record kinds
enum UberRecordKind : uint8_t {
    kUberRecAlias      = 0,
    kUberRecAliasCache = 1,
    kUberRecSetTiki    = 2,
    kUberRecFallback   = 3,
};

// Record flags
static constexpr uint8_t kUberRecFlagAlways         = 1u << 0;
static constexpr uint8_t kUberRecFlagSetTikiNone    = 1u << 1;
static constexpr uint8_t kUberRecFlagSetTikiBadArgs = 1u << 2;

// Map group flags (exact server vs client empty-maps error parity)
static constexpr uint32_t kUberMapGrpErrServer = 1u << 0;
static constexpr uint32_t kUberMapGrpErrClient = 1u << 1;

struct UberBinHeader {
    char     magic[8];
    uint32_t version;
    uint32_t endian_marker;
    uint64_t key64_lo;
    uint64_t key64_hi;
    uint32_t total_size;
    uint32_t payload_crc32;
    uint32_t flags;
    uint32_t file_count;
    uint32_t record_count;
    uint32_t map_group_count;
    uint32_t map_token_count;
    uint32_t fallback_arg_count;
    uint32_t files_offset;
    uint32_t records_offset;
    uint32_t map_groups_offset;
    uint32_t map_tokens_offset;
    uint32_t fallback_args_offset;
    uint32_t string_pool_offset;
    uint32_t string_pool_size;
    uint32_t reserved0;
};
static_assert(sizeof(UberBinHeader) == 96, "UberBinHeader must be 96 bytes");

struct UberFileDesc {
    uint32_t filename_off;
    uint32_t first_record;
    uint32_t record_count;
    uint32_t flags;
};
static_assert(sizeof(UberFileDesc) == 16, "UberFileDesc must be 16 bytes");

struct UberMapGroup {
    uint32_t first_token;
    uint32_t token_count;
    uint32_t flags;
};
static_assert(sizeof(UberMapGroup) == 12, "UberMapGroup must be 12 bytes");

struct UberMapToken {
    uint32_t str_off; // ASCII-lowercased prefix token in string pool
    uint16_t str_len;
    uint16_t prefix2; // low byte = str[0], high byte = (str_len >= 2 ? str[1] : 0)
};
static_assert(sizeof(UberMapToken) == 8, "UberMapToken must be 8 bytes");

struct UberRecord {
    uint8_t  kind;      // UberRecordKind
    uint8_t  flags;     // kUberRecFlag*
    uint16_t aux_count; // FALLBACK: arg count; unused for others
    uint32_t aux_index; // ALIAS/ALIASCACHE: map_group index; FALLBACK: first fallback_args index
    uint32_t alias_off; // ALIAS/ALIASCACHE: alias name; SETTIKI: tiki name; FALLBACK: command name
    uint32_t real_off;  // ALIAS/ALIASCACHE: real path
    uint32_t parms_off; // ALIAS/ALIASCACHE: pre-formatted parameter string for Alias_Add / Alias_ListAdd
};
static_assert(sizeof(UberRecord) == 20, "UberRecord must be 20 bytes");

// ============================================================================
// Small ASCII & hashing utilities (zero engine symbol dependencies)
// ============================================================================

inline char AsciiLower(char c)
{
    return (c >= 'A' && c <= 'Z') ? static_cast<char>(c + ('a' - 'A')) : c;
}

inline int AsciiIcmp(const char *a, const char *b)
{
    if (a == b) {
        return 0;
    }
    if (!a) {
        return -1;
    }
    if (!b) {
        return 1;
    }
    while (*a || *b) {
        const unsigned char ca = static_cast<unsigned char>(AsciiLower(*a++));
        const unsigned char cb = static_cast<unsigned char>(AsciiLower(*b++));
        if (ca != cb) {
            return static_cast<int>(ca) - static_cast<int>(cb);
        }
    }
    return 0;
}

inline bool EndsWithScrIcase(const char *name)
{
    if (!name) {
        return false;
    }
    const size_t len = std::strlen(name);
    if (len < 4) {
        return false;
    }
    return name[len - 4] == '.' && AsciiLower(name[len - 3]) == 's' && AsciiLower(name[len - 2]) == 'c'
        && AsciiLower(name[len - 1]) == 'r';
}

struct Hash128 {
    uint64_t h1 = 14695981039346656037ULL;
    uint64_t h2 = 0x9e3779b97f4a7c15ULL;

    inline void MixBytes(const void *data, size_t len)
    {
        const auto *p = static_cast<const uint8_t *>(data);
        for (size_t i = 0; i < len; ++i) {
            h1 = (h1 ^ static_cast<uint64_t>(p[i])) * 1099511628211ULL;
            h2 = (h2 ^ static_cast<uint64_t>(p[i] ^ 0x5Au)) * 0x9e3779b185ebca87ULL;
            h2 ^= h2 >> 31;
        }
    }

    inline void MixU32(uint32_t v)
    {
        uint8_t le[4];
        le[0] = static_cast<uint8_t>(v & 0xFFu);
        le[1] = static_cast<uint8_t>((v >> 8) & 0xFFu);
        le[2] = static_cast<uint8_t>((v >> 16) & 0xFFu);
        le[3] = static_cast<uint8_t>((v >> 24) & 0xFFu);
        MixBytes(le, sizeof(le));
    }

    inline void MixU64(uint64_t v)
    {
        uint8_t le[8];
        for (int i = 0; i < 8; ++i) {
            le[i] = static_cast<uint8_t>((v >> (i * 8)) & 0xFFu);
        }
        MixBytes(le, sizeof(le));
    }

    inline void MixStr(const char *s)
    {
        const size_t len = s ? std::strlen(s) : 0;
        MixU64(static_cast<uint64_t>(len));
        if (len > 0) {
            MixBytes(s, len);
        }
        const uint8_t sep = 0xFFu;
        MixBytes(&sep, 1);
    }

    inline void MixStdStr(const std::string &s)
    {
        MixU64(static_cast<uint64_t>(s.size()));
        if (!s.empty()) {
            MixBytes(s.data(), s.size());
        }
        const uint8_t sep = 0xFFu;
        MixBytes(&sep, 1);
    }

    inline void Finalize()
    {
        h1 ^= h1 >> 33;
        h1 *= 0xff51afd7ed558ccdULL;
        h1 ^= h1 >> 33;
        h1 *= 0xc4ceb9fe1a85ec53ULL;
        h1 ^= h1 >> 33;

        h2 ^= h2 >> 30;
        h2 *= 0xbf58476d1ce4e5b9ULL;
        h2 ^= h2 >> 27;
        h2 *= 0x94d049bb133111ebULL;
        h2 ^= h2 >> 31;
    }
};

struct Crc32Tables {
    uint32_t t[4][256];

    Crc32Tables()
    {
        for (uint32_t i = 0; i < 256u; ++i) {
            uint32_t c = i;
            for (int k = 0; k < 8; ++k) {
                c = (c & 1u) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
            }
            t[0][i] = c;
        }
        for (uint32_t i = 0; i < 256u; ++i) {
            t[1][i] = (t[0][i] >> 8) ^ t[0][t[0][i] & 0xFFu];
            t[2][i] = (t[1][i] >> 8) ^ t[0][t[1][i] & 0xFFu];
            t[3][i] = (t[2][i] >> 8) ^ t[0][t[2][i] & 0xFFu];
        }
    }
};

inline uint32_t ComputeCrc32Software(const uint8_t *data, size_t len)
{
    static const Crc32Tables tables;
    uint32_t                 crc = 0xFFFFFFFFu;
    size_t                   i   = 0;

    while (i + 4 <= len) {
        const uint32_t word = static_cast<uint32_t>(data[i]) | (static_cast<uint32_t>(data[i + 1]) << 8)
                            | (static_cast<uint32_t>(data[i + 2]) << 16) | (static_cast<uint32_t>(data[i + 3]) << 24);
        crc ^= word;
        crc = tables.t[3][crc & 0xFFu] ^ tables.t[2][(crc >> 8) & 0xFFu] ^ tables.t[1][(crc >> 16) & 0xFFu]
            ^ tables.t[0][(crc >> 24) & 0xFFu];
        i += 4;
    }
    while (i < len) {
        crc = tables.t[0][(crc ^ data[i]) & 0xFFu] ^ (crc >> 8);
        ++i;
    }
    return crc ^ 0xFFFFFFFFu;
}

inline uint32_t ComputeCrc32(const uint8_t *data, size_t len)
{
#if UBER_CACHE_USE_ARM_CRC32
    uint32_t crc = 0xFFFFFFFFu;
    size_t   i   = 0;
    while (i + 8 <= len) {
        uint64_t v = 0;
        std::memcpy(&v, data + i, sizeof(v));
        crc = __crc32d(crc, v);
        i += 8;
    }
    if (i + 4 <= len) {
        uint32_t v = 0;
        std::memcpy(&v, data + i, sizeof(v));
        crc = __crc32w(crc, v);
        i += 4;
    }
    if (i + 2 <= len) {
        uint16_t v = 0;
        std::memcpy(&v, data + i, sizeof(v));
        crc = __crc32h(crc, v);
        i += 2;
    }
    if (i < len) {
        crc = __crc32b(crc, data[i]);
    }
    return crc ^ 0xFFFFFFFFu;
#else
    return ComputeCrc32Software(data, len);
#endif
}

inline std::string FormatHex16(uint64_t v)
{
    char buf[17];
    std::snprintf(
        buf,
        sizeof(buf),
        "%08x%08x",
        static_cast<unsigned int>(v >> 32),
        static_cast<unsigned int>(v & 0xFFFFFFFFu)
    );
    return std::string(buf, 16);
}

inline size_t AlignUp4(size_t v)
{
    return (v + 3u) & ~size_t(3u);
}

// ============================================================================
// Exact COM_ParseExt & COM_GetToken tokenizers (matching code/qcommon/q_shared.c)
// ============================================================================

inline void ParseExt(const char *&data, bool allowLineBreaks, std::string &out)
{
    out.clear();
    if (!data) {
        return;
    }

    bool hasNewLines = false;
    int  c           = 0;

    for (;;) {
        while (static_cast<unsigned char>(*data) <= static_cast<unsigned char>(' ')) {
            if (!*data) {
                data = nullptr;
                return;
            }
            if (*data == '\n') {
                hasNewLines = true;
            }
            ++data;
        }

        if (hasNewLines && !allowLineBreaks) {
            return;
        }

        c = static_cast<unsigned char>(*data);

        // Skip // comments
        if (c == '/' && data[1] == '/') {
            while (*data && *data != '\n') {
                ++data;
            }
        }
        // Skip /* */ comments
        else if (c == '/' && data[1] == '*') {
            while (*data && (*data != '*' || data[1] != '/')) {
                ++data;
            }
            if (*data) {
                data += 2;
            }
        } else {
            break;
        }
    }

    // Quoted strings: span newlines verbatim (multiline subtitles in mainta/maintt uberdialog.scr)
    if (c == '"') {
        ++data;
        size_t len = 0;
        for (;;) {
            const char ch = *data;
            if (!ch) {
                data = nullptr;
                return;
            }
            ++data;
            if (ch == '"') {
                return;
            }
            if (len < kUberMaxTokenChars - 1) {
                out.push_back(ch);
                ++len;
            }
        }
    }

    // Unquoted regular word
    size_t len = 0;
    do {
        if (len > 0 && (c == '{' || c == '}')) {
            break;
        }

        ++data;
        if (len < kUberMaxTokenChars) {
            if (c == '\\' && *data == 'n') {
                if (len < kUberMaxTokenChars - 1) {
                    out.push_back('\n');
                }
                ++data;
            } else {
                if (len < kUberMaxTokenChars - 1) {
                    out.push_back(static_cast<char>(c));
                }
            }
            ++len;

            if (len == 1 && (c == '{' || c == '}')) {
                break;
            }
        }
        c = static_cast<unsigned char>(*data);
    } while (c > 32);

    if (len == kUberMaxTokenChars) {
        out.clear();
    }
}

// Exact COM_GetToken(&data, qtrue) matching code/qcommon/q_shared.c:675-793.
// Returns false if EOF was hit before any token (data becomes nullptr).
// Returns true if a token was parsed (out may be empty for quoted "").
inline bool ParseMapsToken(const char *&data, std::string &out)
{
    out.clear();
    if (!data) {
        return false;
    }

    int c = 0;
    for (;;) {
        while (static_cast<unsigned char>(*data) <= static_cast<unsigned char>(' ')) {
            if (!*data) {
                data = nullptr;
                return false;
            }
            ++data;
        }

        c = static_cast<unsigned char>(*data);

        if (c == '/' && data[1] == '/') {
            while (*data && *data != '\n') {
                ++data;
            }
            continue;
        }
        if (c == '/' && data[1] == '*') {
            ++data;
            while (*data) {
                if (*(data - 1) == '*' && *data == '/') {
                    break;
                }
                ++data;
            }
            while (*data && *data != '\n') {
                ++data;
            }
            continue;
        }
        break;
    }

    if (c == '"') {
        ++data;
        size_t len = 0;
        for (;;) {
            const char ch = *data;
            if (!ch) {
                data = nullptr;
                return true;
            }
            ++data;
            if (ch == '\\' && *data == '"') {
                if (len < 2047) {
                    out.push_back('"');
                    ++len;
                }
                ++data;
            } else if (ch == '"') {
                return true;
            } else if (len < 2047) {
                if (ch == '\\' && *data == 'n') {
                    out.push_back('\n');
                    ++data;
                } else {
                    out.push_back(ch);
                }
                ++len;
            }
        }
    }

    size_t len = 0;
    do {
        if (len < 2047) {
            out.push_back(static_cast<char>(c));
        }
        ++len;
        ++data;
        c = static_cast<unsigned char>(*data);
    } while (c > 32);

    if (len >= 2048) {
        out.clear();
    }
    return true;
}

// ============================================================================
// Portable filesystem helpers (atomic write, directory creation, loose scan)
// ============================================================================

inline std::string JoinOsPath(const std::string &base, const std::string &child)
{
    if (base.empty()) {
        return child;
    }
    if (child.empty()) {
        return base;
    }
    std::string out = base;
    while (!out.empty() && (out.back() == '/' || out.back() == '\\')) {
#ifdef _WIN32
        if (out.size() == 3 && out[1] == ':') {
            break;
        }
#else
        if (out.size() == 1) {
            break;
        }
#endif
        out.pop_back();
    }
#ifdef _WIN32
    if (!out.empty() && out.back() != '\\' && out.back() != '/') {
        out.push_back('\\');
    }
#else
    if (!out.empty() && out.back() != '/') {
        out.push_back('/');
    }
#endif
    size_t start = 0;
    while (start < child.size() && (child[start] == '/' || child[start] == '\\')) {
        ++start;
    }
    out.append(child, start, child.size() - start);
    return out;
}

inline bool IsDirectoryPath(const std::string &path)
{
#ifdef _WIN32
    struct _stat64 st;
    return _stat64(path.c_str(), &st) == 0 && ((st.st_mode & _S_IFDIR) != 0);
#else
    struct stat st;
    return stat(path.c_str(), &st) == 0 && S_ISDIR(st.st_mode);
#endif
}

inline bool MakeDirsRecursive(const std::string &dirPath)
{
    if (dirPath.empty()) {
        return false;
    }

    std::string clean = dirPath;
    while (clean.size() > 1 && (clean.back() == '/' || clean.back() == '\\')) {
#ifdef _WIN32
        if (clean.size() == 3 && clean[1] == ':') {
            break;
        }
#endif
        clean.pop_back();
    }

    if (IsDirectoryPath(clean)) {
        return true;
    }

    size_t pos = 0;
#ifdef _WIN32
    if (clean.size() >= 2 && clean[1] == ':') {
        pos = 2;
        if (pos < clean.size() && (clean[pos] == '/' || clean[pos] == '\\')) {
            ++pos;
        }
    } else if (clean.size() >= 2 && (clean[0] == '\\' || clean[0] == '/') && (clean[1] == '\\' || clean[1] == '/')) {
        pos         = 2;
        int skipped = 0;
        while (pos < clean.size() && skipped < 2) {
            if (clean[pos] == '\\' || clean[pos] == '/') {
                ++skipped;
            }
            ++pos;
        }
    }
#else
    if (!clean.empty() && clean[0] == '/') {
        pos = 1;
    }
#endif

    while (pos <= clean.size()) {
        size_t next = clean.find_first_of("/\\", pos);
        if (next == std::string::npos) {
            next = clean.size();
        }
        if (next > pos) {
            const std::string sub = clean.substr(0, next);
#ifdef _WIN32
            if (_mkdir(sub.c_str()) != 0 && errno != EEXIST) {
                if (!IsDirectoryPath(sub)) {
                    return false;
                }
            }
#else
            if (mkdir(sub.c_str(), 0755) != 0 && errno != EEXIST) {
                if (!IsDirectoryPath(sub)) {
                    return false;
                }
            }
#endif
        }
        if (next == clean.size()) {
            break;
        }
        pos = next + 1;
    }

    return IsDirectoryPath(clean);
}

inline bool WriteFileAtomically(
    const std::string &dirPath, const std::string &finalPath, const uint8_t *data, size_t size
)
{
    if (!MakeDirsRecursive(dirPath)) {
        return false;
    }

    static std::atomic<uint32_t> s_tmpCounter{0};
    const uint32_t               seq = s_tmpCounter.fetch_add(1, std::memory_order_relaxed);
#ifdef _WIN32
    const unsigned long pid = static_cast<unsigned long>(_getpid());
#else
    const unsigned long pid = static_cast<unsigned long>(getpid());
#endif
    char tmpSuffix[48];
    std::snprintf(tmpSuffix, sizeof(tmpSuffix), ".tmp.%lu.%u", pid, static_cast<unsigned int>(seq));
    const std::string tmpPath = finalPath + tmpSuffix;

#ifdef _WIN32
    FILE *fp = std::fopen(tmpPath.c_str(), "wb");
    if (!fp) {
        return false;
    }
    const size_t written = (size > 0) ? std::fwrite(data, 1, size, fp) : 0;
    const int    flushRc = std::fflush(fp);
    const int    closeRc = std::fclose(fp);
    if (written != size || flushRc != 0 || closeRc != 0) {
        std::remove(tmpPath.c_str());
        return false;
    }
    if (std::rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
        std::remove(finalPath.c_str());
        if (std::rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
            std::remove(tmpPath.c_str());
            return false;
        }
    }
    return true;
#else
    const int fd = open(tmpPath.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        return false;
    }

    size_t offset = 0;
    while (offset < size) {
        const ssize_t n = write(fd, data + offset, size - offset);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            close(fd);
            unlink(tmpPath.c_str());
            return false;
        }
        if (n == 0) {
            close(fd);
            unlink(tmpPath.c_str());
            return false;
        }
        offset += static_cast<size_t>(n);
    }

    if (close(fd) != 0) {
        unlink(tmpPath.c_str());
        return false;
    }

    if (rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
        unlink(tmpPath.c_str());
        return false;
    }
    return true;
#endif
}

// ============================================================================
// Engine host adapter (decouples header from gi vs cgi globals)
// ============================================================================

struct UberHost {
    void *ctx                                                                     = nullptr;
    const char *(*getCvarString)(void *ctx, const char *name)                     = nullptr;
    long (*readFile)(void *ctx, const char *qpath, void **buffer, bool quiet)     = nullptr;
    void (*freeFile)(void *ctx, void *buffer)                                     = nullptr;
};

struct LooseFileStamp {
    std::string path;
    uint64_t    size      = 0;
    int64_t     mtimeSec  = 0;
    int64_t     mtimeNsec = 0;
    uint64_t    inode     = 0;
};

inline void AddUniqueHostCvarPath(const UberHost &host, std::vector<std::string> &out, const char *cvarName)
{
    if (!host.getCvarString) {
        return;
    }
    const char *val = host.getCvarString(host.ctx, cvarName);
    if (!val || !val[0]) {
        return;
    }
    for (const std::string &existing : out) {
        if (AsciiIcmp(existing.c_str(), val) == 0) {
            return;
        }
    }
    out.emplace_back(val);
}

inline bool CollectLooseUbersoundFiles(const UberHost &host, std::vector<LooseFileStamp> &out)
{
    out.clear();

    std::vector<std::string> roots;
    roots.reserve(8);
    AddUniqueHostCvarPath(host, roots, "fs_homeconfigpath");
    AddUniqueHostCvarPath(host, roots, "fs_homedatapath");
    AddUniqueHostCvarPath(host, roots, "fs_homestatepath");
    AddUniqueHostCvarPath(host, roots, "fs_basepath");
#ifdef __APPLE__
    AddUniqueHostCvarPath(host, roots, "fs_apppath");
#endif
    AddUniqueHostCvarPath(host, roots, "fs_steampath");
    AddUniqueHostCvarPath(host, roots, "fs_gogpath");
    AddUniqueHostCvarPath(host, roots, "fs_microsoftstorepath");

    std::vector<std::string> gameDirs;
    gameDirs.reserve(3);
    AddUniqueHostCvarPath(host, gameDirs, "com_basegame");
    AddUniqueHostCvarPath(host, gameDirs, "fs_basegame");
    AddUniqueHostCvarPath(host, gameDirs, "fs_game");

    for (const std::string &root : roots) {
        for (const std::string &gameDir : gameDirs) {
            const std::string uberDir = JoinOsPath(JoinOsPath(root, gameDir), "ubersound");
#ifdef _WIN32
            const std::string     pattern = JoinOsPath(uberDir, "*.scr");
            struct __finddata64_t fd;
            const intptr_t        hFind = _findfirst64(pattern.c_str(), &fd);
            if (hFind == -1) {
                if (errno == ENOENT || errno == EINVAL) {
                    continue;
                }
                return false;
            }
            do {
                if ((fd.attrib & _A_SUBDIR) != 0) {
                    continue;
                }
                if (!EndsWithScrIcase(fd.name)) {
                    continue;
                }
                LooseFileStamp stamp;
                stamp.path      = JoinOsPath(uberDir, fd.name);
                stamp.size      = static_cast<uint64_t>(fd.size);
                stamp.mtimeSec  = static_cast<int64_t>(fd.time_write);
                stamp.mtimeNsec = 0;
                stamp.inode     = 0;
                out.push_back(std::move(stamp));
            } while (_findnext64(hFind, &fd) == 0);
            _findclose(hFind);
#else
            DIR *dir = opendir(uberDir.c_str());
            if (!dir) {
                if (errno == ENOENT || errno == ENOTDIR) {
                    continue;
                }
                return false;
            }
            while (const struct dirent *ent = readdir(dir)) {
                const char *name = ent->d_name;
                if (name[0] == '.' && (name[1] == '\0' || (name[1] == '.' && name[2] == '\0'))) {
                    continue;
                }
                if (!EndsWithScrIcase(name)) {
                    continue;
                }
                const std::string filePath = JoinOsPath(uberDir, name);
                struct stat       st;
                if (stat(filePath.c_str(), &st) != 0) {
                    closedir(dir);
                    return false;
                }
                if (S_ISDIR(st.st_mode)) {
                    continue;
                }
                LooseFileStamp stamp;
                stamp.path  = filePath;
                stamp.size  = static_cast<uint64_t>(st.st_size);
                stamp.inode = static_cast<uint64_t>(st.st_ino);
#    if defined(__APPLE__)
                stamp.mtimeSec  = static_cast<int64_t>(st.st_mtimespec.tv_sec);
                stamp.mtimeNsec = static_cast<int64_t>(st.st_mtimespec.tv_nsec);
#    elif defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__) || defined(__OpenBSD__)
                stamp.mtimeSec  = static_cast<int64_t>(st.st_mtim.tv_sec);
                stamp.mtimeNsec = static_cast<int64_t>(st.st_mtim.tv_nsec);
#    else
                stamp.mtimeSec  = static_cast<int64_t>(st.st_mtime);
                stamp.mtimeNsec = 0;
#    endif
                out.push_back(std::move(stamp));
            }
            closedir(dir);
#endif
        }
    }

    std::sort(out.begin(), out.end(), [](const LooseFileStamp &a, const LooseFileStamp &b) {
        if (a.path != b.path) {
            return a.path < b.path;
        }
        if (a.size != b.size) {
            return a.size < b.size;
        }
        if (a.mtimeSec != b.mtimeSec) {
            return a.mtimeSec < b.mtimeSec;
        }
        if (a.mtimeNsec != b.mtimeNsec) {
            return a.mtimeNsec < b.mtimeNsec;
        }
        return a.inode < b.inode;
    });

    return true;
}

struct UberFingerprint {
    uint64_t lo              = 0;
    uint64_t hi              = 0;
    bool     canUseDiskCache = false;
};

inline UberFingerprint ComputeUberFingerprint(
    const UberHost &host, int targetGame, char *const *sortedFileList, int numFiles
)
{
    UberFingerprint fp;

    const char *pakManifest = host.getCvarString ? host.getCvarString(host.ctx, "fs_pak_manifest_hash") : "";
    const char *comBaseGame = host.getCvarString ? host.getCvarString(host.ctx, "com_basegame") : "";
    const char *fsBaseGame  = host.getCvarString ? host.getCvarString(host.ctx, "fs_basegame") : "";
    const char *fsGame      = host.getCvarString ? host.getCvarString(host.ctx, "fs_game") : "";
    const char *fsRestrict  = host.getCvarString ? host.getCvarString(host.ctx, "fs_restrict") : "";
    const char *assetCache  = host.getCvarString ? host.getCvarString(host.ctx, "com_assetCache") : "";

    const bool hasPakManifest    = (pakManifest && pakManifest[0] != '\0');
    const bool assetCacheEnabled = (!assetCache || !assetCache[0] || std::atoi(assetCache) != 0);

    std::vector<LooseFileStamp> looseFiles;
    const bool                  looseScanOk = CollectLooseUbersoundFiles(host, looseFiles);

    Hash128 hasher;
    hasher.MixBytes(kUberMagic, sizeof(kUberMagic));
    hasher.MixU32(kUberVersion);
    hasher.MixU32(kUberEndianMarker);
    hasher.MixU32(static_cast<uint32_t>(targetGame));
    hasher.MixStr(pakManifest ? pakManifest : "");
    hasher.MixStr(comBaseGame ? comBaseGame : "");
    hasher.MixStr(fsBaseGame ? fsBaseGame : "");
    hasher.MixStr(fsGame ? fsGame : "");
    hasher.MixStr(fsRestrict ? fsRestrict : "");

    hasher.MixU32(static_cast<uint32_t>(numFiles > 0 ? numFiles : 0));
    for (int i = 0; i < numFiles; ++i) {
        hasher.MixStr(sortedFileList[i] ? sortedFileList[i] : "");
    }

    hasher.MixU64(static_cast<uint64_t>(looseFiles.size()));
    for (const LooseFileStamp &stamp : looseFiles) {
        hasher.MixStdStr(stamp.path);
        hasher.MixU64(stamp.size);
        hasher.MixU64(static_cast<uint64_t>(stamp.mtimeSec));
        hasher.MixU64(static_cast<uint64_t>(stamp.mtimeNsec));
        hasher.MixU64(stamp.inode);
    }

    hasher.Finalize();
    fp.lo              = hasher.h1;
    fp.hi              = hasher.h2;
    fp.canUseDiskCache = looseScanOk && hasPakManifest && assetCacheEnabled;
    return fp;
}

inline bool ResolveUberCachePath(
    const UberHost &host, uint64_t keyLo, std::string &outDir, std::string &outFilePath
)
{
    const char *baseDir = nullptr;
    if (host.getCvarString) {
        const char *statePath = host.getCvarString(host.ctx, "fs_homestatepath");
        if (statePath && statePath[0]) {
            baseDir = statePath;
        } else {
            const char *dataPath = host.getCvarString(host.ctx, "fs_homedatapath");
            if (dataPath && dataPath[0]) {
                baseDir = dataPath;
            }
        }
    }
    if (!baseDir || !baseDir[0]) {
        return false;
    }

    outDir      = JoinOsPath(JoinOsPath(JoinOsPath(baseDir, "cache"), "v1"), "uber");
    outFilePath = JoinOsPath(outDir, FormatHex16(keyLo) + ".uberbin");
    return true;
}

// ============================================================================
// Validated Binary Blob Wrapper (supports mmap on POSIX or owned vector)
// ============================================================================

class UberBlob {
public:
    UberBlob() = default;
    ~UberBlob() { Reset(); }

    UberBlob(const UberBlob &)            = delete;
    UberBlob &operator=(const UberBlob &) = delete;

    UberBlob(UberBlob &&other) noexcept
        : m_data(other.m_data)
        , m_size(other.m_size)
        , m_isMmap(other.m_isMmap)
        , m_owned(std::move(other.m_owned))
    {
        if (!m_isMmap && !m_owned.empty()) {
            m_data = m_owned.data();
        }
        other.m_data   = nullptr;
        other.m_size   = 0;
        other.m_isMmap = false;
    }

    UberBlob &operator=(UberBlob &&other) noexcept
    {
        if (this != &other) {
            Reset();
            m_data   = other.m_data;
            m_size   = other.m_size;
            m_isMmap = other.m_isMmap;
            m_owned  = std::move(other.m_owned);
            if (!m_isMmap && !m_owned.empty()) {
                m_data = m_owned.data();
            }
            other.m_data   = nullptr;
            other.m_size   = 0;
            other.m_isMmap = false;
        }
        return *this;
    }

    inline void Reset()
    {
#ifndef _WIN32
        if (m_isMmap && m_data && m_size > 0) {
            munmap(const_cast<uint8_t *>(m_data), m_size);
        }
#endif
        m_data   = nullptr;
        m_size   = 0;
        m_isMmap = false;
        m_owned.clear();
    }

    inline bool InitOwned(std::vector<uint8_t> &&bytes, uint64_t expectedLo, uint64_t expectedHi)
    {
        Reset();
        if (!ValidateRaw(bytes.data(), bytes.size(), expectedLo, expectedHi)) {
            return false;
        }
        m_owned  = std::move(bytes);
        m_data   = m_owned.data();
        m_size   = m_owned.size();
        m_isMmap = false;
        return true;
    }

    inline bool LoadFromDisk(const std::string &path, uint64_t expectedLo, uint64_t expectedHi)
    {
        Reset();
#ifndef _WIN32
        const int fd = open(path.c_str(), O_RDONLY);
        if (fd < 0) {
            return false;
        }
        struct stat st;
        if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size < static_cast<off_t>(sizeof(UberBinHeader))
            || static_cast<uint64_t>(st.st_size) > kUberMaxFileBytes) {
            close(fd);
            return false;
        }
        const size_t fileSize = static_cast<size_t>(st.st_size);
        void        *mapped   = mmap(nullptr, fileSize, PROT_READ, MAP_PRIVATE, fd, 0);
        close(fd);
        if (mapped == MAP_FAILED) {
            return false;
        }
        const auto *bytes = static_cast<const uint8_t *>(mapped);
        if (!ValidateRaw(bytes, fileSize, expectedLo, expectedHi)) {
            munmap(mapped, fileSize);
            return false;
        }
        m_data   = bytes;
        m_size   = fileSize;
        m_isMmap = true;
        return true;
#else
        FILE *fp = std::fopen(path.c_str(), "rb");
        if (!fp) {
            return false;
        }
        if (std::fseek(fp, 0, SEEK_END) != 0) {
            std::fclose(fp);
            return false;
        }
        const long fileLen = std::ftell(fp);
        if (fileLen < static_cast<long>(sizeof(UberBinHeader))
            || static_cast<uint64_t>(fileLen) > kUberMaxFileBytes) {
            std::fclose(fp);
            return false;
        }
        if (std::fseek(fp, 0, SEEK_SET) != 0) {
            std::fclose(fp);
            return false;
        }
        std::vector<uint8_t> bytes(static_cast<size_t>(fileLen));
        const size_t         readBytes = std::fread(bytes.data(), 1, bytes.size(), fp);
        std::fclose(fp);
        if (readBytes != bytes.size()) {
            return false;
        }
        return InitOwned(std::move(bytes), expectedLo, expectedHi);
#endif
    }

    inline bool                 Valid() const { return m_data != nullptr && m_size >= sizeof(UberBinHeader); }
    inline const uint8_t       *Data() const { return m_data; }
    inline size_t               Size() const { return m_size; }
    inline const UberBinHeader *Header() const { return reinterpret_cast<const UberBinHeader *>(m_data); }
    inline const UberFileDesc  *Files() const
    {
        return reinterpret_cast<const UberFileDesc *>(m_data + Header()->files_offset);
    }
    inline const UberRecord *Records() const
    {
        return reinterpret_cast<const UberRecord *>(m_data + Header()->records_offset);
    }
    inline const UberMapGroup *MapGroups() const
    {
        return reinterpret_cast<const UberMapGroup *>(m_data + Header()->map_groups_offset);
    }
    inline const UberMapToken *MapTokens() const
    {
        return reinterpret_cast<const UberMapToken *>(m_data + Header()->map_tokens_offset);
    }
    inline const uint32_t *FallbackArgs() const
    {
        return reinterpret_cast<const uint32_t *>(m_data + Header()->fallback_args_offset);
    }
    inline const char *StringPool() const
    {
        return reinterpret_cast<const char *>(m_data + Header()->string_pool_offset);
    }

    static inline bool ValidateRaw(const uint8_t *bytes, size_t size, uint64_t expectedLo, uint64_t expectedHi)
    {
        if (!bytes || size < sizeof(UberBinHeader) || size > kUberMaxFileBytes) {
            return false;
        }

        UberBinHeader hdr;
        std::memcpy(&hdr, bytes, sizeof(hdr));

        if (std::memcmp(hdr.magic, kUberMagic, sizeof(kUberMagic)) != 0) {
            return false;
        }
        if (hdr.version != kUberVersion || hdr.endian_marker != kUberEndianMarker) {
            return false;
        }
        if (hdr.key64_lo != expectedLo || hdr.key64_hi != expectedHi) {
            return false;
        }
        if (hdr.total_size != size) {
            return false;
        }

        const uint32_t crc = ComputeCrc32(bytes + sizeof(UberBinHeader), size - sizeof(UberBinHeader));
        if (crc != hdr.payload_crc32) {
            return false;
        }

        auto rangeValid = [size](uint32_t off, uint64_t count, size_t elemSize, bool aligned4) -> bool {
            if (aligned4 && (off & 3u) != 0) {
                return false;
            }
            if (off < sizeof(UberBinHeader) || off > size) {
                return false;
            }
            if (count > (static_cast<uint64_t>(size - off) / elemSize)) {
                return false;
            }
            return true;
        };

        if (!rangeValid(hdr.files_offset, hdr.file_count, sizeof(UberFileDesc), true)) {
            return false;
        }
        if (!rangeValid(hdr.records_offset, hdr.record_count, sizeof(UberRecord), true)) {
            return false;
        }
        if (!rangeValid(hdr.map_groups_offset, hdr.map_group_count, sizeof(UberMapGroup), true)) {
            return false;
        }
        if (!rangeValid(hdr.map_tokens_offset, hdr.map_token_count, sizeof(UberMapToken), true)) {
            return false;
        }
        if (!rangeValid(hdr.fallback_args_offset, hdr.fallback_arg_count, sizeof(uint32_t), true)) {
            return false;
        }
        if (!rangeValid(hdr.string_pool_offset, hdr.string_pool_size, 1, false)) {
            return false;
        }
        if (hdr.string_pool_size == 0) {
            return false;
        }

        const char *strPool = reinterpret_cast<const char *>(bytes + hdr.string_pool_offset);
        if (strPool[0] != '\0' || strPool[hdr.string_pool_size - 1] != '\0') {
            return false;
        }

        const auto *files = reinterpret_cast<const UberFileDesc *>(bytes + hdr.files_offset);
        for (uint32_t i = 0; i < hdr.file_count; ++i) {
            if (files[i].filename_off >= hdr.string_pool_size) {
                return false;
            }
            if (static_cast<uint64_t>(files[i].first_record) + files[i].record_count > hdr.record_count) {
                return false;
            }
        }

        const auto *groups = reinterpret_cast<const UberMapGroup *>(bytes + hdr.map_groups_offset);
        for (uint32_t i = 0; i < hdr.map_group_count; ++i) {
            if (static_cast<uint64_t>(groups[i].first_token) + groups[i].token_count > hdr.map_token_count) {
                return false;
            }
        }

        const auto *tokens = reinterpret_cast<const UberMapToken *>(bytes + hdr.map_tokens_offset);
        for (uint32_t i = 0; i < hdr.map_token_count; ++i) {
            if (static_cast<uint64_t>(tokens[i].str_off) + tokens[i].str_len >= hdr.string_pool_size) {
                return false;
            }
        }

        const auto *fbArgs = reinterpret_cast<const uint32_t *>(bytes + hdr.fallback_args_offset);
        for (uint32_t i = 0; i < hdr.fallback_arg_count; ++i) {
            if (fbArgs[i] >= hdr.string_pool_size) {
                return false;
            }
        }

        const auto *recs = reinterpret_cast<const UberRecord *>(bytes + hdr.records_offset);
        for (uint32_t i = 0; i < hdr.record_count; ++i) {
            const UberRecord &r = recs[i];
            if (r.alias_off >= hdr.string_pool_size || r.real_off >= hdr.string_pool_size
                || r.parms_off >= hdr.string_pool_size) {
                return false;
            }
            if (r.kind == kUberRecAlias || r.kind == kUberRecAliasCache) {
                if (r.aux_index >= hdr.map_group_count) {
                    return false;
                }
            } else if (r.kind == kUberRecSetTiki) {
                // alias_off validated above
            } else if (r.kind == kUberRecFallback) {
                if (static_cast<uint64_t>(r.aux_index) + r.aux_count > hdr.fallback_arg_count) {
                    return false;
                }
            } else {
                return false;
            }
        }

        return true;
    }

private:
    const uint8_t       *m_data   = nullptr;
    size_t               m_size   = 0;
    bool                 m_isMmap = false;
    std::vector<uint8_t> m_owned;
};

// ============================================================================
// Binary Cache Compiler (parses ubersound/*.scr into a flat OMUBER01 blob)
// ============================================================================

class UberBuilder {
public:
    UberBuilder()
    {
        m_stringPool.reserve(256 * 1024);
        m_stringPool.push_back('\0'); // offset 0 is always ""
    }

    inline bool AddScriptFile(const char *qpath, const char *buffer, bool missing)
    {
        UberFileDesc fd{};
        fd.filename_off = InternString(qpath ? qpath : "");
        fd.first_record = static_cast<uint32_t>(m_records.size());
        fd.record_count = 0;
        fd.flags        = missing ? kUberFileFlagMissing : 0u;

        if (!missing && buffer) {
            if (!ParseBuffer(buffer)) {
                return false;
            }
        }

        fd.record_count = static_cast<uint32_t>(m_records.size()) - fd.first_record;
        m_files.push_back(fd);
        return !m_overflow;
    }

    inline bool Finalize(uint64_t keyLo, uint64_t keyHi, std::vector<uint8_t> &outBytes)
    {
        if (m_overflow) {
            return false;
        }

        size_t cur = sizeof(UberBinHeader);

        const size_t filesOff = AlignUp4(cur);
        cur                   = filesOff + m_files.size() * sizeof(UberFileDesc);

        const size_t recordsOff = AlignUp4(cur);
        cur                     = recordsOff + m_records.size() * sizeof(UberRecord);

        const size_t mapGroupsOff = AlignUp4(cur);
        cur                       = mapGroupsOff + m_mapGroups.size() * sizeof(UberMapGroup);

        const size_t mapTokensOff = AlignUp4(cur);
        cur                       = mapTokensOff + m_mapTokens.size() * sizeof(UberMapToken);

        const size_t fbArgsOff = AlignUp4(cur);
        cur                    = fbArgsOff + m_fallbackArgs.size() * sizeof(uint32_t);

        const size_t strPoolOff = AlignUp4(cur);
        cur                     = strPoolOff + m_stringPool.size();

        if (cur > kUberMaxFileBytes) {
            return false;
        }

        outBytes.assign(cur, 0u);

        if (!m_files.empty()) {
            std::memcpy(outBytes.data() + filesOff, m_files.data(), m_files.size() * sizeof(UberFileDesc));
        }
        if (!m_records.empty()) {
            std::memcpy(outBytes.data() + recordsOff, m_records.data(), m_records.size() * sizeof(UberRecord));
        }
        if (!m_mapGroups.empty()) {
            std::memcpy(outBytes.data() + mapGroupsOff, m_mapGroups.data(), m_mapGroups.size() * sizeof(UberMapGroup));
        }
        if (!m_mapTokens.empty()) {
            std::memcpy(outBytes.data() + mapTokensOff, m_mapTokens.data(), m_mapTokens.size() * sizeof(UberMapToken));
        }
        if (!m_fallbackArgs.empty()) {
            std::memcpy(outBytes.data() + fbArgsOff, m_fallbackArgs.data(), m_fallbackArgs.size() * sizeof(uint32_t));
        }
        if (!m_stringPool.empty()) {
            std::memcpy(outBytes.data() + strPoolOff, m_stringPool.data(), m_stringPool.size());
        }

        UberBinHeader hdr{};
        std::memcpy(hdr.magic, kUberMagic, sizeof(kUberMagic));
        hdr.version              = kUberVersion;
        hdr.endian_marker        = kUberEndianMarker;
        hdr.key64_lo             = keyLo;
        hdr.key64_hi             = keyHi;
        hdr.total_size           = static_cast<uint32_t>(cur);
        hdr.payload_crc32        = ComputeCrc32(outBytes.data() + sizeof(UberBinHeader), cur - sizeof(UberBinHeader));
        hdr.flags                = m_hdrFlags;
        hdr.file_count           = static_cast<uint32_t>(m_files.size());
        hdr.record_count         = static_cast<uint32_t>(m_records.size());
        hdr.map_group_count      = static_cast<uint32_t>(m_mapGroups.size());
        hdr.map_token_count      = static_cast<uint32_t>(m_mapTokens.size());
        hdr.fallback_arg_count   = static_cast<uint32_t>(m_fallbackArgs.size());
        hdr.files_offset         = static_cast<uint32_t>(filesOff);
        hdr.records_offset       = static_cast<uint32_t>(recordsOff);
        hdr.map_groups_offset    = static_cast<uint32_t>(mapGroupsOff);
        hdr.map_tokens_offset    = static_cast<uint32_t>(mapTokensOff);
        hdr.fallback_args_offset = static_cast<uint32_t>(fbArgsOff);
        hdr.string_pool_offset   = static_cast<uint32_t>(strPoolOff);
        hdr.string_pool_size     = static_cast<uint32_t>(m_stringPool.size());
        hdr.reserved0            = 0;

        std::memcpy(outBytes.data(), &hdr, sizeof(hdr));
        return true;
    }

private:
    inline uint32_t InternString(const std::string &s)
    {
        if (s.empty()) {
            return 0u;
        }
        auto it = m_strTable.find(s);
        if (it != m_strTable.end()) {
            return it->second;
        }
        if (m_stringPool.size() + s.size() + 1 > kUberMaxFileBytes) {
            m_overflow = true;
            return 0u;
        }
        const uint32_t off = static_cast<uint32_t>(m_stringPool.size());
        m_stringPool.insert(m_stringPool.end(), s.begin(), s.end());
        m_stringPool.push_back('\0');
        m_strTable.emplace(s, off);
        return off;
    }

    inline uint32_t InternString(const char *s)
    {
        if (!s || !s[0]) {
            return 0u;
        }
        return InternString(std::string(s));
    }

    inline uint32_t InternMapSpec(const char *mapsSpec)
    {
        std::vector<std::string> lowerTokens;
        uint32_t                 groupFlags = 0u;

        if (!mapsSpec) {
            groupFlags = kUberMapGrpErrServer;
        } else {
            const char *p = mapsSpec;
            std::string tok;
            const bool  gotFirst = ParseMapsToken(p, tok);
            if (!gotFirst) {
                // NULL / empty / whitespace-only maps spec:
                // server prints empty-maps error; client returns false silently because psMapsBuffer == NULL.
                groupFlags = kUberMapGrpErrServer;
            } else if (tok.empty()) {
                // Quoted "" maps spec: both server and client print empty-maps error.
                groupFlags = kUberMapGrpErrServer | kUberMapGrpErrClient;
            } else {
                for (;;) {
                    for (char &ch : tok) {
                        ch = AsciiLower(ch);
                    }
                    lowerTokens.push_back(std::move(tok));
                    tok.clear();
                    if (!ParseMapsToken(p, tok) || tok.empty()) {
                        break;
                    }
                }
            }
        }

        std::string key;
        key.reserve(32);
        key.push_back(static_cast<char>('0' + groupFlags));
        key.push_back('\x1f');
        for (const std::string &t : lowerTokens) {
            key.append(t);
            key.push_back('\x1f');
        }

        auto it = m_mapGroupTable.find(key);
        if (it != m_mapGroupTable.end()) {
            return it->second;
        }

        UberMapGroup grp{};
        grp.first_token = static_cast<uint32_t>(m_mapTokens.size());
        grp.token_count = static_cast<uint32_t>(lowerTokens.size());
        grp.flags       = groupFlags;

        for (const std::string &t : lowerTokens) {
            UberMapToken mt{};
            mt.str_off = InternString(t);
            mt.str_len = static_cast<uint16_t>(std::min<size_t>(t.size(), 65535u));
            uint16_t p2 = 0;
            if (!t.empty()) {
                p2 = static_cast<uint8_t>(t[0]);
                if (t.size() >= 2) {
                    p2 |= static_cast<uint16_t>(static_cast<uint8_t>(t[1])) << 8;
                }
            }
            mt.prefix2 = p2;
            m_mapTokens.push_back(mt);
        }

        const uint32_t idx = static_cast<uint32_t>(m_mapGroups.size());
        m_mapGroups.push_back(grp);
        m_mapGroupTable.emplace(std::move(key), idx);
        return idx;
    }

    inline bool AddFallbackRecord(const std::string &cmd, const std::vector<std::string> &args)
    {
        if (args.size() > 65535u) {
            m_overflow = true;
            return false;
        }
        m_hdrFlags |= kUberHdrFlagHasFallback;

        UberRecord rec{};
        rec.kind      = kUberRecFallback;
        rec.flags     = 0u;
        rec.aux_count = static_cast<uint16_t>(args.size());
        rec.aux_index = static_cast<uint32_t>(m_fallbackArgs.size());
        rec.alias_off = InternString(cmd);
        rec.real_off  = 0u;
        rec.parms_off = 0u;

        for (const std::string &a : args) {
            m_fallbackArgs.push_back(InternString(a));
        }
        m_records.push_back(rec);
        return !m_overflow;
    }

    inline bool ParseBuffer(const char *buffer)
    {
        const char              *p = buffer;
        std::string              cmd;
        std::string              tok;
        std::vector<std::string> args;
        std::string              parms;
        cmd.reserve(64);
        tok.reserve(128);
        args.reserve(16);
        parms.reserve(256);

        for (;;) {
            ParseExt(p, true, cmd);
            if (cmd.empty()) {
                break;
            }

            if (AsciiIcmp(cmd.c_str(), "end") == 0 || AsciiIcmp(cmd.c_str(), "server") == 0) {
                for (;;) {
                    ParseExt(p, false, tok);
                    if (tok.empty()) {
                        break;
                    }
                }
                continue;
            }

            args.clear();
            for (;;) {
                ParseExt(p, false, tok);
                if (tok.empty()) {
                    break;
                }
                args.push_back(tok);
            }

            if (AsciiIcmp(cmd.c_str(), "settiki") == 0) {
                UberRecord rec{};
                rec.kind = kUberRecSetTiki;
                if (args.size() != 1) {
                    rec.flags = kUberRecFlagSetTikiBadArgs;
                    m_hdrFlags |= kUberHdrFlagHasNonGlobalSettiki;
                } else if (AsciiIcmp(args[0].c_str(), "none") == 0) {
                    rec.flags     = kUberRecFlagSetTikiNone;
                    rec.alias_off = InternString(args[0]);
                } else {
                    rec.flags     = 0u;
                    rec.alias_off = InternString(args[0]);
                    m_hdrFlags |= kUberHdrFlagHasNonGlobalSettiki;
                }
                m_records.push_back(rec);
                if (m_overflow) {
                    return false;
                }
                continue;
            }

            const bool isAlias      = (AsciiIcmp(cmd.c_str(), "alias") == 0);
            const bool isAliasCache = !isAlias && (AsciiIcmp(cmd.c_str(), "aliascache") == 0);
            if (!isAlias && !isAliasCache) {
                if (!AddFallbackRecord(cmd, args)) {
                    return false;
                }
                continue;
            }

            // alias / aliascache with < 2 args is a no-op in both server and client
            if (args.size() < 2) {
                continue;
            }

            // Parse arguments 2..n-1 matching Alias/AliasCache/RegisterAlias/RegisterAliasAndCache exactly.
            // If a malformed trailing "maps" with no following token appears, fall back to Event dispatch.
            parms.clear();
            bool        bAlwaysLoaded  = false;
            bool        expectSubtitle = false;
            bool        malformedMaps  = false;
            const char *mapsSpec       = nullptr;

            for (size_t i = 2; i < args.size(); ++i) {
                const std::string &s = args[i];
                if (AsciiIcmp(s.c_str(), "maps") == 0) {
                    if (i + 1 >= args.size()) {
                        malformedMaps = true;
                        break;
                    }
                    ++i;
                    mapsSpec = args[i].c_str();
                    continue;
                }

                if (AsciiIcmp(s.c_str(), "always") == 0) {
                    bAlwaysLoaded = true;
                    continue;
                }

                if (isAlias && expectSubtitle) {
                    parms.push_back('"');
                    parms.append(s);
                    parms.append("\" ");
                    expectSubtitle = false;
                    continue;
                }

                if (isAlias) {
                    expectSubtitle =
                        (AsciiIcmp(s.c_str(), "subtitle") == 0 || AsciiIcmp(s.c_str(), "forcesubtitle") == 0);
                }

                parms.append(s);
                parms.push_back(' ');
            }

            if (malformedMaps) {
                if (!AddFallbackRecord(cmd, args)) {
                    return false;
                }
                continue;
            }

            UberRecord rec{};
            rec.kind      = isAliasCache ? kUberRecAliasCache : kUberRecAlias;
            rec.flags     = bAlwaysLoaded ? kUberRecFlagAlways : 0u;
            rec.aux_count = 0u;
            rec.aux_index = InternMapSpec(mapsSpec);
            rec.alias_off = InternString(args[0]);
            rec.real_off  = InternString(args[1]);
            rec.parms_off = InternString(parms);
            m_records.push_back(rec);

            if (m_overflow) {
                return false;
            }
        }

        return !m_overflow;
    }

    uint32_t                                 m_hdrFlags = 0u;
    bool                                     m_overflow = false;
    std::vector<UberFileDesc>                m_files;
    std::vector<UberRecord>                  m_records;
    std::vector<UberMapGroup>                m_mapGroups;
    std::vector<UberMapToken>                m_mapTokens;
    std::vector<uint32_t>                    m_fallbackArgs;
    std::vector<char>                        m_stringPool;
    std::unordered_map<std::string, uint32_t> m_strTable;
    std::unordered_map<std::string, uint32_t> m_mapGroupTable;
};

// ============================================================================
// In-process + on-disk cache manager
// ============================================================================

struct UberProcessCache {
    uint64_t                  keyLo = 0;
    uint64_t                  keyHi = 0;
    std::shared_ptr<UberBlob> blob;
};

inline UberProcessCache &GetProcessCache()
{
    static UberProcessCache s_cache;
    return s_cache;
}

inline std::shared_ptr<UberBlob> LoadOrBuildUberCache(
    const UberHost        &host,
    const UberFingerprint &fp,
    char *const           *sortedFileList,
    int                    numFiles
)
{
    UberProcessCache &procCache = GetProcessCache();
    if (procCache.blob && procCache.blob->Valid() && procCache.keyLo == fp.lo && procCache.keyHi == fp.hi) {
        return procCache.blob;
    }

    std::string cacheDir;
    std::string cachePath;
    const bool  hasCachePath = fp.canUseDiskCache && ResolveUberCachePath(host, fp.lo, cacheDir, cachePath);

    if (hasCachePath) {
        auto diskBlob = std::make_shared<UberBlob>();
        if (diskBlob->LoadFromDisk(cachePath, fp.lo, fp.hi)) {
            procCache.keyLo = fp.lo;
            procCache.keyHi = fp.hi;
            procCache.blob  = diskBlob;
            return diskBlob;
        }
    }

    // Cache miss or corrupt cache file: compile from source ubersound/*.scr files
    if (!host.readFile || !host.freeFile) {
        return nullptr;
    }

    UberBuilder builder;
    for (int i = 0; i < numFiles; ++i) {
        if (!sortedFileList[i]) {
            continue;
        }
        std::string qpath = "ubersound/";
        qpath.append(sortedFileList[i]);

        void      *rawBuf = nullptr;
        const long len    = host.readFile(host.ctx, qpath.c_str(), &rawBuf, false);
        if (len == -1 || !rawBuf) {
            if (rawBuf) {
                host.freeFile(host.ctx, rawBuf);
            }
            if (!builder.AddScriptFile(qpath.c_str(), nullptr, true)) {
                return nullptr;
            }
            continue;
        }

        const bool ok = builder.AddScriptFile(qpath.c_str(), static_cast<const char *>(rawBuf), false);
        host.freeFile(host.ctx, rawBuf);
        if (!ok) {
            return nullptr;
        }
    }

    std::vector<uint8_t> bytes;
    if (!builder.Finalize(fp.lo, fp.hi, bytes)) {
        return nullptr;
    }

    if (hasCachePath) {
        WriteFileAtomically(cacheDir, cachePath, bytes.data(), bytes.size());
    }

    auto compiledBlob = std::make_shared<UberBlob>();
    if (!compiledBlob->InitOwned(std::move(bytes), fp.lo, fp.hi)) {
        return nullptr;
    }

    procCache.keyLo = fp.lo;
    procCache.keyHi = fp.hi;
    procCache.blob  = compiledBlob;
    return compiledBlob;
}

// ============================================================================
// Fast Map-Group Evaluation & Listen-Server Sync Helpers
// ============================================================================

inline void EvaluateMapGroups(
    const UberBlob       &blob,
    const char           *rawMapName,
    bool                  isServer,
    std::vector<uint8_t> &outMatches
)
{
    const UberBinHeader *hdr = blob.Header();
    outMatches.assign(hdr->map_group_count, 0u);
    if (hdr->map_group_count == 0) {
        return;
    }

    const char *mapStr = rawMapName ? rawMapName : "";

    // Preserve exact server vs client "test" map behavior:
    //   server (scriptmaster.cpp:141): !strncmp("test", mapname->string, sizeof("test")) -> exact "test"
    //   client (cg_commands.cpp:4304): !strncmp("test", mapname, strlen("test"))        -> prefix "test"
    const bool isTestMap =
        isServer ? (std::strcmp(mapStr, "test") == 0) : (std::strncmp(mapStr, "test", 4) == 0);

    if (isTestMap) {
        std::fill(outMatches.begin(), outMatches.end(), static_cast<uint8_t>(1u));
        return;
    }

    char         lowerMapStack[256];
    std::string  lowerMapHeap;
    const size_t mapLen   = std::strlen(mapStr);
    char        *lowerMap = lowerMapStack;
    if (mapLen >= sizeof(lowerMapStack)) {
        lowerMapHeap.resize(mapLen + 1);
        lowerMap = &lowerMapHeap[0];
    }
    for (size_t i = 0; i < mapLen; ++i) {
        lowerMap[i] = AsciiLower(mapStr[i]);
    }
    lowerMap[mapLen] = '\0';

    const uint8_t  mapB0 = (mapLen >= 1) ? static_cast<uint8_t>(lowerMap[0]) : 0u;
    const uint16_t mapP2 =
        (mapLen >= 2) ? static_cast<uint16_t>(mapB0 | (static_cast<uint16_t>(static_cast<uint8_t>(lowerMap[1])) << 8))
                      : static_cast<uint16_t>(mapB0);

    const UberMapGroup *groups  = blob.MapGroups();
    const UberMapToken *tokens  = blob.MapTokens();
    const char         *strPool = blob.StringPool();

    for (uint32_t g = 0; g < hdr->map_group_count; ++g) {
        const UberMapGroup &grp = groups[g];
        for (uint32_t k = 0; k < grp.token_count; ++k) {
            const UberMapToken &mt = tokens[grp.first_token + k];
            if (mt.str_len > mapLen) {
                continue;
            }
            if (mt.str_len >= 2) {
                if (mt.prefix2 != mapP2) {
                    continue;
                }
                if (mt.str_len == 2 || std::memcmp(strPool + mt.str_off, lowerMap, mt.str_len) == 0) {
                    outMatches[g] = 1u;
                    break;
                }
            } else if (mt.str_len == 1) {
                if (static_cast<uint8_t>(mt.prefix2 & 0xFFu) == mapB0) {
                    outMatches[g] = 1u;
                    break;
                }
            }
        }
    }
}

// Compute a 64-bit hash over the exact sequence of global-alias record indices that will be added
// for the evaluated map groups. Used to prove server/client alias set parity on listen servers.
inline uint64_t ComputeMatchedGlobalAliasHash(const UberBlob &blob, const std::vector<uint8_t> &groupMatches)
{
    const UberBinHeader *hdr     = blob.Header();
    const UberRecord    *records = blob.Records();

    uint64_t h = 14695981039346656037ULL;
    for (uint32_t r = 0; r < hdr->record_count; ++r) {
        const UberRecord &rec = records[r];
        if (rec.kind != kUberRecAlias && rec.kind != kUberRecAliasCache) {
            continue;
        }
        const bool always   = (rec.flags & kUberRecFlagAlways) != 0;
        const bool mapMatch = (groupMatches[rec.aux_index] != 0);
        if (always || mapMatch) {
            h ^= static_cast<uint64_t>(r) + 1u;
            h *= 1099511628211ULL;
        }
    }
    h ^= h >> 33;
    h *= 0xff51afd7ed558ccdULL;
    h ^= h >> 33;
    return h;
}

// Lightweight zero-per-entry-malloc tracker mirroring Alias_NormalizeName / Alias_ListAdd uniqueness.
class UniqueAliasTracker {
public:
    UniqueAliasTracker()
    {
        m_buckets.assign(4096u, 0u); // 1-based offset into m_arena; 0 = empty
        m_arena.reserve(64u * 1024u);
        m_arena.push_back('\0');
        m_lastAlias[0] = '\0';
    }

    inline void Add(const char *alias)
    {
        if (!alias) {
            return;
        }
        char   norm[kUberMaxAliasLen];
        size_t len = 0;
        while (len < kUberMaxAliasLen - 1 && alias[len]) {
            norm[len] = AsciiLower(alias[len]);
            ++len;
        }
        norm[len] = '\0';

        uint32_t hash = 2166136261u;
        for (size_t i = 0; i < len; ++i) {
            hash ^= static_cast<uint8_t>(norm[i]);
            hash *= 16777619u;
        }

        if ((m_uniqueCount + 1u) * 2u > m_buckets.size()) {
            Grow();
        }

        const uint32_t mask = static_cast<uint32_t>(m_buckets.size() - 1u);
        uint32_t       idx  = hash & mask;
        for (;;) {
            const uint32_t entryOff = m_buckets[idx];
            if (entryOff == 0u) {
                const uint32_t newOff = static_cast<uint32_t>(m_arena.size());
                m_arena.insert(m_arena.end(), norm, norm + len + 1);
                m_buckets[idx] = newOff;
                ++m_uniqueCount;
                std::memcpy(m_lastAlias, norm, len + 1);
                return;
            }
            if (std::strcmp(&m_arena[entryOff], norm) == 0) {
                return; // Duplicate alias: Alias_ListAdd keeps first entry and does not change data_list head
            }
            idx = (idx + 1u) & mask;
        }
    }

    inline uint32_t    Count() const { return m_uniqueCount; }
    inline const char *LastAlias() const { return m_lastAlias; }

    inline bool LastAliasHasWhitespace() const
    {
        for (const char *p = m_lastAlias; *p; ++p) {
            if (static_cast<unsigned char>(*p) <= static_cast<unsigned char>(' ')) {
                return true;
            }
        }
        return false;
    }

private:
    inline void Grow()
    {
        std::vector<uint32_t> newBuckets(m_buckets.size() * 2u, 0u);
        const uint32_t        mask = static_cast<uint32_t>(newBuckets.size() - 1u);
        for (uint32_t off : m_buckets) {
            if (off == 0u) {
                continue;
            }
            const char *s    = &m_arena[off];
            uint32_t    hash = 2166136261u;
            while (*s) {
                hash ^= static_cast<uint8_t>(*s++);
                hash *= 16777619u;
            }
            uint32_t idx = hash & mask;
            while (newBuckets[idx] != 0u) {
                idx = (idx + 1u) & mask;
            }
            newBuckets[idx] = off;
        }
        m_buckets.swap(newBuckets);
    }

    std::vector<uint32_t> m_buckets;
    std::vector<char>     m_arena;
    uint32_t              m_uniqueCount = 0u;
    char                  m_lastAlias[kUberMaxAliasLen];
};

// ============================================================================
// Replay Engine (Executes UberBlob in < 0.5 ms)
// ============================================================================

template <typename Callbacks>
inline void ExecuteUberBlob(
    const UberBlob             &blob,
    const std::vector<uint8_t> &groupMatches,
    bool                        isServer,
    bool                        skipGlobalAliases,
    Callbacks                  &cb
)
{
    const UberBinHeader *hdr     = blob.Header();
    const UberFileDesc  *files   = blob.Files();
    const UberRecord    *records = blob.Records();
    const UberMapGroup  *groups  = blob.MapGroups();
    const uint32_t      *fbArgs  = blob.FallbackArgs();
    const char          *strPool = blob.StringPool();
    const uint32_t       errMask = isServer ? kUberMapGrpErrServer : kUberMapGrpErrClient;

    std::vector<const char *> fbArgPtrs;

    for (uint32_t f = 0; f < hdr->file_count; ++f) {
        const UberFileDesc &file     = files[f];
        const char         *filename = strPool + file.filename_off;
        const bool          missing  = (file.flags & kUberFileFlagMissing) != 0;

        cb.OnFileBegin(filename, missing);

        if (!missing) {
            const uint32_t recEnd = file.first_record + file.record_count;
            for (uint32_t r = file.first_record; r < recEnd; ++r) {
                const UberRecord &rec = records[r];

                if (rec.kind == kUberRecAlias) {
                    const bool always = (rec.flags & kUberRecFlagAlways) != 0;
                    bool       load   = always;
                    if (!load) {
                        load = (groupMatches[rec.aux_index] != 0);
                        if (!load && (groups[rec.aux_index].flags & errMask) != 0) {
                            cb.OnEmptyMapsError(strPool + rec.alias_off);
                        }
                    }
                    if (load && !skipGlobalAliases) {
                        cb.OnAlias(strPool + rec.alias_off, strPool + rec.real_off, strPool + rec.parms_off);
                    }
                } else if (rec.kind == kUberRecAliasCache) {
                    const bool always   = (rec.flags & kUberRecFlagAlways) != 0;
                    const bool mapMatch = (groupMatches[rec.aux_index] != 0);

                    if (always && !skipGlobalAliases) {
                        cb.OnAlias(strPool + rec.alias_off, strPool + rec.real_off, strPool + rec.parms_off);
                    }

                    if (mapMatch) {
                        if (!always && !skipGlobalAliases) {
                            cb.OnAlias(strPool + rec.alias_off, strPool + rec.real_off, strPool + rec.parms_off);
                        }
                        cb.OnCacheResource(strPool + rec.real_off);
                    } else if ((groups[rec.aux_index].flags & errMask) != 0) {
                        cb.OnEmptyMapsError(strPool + rec.alias_off);
                    }
                } else if (rec.kind == kUberRecSetTiki) {
                    cb.OnSetTiki(strPool + rec.alias_off, rec.flags);
                } else if (rec.kind == kUberRecFallback) {
                    const char *stackPtrs[32];
                    const char **ptrs = stackPtrs;
                    if (rec.aux_count > 32) {
                        fbArgPtrs.resize(rec.aux_count);
                        ptrs = fbArgPtrs.data();
                    }
                    for (uint16_t a = 0; a < rec.aux_count; ++a) {
                        ptrs[a] = strPool + fbArgs[rec.aux_index + a];
                    }
                    cb.OnFallbackCommand(strPool + rec.alias_off, ptrs, static_cast<size_t>(rec.aux_count));
                }
            }
        }

        cb.OnFileEnd(filename, missing);
    }
}

// ============================================================================
// Listen-Server Sync Token Formatting/Parsing (shared by fgame & cgame)
// ============================================================================

struct UberServerSyncInfo {
    int      serverId         = 0;
    int      targetGame       = 0;
    uint64_t keyLo            = 0;
    uint64_t keyHi            = 0;
    uint64_t matchedAliasHash = 0;
    uint32_t uniqueAliasCount = 0;
    char     lastAlias[kUberMaxAliasLen]{};
};

inline bool FormatUberServerSync(const UberServerSyncInfo &info, char *outBuf, size_t outBufSize)
{
    if (!outBuf || outBufSize == 0 || info.uniqueAliasCount == 0 || !info.lastAlias[0]) {
        return false;
    }
    for (const char *p = info.lastAlias; *p; ++p) {
        if (static_cast<unsigned char>(*p) <= static_cast<unsigned char>(' ')) {
            return false;
        }
    }
    const int n = std::snprintf(
        outBuf,
        outBufSize,
        "%d %d %016llx %016llx %016llx %u %s",
        info.serverId,
        info.targetGame,
        static_cast<unsigned long long>(info.keyLo),
        static_cast<unsigned long long>(info.keyHi),
        static_cast<unsigned long long>(info.matchedAliasHash),
        static_cast<unsigned int>(info.uniqueAliasCount),
        info.lastAlias
    );
    return n > 0 && static_cast<size_t>(n) < outBufSize;
}

inline bool ParseUberServerSync(const char *str, UberServerSyncInfo &out)
{
    if (!str || !str[0]) {
        return false;
    }
    unsigned long long lo  = 0;
    unsigned long long hi  = 0;
    unsigned long long mh  = 0;
    unsigned int       cnt = 0;
    char               last[kUberMaxAliasLen];
    last[0] = '\0';

    // kUberMaxAliasLen == 40 => max 39 chars
    const int matched = std::sscanf(str, "%d %d %16llx %16llx %16llx %u %39s", &out.serverId, &out.targetGame, &lo, &hi, &mh, &cnt, last);
    if (matched != 7 || cnt == 0 || !last[0]) {
        return false;
    }
    out.keyLo            = static_cast<uint64_t>(lo);
    out.keyHi            = static_cast<uint64_t>(hi);
    out.matchedAliasHash = static_cast<uint64_t>(mh);
    out.uniqueAliasCount = static_cast<uint32_t>(cnt);
    std::memcpy(out.lastAlias, last, sizeof(out.lastAlias));
    return true;
}

// ============================================================================
// Direct Single-Buffer Fast Path (used by standalone G/CG_Command_ProcessFile
// without creating Event/ScriptVariable allocations for ubersound commands)
// ============================================================================

inline bool MatchMapsBufferDirect(
    const char *mapsSpec,
    const char *lowerMap,
    size_t      mapLen,
    bool        isTestMap,
    bool        isServer,
    bool       &outPrintEmptyErr
)
{
    outPrintEmptyErr = false;
    if (isTestMap) {
        return true;
    }
    if (!mapsSpec) {
        outPrintEmptyErr = isServer;
        return false;
    }

    const char *p = mapsSpec;
    std::string tok;
    if (!ParseMapsToken(p, tok)) {
        outPrintEmptyErr = isServer;
        return false;
    }
    if (tok.empty()) {
        outPrintEmptyErr = true;
        return false;
    }

    for (;;) {
        const size_t tlen = tok.size();
        if (tlen <= mapLen) {
            bool match = true;
            for (size_t i = 0; i < tlen; ++i) {
                if (AsciiLower(tok[i]) != lowerMap[i]) {
                    match = false;
                    break;
                }
            }
            if (match) {
                return true;
            }
        }
        if (!ParseMapsToken(p, tok) || tok.empty()) {
            break;
        }
    }
    return false;
}

template <typename Callbacks>
inline void ExecuteScriptBufferDirect(const char *buffer, const char *rawMapName, bool isServer, Callbacks &cb)
{
    if (!buffer) {
        return;
    }

    const char *mapStr    = rawMapName ? rawMapName : "";
    const bool  isTestMap = isServer ? (std::strcmp(mapStr, "test") == 0) : (std::strncmp(mapStr, "test", 4) == 0);

    char         lowerMapStack[256];
    std::string  lowerMapHeap;
    const size_t mapLen   = std::strlen(mapStr);
    char        *lowerMap = lowerMapStack;
    if (mapLen >= sizeof(lowerMapStack)) {
        lowerMapHeap.resize(mapLen + 1);
        lowerMap = &lowerMapHeap[0];
    }
    for (size_t i = 0; i < mapLen; ++i) {
        lowerMap[i] = AsciiLower(mapStr[i]);
    }
    lowerMap[mapLen] = '\0';

    const char               *p = buffer;
    std::string               cmd;
    std::string               tok;
    std::vector<std::string>  args;
    std::vector<const char *> fbPtrs;
    std::string               parms;
    cmd.reserve(64);
    tok.reserve(128);
    args.reserve(16);
    parms.reserve(256);

    for (;;) {
        ParseExt(p, true, cmd);
        if (cmd.empty()) {
            break;
        }

        if (AsciiIcmp(cmd.c_str(), "end") == 0 || AsciiIcmp(cmd.c_str(), "server") == 0) {
            for (;;) {
                ParseExt(p, false, tok);
                if (tok.empty()) {
                    break;
                }
            }
            continue;
        }

        args.clear();
        for (;;) {
            ParseExt(p, false, tok);
            if (tok.empty()) {
                break;
            }
            args.push_back(tok);
        }

        if (AsciiIcmp(cmd.c_str(), "settiki") == 0) {
            if (args.size() != 1) {
                cb.OnSetTiki("", kUberRecFlagSetTikiBadArgs);
            } else if (AsciiIcmp(args[0].c_str(), "none") == 0) {
                cb.OnSetTiki(args[0].c_str(), kUberRecFlagSetTikiNone);
            } else {
                cb.OnSetTiki(args[0].c_str(), 0u);
            }
            continue;
        }

        const bool isAlias      = (AsciiIcmp(cmd.c_str(), "alias") == 0);
        const bool isAliasCache = !isAlias && (AsciiIcmp(cmd.c_str(), "aliascache") == 0);
        if (!isAlias && !isAliasCache) {
            fbPtrs.resize(args.size());
            for (size_t i = 0; i < args.size(); ++i) {
                fbPtrs[i] = args[i].c_str();
            }
            cb.OnFallbackCommand(cmd.c_str(), fbPtrs.data(), args.size());
            continue;
        }

        if (args.size() < 2) {
            continue;
        }

        // First scan for maps & always BEFORE building parms (skips 80-92% non-matching lines cheaply!)
        bool        bAlwaysLoaded = false;
        bool        malformedMaps = false;
        const char *mapsSpec      = nullptr;

        for (size_t i = 2; i < args.size(); ++i) {
            if (AsciiIcmp(args[i].c_str(), "maps") == 0) {
                if (i + 1 >= args.size()) {
                    malformedMaps = true;
                    break;
                }
                ++i;
                mapsSpec = args[i].c_str();
            } else if (AsciiIcmp(args[i].c_str(), "always") == 0) {
                bAlwaysLoaded = true;
            }
        }

        if (malformedMaps) {
            fbPtrs.resize(args.size());
            for (size_t i = 0; i < args.size(); ++i) {
                fbPtrs[i] = args[i].c_str();
            }
            cb.OnFallbackCommand(cmd.c_str(), fbPtrs.data(), args.size());
            continue;
        }

        bool printEmptyErr = false;
        bool mapMatch      = false;
        bool needAlias     = false;
        bool needCache     = false;

        if (isAlias) {
            if (bAlwaysLoaded) {
                needAlias = true;
            } else {
                mapMatch  = MatchMapsBufferDirect(mapsSpec, lowerMap, mapLen, isTestMap, isServer, printEmptyErr);
                needAlias = mapMatch;
                if (printEmptyErr) {
                    cb.OnEmptyMapsError(args[0].c_str());
                }
            }
        } else {
            mapMatch  = MatchMapsBufferDirect(mapsSpec, lowerMap, mapLen, isTestMap, isServer, printEmptyErr);
            needAlias = bAlwaysLoaded || mapMatch;
            needCache = mapMatch;
            if (!mapMatch && printEmptyErr) {
                cb.OnEmptyMapsError(args[0].c_str());
            }
        }

        if (!needAlias && !needCache) {
            continue;
        }

        if (needAlias) {
            parms.clear();
            bool expectSubtitle = false;
            for (size_t i = 2; i < args.size(); ++i) {
                const std::string &s = args[i];
                if (AsciiIcmp(s.c_str(), "maps") == 0) {
                    ++i;
                    continue;
                }
                if (AsciiIcmp(s.c_str(), "always") == 0) {
                    continue;
                }
                if (isAlias && expectSubtitle) {
                    parms.push_back('"');
                    parms.append(s);
                    parms.append("\" ");
                    expectSubtitle = false;
                    continue;
                }
                if (isAlias) {
                    expectSubtitle =
                        (AsciiIcmp(s.c_str(), "subtitle") == 0 || AsciiIcmp(s.c_str(), "forcesubtitle") == 0);
                }
                parms.append(s);
                parms.push_back(' ');
            }

            cb.OnAlias(args[0].c_str(), args[1].c_str(), parms.c_str());
        }

        if (needCache) {
            cb.OnCacheResource(args[1].c_str());
        }
    }
}

} // namespace ubersound_cache
