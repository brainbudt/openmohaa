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

/**
 * @file navigation_recast_load.cpp
 * @brief Modern navigation system using Recast and Detour.
 *
 * Parse BSP file, get surface triangles and rasterize them to create a navigation mesh.
 */

#include "g_local.h"
#include "navigation_recast_load.h"
#include "navigation_recast_load_ext.h"
#include "navigation_recast_obstacle.h"
#include "navigation_recast_path.h"
#include "navigation_recast_config.h"
#include "navigation_recast_config_ext.h"
#include "navigation_recast_helpers.h"
#include "navigation_recast_debug.h"
#include "../qcommon/qfiles.h"
#include "../script/scriptexception.h"
#include "entity.h"
#include "misc.h"
#include "navigate.h"
#include "debuglines.h"
#include "level.h"

#include <algorithm>
#include <cctype>
#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <memory>
#include <string>
#include <vector>

#ifdef _WIN32
#    include <direct.h>
#    include <process.h>
#    include <sys/stat.h>
#else
#    include <sys/stat.h>
#    include <unistd.h>
#endif

#include "Recast.h"
#include "DetourNavMesh.h"
#include "DetourNavMeshBuilder.h"
#include "DetourNavMeshQuery.h"
#include "DetourNode.h"

NavigationMap navigationMap;

namespace {

static constexpr char     kRnavMagic[8]       = {'O', 'M', 'R', 'N', 'A', 'V', '0', '1'};
static constexpr uint32_t kRnavFormatVersion  = 1;
static constexpr uint32_t kRnavMaxPayloadSize = 128u * 1024u * 1024u;
static constexpr int      kNavMeshMaxTiles    = 32;
static constexpr int      kNavMeshMaxPolys    = 32768;

struct RnavCacheHeader {
    char     magic[8];
    uint32_t version;
    uint32_t reserved;
    uint64_t key64;
    uint32_t navDataSize;
    uint32_t payloadCrc32;
};

static_assert(sizeof(RnavCacheHeader) == 32, "RnavCacheHeader must be 32 bytes");

static uint32_t ComputeCrc32(const void *data, size_t len)
{
    static uint32_t table[256];
    static bool     tableInit = false;

    if (!tableInit) {
        for (uint32_t i = 0; i < 256; i++) {
            uint32_t c = i;
            for (int bit = 0; bit < 8; bit++) {
                c = (c & 1u) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
            }
            table[i] = c;
        }
        tableInit = true;
    }

    const unsigned char *bytes = static_cast<const unsigned char *>(data);
    uint32_t             crc   = 0xFFFFFFFFu;
    for (size_t i = 0; i < len; i++) {
        crc = table[(crc ^ bytes[i]) & 0xFFu] ^ (crc >> 8);
    }
    return crc ^ 0xFFFFFFFFu;
}

static void Fnv1aUpdateBytes(uint64_t& h, const void *data, size_t len)
{
    const unsigned char *bytes = static_cast<const unsigned char *>(data);
    for (size_t i = 0; i < len; i++) {
        h ^= static_cast<uint64_t>(bytes[i]);
        h *= 1099511628211ULL;
    }
}

template<typename T>
static void Fnv1aUpdatePod(uint64_t& h, const T& value)
{
    Fnv1aUpdateBytes(h, &value, sizeof(T));
}

static uint32_t FloatToCanonicalBits(float v)
{
    if (v == 0.0f) {
        v = 0.0f;
    }
    uint32_t bits = 0;
    memcpy(&bits, &v, sizeof(bits));
    return bits;
}

static void Fnv1aUpdateFloat(uint64_t& h, float v)
{
    const uint32_t bits = FloatToCanonicalBits(v);
    Fnv1aUpdatePod(h, bits);
}

static void Fnv1aUpdateString(uint64_t& h, const std::string& s)
{
    const uint32_t len = static_cast<uint32_t>(s.size());
    Fnv1aUpdatePod(h, len);
    if (len > 0) {
        Fnv1aUpdateBytes(h, s.data(), len);
    }
}

static void Fnv1aUpdateCStr(uint64_t& h, const char *s)
{
    const uint32_t len = s ? static_cast<uint32_t>(strlen(s)) : 0u;
    Fnv1aUpdatePod(h, len);
    if (len > 0) {
        Fnv1aUpdateBytes(h, s, len);
    }
}

static uint64_t Fnv1aFinalize(uint64_t h)
{
    h ^= h >> 33;
    h *= 0xff51afd7ed558ccdULL;
    h ^= h >> 33;
    h *= 0xc4ceb9fe1a85ec53ULL;
    h ^= h >> 33;
    return h;
}

static std::string NormalizeMapPath(const char *mapname)
{
    std::string out;
    if (!mapname) {
        return out;
    }

    out.reserve(strlen(mapname));
    for (const unsigned char *p = reinterpret_cast<const unsigned char *>(mapname); *p; p++) {
        char c = static_cast<char>(std::tolower(*p));
        if (c == '\\') {
            c = '/';
        }
        if (out.empty() && c == '/') {
            continue;
        }
        out.push_back(c);
    }
    return out;
}

static std::string SanitizeMapStem(const std::string& normalizedMap)
{
    std::string stem = normalizedMap;
    if (stem.size() > 5 && stem.compare(0, 5, "maps/") == 0) {
        stem.erase(0, 5);
    }
    if (stem.size() > 4 && stem.compare(stem.size() - 4, 4, ".bsp") == 0) {
        stem.erase(stem.size() - 4);
    }

    std::string sanitized;
    sanitized.reserve(stem.size());
    for (char c : stem) {
        if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '_' || c == '-') {
            sanitized.push_back(c);
        } else {
            sanitized.push_back('_');
        }
        if (sanitized.size() >= 96) {
            break;
        }
    }

    if (sanitized.empty()) {
        return "map";
    }
    return sanitized;
}

