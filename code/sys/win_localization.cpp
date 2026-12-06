/*
===========================================================================
Copyright (C) 2025 the OpenMoHAA team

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

// localization.cpp : Localization for different languages

#include "win_localization.h"
#include "../corepp/tiki.h"

#include <algorithm>
#include <cctype>
#include <cerrno>
#include <climits>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#if defined(__ARM_FEATURE_CRC32) && (!defined(__BYTE_ORDER__) || __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__)
#    include <arm_acle.h>
#    define LOC_USE_ARM_CRC32 1
#else
#    define LOC_USE_ARM_CRC32 0
#endif

#ifdef _WIN32
#    ifndef WIN32_LEAN_AND_MEAN
#        define WIN32_LEAN_AND_MEAN
#    endif
#    ifndef NOMINMAX
#        define NOMINMAX
#    endif
#    include <windows.h>
#    include <direct.h>
#    include <process.h>
#    include <sys/stat.h>
#else
#    include <dirent.h>
#    include <fcntl.h>
#    include <sys/mman.h>
#    include <sys/stat.h>
#    include <unistd.h>
#endif

#define LOCALIZATION_NUM_BUFFERS 6
#define MAX_LOCALIZATION_LENGTH  1024

namespace {

constexpr char     kLocBinMagic[8]      = {'O', 'M', 'L', 'O', 'C', 'B', 'N', '1'};
constexpr uint32_t kLocBinVersion       = 1u;
constexpr uint32_t kLocBinEndianMarker  = 0x01020304u;
constexpr uint32_t kLocBinEmptySlot     = 0xFFFFFFFFu;
constexpr uint32_t kLocBinMaxFileBytes  = 64u * 1024u * 1024u;

constexpr uint64_t kFnvOffsetBasis      = 14695981039346656037ULL;
constexpr uint64_t kFnvPrime            = 1099511628211ULL;

constexpr uint32_t kExactFlagHasCtrlWs  = 1u << 0;

constexpr uint32_t kTmplFlagHasPrefix4  = 1u << 0; // r1 >= 4 && ref[0..3] has no \t\n\v\f\r
constexpr uint32_t kTmplFlagHasSuffix4  = 1u << 1; // tailLen >= 4 && tail[0..tailLen-1] has no \t\n\v\f\r
constexpr uint32_t kTmplFlagPrefixNoWs  = 1u << 2; // r1 >= 4 && ref[0..3] has no ASCII whitespace at all
constexpr uint32_t kTmplFlagSuffixNoWs  = 1u << 3; // tailLen >= 4 && tail[0..tailLen-1] has no ASCII whitespace at all

inline bool IsCtrlSpace(unsigned char c)
{
    return static_cast<unsigned char>(c - '\t') <= 4u; // \t \n \v \f \r
}

inline bool IsAsciiSpace(unsigned char c)
{
    return c == ' ' || IsCtrlSpace(c);
}

inline uint64_t Fnv1aUpdate(uint64_t h, const void *data, size_t len)
{
    const auto *p = static_cast<const uint8_t *>(data);
    for (size_t i = 0; i < len; ++i) {
        h ^= p[i];
        h *= kFnvPrime;
    }
    return h;
}

inline uint64_t Fnv1aUpdateU32(uint64_t h, uint32_t v)
{
    return Fnv1aUpdate(h, &v, sizeof(v));
}

inline uint64_t Fnv1aUpdateU64(uint64_t h, uint64_t v)
{
    return Fnv1aUpdate(h, &v, sizeof(v));
}

inline uint64_t Fnv1aUpdateStr(uint64_t h, const char *s)
{
    const size_t len = s ? strlen(s) : 0;
    h                = Fnv1aUpdateU64(h, static_cast<uint64_t>(len));
    if (len > 0) {
        h = Fnv1aUpdate(h, s, len);
    }
    return h;
}

inline uint64_t Fnv1aUpdateStdStr(uint64_t h, const std::string &s)
{
    h = Fnv1aUpdateU64(h, static_cast<uint64_t>(s.size()));
    if (!s.empty()) {
        h = Fnv1aUpdate(h, s.data(), s.size());
    }
    return h;
}

inline uint32_t HashU32(uint32_t x)
{
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

#if !LOC_USE_ARM_CRC32
struct Crc32Tables {
    uint32_t t[8][256];

    Crc32Tables()
    {
        for (uint32_t i = 0; i < 256u; ++i) {
            uint32_t c = i;
            for (int k = 0; k < 8; ++k) {
                c = (c & 1u) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
            }
            t[0][i] = c;
        }
        for (uint32_t s = 1; s < 8u; ++s) {
            for (uint32_t i = 0; i < 256u; ++i) {
                t[s][i] = (t[s - 1][i] >> 8) ^ t[0][t[s - 1][i] & 0xFFu];
            }
        }
    }
};
#endif

uint32_t ComputeCrc32(const uint8_t *data, size_t len)
{
    uint32_t crc = 0xFFFFFFFFu;
    size_t   i   = 0;

#if LOC_USE_ARM_CRC32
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
#else
    static const Crc32Tables tables;
    while (i + 8 <= len) {
        const uint32_t lo = static_cast<uint32_t>(data[i]) |
                            (static_cast<uint32_t>(data[i + 1]) << 8) |
                            (static_cast<uint32_t>(data[i + 2]) << 16) |
                            (static_cast<uint32_t>(data[i + 3]) << 24);
        const uint32_t hi = static_cast<uint32_t>(data[i + 4]) |
                            (static_cast<uint32_t>(data[i + 5]) << 8) |
                            (static_cast<uint32_t>(data[i + 6]) << 16) |
                            (static_cast<uint32_t>(data[i + 7]) << 24);
        crc ^= lo;
        crc = tables.t[7][crc & 0xFFu] ^
              tables.t[6][(crc >> 8) & 0xFFu] ^
              tables.t[5][(crc >> 16) & 0xFFu] ^
              tables.t[4][(crc >> 24) & 0xFFu] ^
              tables.t[3][hi & 0xFFu] ^
              tables.t[2][(hi >> 8) & 0xFFu] ^
              tables.t[1][(hi >> 16) & 0xFFu] ^
              tables.t[0][(hi >> 24) & 0xFFu];
        i += 8;
    }
    while (i < len) {
        crc = tables.t[0][(crc ^ data[i]) & 0xFFu] ^ (crc >> 8);
        ++i;
    }
#endif

    return crc ^ 0xFFFFFFFFu;
}

inline size_t AlignUp8(size_t v)
{
    return (v + 7u) & ~size_t(7u);
}

std::string FormatHex16(uint64_t v)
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

std::string JoinOsPath(const std::string &base, const std::string &child)
{
    if (base.empty()) {
        return child;
    }
    if (child.empty()) {
        return base;
    }
    std::string out = base;
    while (!out.empty() && (out.back() == '/' || out.back() == '\\')) {
        out.pop_back();
    }
#ifdef _WIN32
    out.push_back('\\');
#else
    out.push_back('/');
#endif
    size_t start = 0;
    while (start < child.size() && (child[start] == '/' || child[start] == '\\')) {
        ++start;
    }
    out.append(child, start, child.size() - start);
    return out;
}

bool IsDirectoryPath(const std::string &path)
{
#ifdef _WIN32
    struct _stat64 st;
    return _stat64(path.c_str(), &st) == 0 && ((st.st_mode & _S_IFDIR) != 0);
#else
    struct stat st;
    return stat(path.c_str(), &st) == 0 && S_ISDIR(st.st_mode);
#endif
}

bool MakeDirsRecursive(const std::string &dirPath)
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
        // UNC prefix \\server\share
        pos = 2;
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

bool WriteFileAtomically(const std::string &dirPath, const std::string &finalPath, const uint8_t *data, size_t size)
{
    if (!MakeDirsRecursive(dirPath)) {
        return false;
    }

#ifdef _WIN32
    const unsigned long pid = static_cast<unsigned long>(_getpid());
#else
    const unsigned long pid = static_cast<unsigned long>(getpid());
#endif
    char pidSuffix[32];
    std::snprintf(pidSuffix, sizeof(pidSuffix), ".tmp.%lu", pid);
    const std::string tmpPath = finalPath + pidSuffix;

#ifdef _WIN32
    FILE *fp = std::fopen(tmpPath.c_str(), "wb");
    if (!fp) {
        return false;
    }
    const size_t written = (size > 0) ? std::fwrite(data, 1, size, fp) : 0;
    const int    closeRc = std::fclose(fp);
    if (written != size || closeRc != 0) {
        DeleteFileA(tmpPath.c_str());
        return false;
    }
    if (!MoveFileExA(tmpPath.c_str(), finalPath.c_str(), MOVEFILE_REPLACE_EXISTING)) {
        DeleteFileA(tmpPath.c_str());
        return false;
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

struct LooseFileStamp {
    std::string path;
    uint64_t    size;
    int64_t     mtimeSec;
    int64_t     mtimeNsec;
    uint64_t    inode;
};

void AddUniqueCvarPath(std::vector<std::string> &out, const char *cvarName)
{
    const char *val = Cvar_VariableString(cvarName);
    if (!val || !val[0]) {
        return;
    }
    for (const std::string &existing : out) {
        if (Q_stricmp(existing.c_str(), val) == 0) {
            return;
        }
    }
    out.emplace_back(val);
}

bool CollectLooseLocalizationFiles(std::vector<LooseFileStamp> &out)
{
    out.clear();

    std::vector<std::string> roots;
    roots.reserve(8);
    AddUniqueCvarPath(roots, "fs_homeconfigpath");
    AddUniqueCvarPath(roots, "fs_homedatapath");
    AddUniqueCvarPath(roots, "fs_homestatepath");
    AddUniqueCvarPath(roots, "fs_basepath");
#ifdef __APPLE__
    AddUniqueCvarPath(roots, "fs_apppath");
#endif
    AddUniqueCvarPath(roots, "fs_steampath");
    AddUniqueCvarPath(roots, "fs_gogpath");
    AddUniqueCvarPath(roots, "fs_microsoftstorepath");

    std::vector<std::string> gameDirs;
    gameDirs.reserve(3);
    AddUniqueCvarPath(gameDirs, "com_basegame");
    AddUniqueCvarPath(gameDirs, "fs_basegame");
    AddUniqueCvarPath(gameDirs, "fs_game");

    for (const std::string &root : roots) {
        for (const std::string &gameDir : gameDirs) {
            const std::string globalDir = JoinOsPath(JoinOsPath(root, gameDir), "global");
#ifdef _WIN32
            const std::string pattern = JoinOsPath(globalDir, "*");
            WIN32_FIND_DATAA  fd;
            HANDLE            hFind = FindFirstFileA(pattern.c_str(), &fd);
            if (hFind == INVALID_HANDLE_VALUE) {
                const DWORD err = GetLastError();
                if (err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND || err == ERROR_DIRECTORY) {
                    continue;
                }
                return false;
            }
            do {
                if ((fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
                    continue;
                }
                if (!Com_FilterPath("localization*.txt", fd.cFileName, qfalse)) {
                    continue;
                }
                LooseFileStamp stamp;
                stamp.path      = JoinOsPath(globalDir, fd.cFileName);
                stamp.size      = (static_cast<uint64_t>(fd.nFileSizeHigh) << 32) | static_cast<uint64_t>(fd.nFileSizeLow);
                stamp.mtimeSec  = static_cast<int64_t>(
                    (static_cast<uint64_t>(fd.ftLastWriteTime.dwHighDateTime) << 32) |
                    static_cast<uint64_t>(fd.ftLastWriteTime.dwLowDateTime)
                );
                stamp.mtimeNsec = 0;
                stamp.inode     = 0;
                out.push_back(std::move(stamp));
            } while (FindNextFileA(hFind, &fd));
            FindClose(hFind);
#else
            DIR *dir = opendir(globalDir.c_str());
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
                if (!Com_FilterPath("localization*.txt", name, qfalse)) {
                    continue;
                }
                const std::string filePath = JoinOsPath(globalDir, name);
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

std::vector<std::string> CollectCacheDirs()
{
    std::vector<std::string> dirs;
    dirs.reserve(2);

    const char *statePath = Cvar_VariableString("fs_homestatepath");
    if (statePath && statePath[0]) {
        dirs.push_back(JoinOsPath(JoinOsPath(JoinOsPath(statePath, "cache"), "v1"), "loc"));
    }

    const char *dataPath = Cvar_VariableString("fs_homedatapath");
    if (dataPath && dataPath[0] && (!statePath || Q_stricmp(statePath, dataPath) != 0)) {
        dirs.push_back(JoinOsPath(JoinOsPath(JoinOsPath(dataPath, "cache"), "v1"), "loc"));
    }

    return dirs;
}

bool HasTikiIncludeDirective(const char *data, size_t len)
{
    static constexpr char   kNeedle[]  = "include";
    static constexpr size_t kNeedleLen = 7;

    const char *cur = data;
    const char *end = data + len;
    while (cur < end) {
        const void *found = std::memchr(cur, '$', static_cast<size_t>(end - cur));
        if (!found) {
            return false;
        }
        const char *p = static_cast<const char *>(found) + 1;
        if (static_cast<size_t>(end - p) >= kNeedleLen && Q_stricmpn(p, kNeedle, kNeedleLen) == 0) {
            return true;
        }
        cur = p;
    }
    return false;
}

} // namespace

struct LocBinHeader {
    char     magic[8];
    uint32_t version;
    uint32_t endian_marker;
    uint64_t source_hash;
    uint32_t total_size;
    uint32_t payload_crc32;
    uint32_t total_entries;
    uint32_t source_file_count;
    uint32_t exact_count;
    uint32_t template_count;
    uint32_t hash_capacity;
    uint32_t ws_exact_count;
    uint64_t ws_exact_len_mask;
    uint32_t prefix_bucket_cap;
    uint32_t suffix_bucket_cap;
    uint32_t tmpl_index_count;
    uint32_t unindexed_start;
    uint32_t unindexed_count;
    uint32_t exact_offset;
    uint32_t hash_offset;
    uint32_t ws_exact_offset;
    uint32_t template_offset;
    uint32_t prefix_bucket_offset;
    uint32_t suffix_bucket_offset;
    uint32_t tmpl_index_offset;
    uint32_t string_pool_offset;
    uint32_t string_pool_size;
    uint32_t reserved0;
    uint32_t reserved1;
};
static_assert(sizeof(LocBinHeader) == 128, "LocBinHeader must be 128 bytes");

struct LocExactEntry {
    uint32_t ref_off;
    uint32_t loc_off;
    uint32_t r1;
    uint32_t l1;
    uint32_t loc_len;
    uint32_t decl_order;
    uint32_t shadow_tmpl_limit;
    uint32_t flags;
};
static_assert(sizeof(LocExactEntry) == 32, "LocExactEntry must be 32 bytes");

struct LocHashSlot {
    uint64_t hash;
    uint32_t entry_idx;
    uint32_t ref_len;
};
static_assert(sizeof(LocHashSlot) == 16, "LocHashSlot must be 16 bytes");

struct LocTemplateEntry {
    uint64_t mid_char_mask;
    uint32_t ref_off;
    uint32_t loc_off;
    uint32_t mid_off;
    uint32_t decl_order;
    int32_t  r1;
    int32_t  r2;
    int32_t  r3;
    int32_t  l1;
    int32_t  l2;
    int32_t  l3;
    uint32_t min_len;
    uint32_t prefix4;
    uint32_t suffix4;
    uint32_t flags;
};
static_assert(sizeof(LocTemplateEntry) == 64, "LocTemplateEntry must be 64 bytes");

struct LocTmplBucket {
    uint32_t key;
    uint32_t start;
    uint32_t count;
};
static_assert(sizeof(LocTmplBucket) == 12, "LocTmplBucket must be 12 bytes");

cLocalization *g_localization;
static char    global_buf[LOCALIZATION_NUM_BUFFERS][MAX_LOCALIZATION_LENGTH];
static size_t  buf_index = 0;

void Sys_InitLocalization()
{
    delete g_localization;
    g_localization = new cLocalization;
}

void Sys_ShutLocalization()
{
    delete g_localization;
    g_localization = NULL;
}

const char *Sys_LV_ConvertString(const char *var)
{
    //
    // Changed in 2.0
    //  Don't localize messages from fgame.
    //  The client already localize messages it receives
    //
    return var;
}

const char *Sys_LV_CL_ConvertString(const char *var)
{
    if (!g_localization) {
        return var;
    }

    return g_localization->ConvertString(var);
}

int compare_strings(const void *pe1, const void *pe2)
{
    const char *psz1 = *static_cast<const char *const *>(pe1);
    const char *psz2 = *static_cast<const char *const *>(pe2);
    return Q_stricmp(psz1, psz2);
}

static int bjb_strnscmp(const char *a, const char *b, size_t n)
{
    while (n > 0 && *a && *b) {
        if (*a == *b) {
            a++;
            b++;
            n--;
            continue;
        }

        if (!IsAsciiSpace(static_cast<unsigned char>(*a)) || !IsAsciiSpace(static_cast<unsigned char>(*b))) {
            return static_cast<int>(*a) - static_cast<int>(*b);
        }

        while (n > 0 && *a && IsAsciiSpace(static_cast<unsigned char>(*a))) {
            a++;
            n--;
        }

        while (*b && IsAsciiSpace(static_cast<unsigned char>(*b))) {
            b++;
        }
    }

    while (n > 0 && *a && IsAsciiSpace(static_cast<unsigned char>(*a))) {
        a++;
        n--;
    }

    while (*b && IsAsciiSpace(static_cast<unsigned char>(*b))) {
        b++;
    }

    if (n <= 0) {
        return 0;
    }

    return static_cast<int>(*a) - static_cast<int>(*b);
}

static void bjb_rebreak(const char *var, char *buf, size_t max)
{
    (void)var;
    (void)buf;
    (void)max;
}

namespace {

bool CheckSectionBounds(uint32_t offset, uint64_t byteSize, size_t fileSize)
{
    if ((offset & 7u) != 0) {
        return false;
    }
    if (offset < sizeof(LocBinHeader)) {
        return false;
    }
    const uint64_t off64 = static_cast<uint64_t>(offset);
    if (byteSize > static_cast<uint64_t>(fileSize) || off64 > static_cast<uint64_t>(fileSize) - byteSize) {
        return false;
    }
    return true;
}

bool ValidateLocBin(const uint8_t *data, size_t fileSize, uint64_t expectedHash)
{
    if (!data || fileSize < sizeof(LocBinHeader) || fileSize > kLocBinMaxFileBytes) {
        return false;
    }

    const auto *hdr = reinterpret_cast<const LocBinHeader *>(data);
    if (std::memcmp(hdr->magic, kLocBinMagic, sizeof(kLocBinMagic)) != 0) {
        return false;
    }
    if (hdr->version != kLocBinVersion || hdr->endian_marker != kLocBinEndianMarker) {
        return false;
    }
    if (hdr->source_hash != expectedHash || hdr->total_size != fileSize) {
        return false;
    }
    if (hdr->reserved0 != 0 || hdr->reserved1 != 0) {
        return false;
    }
    if (static_cast<uint64_t>(hdr->exact_count) + static_cast<uint64_t>(hdr->template_count) !=
        static_cast<uint64_t>(hdr->total_entries)) {
        return false;
    }
    if (hdr->ws_exact_count > hdr->exact_count) {
        return false;
    }

    if (hdr->exact_count == 0) {
        if (hdr->hash_capacity != 0) {
            return false;
        }
    } else {
        const uint32_t cap = hdr->hash_capacity;
        if (cap <= hdr->exact_count || (cap & (cap - 1u)) != 0) {
            return false;
        }
    }

    if (hdr->prefix_bucket_cap != 0 && (hdr->prefix_bucket_cap & (hdr->prefix_bucket_cap - 1u)) != 0) {
        return false;
    }
    if (hdr->suffix_bucket_cap != 0 && (hdr->suffix_bucket_cap & (hdr->suffix_bucket_cap - 1u)) != 0) {
        return false;
    }
    if (hdr->tmpl_index_count != hdr->template_count) {
        return false;
    }
    if (static_cast<uint64_t>(hdr->unindexed_start) + static_cast<uint64_t>(hdr->unindexed_count) >
        static_cast<uint64_t>(hdr->tmpl_index_count)) {
        return false;
    }

    const uint64_t exactBytes     = static_cast<uint64_t>(hdr->exact_count) * sizeof(LocExactEntry);
    const uint64_t hashBytes      = static_cast<uint64_t>(hdr->hash_capacity) * sizeof(LocHashSlot);
    const uint64_t wsExactBytes   = static_cast<uint64_t>(hdr->ws_exact_count) * sizeof(uint32_t);
    const uint64_t tmplBytes      = static_cast<uint64_t>(hdr->template_count) * sizeof(LocTemplateEntry);
    const uint64_t prefBktBytes   = static_cast<uint64_t>(hdr->prefix_bucket_cap) * sizeof(LocTmplBucket);
    const uint64_t sufBktBytes    = static_cast<uint64_t>(hdr->suffix_bucket_cap) * sizeof(LocTmplBucket);
    const uint64_t tmplIndexBytes = static_cast<uint64_t>(hdr->tmpl_index_count) * sizeof(uint32_t);
    const uint64_t poolBytes      = static_cast<uint64_t>(hdr->string_pool_size);

    if (!CheckSectionBounds(hdr->exact_offset, exactBytes, fileSize) ||
        !CheckSectionBounds(hdr->hash_offset, hashBytes, fileSize) ||
        !CheckSectionBounds(hdr->ws_exact_offset, wsExactBytes, fileSize) ||
        !CheckSectionBounds(hdr->template_offset, tmplBytes, fileSize) ||
        !CheckSectionBounds(hdr->prefix_bucket_offset, prefBktBytes, fileSize) ||
        !CheckSectionBounds(hdr->suffix_bucket_offset, sufBktBytes, fileSize) ||
        !CheckSectionBounds(hdr->tmpl_index_offset, tmplIndexBytes, fileSize) ||
        !CheckSectionBounds(hdr->string_pool_offset, poolBytes, fileSize)) {
        return false;
    }

    const uint32_t computedCrc = ComputeCrc32(data + sizeof(LocBinHeader), fileSize - sizeof(LocBinHeader));
    if (computedCrc != hdr->payload_crc32) {
        return false;
    }

    const auto    *exactEntries  = reinterpret_cast<const LocExactEntry *>(data + hdr->exact_offset);
    const auto    *hashSlots     = reinterpret_cast<const LocHashSlot *>(data + hdr->hash_offset);
    const auto    *wsIndices     = reinterpret_cast<const uint32_t *>(data + hdr->ws_exact_offset);
    const auto    *templates     = reinterpret_cast<const LocTemplateEntry *>(data + hdr->template_offset);
    const auto    *prefixBuckets = reinterpret_cast<const LocTmplBucket *>(data + hdr->prefix_bucket_offset);
    const auto    *suffixBuckets = reinterpret_cast<const LocTmplBucket *>(data + hdr->suffix_bucket_offset);
    const auto    *tmplIndexList = reinterpret_cast<const uint32_t *>(data + hdr->tmpl_index_offset);
    const char    *pool          = reinterpret_cast<const char *>(data + hdr->string_pool_offset);
    const uint32_t poolSize      = hdr->string_pool_size;

    if (poolSize > 0 && pool[poolSize - 1] != '\0') {
        return false;
    }

    if (hdr->hash_capacity > 0) {
        bool hasEmptySlot = false;
        for (uint32_t i = 0; i < hdr->hash_capacity; ++i) {
            const uint32_t idx = hashSlots[i].entry_idx;
            if (idx == kLocBinEmptySlot) {
                hasEmptySlot = true;
            } else if (idx >= hdr->exact_count) {
                return false;
            }
        }
        if (!hasEmptySlot) {
            return false;
        }
    }

    uint32_t prevExactOrder = 0;
    for (uint32_t i = 0; i < hdr->exact_count; ++i) {
        const LocExactEntry &e = exactEntries[i];
        if (i > 0 && e.decl_order <= prevExactOrder) {
            return false;
        }
        prevExactOrder = e.decl_order;
        if (static_cast<uint64_t>(e.ref_off) + static_cast<uint64_t>(e.r1) >= poolSize ||
            pool[e.ref_off + e.r1] != '\0') {
            return false;
        }
        if (static_cast<uint64_t>(e.loc_off) + static_cast<uint64_t>(e.loc_len) >= poolSize ||
            pool[e.loc_off + e.loc_len] != '\0') {
            return false;
        }
        if (e.l1 > e.loc_len || e.shadow_tmpl_limit > hdr->template_count) {
            return false;
        }
    }

    uint32_t prevWsIdx = 0;
    for (uint32_t i = 0; i < hdr->ws_exact_count; ++i) {
        const uint32_t idx = wsIndices[i];
        if (idx >= hdr->exact_count || (i > 0 && idx <= prevWsIdx)) {
            return false;
        }
        prevWsIdx = idx;
    }

    uint32_t prevTmplOrder = 0;
    for (uint32_t i = 0; i < hdr->template_count; ++i) {
        const LocTemplateEntry &t = templates[i];
        if (i > 0 && t.decl_order <= prevTmplOrder) {
            return false;
        }
        prevTmplOrder = t.decl_order;
        if (t.r1 < 0 || t.r2 < 0 || t.r3 < -1 || t.l1 < 0 || t.l2 < 0 || t.l3 < -1) {
            return false;
        }

        const uint64_t refNeed = static_cast<uint64_t>(t.r1) + 3ULL + static_cast<uint64_t>(t.r2) +
                                 (t.r3 >= 0 ? (3ULL + static_cast<uint64_t>(t.r3)) : 0ULL);
        const uint64_t locNeed = static_cast<uint64_t>(t.l1) + 3ULL + static_cast<uint64_t>(t.l2) +
                                 (t.l3 >= 0 ? (3ULL + static_cast<uint64_t>(t.l3)) : 0ULL);
        const uint64_t minNeed = static_cast<uint64_t>(t.r1) + static_cast<uint64_t>(t.r2) +
                                 (t.r3 >= 0 ? static_cast<uint64_t>(t.r3) : 0ULL);

        if (static_cast<uint64_t>(t.min_len) != minNeed) {
            return false;
        }
        if (static_cast<uint64_t>(t.ref_off) + refNeed >= poolSize || pool[t.ref_off + refNeed] != '\0') {
            return false;
        }
        if (static_cast<uint64_t>(t.loc_off) + locNeed >= poolSize || pool[t.loc_off + locNeed] != '\0') {
            return false;
        }
        if (t.r3 >= 0 && t.r2 <= 100) {
            if (static_cast<uint64_t>(t.mid_off) + static_cast<uint64_t>(t.r2) >= poolSize ||
                pool[t.mid_off + t.r2] != '\0') {
                return false;
            }
        }
        if ((t.flags & (kTmplFlagHasPrefix4 | kTmplFlagPrefixNoWs)) != 0 && t.r1 < 4) {
            return false;
        }
        const int32_t tailLen = (t.r3 >= 0) ? t.r3 : t.r2;
        if ((t.flags & (kTmplFlagHasSuffix4 | kTmplFlagSuffixNoWs)) != 0 && tailLen < 4) {
            return false;
        }
    }

    for (uint32_t i = 0; i < hdr->tmpl_index_count; ++i) {
        if (tmplIndexList[i] >= hdr->template_count) {
            return false;
        }
    }

    auto validateBuckets = [hdr, tmplIndexList](const LocTmplBucket *buckets, uint32_t cap) -> bool {
        if (cap == 0) {
            return true;
        }
        bool hasEmpty = false;
        for (uint32_t i = 0; i < cap; ++i) {
            const LocTmplBucket &b = buckets[i];
            if (b.count == 0) {
                hasEmpty = true;
                continue;
            }
            if (static_cast<uint64_t>(b.start) + static_cast<uint64_t>(b.count) >
                static_cast<uint64_t>(hdr->tmpl_index_count)) {
                return false;
            }
            for (uint32_t j = 1; j < b.count; ++j) {
                if (tmplIndexList[b.start + j] <= tmplIndexList[b.start + j - 1]) {
                    return false;
                }
            }
        }
        return hasEmpty;
    };

    if (!validateBuckets(prefixBuckets, hdr->prefix_bucket_cap) ||
        !validateBuckets(suffixBuckets, hdr->suffix_bucket_cap)) {
        return false;
    }

    for (uint32_t j = 1; j < hdr->unindexed_count; ++j) {
        if (tmplIndexList[hdr->unindexed_start + j] <= tmplIndexList[hdr->unindexed_start + j - 1]) {
            return false;
        }
    }

    return true;
}

class RefDedupSet {
    struct Slot {
        uint64_t hash;
        uint32_t off;
        uint32_t len;
    };

    std::vector<Slot> m_slots;
    size_t            m_count = 0;

    void Grow(const std::vector<char> &pool)
    {
        const size_t      newCap = m_slots.empty() ? 1024u : (m_slots.size() * 2u);
        std::vector<Slot> next(newCap, Slot {0, kLocBinEmptySlot, 0});
        const size_t      mask = newCap - 1u;

        for (const Slot &s : m_slots) {
            if (s.off == kLocBinEmptySlot) {
                continue;
            }
            size_t idx = static_cast<size_t>(s.hash) & mask;
            while (next[idx].off != kLocBinEmptySlot) {
                idx = (idx + 1u) & mask;
            }
            next[idx] = s;
        }
        (void)pool;
        m_slots.swap(next);
    }

public:
    bool Contains(const std::vector<char> &pool, uint64_t h, const char *str, size_t len) const
    {
        if (m_slots.empty()) {
            return false;
        }
        const size_t mask = m_slots.size() - 1u;
        size_t       idx  = static_cast<size_t>(h) & mask;
        for (;;) {
            const Slot &s = m_slots[idx];
            if (s.off == kLocBinEmptySlot) {
                return false;
            }
            if (s.hash == h && s.len == len && (len == 0 || std::memcmp(pool.data() + s.off, str, len) == 0)) {
                return true;
            }
            idx = (idx + 1u) & mask;
        }
    }

    void Insert(const std::vector<char> &pool, uint64_t h, uint32_t off, uint32_t len)
    {
        if (m_slots.empty() || (m_count + 1u) * 2u >= m_slots.size()) {
            Grow(pool);
        }
        const size_t mask = m_slots.size() - 1u;
        size_t       idx  = static_cast<size_t>(h) & mask;
        while (m_slots[idx].off != kLocBinEmptySlot) {
            idx = (idx + 1u) & mask;
        }
        m_slots[idx] = Slot {h, off, len};
        ++m_count;
    }
};

struct LocBuilder {
    std::vector<LocExactEntry>    exactEntries;
    std::vector<uint64_t>         exactHashes;
    std::vector<uint32_t>         wsExactIndices;
    std::vector<LocTemplateEntry> templates;
    std::vector<char>             stringPool;
    RefDedupSet                   dedup;
    uint64_t                      wsExactLenMask  = 0;
    uint32_t                      totalEntries    = 0;
    uint32_t                      sourceFileCount = 0;
    bool                          hasIncludes     = false;

    LocBuilder()
    {
        exactEntries.reserve(2048);
        exactHashes.reserve(2048);
        templates.reserve(384);
        stringPool.reserve(256 * 1024);
    }

    uint32_t AppendString(const char *s, size_t len)
    {
        const uint32_t off = static_cast<uint32_t>(stringPool.size());
        stringPool.insert(stringPool.end(), s, s + len);
        stringPool.push_back('\0');
        return off;
    }

    void ParseBuffer(const char *name, char *buffer, int length)
    {
        ++sourceFileCount;
        if (length > 0 && HasTikiIncludeDirective(buffer, static_cast<size_t>(length))) {
            hasIncludes = true;
        }

        TikiScript tiki;
        tiki.Parse(buffer, length, name);

        std::string refStr;
        std::string locStr;
        refStr.reserve(256);
        locStr.reserve(256);

        while (tiki.TokenAvailable(qtrue)) {
            const char *token = tiki.GetToken(qtrue);

            if (!Q_stricmp(token, "{")) {
                if (!tiki.TokenAvailable(qtrue)) {
                    break;
                }

                token           = tiki.GetToken(qtrue);
                const size_t rl = std::strlen(token);
                refStr.assign(token, rl);

                intptr_t    r1 = 0, r2 = -1, r3 = -1;
                intptr_t    l1 = -1, l2 = -1, l3 = -1;
                const char *p = std::strstr(refStr.c_str(), "&&&");

                if (p) {
                    r1             = p - refStr.c_str();
                    const char *p2 = p + 3;
                    p              = std::strstr(p2, "&&&");
                    if (p) {
                        r2 = p - p2;
                        r3 = static_cast<intptr_t>(std::strlen(p + 3));
                    } else {
                        r2 = static_cast<intptr_t>(std::strlen(p2));
                        r3 = -1;
                    }
                } else {
                    r1 = static_cast<intptr_t>(rl);
                    r2 = -1;
                    r3 = -1;
                    l1 = -1;
                    l2 = -1;
                    l3 = -1;
                }

                if (!tiki.TokenAvailable(qtrue)) {
                    Com_Printf(
                        "--- Error: EOF Found without LocName. Last RefName was %s. (Misspelling/Unused)\n",
                        refStr.c_str()
                    );
                    break;
                }

                token           = tiki.GetToken(qtrue);
                const size_t ll = std::strlen(token);
                locStr.assign(token, ll);

                p = std::strstr(locStr.c_str(), "&&&");
                if (p) {
                    l1             = p - locStr.c_str();
                    const char *p2 = p + 3;
                    p              = std::strstr(p2, "&&&");
                    if (p) {
                        l2 = p - p2;
                        l3 = static_cast<intptr_t>(std::strlen(p + 3));
                    } else {
                        l2 = static_cast<intptr_t>(std::strlen(p2));
                        l3 = -1;
                    }
                } else {
                    // Exact placeholder fallback rule: no "&&&" in locName => exact entry
                    r1 = static_cast<intptr_t>(rl);
                    r2 = -1;
                    r3 = -1;
                    l1 = static_cast<intptr_t>(ll);
                    l2 = -1;
                    l3 = -1;
                }

                const uint64_t refHash = Fnv1aUpdate(kFnvOffsetBasis, refStr.data(), rl);
                if (!dedup.Contains(stringPool, refHash, refStr.data(), rl)) {
                    const uint32_t refOff    = AppendString(refStr.data(), rl);
                    const uint32_t locOff    = AppendString(locStr.data(), ll);
                    const uint32_t declOrder = totalEntries++;

                    dedup.Insert(stringPool, refHash, refOff, static_cast<uint32_t>(rl));

                    if (r2 < 0) {
                        bool hasCtrlWs = false;
                        for (size_t k = 0; k < rl; ++k) {
                            if (IsCtrlSpace(static_cast<unsigned char>(refStr[k]))) {
                                hasCtrlWs = true;
                                break;
                            }
                        }

                        LocExactEntry entry {};
                        entry.ref_off           = refOff;
                        entry.loc_off           = locOff;
                        entry.r1                = static_cast<uint32_t>(r1);
                        entry.l1                = static_cast<uint32_t>(l1 >= 0 ? l1 : 0);
                        entry.loc_len           = static_cast<uint32_t>(ll);
                        entry.decl_order        = declOrder;
                        entry.shadow_tmpl_limit = 0;
                        entry.flags             = hasCtrlWs ? kExactFlagHasCtrlWs : 0u;

                        const uint32_t exactIdx = static_cast<uint32_t>(exactEntries.size());
                        exactEntries.push_back(entry);
                        exactHashes.push_back(refHash);

                        if (hasCtrlWs) {
                            wsExactIndices.push_back(exactIdx);
                            wsExactLenMask |= (1ULL << (entry.r1 & 63u));
                        }
                    } else {
                        LocTemplateEntry tmpl {};
                        tmpl.ref_off    = refOff;
                        tmpl.loc_off    = locOff;
                        tmpl.mid_off    = 0;
                        tmpl.decl_order = declOrder;
                        tmpl.r1         = static_cast<int32_t>(r1);
                        tmpl.r2         = static_cast<int32_t>(r2);
                        tmpl.r3         = static_cast<int32_t>(r3);
                        tmpl.l1         = static_cast<int32_t>(l1);
                        tmpl.l2         = static_cast<int32_t>(l2);
                        tmpl.l3         = static_cast<int32_t>(l3);
                        tmpl.min_len    = static_cast<uint32_t>(r1 + r2 + (r3 >= 0 ? r3 : 0));

                        if (r3 >= 0 && r2 <= 100) {
                            const char *midSrc = refStr.data() + r1 + 3;
                            tmpl.mid_off       = AppendString(midSrc, static_cast<size_t>(r2));
                            if (r2 > 0) {
                                uint64_t mask      = 0;
                                bool     midHasCtl = false;
                                for (intptr_t k = 0; k < r2; ++k) {
                                    const unsigned char ch = static_cast<unsigned char>(midSrc[k]);
                                    if (ch < ' ') {
                                        midHasCtl = true;
                                        break;
                                    }
                                    mask |= (1ULL << (ch & 63u));
                                }
                                if (!midHasCtl) {
                                    tmpl.mid_char_mask = mask;
                                }
                            }
                        }

                        if (r1 >= 4) {
                            bool prefixCtrlWs = false;
                            bool prefixAnyWs  = false;
                            for (size_t k = 0; k < 4; ++k) {
                                const unsigned char ch = static_cast<unsigned char>(refStr[k]);
                                if (IsCtrlSpace(ch)) {
                                    prefixCtrlWs = true;
                                }
                                if (IsAsciiSpace(ch)) {
                                    prefixAnyWs = true;
                                }
                            }
                            if (!prefixCtrlWs) {
                                std::memcpy(&tmpl.prefix4, refStr.data(), 4);
                                tmpl.flags |= kTmplFlagHasPrefix4;
                                if (!prefixAnyWs) {
                                    tmpl.flags |= kTmplFlagPrefixNoWs;
                                }
                            }
                        }

                        const intptr_t tailLen = (r3 >= 0) ? r3 : r2;
                        if (tailLen >= 4) {
                            const char *tailPtr =
                                (r3 >= 0) ? (refStr.data() + r1 + 3 + r2 + 3) : (refStr.data() + r1 + 3);
                            bool tailCtrlWs = false;
                            bool tailAnyWs  = false;
                            for (intptr_t k = 0; k < tailLen; ++k) {
                                const unsigned char ch = static_cast<unsigned char>(tailPtr[k]);
                                if (IsCtrlSpace(ch)) {
                                    tailCtrlWs = true;
                                }
                                if (IsAsciiSpace(ch)) {
                                    tailAnyWs = true;
                                }
                            }
                            if (!tailCtrlWs) {
                                std::memcpy(&tmpl.suffix4, tailPtr + tailLen - 4, 4);
                                tmpl.flags |= kTmplFlagHasSuffix4;
                                if (!tailAnyWs) {
                                    tmpl.flags |= kTmplFlagSuffixNoWs;
                                }
                            }
                        }

                        templates.push_back(tmpl);
                    }
                }

                if (!tiki.TokenAvailable(qtrue)) {
                    break;
                }

                token = tiki.GetToken(qtrue);

                if (Q_stricmp(token, "}")) {
                    Com_Printf(
                        "--- Error: Invalid Entry... RefName: %s\t\tLocName: %s  Attempting to Recover.\n",
                        refStr.c_str(),
                        locStr.c_str()
                    );
                    do {
                        if (!tiki.TokenAvailable(qtrue)) {
                            Com_Printf("--- Error: EOF Found. Unable to Recover from Error. \n");
                            break;
                        }

                        token = tiki.GetToken(qtrue);
                    } while (Q_stricmp(token, "}"));

                    Com_Printf("--- Warning: Recovered From Error, Data May have been lost.\n");
                }
            }
        }

        Com_Printf("Loaded %u localization entries\n", totalEntries);
    }

    void ComputeExactShadowLimits()
    {
        if (templates.empty() || exactEntries.empty()) {
            return;
        }

        const char *pool = stringPool.data();
        for (LocExactEntry &e : exactEntries) {
            if ((e.flags & kExactFlagHasCtrlWs) != 0) {
                // Runtime always checks earlier templates when entry has control-ws.
                continue;
            }

            const char *eRef     = pool + e.ref_off;
            uint32_t    ePrefix4 = 0;
            uint32_t    eSuffix4 = 0;
            if (e.r1 >= 4) {
                std::memcpy(&ePrefix4, eRef, 4);
                std::memcpy(&eSuffix4, eRef + e.r1 - 4, 4);
            }

            uint32_t limit = 0;
            for (size_t ti = 0; ti < templates.size(); ++ti) {
                const LocTemplateEntry &t = templates[ti];
                if (t.decl_order >= e.decl_order) {
                    break;
                }
                if (t.min_len > e.r1) {
                    continue;
                }
                if (t.r3 >= 0 && t.r2 > 100) {
                    continue;
                }
                if ((t.flags & kTmplFlagHasPrefix4) != 0 && ePrefix4 != t.prefix4) {
                    continue;
                }
                if ((t.flags & kTmplFlagHasSuffix4) != 0 && eSuffix4 != t.suffix4) {
                    continue;
                }

                const char *tRef = pool + t.ref_off;
                if (t.r1 > 0 && bjb_strnscmp(eRef, tRef, static_cast<size_t>(t.r1)) != 0) {
                    continue;
                }

                if (t.r3 >= 0) {
                    if (t.r3 > 0) {
                        const char *tTail = tRef + t.r1 + 3 + t.r2 + 3;
                        if (bjb_strnscmp(eRef + e.r1 - static_cast<uint32_t>(t.r3), tTail, static_cast<size_t>(t.r3)) !=
                            0) {
                            continue;
                        }
                    }

                    if (t.r2 > 0) {
                        const char *tMid      = pool + t.mid_off;
                        bool        midHasCtl = false;
                        for (int32_t k = 0; k < t.r2; ++k) {
                            if (static_cast<unsigned char>(tMid[k]) < ' ') {
                                midHasCtl = true;
                                break;
                            }
                        }
                        if (!midHasCtl && std::strstr(eRef + t.r1, tMid) == nullptr) {
                            continue;
                        }
                    }
                    limit = static_cast<uint32_t>(ti + 1);
                } else {
                    if (t.r2 > 0) {
                        const char *tTail = tRef + t.r1 + 3;
                        if (bjb_strnscmp(eRef + e.r1 - static_cast<uint32_t>(t.r2), tTail, static_cast<size_t>(t.r2)) !=
                            0) {
                            continue;
                        }
                    }
                    limit = static_cast<uint32_t>(ti + 1);
                }
            }
            e.shadow_tmpl_limit = limit;
        }
    }

    std::vector<uint8_t> FinalizeBlob(uint64_t sourceHash)
    {
        ComputeExactShadowLimits();

        uint32_t hashCap = 0;
        if (!exactEntries.empty()) {
            hashCap = 16u;
            while (hashCap <= exactEntries.size() * 2u) {
                hashCap <<= 1u;
            }
        }

        std::vector<LocHashSlot> hashSlots(hashCap, LocHashSlot {0, kLocBinEmptySlot, 0});
        if (hashCap > 0) {
            const size_t mask = static_cast<size_t>(hashCap - 1u);
            for (uint32_t i = 0; i < exactEntries.size(); ++i) {
                const uint64_t h   = exactHashes[i];
                size_t         idx = static_cast<size_t>(h) & mask;
                while (hashSlots[idx].entry_idx != kLocBinEmptySlot) {
                    idx = (idx + 1u) & mask;
                }
                hashSlots[idx].hash      = h;
                hashSlots[idx].entry_idx = i;
                hashSlots[idx].ref_len   = exactEntries[i].r1;
            }
        }

        // Partition templates into 3 disjoint buckets:
        //  1) prefix4-indexed, 2) suffix4-indexed (without prefix4), 3) unindexed fallback.
        struct KeyGroup {
            uint32_t key;
            uint32_t tmplIdx;
        };
        std::vector<KeyGroup> prefPairs;
        std::vector<KeyGroup> sufPairs;
        std::vector<uint32_t> unindexed;
        prefPairs.reserve(templates.size());
        sufPairs.reserve(templates.size());

        for (uint32_t ti = 0; ti < static_cast<uint32_t>(templates.size()); ++ti) {
            const LocTemplateEntry &t = templates[ti];
            if ((t.flags & kTmplFlagHasPrefix4) != 0) {
                prefPairs.push_back(KeyGroup {t.prefix4, ti});
            } else if ((t.flags & kTmplFlagHasSuffix4) != 0) {
                sufPairs.push_back(KeyGroup {t.suffix4, ti});
            } else {
                unindexed.push_back(ti);
            }
        }

        std::vector<uint32_t> tmplIndexList;
        tmplIndexList.reserve(templates.size());

        auto buildBucketTable = [&tmplIndexList](std::vector<KeyGroup> &pairs, std::vector<LocTmplBucket> &buckets) {
            buckets.clear();
            if (pairs.empty()) {
                return;
            }
            std::sort(pairs.begin(), pairs.end(), [](const KeyGroup &a, const KeyGroup &b) {
                if (a.key != b.key) {
                    return a.key < b.key;
                }
                return a.tmplIdx < b.tmplIdx;
            });

            uint32_t distinct = 1;
            for (size_t i = 1; i < pairs.size(); ++i) {
                if (pairs[i].key != pairs[i - 1].key) {
                    ++distinct;
                }
            }

            uint32_t cap = 16u;
            while (cap <= distinct * 2u) {
                cap <<= 1u;
            }
            buckets.assign(cap, LocTmplBucket {0, 0, 0});
            const size_t mask = static_cast<size_t>(cap - 1u);

            size_t i = 0;
            while (i < pairs.size()) {
                const uint32_t key   = pairs[i].key;
                const uint32_t start = static_cast<uint32_t>(tmplIndexList.size());
                size_t         j     = i;
                while (j < pairs.size() && pairs[j].key == key) {
                    tmplIndexList.push_back(pairs[j].tmplIdx);
                    ++j;
                }
                const uint32_t count = static_cast<uint32_t>(j - i);
                size_t         slot  = static_cast<size_t>(HashU32(key)) & mask;
                while (buckets[slot].count != 0) {
                    slot = (slot + 1u) & mask;
                }
                buckets[slot] = LocTmplBucket {key, start, count};
                i             = j;
            }
        };

        std::vector<LocTmplBucket> prefixBuckets;
        std::vector<LocTmplBucket> suffixBuckets;
        buildBucketTable(prefPairs, prefixBuckets);
        buildBucketTable(sufPairs, suffixBuckets);

        const uint32_t unindexedStart = static_cast<uint32_t>(tmplIndexList.size());
        const uint32_t unindexedCount = static_cast<uint32_t>(unindexed.size());
        tmplIndexList.insert(tmplIndexList.end(), unindexed.begin(), unindexed.end());

        const size_t exactOff     = AlignUp8(sizeof(LocBinHeader));
        const size_t hashOff      = AlignUp8(exactOff + exactEntries.size() * sizeof(LocExactEntry));
        const size_t wsOff        = AlignUp8(hashOff + hashSlots.size() * sizeof(LocHashSlot));
        const size_t tmplOff      = AlignUp8(wsOff + wsExactIndices.size() * sizeof(uint32_t));
        const size_t prefBktOff   = AlignUp8(tmplOff + templates.size() * sizeof(LocTemplateEntry));
        const size_t sufBktOff    = AlignUp8(prefBktOff + prefixBuckets.size() * sizeof(LocTmplBucket));
        const size_t tmplIndexOff = AlignUp8(sufBktOff + suffixBuckets.size() * sizeof(LocTmplBucket));
        const size_t poolOff      = AlignUp8(tmplIndexOff + tmplIndexList.size() * sizeof(uint32_t));
        const size_t totalSize    = AlignUp8(poolOff + stringPool.size());

        std::vector<uint8_t> blob(totalSize, 0);

        if (!exactEntries.empty()) {
            std::memcpy(blob.data() + exactOff, exactEntries.data(), exactEntries.size() * sizeof(LocExactEntry));
        }
        if (!hashSlots.empty()) {
            std::memcpy(blob.data() + hashOff, hashSlots.data(), hashSlots.size() * sizeof(LocHashSlot));
        }
        if (!wsExactIndices.empty()) {
            std::memcpy(blob.data() + wsOff, wsExactIndices.data(), wsExactIndices.size() * sizeof(uint32_t));
        }
        if (!templates.empty()) {
            std::memcpy(blob.data() + tmplOff, templates.data(), templates.size() * sizeof(LocTemplateEntry));
        }
        if (!prefixBuckets.empty()) {
            std::memcpy(blob.data() + prefBktOff, prefixBuckets.data(), prefixBuckets.size() * sizeof(LocTmplBucket));
        }
        if (!suffixBuckets.empty()) {
            std::memcpy(blob.data() + sufBktOff, suffixBuckets.data(), suffixBuckets.size() * sizeof(LocTmplBucket));
        }
        if (!tmplIndexList.empty()) {
            std::memcpy(blob.data() + tmplIndexOff, tmplIndexList.data(), tmplIndexList.size() * sizeof(uint32_t));
        }
        if (!stringPool.empty()) {
            std::memcpy(blob.data() + poolOff, stringPool.data(), stringPool.size());
        }

        LocBinHeader hdr {};
        std::memcpy(hdr.magic, kLocBinMagic, sizeof(kLocBinMagic));
        hdr.version              = kLocBinVersion;
        hdr.endian_marker        = kLocBinEndianMarker;
        hdr.source_hash          = sourceHash;
        hdr.total_size           = static_cast<uint32_t>(totalSize);
        hdr.payload_crc32        = ComputeCrc32(blob.data() + sizeof(LocBinHeader), totalSize - sizeof(LocBinHeader));
        hdr.total_entries        = totalEntries;
        hdr.source_file_count    = sourceFileCount;
        hdr.exact_count          = static_cast<uint32_t>(exactEntries.size());
        hdr.template_count       = static_cast<uint32_t>(templates.size());
        hdr.hash_capacity        = hashCap;
        hdr.ws_exact_count       = static_cast<uint32_t>(wsExactIndices.size());
        hdr.ws_exact_len_mask    = wsExactLenMask;
        hdr.prefix_bucket_cap    = static_cast<uint32_t>(prefixBuckets.size());
        hdr.suffix_bucket_cap    = static_cast<uint32_t>(suffixBuckets.size());
        hdr.tmpl_index_count     = static_cast<uint32_t>(tmplIndexList.size());
        hdr.unindexed_start      = unindexedStart;
        hdr.unindexed_count      = unindexedCount;
        hdr.exact_offset         = static_cast<uint32_t>(exactOff);
        hdr.hash_offset          = static_cast<uint32_t>(hashOff);
        hdr.ws_exact_offset      = static_cast<uint32_t>(wsOff);
        hdr.template_offset      = static_cast<uint32_t>(tmplOff);
        hdr.prefix_bucket_offset = static_cast<uint32_t>(prefBktOff);
        hdr.suffix_bucket_offset = static_cast<uint32_t>(sufBktOff);
        hdr.tmpl_index_offset    = static_cast<uint32_t>(tmplIndexOff);
        hdr.string_pool_offset   = static_cast<uint32_t>(poolOff);
        hdr.string_pool_size     = static_cast<uint32_t>(stringPool.size());
        hdr.reserved0            = 0;
        hdr.reserved1            = 0;

        std::memcpy(blob.data(), &hdr, sizeof(hdr));
        return blob;
    }
};

void SaveBlobToCacheDirs(const std::vector<std::string> &cacheDirs, uint64_t sourceHash, const std::vector<uint8_t> &blob)
{
    if (cacheDirs.empty() || blob.size() > kLocBinMaxFileBytes) {
        return;
    }
    const std::string fileName = FormatHex16(sourceHash) + ".locbin";
    for (const std::string &dir : cacheDirs) {
        const std::string fullPath = JoinOsPath(dir, fileName);
        if (WriteFileAtomically(dir, fullPath, blob.data(), blob.size())) {
            return;
        }
    }
}

const char *FormatExactEntry(
    const LocExactEntry *entry,
    const char          *stringPool,
    const char          *var,
    const char          *pRef,
    size_t               m,
    size_t               n,
    char                *buf
)
{
    const char *loc = stringPool + entry->loc_off;
    if (!(m + n)) {
        const size_t copyLen = entry->loc_len < MAX_LOCALIZATION_LENGTH
                                   ? static_cast<size_t>(entry->loc_len)
                                   : static_cast<size_t>(MAX_LOCALIZATION_LENGTH - 1);
        std::memcpy(buf, loc, copyLen);
        buf[copyLen] = '\0';
        bjb_rebreak(var, buf, MAX_LOCALIZATION_LENGTH);
        return buf;
    }

    if (static_cast<size_t>(entry->l1) + m + n < MAX_LOCALIZATION_LENGTH) {
        if (n > 0) {
            std::memcpy(buf, var, n);
        }
        if (entry->l1 > 0) {
            std::memcpy(&buf[n], loc, entry->l1);
        }
        if (m > 0) {
            std::memcpy(&buf[entry->l1 + n], pRef, m);
        }
        buf[entry->l1 + m + n] = '\0';
        bjb_rebreak(var, buf, entry->l1);
        return buf;
    }

    return var;
}

} // namespace

cLocalization::cLocalization()
{
    const std::vector<std::string> cacheDirs = CollectCacheDirs();

    const char *pakManifest  = Cvar_VariableString("fs_pak_manifest_hash");
    const char *pakChecksums = FS_LoadedPakChecksums();
    const char *pakNames     = FS_LoadedPakNames();
    const char *baseGame     = Cvar_VariableString("com_basegame");
    const char *fsBaseGame   = Cvar_VariableString("fs_basegame");
    const char *fsGame       = Cvar_VariableString("fs_game");

    const bool hasPakManifest = (pakManifest && pakManifest[0] != '\0');
    const bool checksumsComplete =
        (pakChecksums && pakNames && std::strlen(pakChecksums) < (BIG_INFO_STRING - 64) &&
         std::strlen(pakNames) < (BIG_INFO_STRING - 64));

    std::vector<LooseFileStamp> looseFiles;
    const bool                  looseScanOk = CollectLooseLocalizationFiles(looseFiles);
    const bool                  canUseManifestKey =
        looseScanOk && (hasPakManifest || (checksumsComplete && pakChecksums[0] != '\0'));

    uint64_t manifestHash = 0;
    if (canUseManifestKey) {
        uint64_t h = Fnv1aUpdateStr(kFnvOffsetBasis, "OMLOCBN1:manifest");
        h          = Fnv1aUpdateU32(h, kLocBinVersion);
        h          = Fnv1aUpdateU32(h, kLocBinEndianMarker);
        h          = Fnv1aUpdateStr(h, hasPakManifest ? pakManifest : "");
        h          = Fnv1aUpdateStr(h, checksumsComplete ? pakChecksums : "");
        h          = Fnv1aUpdateStr(h, checksumsComplete ? pakNames : "");
        h          = Fnv1aUpdateStr(h, baseGame);
        h          = Fnv1aUpdateStr(h, fsBaseGame);
        h          = Fnv1aUpdateStr(h, fsGame);
        h          = Fnv1aUpdateU64(h, static_cast<uint64_t>(looseFiles.size()));
        for (const LooseFileStamp &stamp : looseFiles) {
            h = Fnv1aUpdateStdStr(h, stamp.path);
            h = Fnv1aUpdateU64(h, stamp.size);
            h = Fnv1aUpdateU64(h, static_cast<uint64_t>(stamp.mtimeSec));
            h = Fnv1aUpdateU64(h, static_cast<uint64_t>(stamp.mtimeNsec));
            h = Fnv1aUpdateU64(h, stamp.inode);
        }
        manifestHash = h;

        if (TryLoadFromDiskCache(cacheDirs, manifestHash)) {
            if (m_header->source_file_count > 0) {
                Com_Printf("Loaded %u localization entries\n", m_header->total_entries);
            }
            return;
        }
    }

    int    iFileCount = 0;
    char **ppszFiles  = FS_ListFilteredFiles("global", "txt", "localization*.txt", qfalse, &iFileCount, qtrue);

    if (iFileCount > 1 && ppszFiles) {
        std::qsort(ppszFiles, static_cast<size_t>(iFileCount), sizeof(char *), compare_strings);
    }

    char szFilename[MAX_QPATH];
    Q_strncpyz(szFilename, "global/", sizeof(szFilename));
    std::memset(szFilename + 8, 0, sizeof(szFilename) - 8);
    const size_t iBasePos = std::strlen(szFilename);

    if (!canUseManifestKey) {
        // Content-hash fallback: read files once, check cache by content hash, parse without re-reading on miss.
        struct LoadedSourceFile {
            std::string       qpath;
            std::vector<char> bytes;
            int               length = -1;
        };

        std::vector<LoadedSourceFile> loadedFiles;
        loadedFiles.reserve(iFileCount > 0 ? static_cast<size_t>(iFileCount) : 0u);

        uint64_t contentHash = Fnv1aUpdateStr(kFnvOffsetBasis, "OMLOCBN1:content");
        contentHash          = Fnv1aUpdateU32(contentHash, kLocBinVersion);
        contentHash          = Fnv1aUpdateU32(contentHash, kLocBinEndianMarker);
        contentHash          = Fnv1aUpdateStr(contentHash, baseGame);
        contentHash          = Fnv1aUpdateStr(contentHash, fsBaseGame);
        contentHash          = Fnv1aUpdateStr(contentHash, fsGame);
        contentHash          = Fnv1aUpdateU32(contentHash, static_cast<uint32_t>(iFileCount > 0 ? iFileCount : 0));

        for (int i = 0; i < iFileCount; ++i) {
            Q_strncpyz(szFilename + iBasePos, ppszFiles[i], sizeof(szFilename) - iBasePos);

            LoadedSourceFile src;
            src.qpath = szFilename;

            void      *rawBuf = nullptr;
            const long len    = FS_ReadFileEx(szFilename, &rawBuf, qtrue);
            if (len >= 0 && rawBuf && len <= INT_MAX - 1) {
                src.length = static_cast<int>(len);
                src.bytes.resize(static_cast<size_t>(len) + 1u);
                if (len > 0) {
                    std::memcpy(src.bytes.data(), rawBuf, static_cast<size_t>(len));
                }
                src.bytes[static_cast<size_t>(len)] = '\0';
                FS_FreeFile(rawBuf);

                contentHash = Fnv1aUpdateStdStr(contentHash, src.qpath);
                contentHash = Fnv1aUpdateU64(contentHash, static_cast<uint64_t>(len));
                contentHash = Fnv1aUpdateU64(
                    contentHash, Fnv1aUpdate(kFnvOffsetBasis, src.bytes.data(), static_cast<size_t>(len))
                );
            } else {
                if (rawBuf) {
                    FS_FreeFile(rawBuf);
                }
                src.length  = -1;
                contentHash = Fnv1aUpdateStdStr(contentHash, src.qpath);
                contentHash = Fnv1aUpdateU64(contentHash, UINT64_MAX);
            }

            loadedFiles.push_back(std::move(src));
        }

        if (ppszFiles) {
            FS_FreeFileList(ppszFiles);
            ppszFiles = nullptr;
        }

        if (TryLoadFromDiskCache(cacheDirs, contentHash)) {
            if (m_header->source_file_count > 0) {
                Com_Printf("Loaded %u localization entries\n", m_header->total_entries);
            }
            return;
        }

        Com_Printf("-- Localization: I see %d localization files\n", iFileCount);
        LocBuilder builder;
        for (LoadedSourceFile &src : loadedFiles) {
            Com_Printf("--- Localization: reading file %s\n", src.qpath.c_str());
            Com_Printf("Loading Localization File %s\n", src.qpath.c_str());
            if (src.length < 0) {
                Com_Printf("--- Error: File Not Found\n");
                continue;
            }
            builder.ParseBuffer(src.qpath.c_str(), src.bytes.data(), src.length);
        }

        m_ownedBlob = builder.FinalizeBlob(contentHash);
        BindBlob(m_ownedBlob.data());
        if (!builder.hasIncludes) {
            SaveBlobToCacheDirs(cacheDirs, contentHash, m_ownedBlob);
        }
        return;
    }

    // Cold manifest build: stream one file at a time (immediately releasing Hunk temp memory before TikiScript::Parse).
    Com_Printf("-- Localization: I see %d localization files\n", iFileCount);
    LocBuilder        builder;
    std::vector<char> fileBuf;

    for (int i = 0; i < iFileCount; ++i) {
        Q_strncpyz(szFilename + iBasePos, ppszFiles[i], sizeof(szFilename) - iBasePos);
        Com_Printf("--- Localization: reading file %s\n", szFilename);
        Com_Printf("Loading Localization File %s\n", szFilename);

        void      *rawBuf = nullptr;
        const long len    = FS_ReadFileEx(szFilename, &rawBuf, qtrue);
        if (len < 0 || !rawBuf || len > INT_MAX - 1) {
            if (rawBuf) {
                FS_FreeFile(rawBuf);
            }
            Com_Printf("--- Error: File Not Found\n");
            continue;
        }

        fileBuf.resize(static_cast<size_t>(len) + 1u);
        if (len > 0) {
            std::memcpy(fileBuf.data(), rawBuf, static_cast<size_t>(len));
        }
        fileBuf[static_cast<size_t>(len)] = '\0';
        FS_FreeFile(rawBuf);

        builder.ParseBuffer(szFilename, fileBuf.data(), static_cast<int>(len));
    }

    if (ppszFiles) {
        FS_FreeFileList(ppszFiles);
    }

    m_ownedBlob = builder.FinalizeBlob(manifestHash);
    BindBlob(m_ownedBlob.data());
    if (!builder.hasIncludes) {
        SaveBlobToCacheDirs(cacheDirs, manifestHash, m_ownedBlob);
    }
}

cLocalization::~cLocalization()
{
    UnmapBlob();
}

void cLocalization::UnmapBlob()
{
#ifndef _WIN32
    if (m_mmapPtr != nullptr) {
        munmap(m_mmapPtr, m_mmapSize);
        m_mmapPtr  = nullptr;
        m_mmapSize = 0;
    }
#else
    m_mmapPtr  = nullptr;
    m_mmapSize = 0;
#endif
    m_ownedBlob.clear();
    m_header           = nullptr;
    m_exactEntries     = nullptr;
    m_hashSlots        = nullptr;
    m_wsExactIndices   = nullptr;
    m_templates        = nullptr;
    m_prefixBuckets    = nullptr;
    m_suffixBuckets    = nullptr;
    m_tmplIndexList    = nullptr;
    m_stringPool       = nullptr;
    m_exactCount       = 0;
    m_hashMask         = 0;
    m_wsExactCount     = 0;
    m_wsExactLenMask   = 0;
    m_templateCount    = 0;
    m_prefixBucketMask = 0;
    m_suffixBucketMask = 0;
    m_unindexedStart   = 0;
    m_unindexedCount   = 0;
}

void cLocalization::BindBlob(const uint8_t *data)
{
    const auto *hdr    = reinterpret_cast<const LocBinHeader *>(data);
    m_header           = hdr;
    m_exactEntries     = reinterpret_cast<const LocExactEntry *>(data + hdr->exact_offset);
    m_hashSlots        = reinterpret_cast<const LocHashSlot *>(data + hdr->hash_offset);
    m_wsExactIndices   = reinterpret_cast<const uint32_t *>(data + hdr->ws_exact_offset);
    m_templates        = reinterpret_cast<const LocTemplateEntry *>(data + hdr->template_offset);
    m_prefixBuckets    = reinterpret_cast<const LocTmplBucket *>(data + hdr->prefix_bucket_offset);
    m_suffixBuckets    = reinterpret_cast<const LocTmplBucket *>(data + hdr->suffix_bucket_offset);
    m_tmplIndexList    = reinterpret_cast<const uint32_t *>(data + hdr->tmpl_index_offset);
    m_stringPool       = reinterpret_cast<const char *>(data + hdr->string_pool_offset);
    m_exactCount       = hdr->exact_count;
    m_hashMask         = hdr->hash_capacity > 0 ? static_cast<size_t>(hdr->hash_capacity - 1u) : 0u;
    m_wsExactCount     = hdr->ws_exact_count;
    m_wsExactLenMask   = hdr->ws_exact_len_mask;
    m_templateCount    = hdr->template_count;
    m_prefixBucketMask = hdr->prefix_bucket_cap > 0 ? static_cast<size_t>(hdr->prefix_bucket_cap - 1u) : 0u;
    m_suffixBucketMask = hdr->suffix_bucket_cap > 0 ? static_cast<size_t>(hdr->suffix_bucket_cap - 1u) : 0u;
    m_unindexedStart   = hdr->unindexed_start;
    m_unindexedCount   = hdr->unindexed_count;
}

bool cLocalization::TryLoadFromDiskCache(const std::vector<std::string> &cacheDirs, uint64_t sourceHash)
{
    if (cacheDirs.empty()) {
        return false;
    }
    const std::string fileName = FormatHex16(sourceHash) + ".locbin";
    for (const std::string &dir : cacheDirs) {
        if (TryLoadCacheFile(JoinOsPath(dir, fileName), sourceHash)) {
            return true;
        }
    }
    return false;
}

bool cLocalization::TryLoadCacheFile(const std::string &path, uint64_t expectedHash)
{
#ifdef _WIN32
    struct _stat64 st;
    if (_stat64(path.c_str(), &st) != 0 || (st.st_mode & _S_IFREG) == 0) {
        return false;
    }
    if (st.st_size < static_cast<int64_t>(sizeof(LocBinHeader)) ||
        st.st_size > static_cast<int64_t>(kLocBinMaxFileBytes)) {
        return false;
    }
    const size_t fileSize = static_cast<size_t>(st.st_size);

    FILE *fp = std::fopen(path.c_str(), "rb");
    if (!fp) {
        return false;
    }

    std::vector<uint8_t> buf(fileSize);
    const size_t         nRead = std::fread(buf.data(), 1, fileSize, fp);
    std::fclose(fp);

    if (nRead != fileSize || !ValidateLocBin(buf.data(), fileSize, expectedHash)) {
        return false;
    }

    m_ownedBlob = std::move(buf);
    BindBlob(m_ownedBlob.data());
    return true;
#else
    const int fd = open(path.c_str(), O_RDONLY);
    if (fd < 0) {
        return false;
    }

    struct stat st;
    if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size < static_cast<off_t>(sizeof(LocBinHeader)) ||
        st.st_size > static_cast<off_t>(kLocBinMaxFileBytes)) {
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
    if (!ValidateLocBin(bytes, fileSize, expectedHash)) {
        munmap(mapped, fileSize);
        return false;
    }

    m_mmapPtr  = mapped;
    m_mmapSize = fileSize;
    BindBlob(bytes);
    return true;
#endif
}

const char *cLocalization::TryMatchSingleTemplate(
    const LocTemplateEntry &t,
    const char             *pVar,
    size_t                  o,
    const char             *var,
    size_t                  l,
    const char             *pRef,
    size_t                  m,
    size_t                  n,
    char                   *buf
) const
{
    const char *refStr = m_stringPool + t.ref_off;
    if (t.r1 > 0 && bjb_strnscmp(pVar, refStr, static_cast<size_t>(t.r1)) != 0) {
        return nullptr;
    }

    const char *pSrc    = &pVar[t.r1];
    const char *pArg2   = nullptr;
    intptr_t    nAfter  = 0;
    intptr_t    nBefore = -1;

    if (t.r3 >= 0) {
        if (t.r2 > 100) {
            return nullptr;
        }

        const char *pAfter = refStr + t.r1 + 3;
        const char *pMid   = m_stringPool + t.mid_off;

        const char *pArg1 = std::strstr(pSrc, pMid);
        if (!pArg1) {
            return nullptr;
        }

        nAfter = pArg1 - pSrc;
        pArg2  = &pArg1[t.r2];

        if (t.r3 > 0) {
            const size_t remaining = static_cast<size_t>((var + l) - pArg2);
            if (remaining < static_cast<size_t>(t.r3)) {
                return nullptr;
            }

            if (bjb_strnscmp(&pVar[o - static_cast<size_t>(t.r3)], &pAfter[t.r2 + 3], static_cast<size_t>(t.r3)) != 0) {
                return nullptr;
            }

            nBefore = &pVar[o - static_cast<size_t>(t.r3)] - pArg2;
        } else {
            nBefore = static_cast<intptr_t>(o) - (pArg2 - pVar);
        }
    } else {
        if (t.r2 > 0) {
            if (bjb_strnscmp(&pVar[o - static_cast<size_t>(t.r2)], refStr + t.r1 + 3, static_cast<size_t>(t.r2)) != 0) {
                return nullptr;
            }

            nAfter = &pVar[o - static_cast<size_t>(t.r2)] - pSrc;
        } else {
            nAfter = static_cast<intptr_t>(o) - t.r1;
        }

        pArg2   = nullptr;
        nBefore = -1;
    }

    const char *locStr = m_stringPool + t.loc_off;
    intptr_t    n1     = 0;
    intptr_t    n2     = 0;

    if (n > 0) {
        if (n >= MAX_LOCALIZATION_LENGTH) {
            return nullptr;
        }
        std::memcpy(buf, var, n);
        n2 = static_cast<intptr_t>(n);
    }

    if (t.l1 >= 0) {
        if (t.l1 + n2 >= MAX_LOCALIZATION_LENGTH) {
            return nullptr;
        }
        if (t.l1 > 0) {
            std::memcpy(&buf[n2], locStr, static_cast<size_t>(t.l1));
        }
        n2 += t.l1;
        n1 = t.l1 + 3;
    }

    if (nAfter >= 0) {
        if (nAfter + n2 >= MAX_LOCALIZATION_LENGTH) {
            return nullptr;
        }
        if (nAfter > 0) {
            std::memcpy(&buf[n2], pSrc, static_cast<size_t>(nAfter));
        }
        n2 += nAfter;
    }

    if (t.l2 >= 0) {
        if (t.l2 + n2 >= MAX_LOCALIZATION_LENGTH) {
            return nullptr;
        }
        if (t.l2 > 0) {
            std::memcpy(&buf[n2], &locStr[n1], static_cast<size_t>(t.l2));
        }
        n2 += t.l2;
        n1 += t.l2 + 3;
    }

    if (nBefore >= 0) {
        if (nBefore + n2 >= MAX_LOCALIZATION_LENGTH) {
            return nullptr;
        }
        if (nBefore > 0) {
            std::memcpy(&buf[n2], pArg2, static_cast<size_t>(nBefore));
        }
        n2 += nBefore;
    }

    if (t.l3 >= 0) {
        if (t.l3 + n2 >= MAX_LOCALIZATION_LENGTH) {
            return nullptr;
        }
        if (t.l3 > 0) {
            std::memcpy(&buf[n2], &locStr[n1], static_cast<size_t>(t.l3));
        }
        n2 += t.l3;
    }

    if (m == 0 || static_cast<intptr_t>(m) + n2 < MAX_LOCALIZATION_LENGTH) {
        if (static_cast<intptr_t>(m) + n2 < MAX_LOCALIZATION_LENGTH && m > 0) {
            std::memcpy(&buf[n2], pRef, m);
            n2 += static_cast<intptr_t>(m);
        }

        buf[n2] = '\0';
        bjb_rebreak(var, buf, static_cast<size_t>(n2));
        return buf;
    }

    return nullptr;
}

const char *cLocalization::MatchTemplates(
    const char *pVar,
    size_t      o,
    const char *var,
    size_t      l,
    const char *pRef,
    size_t      m,
    size_t      n,
    bool        queryHasCtrlWs,
    uint32_t    limitIdx,
    uint32_t    maxDeclOrder,
    char       *buf
) const
{
    uint32_t queryPrefix4 = 0;
    uint32_t querySuffix4 = 0;
    if (o >= 4) {
        std::memcpy(&queryPrefix4, pVar, 4);
        std::memcpy(&querySuffix4, pVar + o - 4, 4);
    }

    bool     haveCharMask  = false;
    uint64_t queryCharMask = 0;
    auto     ensureCharMask = [&]() -> uint64_t {
        if (!haveCharMask) {
            uint64_t mask = 0;
            for (size_t k = 0; k < o; ++k) {
                mask |= (1ULL << (static_cast<unsigned char>(pVar[k]) & 63u));
            }
            queryCharMask = mask;
            haveCharMask  = true;
        }
        return queryCharMask;
    };

    if (!queryHasCtrlWs) {
        // Fast O(1) bucket lookup for prefix4 and suffix4, merged in strict declaration order
        // with the small unindexed fallback slice (0 entries in AA, 18 in SH/BT).
        const uint32_t *pSlice = nullptr;
        uint32_t        pCount = 0;
        const uint32_t *sSlice = nullptr;
        uint32_t        sCount = 0;

        if (o >= 4) {
            if (m_prefixBucketMask != 0) {
                size_t slot = static_cast<size_t>(HashU32(queryPrefix4)) & m_prefixBucketMask;
                for (;;) {
                    const LocTmplBucket &b = m_prefixBuckets[slot];
                    if (b.count == 0) {
                        break;
                    }
                    if (b.key == queryPrefix4) {
                        pSlice = m_tmplIndexList + b.start;
                        pCount = b.count;
                        break;
                    }
                    slot = (slot + 1u) & m_prefixBucketMask;
                }
            }

            if (m_suffixBucketMask != 0) {
                size_t slot = static_cast<size_t>(HashU32(querySuffix4)) & m_suffixBucketMask;
                for (;;) {
                    const LocTmplBucket &b = m_suffixBuckets[slot];
                    if (b.count == 0) {
                        break;
                    }
                    if (b.key == querySuffix4) {
                        sSlice = m_tmplIndexList + b.start;
                        sCount = b.count;
                        break;
                    }
                    slot = (slot + 1u) & m_suffixBucketMask;
                }
            }
        }

        const uint32_t *uSlice = m_tmplIndexList + m_unindexedStart;
        const uint32_t  uCount = m_unindexedCount;

        if (pCount == 0 && sCount == 0 && uCount == 0) {
            return nullptr;
        }

        uint32_t pi = 0;
        uint32_t si = 0;
        uint32_t ui = 0;

        for (;;) {
            const uint32_t pNext = (pi < pCount) ? pSlice[pi] : UINT32_MAX;
            const uint32_t sNext = (si < sCount) ? sSlice[si] : UINT32_MAX;
            const uint32_t uNext = (ui < uCount) ? uSlice[ui] : UINT32_MAX;

            uint32_t ti = pNext;
            int      src = 0;
            if (sNext < ti) {
                ti  = sNext;
                src = 1;
            }
            if (uNext < ti) {
                ti  = uNext;
                src = 2;
            }
            if (ti >= limitIdx) {
                break;
            }
            if (src == 0) {
                ++pi;
            } else if (src == 1) {
                ++si;
            } else {
                ++ui;
            }

            const LocTemplateEntry &t = m_templates[ti];
            if (t.decl_order >= maxDeclOrder) {
                break;
            }
            if (static_cast<size_t>(t.min_len) > o) {
                continue;
            }
            if (src == 0 && (t.flags & kTmplFlagHasSuffix4) != 0 && querySuffix4 != t.suffix4) {
                continue;
            }
            if (t.mid_char_mask != 0 && (ensureCharMask() & t.mid_char_mask) != t.mid_char_mask) {
                continue;
            }

            if (const char *res = TryMatchSingleTemplate(t, pVar, o, var, l, pRef, m, n, buf)) {
                return res;
            }
        }
        return nullptr;
    }

    // Rare path: pVar contains interior \t/\n/\v/\f/\r.
    for (uint32_t i = 0; i < limitIdx; ++i) {
        const LocTemplateEntry &t = m_templates[i];
        if (t.decl_order >= maxDeclOrder) {
            break;
        }
        if (static_cast<size_t>(t.min_len) > o) {
            continue;
        }
        if ((t.flags & kTmplFlagPrefixNoWs) != 0 && queryPrefix4 != t.prefix4) {
            continue;
        }
        if ((t.flags & kTmplFlagSuffixNoWs) != 0 && querySuffix4 != t.suffix4) {
            continue;
        }
        if (t.mid_char_mask != 0 && (ensureCharMask() & t.mid_char_mask) != t.mid_char_mask) {
            continue;
        }

        if (const char *res = TryMatchSingleTemplate(t, pVar, o, var, l, pRef, m, n, buf)) {
            return res;
        }
    }

    return nullptr;
}

const char *cLocalization::ConvertString(const char *var)
{
    if (!var || !*var) {
        return var;
    }

    const size_t l = std::strlen(var);
    size_t       o = l;

    while (o && var[o - 1] < ' ') {
        o--;
    }

    const char  *pRef = &var[o];
    const char  *pVar = var;
    const size_t m    = l - o;
    size_t       n    = 0;

    while (o && static_cast<unsigned char>(*pVar) < ' ') {
        o--;
        pVar++;
        n++;
    }

    char *buf = global_buf[(buf_index++) % LOCALIZATION_NUM_BUFFERS];

    uint64_t queryHash = kFnvOffsetBasis;
    uint32_t ctrlWsAcc = 0;
    for (size_t k = 0; k < o; ++k) {
        const unsigned char ch = static_cast<unsigned char>(pVar[k]);
        queryHash ^= ch;
        queryHash *= kFnvPrime;
        ctrlWsAcc |= static_cast<uint32_t>(IsCtrlSpace(ch));
    }
    const bool queryHasCtrlWs = (ctrlWsAcc != 0);

    const LocExactEntry *bestExact = nullptr;

    if (!queryHasCtrlWs) {
        if (m_hashMask != 0) {
            size_t slotIdx = static_cast<size_t>(queryHash) & m_hashMask;
            for (;;) {
                const LocHashSlot &slot = m_hashSlots[slotIdx];
                if (slot.entry_idx == kLocBinEmptySlot) {
                    break;
                }
                if (slot.hash == queryHash && slot.ref_len == o) {
                    const LocExactEntry &cand = m_exactEntries[slot.entry_idx];
                    if (o == 0 || std::memcmp(pVar, m_stringPool + cand.ref_off, o) == 0) {
                        bestExact = &cand;
                        break;
                    }
                }
                slotIdx = (slotIdx + 1u) & m_hashMask;
            }
        }

        if (m_wsExactCount != 0 && ((m_wsExactLenMask >> (o & 63u)) & 1ULL) != 0) {
            const uint32_t limitOrder = bestExact ? bestExact->decl_order : UINT32_MAX;
            for (uint32_t i = 0; i < m_wsExactCount; ++i) {
                const LocExactEntry &cand = m_exactEntries[m_wsExactIndices[i]];
                if (cand.decl_order >= limitOrder) {
                    break;
                }
                if (cand.r1 == o && bjb_strnscmp(pVar, m_stringPool + cand.ref_off, o) == 0) {
                    bestExact = &cand;
                    break;
                }
            }
        }
    } else {
        for (uint32_t i = 0; i < m_exactCount; ++i) {
            const LocExactEntry &cand = m_exactEntries[i];
            if (cand.r1 == o && bjb_strnscmp(pVar, m_stringPool + cand.ref_off, o) == 0) {
                bestExact = &cand;
                break;
            }
        }
    }

    if (bestExact != nullptr) {
        const bool entryHasCtrlWs  = (bestExact->flags & kExactFlagHasCtrlWs) != 0;
        const bool needShadowCheck = queryHasCtrlWs || entryHasCtrlWs || (bestExact->shadow_tmpl_limit != 0);
        if (!needShadowCheck) {
            return FormatExactEntry(bestExact, m_stringPool, var, pRef, m, n, buf);
        }

        const uint32_t tmplLimit = (queryHasCtrlWs || entryHasCtrlWs) ? m_templateCount : bestExact->shadow_tmpl_limit;
        if (const char *res =
                MatchTemplates(pVar, o, var, l, pRef, m, n, queryHasCtrlWs, tmplLimit, bestExact->decl_order, buf)) {
            return res;
        }
        return FormatExactEntry(bestExact, m_stringPool, var, pRef, m, n, buf);
    }

    if (m_templateCount != 0) {
        if (const char *res =
                MatchTemplates(pVar, o, var, l, pRef, m, n, queryHasCtrlWs, m_templateCount, UINT32_MAX, buf)) {
            return res;
        }
    }

    if (!developer || !developer->integer || !var[0] || !var[1]) {
        return var;
    }

    size_t idx = 0;
    while (var[idx] < 0 || !IsAsciiSpace(static_cast<unsigned char>(var[idx]))) {
        idx++;
        if (!var[idx]) {
            return var;
        }
    }

    if (m_missing.emplace(var).second) {
        Com_DPrintf("LOCALIZATION ERROR: '%s' does not have a localization entry\n", var);
    }

    return var;
}
