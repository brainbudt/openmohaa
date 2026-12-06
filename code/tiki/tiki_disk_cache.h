/*
===========================================================================
Copyright (C) 2024 the OpenMoHAA team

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

// tiki_disk_cache.h : Internal helpers for persistent TIKI / SKD binary caches

#pragma once

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>
#ifdef _WIN32
#    include <process.h>
#else
#    include <unistd.h>
#endif

#include "q_shared.h"
#include "qcommon.h"

namespace tiki_cache_detail {

inline uint64_t Fnv1a64Update(uint64_t hash, const void *data, size_t len)
{
    const uint8_t *p = static_cast<const uint8_t *>(data);
    for (size_t i = 0; i < len; i++) {
        hash ^= p[i];
        hash *= 1099511628211ULL;
    }
    return hash;
}

inline uint64_t Fnv1a64(const void *data, size_t len)
{
    return Fnv1a64Update(14695981039346656037ULL, data, len);
}

inline void CanonicalizePath(const char *path, std::string& out)
{
    out.clear();
    if (!path) {
        return;
    }
    while (*path == '/' || *path == '\\') {
        ++path;
    }
    out.reserve(strlen(path));
    bool prevSlash = false;
    for (const unsigned char *p = reinterpret_cast<const unsigned char *>(path); *p; ++p) {
        unsigned char c = *p;
        if (c == '\\' || c == '/') {
            if (!prevSlash) {
                out.push_back('/');
                prevSlash = true;
            }
            continue;
        }
        prevSlash = false;
        if (c >= 'A' && c <= 'Z') {
            c = static_cast<unsigned char>(c + ('a' - 'A'));
        }
        out.push_back(static_cast<char>(c));
    }
}

inline bool StripTrailingSlashes(const char *src, char *baseOut, size_t baseOutSize)
{
    if (!src || !src[0] || baseOutSize == 0) {
        return false;
    }

    Q_strncpyz(baseOut, src, baseOutSize);
    size_t len = strlen(baseOut);
    while (len > 1 && (baseOut[len - 1] == '/' || baseOut[len - 1] == '\\')) {
#ifdef _WIN32
        if (len == 3 && baseOut[1] == ':') {
            break;
        }
#endif
        baseOut[--len] = '\0';
    }
    return len > 0;
}

inline const char *GetDiskCacheBaseDir()
{
    if (!FS_Initialized()) {
        return NULL;
    }

    static cvar_t *s_assetCache = NULL;
    if (!s_assetCache) {
        s_assetCache = Cvar_Get("com_assetCache", "1", CVAR_ARCHIVE);
    }
    if (!s_assetCache || !s_assetCache->integer) {
        return NULL;
    }

    static cvar_t *s_rCache = NULL;
    if (!s_rCache) {
        s_rCache = Cvar_FindVar("r_cache");
    }
    if (s_rCache && !s_rCache->integer) {
        return NULL;
    }

    const char *baseDir = Cvar_VariableString("fs_homestatepath");
    if (!baseDir || !baseDir[0]) {
        baseDir = Cvar_VariableString("fs_homedatapath");
    }
    if (!baseDir || !baseDir[0]) {
        return NULL;
    }

    return baseDir;
}

inline bool BuildCacheFilePath(
    const char *baseDir,
    const char *subdir,
    uint64_t    pathHash,
    const char *ext,
    char       *outPath,
    size_t      outSize
)
{
    char base[MAX_OSPATH];
    if (!StripTrailingSlashes(baseDir, base, sizeof(base))) {
        return false;
    }

    const int n = Q_snprintf(
        outPath,
        outSize,
        "%s%ccache%cv1%c%s%c%016llx.%s",
        base,
        PATH_SEP,
        PATH_SEP,
        PATH_SEP,
        subdir,
        PATH_SEP,
        static_cast<unsigned long long>(pathHash),
        ext
    );
    return n > 0 && static_cast<size_t>(n) < outSize;
}

inline bool EnsureCacheSubdir(const char *baseDir, const char *subdir)
{
    char base[MAX_OSPATH];
    if (!StripTrailingSlashes(baseDir, base, sizeof(base))) {
        return false;
    }

    char dirCache[MAX_OSPATH];
    char dirV1[MAX_OSPATH];
    char dirSub[MAX_OSPATH];

    const int n1 = Q_snprintf(dirCache, sizeof(dirCache), "%s%ccache", base, PATH_SEP);
    const int n2 = Q_snprintf(dirV1, sizeof(dirV1), "%s%cv1", dirCache, PATH_SEP);
    const int n3 = Q_snprintf(dirSub, sizeof(dirSub), "%s%c%s", dirV1, PATH_SEP, subdir);

    if (n1 <= 0 || static_cast<size_t>(n1) >= sizeof(dirCache) || n2 <= 0
        || static_cast<size_t>(n2) >= sizeof(dirV1) || n3 <= 0
        || static_cast<size_t>(n3) >= sizeof(dirSub)) {
        return false;
    }

    Sys_Mkdir(base);
    return Sys_Mkdir(dirCache) && Sys_Mkdir(dirV1) && Sys_Mkdir(dirSub);
}

inline uint32_t CurrentProcessId()
{
#ifdef _WIN32
    return static_cast<uint32_t>(_getpid());
#else
    return static_cast<uint32_t>(getpid());
#endif
}

inline bool ReadWholeOsFile(const char *filePath, std::vector<uint8_t>& out, size_t minSize, size_t maxSize)
{
    FILE *fp = Sys_FOpen(filePath, "rb");
    if (!fp) {
        return false;
    }

    if (fseek(fp, 0, SEEK_END) != 0) {
        fclose(fp);
        return false;
    }
    const long fileLen = ftell(fp);
    if (fileLen < 0 || static_cast<size_t>(fileLen) < minSize || static_cast<size_t>(fileLen) > maxSize
        || fseek(fp, 0, SEEK_SET) != 0) {
        fclose(fp);
        return false;
    }

    out.resize(static_cast<size_t>(fileLen));
    if (!out.empty() && fread(out.data(), 1, out.size(), fp) != out.size()) {
        fclose(fp);
        out.clear();
        return false;
    }

    fclose(fp);
    return true;
}

inline bool WriteCacheFileAtomic(const char *finalPath, const void *data, size_t size)
{
    static std::atomic<uint32_t> s_tmpSeq {0};
    const uint32_t               seq = s_tmpSeq.fetch_add(1u, std::memory_order_relaxed);
    char                         tmpPath[MAX_OSPATH];
    const int                    tmpLen = Q_snprintf(
        tmpPath,
        sizeof(tmpPath),
        "%s.tmp.%u.%u",
        finalPath,
        static_cast<unsigned>(CurrentProcessId()),
        static_cast<unsigned>(seq)
    );
    if (tmpLen <= 0 || static_cast<size_t>(tmpLen) >= sizeof(tmpPath)) {
        return false;
    }

    FILE *fp = Sys_FOpen(tmpPath, "wb");
    if (!fp) {
        return false;
    }

    const size_t written = size > 0 ? fwrite(data, 1, size, fp) : 0;
    const int    closed  = fclose(fp);
    if (written != size || closed != 0) {
        remove(tmpPath);
        return false;
    }

    if (rename(tmpPath, finalPath) != 0) {
#ifdef _WIN32
        remove(finalPath);
        if (rename(tmpPath, finalPath) != 0) {
            remove(tmpPath);
            return false;
        }
#else
        remove(tmpPath);
        return false;
#endif
    }

    return true;
}

} // namespace tiki_cache_detail

// Defined in tiki_files.cpp (shared across tiki_skel.cpp, tiki_files.cpp, and tiki_cache.cpp).
bool TIKI_ProbeLooseFile(const char *qpath, uint64_t *outSize, int64_t *outMtime);
void TIKI_ResetLooseFileCache(void);