static uint64_t ComputeRecastConfigHash()
{
    uint64_t h = 14695981039346656037ULL;

    Fnv1aUpdatePod(h, kRnavFormatVersion);
    const uint32_t endianMarker = 0x01020304u;
    Fnv1aUpdatePod(h, endianMarker);

    // Core Recast configuration constants (navigation_recast_config.h)
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::recastCellSize);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::recastCellHeight);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::agentHeight);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::agentMaxClimb);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::agentMaxSlope);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::agentRadius);
    Fnv1aUpdatePod(h, static_cast<int32_t>(NavigationMapConfiguration::regionMinSize));
    Fnv1aUpdatePod(h, static_cast<int32_t>(NavigationMapConfiguration::regionMergeSize));
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::edgeMaxLen);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::edgeMaxError);
    Fnv1aUpdatePod(h, static_cast<int32_t>(NavigationMapConfiguration::vertsPerPoly));
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::detailSampleDist);
    Fnv1aUpdateFloat(h, NavigationMapConfiguration::detailSampleMaxError);
    Fnv1aUpdatePod(h, static_cast<uint32_t>(RECAST_POLYFLAG_WALKABLE));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(RECAST_POLYFLAG_BUSY));

    // Extension configuration constants (navigation_recast_config_ext.h)
    Fnv1aUpdateFloat(h, NavigationMapExtensionConfiguration::agentJumpHeight);
    Fnv1aUpdateFloat(h, NavigationMapExtensionConfiguration::smallFallHeight);
    Fnv1aUpdateFloat(h, NavigationMapExtensionConfiguration::mediumFallHeight);
    Fnv1aUpdateFloat(h, NavigationMapExtensionConfiguration::maxFallHeight);
    Fnv1aUpdatePod(h, static_cast<uint8_t>(RECAST_AREA_LADDER));
    Fnv1aUpdatePod(h, static_cast<uint8_t>(RECAST_AREA_STRAIGHT));
    Fnv1aUpdatePod(h, static_cast<uint8_t>(RECAST_AREA_JUMP));
    Fnv1aUpdatePod(h, static_cast<uint8_t>(RECAST_AREA_FALL));
    Fnv1aUpdatePod(h, static_cast<uint8_t>(RECAST_AREA_MEDIUM_FALL));
    Fnv1aUpdatePod(h, static_cast<uint8_t>(RECAST_AREA_HIGH_FALL));

    // World/player bounds & Detour binary ABI layout constants
    Fnv1aUpdateFloat(h, static_cast<float>(MIN_MAP_BOUNDS));
    Fnv1aUpdateFloat(h, static_cast<float>(MAP_SIZE));
    Fnv1aUpdateFloat(h, static_cast<float>(MINS_X));
    Fnv1aUpdateFloat(h, static_cast<float>(MINS_Y));
    Fnv1aUpdateFloat(h, static_cast<float>(MAXS_X));
    Fnv1aUpdateFloat(h, static_cast<float>(MAXS_Y));
    Fnv1aUpdateFloat(h, static_cast<float>(MAXS_Z));
    Fnv1aUpdateFloat(h, static_cast<float>(STEPSIZE));
    Fnv1aUpdatePod(h, static_cast<int32_t>(kNavMeshMaxTiles));
    Fnv1aUpdatePod(h, static_cast<int32_t>(kNavMeshMaxPolys));
    Fnv1aUpdatePod(h, static_cast<int32_t>(DT_NAVMESH_MAGIC));
    Fnv1aUpdatePod(h, static_cast<int32_t>(DT_NAVMESH_VERSION));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtMeshHeader)));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtPoly)));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtLink)));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtPolyDetail)));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtBVNode)));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtOffMeshConnection)));
    Fnv1aUpdatePod(h, static_cast<uint32_t>(sizeof(dtPolyRef)));

    // Registered navigation extension classes
    std::vector<std::string> extNames;
    for (const ClassDef *c = ClassDef::classlist; c; c = c->next) {
        if (c != INavigationMapExtension::classinfostatic()
            && checkInheritance(INavigationMapExtension::classinfostatic(), c)) {
            extNames.emplace_back(c->classname ? c->classname : "");
        }
    }
    std::sort(extNames.begin(), extNames.end());
    Fnv1aUpdatePod(h, static_cast<uint32_t>(extNames.size()));
    for (const std::string& name : extNames) {
        Fnv1aUpdateString(h, name);
    }

    return Fnv1aFinalize(h);
}

struct NavEntityKey {
    uint32_t fields[19];

    bool operator<(const NavEntityKey& other) const noexcept
    {
        for (int i = 0; i < 19; i++) {
            if (fields[i] != other.fields[i]) {
                return fields[i] < other.fields[i];
            }
        }
        return false;
    }
};

static bool ComputeNavCacheKey(const char *mapname, const std::string& normalizedMap, uint64_t& outKey)
{
    fileHandle_t handle    = 0;
    const long   bspLength = gi.FS_FOpenFile(mapname, &handle, qtrue, qtrue);
    if (bspLength < static_cast<long>(sizeof(dheader_t)) || !handle) {
        if (handle) {
            gi.FS_FCloseFile(handle);
        }
        return false;
    }

    dheader_t    rawHeader;
    const size_t bytesRead = gi.FS_Read(&rawHeader, sizeof(dheader_t), handle);
    gi.FS_FCloseFile(handle);
    if (bytesRead != sizeof(dheader_t)) {
        return false;
    }

    uint64_t h = 14695981039346656037ULL;
    Fnv1aUpdateBytes(h, kRnavMagic, sizeof(kRnavMagic));
    Fnv1aUpdatePod(h, kRnavFormatVersion);

    // 1. Normalized map path
    Fnv1aUpdateString(h, normalizedMap);

    // 2. Mounted pak manifest hash (if available) + map checksum + BSP length & header CRC32/lumps
    if (gi.Cvar_Find) {
        const cvar_t *pakManifest = gi.Cvar_Find("fs_pak_manifest_hash");
        if (pakManifest && pakManifest->string && pakManifest->string[0]) {
            Fnv1aUpdateCStr(h, pakManifest->string);
        } else {
            Fnv1aUpdatePod(h, static_cast<uint32_t>(0));
        }

        const cvar_t *mapChecksum = gi.Cvar_Find("sv_mapChecksum");
        if (mapChecksum && mapChecksum->string && mapChecksum->string[0]) {
            Fnv1aUpdateCStr(h, mapChecksum->string);
        } else {
            Fnv1aUpdatePod(h, static_cast<uint32_t>(0));
        }
    }

    Fnv1aUpdatePod(h, static_cast<uint64_t>(bspLength));
    Fnv1aUpdatePod(h, ComputeCrc32(&rawHeader, sizeof(dheader_t)));
    Fnv1aUpdateBytes(h, &rawHeader, sizeof(dheader_t));

    // 3. Recast & Detour config/ABI hash
    static const uint64_t kRecastConfigHash = ComputeRecastConfigHash();
    Fnv1aUpdatePod(h, kRecastConfigHash);

    // 4. Sorted FuncLadder and nav-affecting static solid entities from level
    std::vector<NavEntityKey> entityKeys;
    for (gentity_t *edict = active_edicts.next; edict != &active_edicts; edict = edict->next) {
        if (!edict->inuse || !edict->entity || edict->entity == world) {
            continue;
        }

        const Entity *ent = edict->entity;
        NavEntityKey  key;
        if (ent->isSubclassOf(FuncLadder)) {
            const FuncLadder *ladder    = static_cast<const FuncLadder *>(ent);
            const Vector&     facingDir = ladder->getFacingDir();

            key.fields[0]  = 1u;
            key.fields[1]  = static_cast<uint32_t>(edict->solid);
            key.fields[2]  = static_cast<uint32_t>(edict->r.contents);
            key.fields[3]  = static_cast<uint32_t>(edict->s.modelindex);
            key.fields[4]  = FloatToCanonicalBits(ent->origin.x);
            key.fields[5]  = FloatToCanonicalBits(ent->origin.y);
            key.fields[6]  = FloatToCanonicalBits(ent->origin.z);
            key.fields[7]  = FloatToCanonicalBits(ent->angles.x);
            key.fields[8]  = FloatToCanonicalBits(ent->angles.y);
            key.fields[9]  = FloatToCanonicalBits(ent->angles.z);
            key.fields[10] = FloatToCanonicalBits(ent->mins.x);
            key.fields[11] = FloatToCanonicalBits(ent->mins.y);
            key.fields[12] = FloatToCanonicalBits(ent->mins.z);
            key.fields[13] = FloatToCanonicalBits(ent->maxs.x);
            key.fields[14] = FloatToCanonicalBits(ent->maxs.y);
            key.fields[15] = FloatToCanonicalBits(ent->maxs.z);
            key.fields[16] = FloatToCanonicalBits(facingDir.x);
            key.fields[17] = FloatToCanonicalBits(facingDir.y);
            key.fields[18] = FloatToCanonicalBits(facingDir.z);
            entityKeys.push_back(key);
        } else if (edict->r.linked && edict->solid != SOLID_NOT && edict->solid != SOLID_TRIGGER
                   && (edict->r.contents & MASK_PLAYERSOLID) && !edict->client && !ent->IsSubclassOfSentient()) {
            key.fields[0]  = 2u;
            key.fields[1]  = static_cast<uint32_t>(edict->solid);
            key.fields[2]  = static_cast<uint32_t>(edict->r.contents);
            key.fields[3]  = static_cast<uint32_t>(edict->s.modelindex);
            key.fields[4]  = FloatToCanonicalBits(ent->origin.x);
            key.fields[5]  = FloatToCanonicalBits(ent->origin.y);
            key.fields[6]  = FloatToCanonicalBits(ent->origin.z);
            key.fields[7]  = FloatToCanonicalBits(ent->angles.x);
            key.fields[8]  = FloatToCanonicalBits(ent->angles.y);
            key.fields[9]  = FloatToCanonicalBits(ent->angles.z);
            key.fields[10] = FloatToCanonicalBits(edict->r.absmin[0]);
            key.fields[11] = FloatToCanonicalBits(edict->r.absmin[1]);
            key.fields[12] = FloatToCanonicalBits(edict->r.absmin[2]);
            key.fields[13] = FloatToCanonicalBits(edict->r.absmax[0]);
            key.fields[14] = FloatToCanonicalBits(edict->r.absmax[1]);
            key.fields[15] = FloatToCanonicalBits(edict->r.absmax[2]);
            key.fields[16] = 0u;
            key.fields[17] = 0u;
            key.fields[18] = 0u;
            entityKeys.push_back(key);
        }
    }

    std::sort(entityKeys.begin(), entityKeys.end());
    Fnv1aUpdatePod(h, static_cast<uint32_t>(entityKeys.size()));
    for (const NavEntityKey& key : entityKeys) {
        Fnv1aUpdateBytes(h, key.fields, sizeof(key.fields));
    }

    outKey = Fnv1aFinalize(h);
    return true;
}

static bool IsDirectory(const std::string& path)
{
#ifdef _WIN32
    struct _stat st;
    if (_stat(path.c_str(), &st) == 0) {
        return (st.st_mode & _S_IFDIR) != 0;
    }
#else
    struct stat st;
    if (stat(path.c_str(), &st) == 0) {
        return S_ISDIR(st.st_mode);
    }
#endif
    return false;
}

static bool EnsureDirHierarchy(const std::string& dirPath)
{
    if (dirPath.empty()) {
        return false;
    }
    if (IsDirectory(dirPath)) {
        return true;
    }

    std::string cur;
    cur.reserve(dirPath.size());

    for (size_t i = 0; i < dirPath.size(); i++) {
        const char c = dirPath[i];
        cur.push_back(c);

        const bool isSep = (c == '/' || c == '\\');
        const bool isEnd = (i + 1 == dirPath.size());
        if (!isSep && !isEnd) {
            continue;
        }

        std::string sub = cur;
        while (sub.size() > 1 && (sub.back() == '/' || sub.back() == '\\')) {
#ifdef _WIN32
            if (sub.size() == 3 && sub[1] == ':') {
                break;
            }
#endif
            sub.pop_back();
        }

        if (sub.empty() || sub == "/") {
            continue;
        }
#ifdef _WIN32
        if (sub.size() == 2 && sub[1] == ':') {
            continue;
        }
#endif

        if (!IsDirectory(sub)) {
#ifdef _WIN32
            const int rc = _mkdir(sub.c_str());
#else
            const int rc = mkdir(sub.c_str(), 0755);
#endif
            if (rc != 0 && errno != EEXIST) {
                return false;
            }
        }
    }

    return IsDirectory(dirPath);
}

static bool BuildNavCachePath(
    const std::string& normalizedMap, uint64_t cacheKey, std::string& outDir, std::string& outPath
)
{
    const char *baseDir = NULL;
    cvar_t     *stateCvar =
        gi.Cvar_Find ? gi.Cvar_Find("fs_homestatepath") : gi.Cvar_Get("fs_homestatepath", "", 0);
    if (stateCvar && stateCvar->string && stateCvar->string[0]) {
        baseDir = stateCvar->string;
    }
    if (!baseDir || !baseDir[0]) {
        cvar_t *dataCvar =
            gi.Cvar_Find ? gi.Cvar_Find("fs_homedatapath") : gi.Cvar_Get("fs_homedatapath", "", 0);
        if (dataCvar && dataCvar->string && dataCvar->string[0]) {
            baseDir = dataCvar->string;
        }
    }
    if (!baseDir || !baseDir[0]) {
        return false;
    }

    std::string root(baseDir);
    while (root.size() > 1 && (root.back() == '/' || root.back() == '\\')) {
#ifdef _WIN32
        if (root.size() == 3 && root[1] == ':') {
            break;
        }
#endif
        root.pop_back();
    }

    outDir = root + "/cache/v1/nav";

    char keyHex[17];
    std::snprintf(keyHex, sizeof(keyHex), "%016llx", static_cast<unsigned long long>(cacheKey));

    outPath = outDir + "/" + SanitizeMapStem(normalizedMap) + "_" + keyHex + ".rnav";
    return true;
}

static inline uint64_t RnavAlign4(uint64_t x)
{
    return (x + 3u) & ~uint64_t(3u);
}

static bool ValidateDetourTileBlob(const unsigned char *data, int dataSize)
{
    if (!data || dataSize < static_cast<int>(sizeof(dtMeshHeader))) {
        return false;
    }

    dtMeshHeader hdr;
    memcpy(&hdr, data, sizeof(dtMeshHeader));

    if (hdr.magic != DT_NAVMESH_MAGIC || hdr.version != DT_NAVMESH_VERSION) {
        return false;
    }
    if (hdr.x != 0 || hdr.y != 0 || hdr.layer != 0) {
        return false;
    }
    if (hdr.polyCount < 2 || hdr.polyCount > kNavMeshMaxPolys || hdr.vertCount < 3 || hdr.maxLinkCount < 1) {
        return false;
    }
    if (hdr.detailMeshCount < 0 || hdr.detailVertCount < 0 || hdr.detailTriCount < 0 || hdr.bvNodeCount < 0
        || hdr.offMeshConCount < 0 || hdr.offMeshBase < 0 || hdr.offMeshBase > hdr.polyCount) {
        return false;
    }

    const uint64_t totalSize =
        RnavAlign4(sizeof(dtMeshHeader))
        + RnavAlign4(sizeof(float) * 3u * static_cast<uint64_t>(hdr.vertCount))
        + RnavAlign4(sizeof(dtPoly) * static_cast<uint64_t>(hdr.polyCount))
        + RnavAlign4(sizeof(dtLink) * static_cast<uint64_t>(hdr.maxLinkCount))
        + RnavAlign4(sizeof(dtPolyDetail) * static_cast<uint64_t>(hdr.detailMeshCount))
        + RnavAlign4(sizeof(float) * 3u * static_cast<uint64_t>(hdr.detailVertCount))
        + RnavAlign4(sizeof(unsigned char) * 4u * static_cast<uint64_t>(hdr.detailTriCount))
        + RnavAlign4(sizeof(dtBVNode) * static_cast<uint64_t>(hdr.bvNodeCount))
        + RnavAlign4(sizeof(dtOffMeshConnection) * static_cast<uint64_t>(hdr.offMeshConCount));

    return totalSize == static_cast<uint64_t>(dataSize);
}

static bool WriteNavCacheAtomic(
    const std::string&   cacheDir,
    const std::string&   cachePath,
    uint64_t             cacheKey,
    const unsigned char *navData,
    int                  navDataSize
)
{
    if (!navData || navDataSize <= 0 || static_cast<uint32_t>(navDataSize) > kRnavMaxPayloadSize) {
        return false;
    }
    if (!EnsureDirHierarchy(cacheDir)) {
        return false;
    }

    RnavCacheHeader hdr;
    memcpy(hdr.magic, kRnavMagic, sizeof(kRnavMagic));
    hdr.version      = kRnavFormatVersion;
    hdr.reserved     = 0;
    hdr.key64        = cacheKey;
    hdr.navDataSize  = static_cast<uint32_t>(navDataSize);
    hdr.payloadCrc32 = ComputeCrc32(navData, static_cast<size_t>(navDataSize));

#ifdef _WIN32
    const unsigned long pid = static_cast<unsigned long>(_getpid());
#else
    const unsigned long pid = static_cast<unsigned long>(getpid());
#endif
    const std::string tmpPath = cachePath + ".tmp." + std::to_string(pid);

    FILE *fp = std::fopen(tmpPath.c_str(), "wb");
    if (!fp) {
        return false;
    }

    bool ok = (std::fwrite(&hdr, 1, sizeof(hdr), fp) == sizeof(hdr))
           && (std::fwrite(navData, 1, static_cast<size_t>(navDataSize), fp) == static_cast<size_t>(navDataSize))
           && (std::fflush(fp) == 0);
    if (std::fclose(fp) != 0) {
        ok = false;
    }

    if (!ok) {
        std::remove(tmpPath.c_str());
        return false;
    }

#ifdef _WIN32
    if (std::rename(tmpPath.c_str(), cachePath.c_str()) != 0) {
        std::remove(cachePath.c_str());
        if (std::rename(tmpPath.c_str(), cachePath.c_str()) != 0) {
            std::remove(tmpPath.c_str());
            return false;
        }
    }
#else
    if (std::rename(tmpPath.c_str(), cachePath.c_str()) != 0) {
        std::remove(tmpPath.c_str());
        return false;
    }
#endif

    return true;
}

} // namespace

/// Recast build context.
class RecastBuildContext : public rcContext
{
protected:
    virtual void doResetLog() override {}

    virtual void doLog(const rcLogCategory category, const char *msg, const int len) override
    {
        gi.DPrintf("Recast (category %d): %s\n", (int)category, msg);
    }
};

/*
============
NavigationMap::GatherOffMeshPoints
============
*/
void NavigationMap::GatherOffMeshPoints(Container<offMeshNavigationPoint>& points, const rcPolyMesh *polyMesh)
{
    size_t i;

    //
    // Look for extensions and extend the navigation map
    //

    for (i = 1; i <= extensions.NumObjects(); i++) {
        INavigationMapExtension *navExtension = extensions.ObjectAt(i);
        navExtension->Handle(points, polyMesh);
    }
}

/*
============
NavigationMap::InitializeNavMesh
============
*/
void NavigationMap::InitializeNavMesh()
{
    dtNavMeshParams params;

    params.orig[0]    = MIN_MAP_BOUNDS;
    params.orig[1]    = MIN_MAP_BOUNDS;
    params.orig[2]    = MIN_MAP_BOUNDS;
    params.tileWidth  = MAP_SIZE * NavigationMapConfiguration::recastCellSize;
    params.tileHeight = MAP_SIZE * NavigationMapConfiguration::recastCellSize;
    params.maxTiles   = kNavMeshMaxTiles;
    params.maxPolys   = kNavMeshMaxPolys;

    navMeshDt = dtAllocNavMesh();
    if (!navMeshDt || dtStatusFailed(navMeshDt->init(&params))) {
        throw ScriptException("Failed to initialize the navigation mesh");
    }

    //
    // Create the nav mesh query
    //
    navMeshQuery = dtAllocNavMeshQuery();
    if (!navMeshQuery || dtStatusFailed(navMeshQuery->init(navMeshDt, MAX_PATHNODES))) {
        throw ScriptException("Could not initialize Detour navmesh query");
    }
}

/*
============
NavigationMap::InitializeFilter
============
*/
void NavigationMap::InitializeFilter()
{
    size_t i, j;

    queryFilter = new dtQueryFilter();
    queryFilter->setExcludeFlags(RECAST_POLYFLAG_BUSY);

    for (i = 1; i <= extensions.NumObjects(); i++) {
        INavigationMapExtension *navExtension = extensions.ObjectAt(i);

        Container<ExtensionArea> areas = navExtension->GetSupportedAreas();
        for (j = 1; j <= areas.NumObjects(); j++) {
            const ExtensionArea& area = areas.ObjectAt(j);

            queryFilter->setAreaCost(area.number, area.cost);
        }
    }
}

/*
============
NavigationMap::InitializeExtensions
============
*/
void NavigationMap::InitializeExtensions()
{
    for (const ClassDef *c = ClassDef::classlist; c; c = c->next) {
        if (c != INavigationMapExtension::classinfostatic()
            && checkInheritance(INavigationMapExtension::classinfostatic(), c)) {
            extensions.AddObject(static_cast<INavigationMapExtension *>(c->newInstance()));
        }
    }
}

/*
============
NavigationMap::ClearExtensions
============
*/
void NavigationMap::ClearExtensions()
{
    size_t i;

    for (i = 1; i <= extensions.NumObjects(); i++) {
        delete extensions.ObjectAt(i);
    }

    extensions.FreeObjectList();
}

/*
============
NavigationMap::BuildDetourData
============
*/
void NavigationMap::BuildDetourData(
    rcPolyMesh                              *polyMesh,
    rcPolyMeshDetail                        *polyMeshDetail,
    int                                      index,
    const Container<offMeshNavigationPoint>& points,
    unsigned char                          **outRawData,
    int                                     *outRawSize
)
{
    unsigned char *navData     = NULL;
    int            navDataSize = 0;
    dtStatus       status;

    if (polyMesh->npolys < 2) {
        throw ScriptException("No usable navigation tile");
    }

    dtNavMeshCreateParams dtParams {0};

    dtParams.verts            = polyMesh->verts;
    dtParams.vertCount        = polyMesh->nverts;
    dtParams.polys            = polyMesh->polys;
    dtParams.polyAreas        = polyMesh->areas;
    dtParams.polyFlags        = polyMesh->flags;
    dtParams.polyCount        = polyMesh->npolys;
    dtParams.nvp              = polyMesh->nvp;
    dtParams.detailMeshes     = polyMeshDetail->meshes;
    dtParams.detailVerts      = polyMeshDetail->verts;
    dtParams.detailVertsCount = polyMeshDetail->nverts;
    dtParams.detailTris       = polyMeshDetail->tris;
    dtParams.detailTriCount   = polyMeshDetail->ntris;
    dtParams.walkableHeight   = NavigationMapConfiguration::agentHeight;
    dtParams.walkableRadius   = NavigationMapConfiguration::agentRadius;
    dtParams.walkableClimb    = NavigationMapConfiguration::agentMaxClimb;
    rcVcopy(dtParams.bmin, polyMesh->bmin);
    rcVcopy(dtParams.bmax, polyMesh->bmax);
    dtParams.cs          = NavigationMapConfiguration::recastCellSize;
    dtParams.ch          = NavigationMapConfiguration::recastCellHeight;
    dtParams.tileX       = 0;
    dtParams.tileY       = 0;
    dtParams.tileLayer   = index;
    dtParams.buildBvTree = true;

    dtParams.offMeshConCount = points.NumObjects();
    std::vector<float> verts(static_cast<size_t>(dtParams.offMeshConCount) * 6);
    std::vector<float> radii(dtParams.offMeshConCount);
    std::vector<unsigned short> flags(dtParams.offMeshConCount);
    std::vector<unsigned char> areas(dtParams.offMeshConCount), directions(dtParams.offMeshConCount);
    std::vector<unsigned int> ids(dtParams.offMeshConCount);

    for (int i = 0; i < dtParams.offMeshConCount; i++) {
        const offMeshNavigationPoint& point = points.ObjectAt(i + 1);

        ConvertGameToRecastCoord(point.start, &verts[i * 6]);
        ConvertGameToRecastCoord(point.end, &verts[i * 6 + 3]);

        radii[i]      = point.radius;
        flags[i]      = point.flags;
        areas[i]      = point.area;
        directions[i] = point.bidirectional ? DT_OFFMESH_CON_BIDIR : 0;
        ids[i]        = i;
    }

    dtParams.offMeshConVerts  = verts.data();
    dtParams.offMeshConRad    = radii.data();
    dtParams.offMeshConFlags  = flags.data();
    dtParams.offMeshConAreas  = areas.data();
    dtParams.offMeshConDir    = directions.data();
    dtParams.offMeshConUserID = ids.data();
    if (!dtCreateNavMeshData(&dtParams, &navData, &navDataSize)) {
        throw ScriptException("Failed to build Detour tile data");
    }

    // Capture the clean pre-addTile Detour tile blob before addTile mutates dynamic link fields.
    std::unique_ptr<unsigned char[]> rawCopy;
    if (outRawData && outRawSize && navData && navDataSize > 0) {
        rawCopy.reset(new unsigned char[static_cast<size_t>(navDataSize)]);
        memcpy(rawCopy.get(), navData, static_cast<size_t>(navDataSize));
    }

    status = navMeshDt->addTile(navData, navDataSize, DT_TILE_FREE_DATA, 0, NULL);
    if (dtStatusFailed(status)) {
        dtFree(navData);
        throw ScriptException("Failed to add navigation mesh tile");
    }

    if (outRawData && outRawSize && rawCopy) {
        *outRawData = rawCopy.release();
        *outRawSize = navDataSize;
    }
}

/*
============
NavigationMap::GeneratePolyMesh
============
*/
void NavigationMap::GeneratePolyMesh(
    RecastBuildContext& buildContext,
    float              *vertsBuffer,
    int                 numVertices,
    int                *indexesBuffer,
    int                 numIndexes,
    rcPolyMesh       *&       outPolyMesh,
    rcPolyMeshDetail *& outPolyMeshDetail
)
{
    Vector             minBounds, maxBounds;
    int                gridSizeX, gridSizeZ;
    const unsigned int walkableHeight =
        (int)ceilf(NavigationMapConfiguration::agentHeight / NavigationMapConfiguration::recastCellHeight);
    const unsigned int walkableClimb =
        (int)floorf(NavigationMapConfiguration::agentMaxClimb / NavigationMapConfiguration::recastCellHeight);
    const unsigned int walkableRadius =
        (int)ceilf(NavigationMapConfiguration::agentRadius / NavigationMapConfiguration::recastCellSize);
    const unsigned int maxEdgeLen =
        (int)(NavigationMapConfiguration::edgeMaxLen / NavigationMapConfiguration::recastCellSize);
    const unsigned int numTris = numIndexes / 3;

    //
    // Calculate the grid size
    //
    rcCalcBounds(vertsBuffer, numVertices, minBounds, maxBounds);
    rcCalcGridSize(minBounds, maxBounds, NavigationMapConfiguration::recastCellSize, &gridSizeX, &gridSizeZ);

    std::unique_ptr<rcHeightfield, decltype(&rcFreeHeightField)> heightfield(rcAllocHeightfield(), rcFreeHeightField);
    if (!heightfield || !rcCreateHeightfield(&buildContext, *heightfield, gridSizeX, gridSizeZ, minBounds, maxBounds,
            NavigationMapConfiguration::recastCellSize, NavigationMapConfiguration::recastCellHeight)) {
        throw ScriptException("Could not create Recast heightfield");
    }

    {
        std::vector<unsigned char> triAreas(numTris);
        rcMarkWalkableTriangles(&buildContext, NavigationMapConfiguration::agentMaxSlope, vertsBuffer,
                                numVertices, indexesBuffer, numTris, triAreas.data());
        if (!rcRasterizeTriangles(&buildContext, vertsBuffer, numVertices, indexesBuffer, triAreas.data(),
                                  numTris, *heightfield, walkableClimb)) {
            throw ScriptException("Could not rasterize navigation triangles");
        }
    }
    rcFilterLowHangingWalkableObstacles(&buildContext, walkableClimb, *heightfield);
    rcFilterWalkableLowHeightSpans(&buildContext, walkableHeight, *heightfield);

    std::unique_ptr<rcCompactHeightfield, decltype(&rcFreeCompactHeightfield)> compact(
        rcAllocCompactHeightfield(), rcFreeCompactHeightfield);
    if (!compact || !rcBuildCompactHeightfield(&buildContext, walkableHeight, walkableClimb, *heightfield, *compact)) {
        throw ScriptException("Could not build compact navigation heightfield");
    }
    heightfield.reset();

    if (!rcErodeWalkableArea(&buildContext, walkableRadius, *compact)
        || !rcBuildDistanceField(&buildContext, *compact)
        || !rcBuildRegions(&buildContext, *compact, 0, Square(NavigationMapConfiguration::regionMinSize),
                           Square(NavigationMapConfiguration::regionMergeSize))) {
        throw ScriptException("Could not build navigation regions");
    }

    std::unique_ptr<rcContourSet, decltype(&rcFreeContourSet)> contours(rcAllocContourSet(), rcFreeContourSet);
    if (!contours || !rcBuildContours(&buildContext, *compact, NavigationMapConfiguration::edgeMaxError,
                                      maxEdgeLen, *contours)) {
        throw ScriptException("Could not build navigation contours");
    }

    std::unique_ptr<rcPolyMesh, decltype(&rcFreePolyMesh)> mesh(rcAllocPolyMesh(), rcFreePolyMesh);
    if (!mesh || !rcBuildPolyMesh(&buildContext, *contours, NavigationMapConfiguration::vertsPerPoly, *mesh)
        || !mesh->npolys) {
        throw ScriptException("Could not build navigation polygons");
    }

    std::unique_ptr<rcPolyMeshDetail, decltype(&rcFreePolyMeshDetail)> detail(rcAllocPolyMeshDetail(), rcFreePolyMeshDetail);
    if (!detail || !rcBuildPolyMeshDetail(&buildContext, *mesh, *compact,
            NavigationMapConfiguration::recastCellSize * NavigationMapConfiguration::detailSampleDist,
            NavigationMapConfiguration::detailSampleMaxError, *detail)) {
        throw ScriptException("Could not build navigation detail mesh");
    }

    outPolyMesh = mesh.release();
    outPolyMeshDetail = detail.release();
}

/*
============
NavigationMap::BuildRecastMesh
============
*/
void NavigationMap::BuildRecastMesh(
    RecastBuildContext& buildContext,
    const navModel_t&   model,
    const Vector&       origin,
    const Vector&       angles,
    rcPolyMesh       *&       outPolyMesh,
    rcPolyMeshDetail *& outPolyMeshDetail
)
{
    int numIndexes  = 0;
    int numVertices = 0;
    int baseVertice, baseIndice;
    int i, j;

    for (i = 1; i <= model.surfaces.NumObjects(); i++) {
        const navSurface_t& surface = model.surfaces.ObjectAt(i);

        numIndexes += surface.indices.NumObjects();
        numVertices += surface.vertices.NumObjects();
    }

    //
    // Recreate the vertice buffer so it's compatible
    // with Recast's right-handed Y-up coordinate system
    if (!numVertices || numIndexes < 3) {
        throw ScriptException("Empty navigation geometry");
    }
    std::vector<float> vertsBuffer(static_cast<size_t>(numVertices) * 3);

    baseIndice  = 0;
    baseVertice = 0;

    if (angles != vec_zero) {
        float axis[3][3];

        AnglesToAxis(angles, axis);
        for (i = 1; i <= model.surfaces.NumObjects(); i++) {
            const navSurface_t& surface = model.surfaces.ObjectAt(i);

            for (j = 0; j < surface.vertices.NumObjects(); j++) {
                const navVertice_t& inVertice = surface.vertices.ObjectAt(j + 1);
                Vector              offset;

                MatrixTransformVector(inVertice.xyz, axis, offset);
                offset += origin;

                ConvertGameToRecastCoord(offset, &vertsBuffer[baseVertice * 3 + j * 3]);
            }

            baseVertice += surface.vertices.NumObjects();
        }
    } else {
        for (i = 1; i <= model.surfaces.NumObjects(); i++) {
            const navSurface_t& surface = model.surfaces.ObjectAt(i);

            for (j = 0; j < surface.vertices.NumObjects(); j++) {
                const navVertice_t& inVertice = surface.vertices.ObjectAt(j + 1);
                const Vector        offset    = inVertice.xyz + origin;

                ConvertGameToRecastCoord(offset, &vertsBuffer[baseVertice * 3 + j * 3]);
            }

            baseVertice += surface.vertices.NumObjects();
        }
    }

    baseIndice  = 0;
    baseVertice = 0;

    std::vector<int> indexesBuffer(numIndexes);
    for (i = 1; i <= model.surfaces.NumObjects(); i++) {
        const navSurface_t& surface = model.surfaces.ObjectAt(i);

        const int numTris = surface.indices.NumObjects() / 3;

        for (j = 0; j < numTris; j++) {
            indexesBuffer[baseIndice + j * 3 + 0] = baseVertice + surface.indices[j * 3 + 2].indice;
            indexesBuffer[baseIndice + j * 3 + 1] = baseVertice + surface.indices[j * 3 + 1].indice;
            indexesBuffer[baseIndice + j * 3 + 2] = baseVertice + surface.indices[j * 3 + 0].indice;
        }

        baseIndice += surface.indices.NumObjects();
        baseVertice += surface.vertices.NumObjects();
    }

    //
    // Generate the mesh
    //

    rcPolyMesh       *polyMesh;
    rcPolyMeshDetail *polyMeshDetail;

    GeneratePolyMesh(buildContext, vertsBuffer.data(), numVertices, indexesBuffer.data(), numIndexes, polyMesh, polyMeshDetail);

    // Update poly flags from areas.
    for (int i = 0; i < polyMesh->npolys; ++i) {
        if (polyMesh->areas[i] == RC_WALKABLE_AREA) {
            polyMesh->flags[i] = RECAST_POLYFLAG_WALKABLE;
        }
    }

    outPolyMesh       = polyMesh;
    outPolyMeshDetail = polyMeshDetail;
}

/*
============
G_Navigation_Frame
============
*/
void G_Navigation_Frame()
{
    pathMaster.Update();
    navigationMap.Update();
    navigationObstacleMap.Update();
    G_Navigation_DebugDraw();
}

/*
============
NavigationMap::NavigationMap
============
*/
NavigationMap::NavigationMap()
    : navMeshDt(NULL)
    , navMeshQuery(NULL)
    , queryFilter(NULL)
{
    validNavigation = false;
}

/*
============
NavigationMap::~NavigationMap
============
*/
NavigationMap::~NavigationMap()
{
    ClearNavigation();
}

/*
============
NavigationMap::GetNavMesh
============
*/
dtNavMesh *NavigationMap::GetNavMesh() const
{
    return navMeshDt;
}

/*
============
NavigationMap::GetNavMeshQuery
============
*/
dtNavMeshQuery *NavigationMap::GetNavMeshQuery() const
{
    return navMeshQuery;
}

/*
============
NavigationMap::GetQueryFilter
============
*/
const dtQueryFilter *NavigationMap::GetQueryFilter() const
{
    return queryFilter;
}

/*
============
NavigationMap::GetNavigationData
============
*/
const navMap_t& NavigationMap::GetNavigationData() const
{
    return navigationData.navMap;
}

/*
============
NavigationMap::Update
============
*/
void NavigationMap::Update() {}

/*
============
NavigationMap::ClearNavigation
============
*/
void NavigationMap::ClearNavigation()
{
    size_t i;

    validNavigation = false;

    pathMaster.ClearNavigation();
    navigationObstacleMap.Clear();

    if (navMeshQuery) {
        dtFreeNavMeshQuery(navMeshQuery);
        navMeshQuery = NULL;
    }

    if (navMeshDt) {
        dtFreeNavMesh(navMeshDt);
        navMeshDt = NULL;
    }

    if (queryFilter) {
        delete queryFilter;
        queryFilter = NULL;
    }

    ClearExtensions();

    navigationData.navMap.worldMap.surfaces.FreeObjectList();
    navigationData.navMap.subModels.FreeObjectList();
}

bool NavigationMap::IsValid() const
{
    return validNavigation;
}

/*
============
NavigationMap::TryLoadCachedNavMesh
============
*/
bool NavigationMap::TryLoadCachedNavMesh(const char *cachePath, uint64_t cacheKey)
{
    if (!cachePath || !cachePath[0]) {
        return false;
    }

    FILE *fp = std::fopen(cachePath, "rb");
    if (!fp) {
        return false;
    }

    RnavCacheHeader hdr;
    if (std::fread(&hdr, 1, sizeof(hdr), fp) != sizeof(hdr)) {
        std::fclose(fp);
        return false;
    }

    if (memcmp(hdr.magic, kRnavMagic, sizeof(kRnavMagic)) != 0 || hdr.version != kRnavFormatVersion
        || hdr.reserved != 0 || hdr.key64 != cacheKey || hdr.navDataSize < sizeof(dtMeshHeader)
        || hdr.navDataSize > kRnavMaxPayloadSize) {
        std::fclose(fp);
        return false;
    }

    unsigned char *navData = static_cast<unsigned char *>(dtAlloc(hdr.navDataSize, DT_ALLOC_PERM));
    if (!navData) {
        std::fclose(fp);
        return false;
    }

    const size_t  nread = std::fread(navData, 1, hdr.navDataSize, fp);
    unsigned char extra = 0;
    const size_t  nextra = std::fread(&extra, 1, 1, fp);
    const bool    atEof  = (std::feof(fp) != 0);
    std::fclose(fp);

    if (nread != hdr.navDataSize || nextra != 0 || !atEof) {
        dtFree(navData);
        return false;
    }

    if (ComputeCrc32(navData, hdr.navDataSize) != hdr.payloadCrc32) {
        dtFree(navData);
        return false;
    }

    if (!ValidateDetourTileBlob(navData, static_cast<int>(hdr.navDataSize))) {
        dtFree(navData);
        return false;
    }

    try {
        InitializeExtensions();
        InitializeNavMesh();
        InitializeFilter();

        const dtStatus status =
            navMeshDt->addTile(navData, static_cast<int>(hdr.navDataSize), DT_TILE_FREE_DATA, 0, NULL);
        if (dtStatusFailed(status)) {
            dtFree(navData);
            ClearNavigation();
            return false;
        }
        navData = NULL; // Owned by navMeshDt now

        pathMaster.PostLoadNavigation(*this);
        navigationObstacleMap.Init();
    } catch (const std::bad_alloc&) {
        if (navData) {
            dtFree(navData);
        }
        ClearNavigation();
        return false;
    } catch (const ScriptException&) {
        if (navData) {
            dtFree(navData);
        }
        ClearNavigation();
        return false;
    }

    ClearExtensions();
    validNavigation = true;
    return true;
}

/*
============
NavigationMap::BuildWorldMesh
============
*/
void NavigationMap::BuildWorldMesh(
    RecastBuildContext& buildContext,
    const navMap_t&     navigationMap,
    unsigned char     **outRawData,
    int                *outRawSize
)
{
    rcPolyMesh       *polyMesh;
    rcPolyMeshDetail *polyMeshDetail;

    BuildRecastMesh(buildContext, navigationMap.GetWorldMap(), vec_origin, vec_zero, polyMesh, polyMeshDetail);

    std::unique_ptr<rcPolyMesh, decltype(&rcFreePolyMesh)> mesh(polyMesh, rcFreePolyMesh);
    std::unique_ptr<rcPolyMeshDetail, decltype(&rcFreePolyMeshDetail)> detail(polyMeshDetail, rcFreePolyMeshDetail);

    //
    // Create detour data
    //

    Container<offMeshNavigationPoint> points;
    GatherOffMeshPoints(points, polyMesh);

    BuildDetourData(polyMesh, polyMeshDetail, 0, points, outRawData, outRawSize);
}

/*
============
NavigationMap::BuildMeshesForEntities
============
*/
void NavigationMap::BuildMeshesForEntities(RecastBuildContext& buildContext, const navMap_t& navigationMap)
{
    gentity_t        *edict;
    rcPolyMesh       *polyMesh;
    rcPolyMeshDetail *polyMeshDetail;

    for (edict = active_edicts.next; edict != &active_edicts; edict = edict->next) {
        if (!edict->entity || edict->entity == world) {
            continue;
        }

        switch (edict->solid) {
        case SOLID_TRIGGER:
        default:
            continue;
        case SOLID_BSP:
            break;
        }

        if (edict->s.modelindex < 1 || edict->s.modelindex > navigationMap.GetNumSubmodels()) {
            continue;
        }

        const navModel_t& submodel = navigationMap.GetSubmodel(edict->s.modelindex - 1);
        if (!submodel.surfaces.NumObjects()) {
            // Could be a trigger
            continue;
        }

        BuildRecastMesh(buildContext, submodel, edict->entity->origin, edict->entity->angles, polyMesh, polyMeshDetail);

        std::unique_ptr<rcPolyMesh, decltype(&rcFreePolyMesh)> mesh(polyMesh, rcFreePolyMesh);
        std::unique_ptr<rcPolyMeshDetail, decltype(&rcFreePolyMeshDetail)> detail(polyMeshDetail, rcFreePolyMeshDetail);
        BuildDetourData(polyMesh, polyMeshDetail, edict->s.modelindex, {});
    }
}

/*
============
NavigationMap::LoadWorldMap
============
*/
void NavigationMap::LoadWorldMap(const char *mapname)
{
    RecastBuildContext buildContext;
    int                start, end;

    gi.Printf("---- Recast Navigation ----\n");

    //
    // Free up existing navigation if there is one
    //

    if (currentMap != mapname) {
        currentMap = mapname;
        ClearNavigation();
    }

    if (!sv_maxbots->integer) {
        gi.Printf("No bots, skipping navigation\n");
        return;
    }

    if (validNavigation) {
        return;
    }

    //
    // Try loading pre-built Detour navmesh from disk cache (.rnav)
    //
    const std::string normalizedMap = NormalizeMapPath(mapname);
    uint64_t          cacheKey      = 0;
    std::string       cacheDir;
    std::string       cachePath;
    const bool        hasCacheTarget =
        ComputeNavCacheKey(mapname, normalizedMap, cacheKey)
        && BuildNavCachePath(normalizedMap, cacheKey, cacheDir, cachePath);

    if (hasCacheTarget) {
        start = gi.Milliseconds();
        if (TryLoadCachedNavMesh(cachePath.c_str(), cacheKey)) {
            end = gi.Milliseconds();
            gi.Printf(
                "Recast navigation mesh loaded from cache in %.03f seconds\n",
                (float)((end - start) / 1000.0)
            );
            return;
        }
    }

    //
    // Parse the BSP file into triangles
    //

    try {
        start = gi.Milliseconds();

        navigationData.ProcessBSPForNavigation(mapname);
    } catch (const ScriptException& e) {
        gi.Printf("Failed to load BSP for navigation: %s\n", e.string.c_str());
        ClearNavigation();
        return;
    }

    end = gi.Milliseconds();

    gi.Printf("BSP file loaded and parsed in %.03f seconds\n", (float)((end - start) / 1000.0));

    //
    // Build and create the navigation mesh
    //

    gi.Printf("Building the navigation mesh...\n");

    unsigned char *rawTilePtr  = NULL;
    int            rawTileSize = 0;
    std::unique_ptr<unsigned char[]> rawTileOwner;

    try {
        start = gi.Milliseconds();

        InitializeExtensions();
        InitializeNavMesh();
        InitializeFilter();
        gi.Printf("  Building the world mesh...\n");
        BuildWorldMesh(
            buildContext,
            navigationData.navMap,
            hasCacheTarget ? &rawTilePtr : NULL,
            hasCacheTarget ? &rawTileSize : NULL
        );
        rawTileOwner.reset(rawTilePtr);
        rawTilePtr = NULL;

        gi.Printf("  Building meshes for entities...\n");
        // FIXME: TODO
        //  Split everything into chunks and use a tile-based approach
        //BuildMeshesForEntities(buildContext, navigationData.navMap);

        pathMaster.PostLoadNavigation(*this);
        navigationObstacleMap.Init();
    } catch (const std::bad_alloc&) {
        if (rawTilePtr) {
            rawTileOwner.reset(rawTilePtr);
            rawTilePtr = NULL;
        }
        gi.Printf("Insufficient memory for navigation mesh\n");
        ClearNavigation();
        return;
    } catch (const ScriptException& e) {
        if (rawTilePtr) {
            rawTileOwner.reset(rawTilePtr);
            rawTilePtr = NULL;
        }
        gi.Printf("Couldn't build recast navigation mesh: %s\n", e.string.c_str());
        ClearNavigation();
        return;
    }

    // Finished processing the map with extensions
    ClearExtensions();

    end = gi.Milliseconds();

    gi.Printf("Recast navigation mesh(es) generated in %.03f seconds\n", (float)((end - start) / 1000.0));

    validNavigation = true;

    if (hasCacheTarget && rawTileOwner && rawTileSize > 0) {
        WriteNavCacheAtomic(cacheDir, cachePath, cacheKey, rawTileOwner.get(), rawTileSize);
    }
}

void NavigationMap::CleanUp(qboolean samemap)
{
    if (!samemap) {
        ClearNavigation();
    }
}
