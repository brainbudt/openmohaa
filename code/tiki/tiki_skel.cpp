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

// tiki_skel.cpp : TIKI skeletor loader
//
// Some part of the code uses CopyLittleLong / LongNoSwapPtr, etc. because some CPUs can't read misaligned memory
//

#include <climits>
#include <cstddef>
#include <stdint.h>
#include <string>
#include <vector>
#include "q_shared.h"
#include "qcommon.h"
#include "../skeletor/skeletor.h"
#include "../client/client.h"
#include "../corepp/tiki.h"
#include "tiki_disk_cache.h"

namespace {

constexpr uint32_t SKEL_HASH_SIZE = 4096;
constexpr uint32_t SKEL_HASH_MASK = SKEL_HASH_SIZE - 1;

int16_t s_skelPathHash[SKEL_HASH_SIZE];
int16_t s_skelHeaderHash[SKEL_HASH_SIZE];
bool    s_skelHashInit = false;
bool    s_skelStandby[TIKI_MAX_SKELCACHE];
int     s_skelFreeHint = 0;

void SkelHashEnsureInit()
{
    if (!s_skelHashInit) {
        for (uint32_t i = 0; i < SKEL_HASH_SIZE; i++) {
            s_skelPathHash[i]   = -1;
            s_skelHeaderHash[i] = -1;
        }
        memset(s_skelStandby, 0, sizeof(s_skelStandby));
        s_skelFreeHint = 0;
        s_skelHashInit = true;
    }
}

uint32_t SkelHashPath(const char *path)
{
    uint32_t hash = 2166136261u;
    for (const unsigned char *p = (const unsigned char *)path; *p; ++p) {
        hash ^= *p;
        hash *= 16777619u;
    }
    return hash;
}

uint32_t SkelHashPtr(const void *ptr)
{
    uint64_t x = (uint64_t)(uintptr_t)ptr;
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 33;
    return (uint32_t)x;
}

void SkelHashInsert(int idx)
{
    SkelHashEnsureInit();

    uint32_t slot = SkelHashPath(skelcache[idx].path) & SKEL_HASH_MASK;
    while (s_skelPathHash[slot] >= 0) {
        if (s_skelPathHash[slot] == idx) {
            break;
        }
        slot = (slot + 1) & SKEL_HASH_MASK;
    }
    s_skelPathHash[slot] = (int16_t)idx;

    slot = SkelHashPtr(skelcache[idx].skel) & SKEL_HASH_MASK;
    while (s_skelHeaderHash[slot] >= 0) {
        if (s_skelHeaderHash[slot] == idx) {
            break;
        }
        slot = (slot + 1) & SKEL_HASH_MASK;
    }
    s_skelHeaderHash[slot] = (int16_t)idx;
}

void SkelHashRemove(int idx)
{
    if (!s_skelHashInit) {
        return;
    }

    // Remove from path hash table with Knuth backward-shift deletion.
    uint32_t slot = SkelHashPath(skelcache[idx].path) & SKEL_HASH_MASK;
    while (s_skelPathHash[slot] >= 0) {
        if (s_skelPathHash[slot] == idx) {
            uint32_t hole = slot;
            uint32_t cur  = (hole + 1) & SKEL_HASH_MASK;
            while (s_skelPathHash[cur] >= 0) {
                uint32_t ideal = SkelHashPath(skelcache[s_skelPathHash[cur]].path) & SKEL_HASH_MASK;
                if (((hole - ideal) & SKEL_HASH_MASK) < ((cur - ideal) & SKEL_HASH_MASK)) {
                    s_skelPathHash[hole] = s_skelPathHash[cur];
                    hole                 = cur;
                }
                cur = (cur + 1) & SKEL_HASH_MASK;
            }
            s_skelPathHash[hole] = -1;
            break;
        }
        slot = (slot + 1) & SKEL_HASH_MASK;
    }

    // Remove from header pointer hash table with Knuth backward-shift deletion.
    slot = SkelHashPtr(skelcache[idx].skel) & SKEL_HASH_MASK;
    while (s_skelHeaderHash[slot] >= 0) {
        if (s_skelHeaderHash[slot] == idx) {
            uint32_t hole = slot;
            uint32_t cur  = (hole + 1) & SKEL_HASH_MASK;
            while (s_skelHeaderHash[cur] >= 0) {
                uint32_t ideal = SkelHashPtr(skelcache[s_skelHeaderHash[cur]].skel) & SKEL_HASH_MASK;
                if (((hole - ideal) & SKEL_HASH_MASK) < ((cur - ideal) & SKEL_HASH_MASK)) {
                    s_skelHeaderHash[hole] = s_skelHeaderHash[cur];
                    hole                   = cur;
                }
                cur = (cur + 1) & SKEL_HASH_MASK;
            }
            s_skelHeaderHash[hole] = -1;
            break;
        }
        slot = (slot + 1) & SKEL_HASH_MASK;
    }

    s_skelStandby[idx] = false;
    if (idx < s_skelFreeHint) {
        s_skelFreeHint = idx;
    }
}

void TIKI_SortLOD_Fallback(skelSurfaceGame_t *surf)
{
    int collapse[TIKI_MAX_VERTEXES];
    int render_count = surf->numTriangles * 3;
    int nTriVerts    = surf->numVerts - 1;
    int i;
    int iTemp;

    for (i = 0; i < surf->numVerts; i++) {
        collapse[i] = i;
    }

    while (nTriVerts > 1) {
        for (i = nTriVerts; i > 1; i--) {
            if (surf->pCollapseIndex[i - 1] != surf->pCollapseIndex[i]) {
                break;
            }
        }

        nTriVerts = i - 1;
        for (; i < surf->numVerts; i++) {
            collapse[i] = collapse[surf->pCollapse[i]];
        }

        i = 0;
        while (i < render_count) {
            if (collapse[surf->pTriangles[i]] != collapse[surf->pTriangles[i + 1]]
                && collapse[surf->pTriangles[i + 1]] != collapse[surf->pTriangles[i + 2]]
                && collapse[surf->pTriangles[i + 2]] != collapse[surf->pTriangles[i]]) {
                i += 3;
            } else {
                render_count -= 3;

                iTemp                          = surf->pTriangles[i];
                surf->pTriangles[i]            = surf->pTriangles[render_count];
                surf->pTriangles[render_count] = iTemp;

                iTemp                              = surf->pTriangles[i + 1];
                surf->pTriangles[i + 1]            = surf->pTriangles[render_count + 1];
                surf->pTriangles[render_count + 1] = iTemp;

                iTemp                              = surf->pTriangles[i + 2];
                surf->pTriangles[i + 2]            = surf->pTriangles[render_count + 2];
                surf->pTriangles[render_count + 2] = iTemp;
            }
        }
    }
}

constexpr char     SKD_CACHE_MAGIC[8]     = {'O', 'M', 'S', 'K', 'D', 'B', '0', '1'};
constexpr uint32_t SKD_CACHE_FORMAT_VER   = 1u;
constexpr uint32_t SKD_CACHE_ENDIAN_TAG   = 0x01020304u;
constexpr size_t   SKD_CACHE_MAX_FILE_LEN = 64u * 1024u * 1024u;
constexpr int32_t  SKD_CACHE_MAX_SURFACES = 1024;
constexpr int32_t  SKD_CACHE_MAX_BOXES    = 4096;
constexpr int32_t  SKD_CACHE_MAX_MORPHS   = 4096;

constexpr uint32_t SKD_SRC_FLAG_IS_SKD  = 1u << 0;
constexpr uint32_t SKD_SRC_FLAG_LOOSE   = 1u << 1;
constexpr uint32_t SKD_SRC_FLAG_HAS_LOD = 1u << 2;

constexpr uint8_t SKD_BONE_FLAG_HAS_CHANNEL = 1u << 0;
constexpr uint8_t SKD_BONE_FLAG_HAS_PARENT  = 1u << 1;
constexpr uint8_t SKD_BONE_FLAG_HAS_CHAN0   = 1u << 2;
constexpr uint8_t SKD_BONE_FLAG_HAS_CHAN1   = 1u << 3;
constexpr uint8_t SKD_BONE_FLAG_HAS_REF0    = 1u << 4;
constexpr uint8_t SKD_BONE_FLAG_HAS_REF1    = 1u << 5;

struct SkdCacheHeader {
    char     magic[8];
    uint32_t formatVersion;
    uint32_t payloadCrc32;
    uint32_t endianTag;
    uint32_t sourceFileLen;
    uint32_t lodFileLen;
    uint32_t sourceFlags;
    uint64_t sourceKeyHash;
    uint32_t canonicalPathLen;
    int32_t  skelVersion;
    float    scale;
    int32_t  numSurfaces;
    int32_t  numBones;
    int32_t  numBoxes;
    int32_t  numMorphTargets;
    uint32_t morphTargetsBytes;
    uint32_t boneNamesBytes;
    uint32_t surfacesDataBytes;
    uint8_t  hasLOD;
    uint8_t  reserved0[3];
    int32_t  lodIndex[TIKI_SKEL_LOD_INDEXES];
    char     skelName[64];
    uint32_t reserved1;
};

struct SkdCacheBoneDesc {
    int32_t  boneType;
    uint8_t  numChannels;
    uint8_t  numRefs;
    uint8_t  flags;
    uint8_t  reserved;
    uint16_t channelNameLen;
    uint16_t parentNameLen;
    uint16_t chanIdxNameLen[2];
    uint16_t refIdxNameLen[2];
    float    offset[3];
    float    length;
    float    weight;
    float    bendRatio;
    float    bendMax;
    float    spinRatio;
};

struct SkdCacheSurfaceDesc {
    int32_t  ident;
    char     name[MAX_QPATH];
    int32_t  numTriangles;
    int32_t  numVerts;
    uint32_t vertexBytes;
    uint8_t  hasCollapseIndex;
    uint8_t  reserved[3];
};

static_assert(sizeof(SkdCacheHeader) == 192, "Unexpected SkdCacheHeader layout");
static_assert(offsetof(SkdCacheHeader, endianTag) == 16, "Unexpected SkdCacheHeader CRC offset");
static_assert(sizeof(SkdCacheBoneDesc) == 52, "Unexpected SkdCacheBoneDesc layout");
static_assert(sizeof(SkdCacheSurfaceDesc) == 20 + MAX_QPATH, "Unexpected SkdCacheSurfaceDesc layout");

bool IsValidBoneTypeValue(int32_t boneType)
{
    return (boneType >= 0 && boneType < SKELBONE_NUMBONETYPES) || boneType == SKELBONE_WORLD
        || boneType == SKELBONE_HOSEROTBOTH || boneType == SKELBONE_HOSEROTPARENT;
}

bool BuildLodPath(const char *skelPath, char *pathLOD, size_t pathLODSize)
{
    Q_strncpyz(pathLOD, skelPath, pathLODSize);
    char *ext = strrchr(pathLOD, '.');
    if (!ext || strlen(ext) != 4) {
        pathLOD[0] = '\0';
        return false;
    }
    ++ext;
    strcpy(ext, "lod");
    return true;
}

uint64_t HashLooseBuffer(uint64_t seed, const void *data, size_t len)
{
    const uint32_t crc32 = skeletor_c::ComputeCRC32(data, len);
    uint64_t       h     = tiki_cache_detail::Fnv1a64Update(seed, data, len);
    h                    = tiki_cache_detail::Fnv1a64Update(h, &crc32, sizeof(crc32));
    const uint64_t len64 = static_cast<uint64_t>(len);
    h                    = tiki_cache_detail::Fnv1a64Update(h, &len64, sizeof(len64));
    return h;
}

bool EnsureSkdCacheDirCached(const char *baseDir)
{
    static std::string s_lastBase;
    static bool        s_lastOk = false;

    if (s_lastBase == baseDir) {
        return s_lastOk;
    }

    s_lastOk   = tiki_cache_detail::EnsureCacheSubdir(baseDir, "skd");
    s_lastBase = baseDir;
    return s_lastOk;
}

bool ValidateSkdSurfaceVerts(
    const uint8_t *vertData, size_t vertBytes, int numVerts, int numBones, int numMorphTargets
)
{
    size_t pos = 0;
    for (int v = 0; v < numVerts; v++) {
        if (pos + sizeof(skeletorVertex_t) > vertBytes) {
            return false;
        }
        skeletorVertex_t hdrVert;
        memcpy(&hdrVert, vertData + pos, sizeof(hdrVert));
        pos += sizeof(skeletorVertex_t);

        if (hdrVert.numMorphs < 0 || hdrVert.numWeights <= 0) {
            return false;
        }

        const uint64_t morphBytes  = static_cast<uint64_t>(hdrVert.numMorphs) * sizeof(skeletorMorph_t);
        const uint64_t weightBytes = static_cast<uint64_t>(hdrVert.numWeights) * sizeof(skelWeight_t);
        if (morphBytes > vertBytes - pos) {
            return false;
        }
        for (int m = 0; m < hdrVert.numMorphs; m++) {
            skeletorMorph_t morph;
            memcpy(&morph, vertData + pos + static_cast<size_t>(m) * sizeof(skeletorMorph_t), sizeof(morph));
            if (morph.morphIndex < 0 || morph.morphIndex >= numMorphTargets) {
                return false;
            }
        }
        pos += static_cast<size_t>(morphBytes);

        if (weightBytes > vertBytes - pos) {
            return false;
        }
        for (int w = 0; w < hdrVert.numWeights; w++) {
            skelWeight_t weight;
            memcpy(&weight, vertData + pos + static_cast<size_t>(w) * sizeof(skelWeight_t), sizeof(weight));
            if (weight.boneIndex < 0 || weight.boneIndex >= numBones) {
                return false;
            }
        }
        pos += static_cast<size_t>(weightBytes);
    }
    return pos == vertBytes;
}

bool TryLoadSkelDiskCache(
    const char  *path,
    skelcache_t *cache,
    uint32_t     sourceFileLen,
    uint32_t     lodFileLen,
    uint32_t     sourceFlags,
    uint64_t     sourceKeyHash
)
{
    const char *baseDir = tiki_cache_detail::GetDiskCacheBaseDir();
    if (!baseDir || !path || !path[0]) {
        return false;
    }

    std::string canonicalPath;
    tiki_cache_detail::CanonicalizePath(path, canonicalPath);
    if (canonicalPath.empty()) {
        return false;
    }

    const uint64_t pathHash = tiki_cache_detail::Fnv1a64(canonicalPath.data(), canonicalPath.size());
    char           filePath[MAX_OSPATH];
    if (!tiki_cache_detail::BuildCacheFilePath(baseDir, "skd", pathHash, "skdbin", filePath, sizeof(filePath))) {
        return false;
    }

    std::vector<uint8_t> raw;
    if (!tiki_cache_detail::ReadWholeOsFile(filePath, raw, sizeof(SkdCacheHeader), SKD_CACHE_MAX_FILE_LEN)) {
        return false;
    }

    SkdCacheHeader hdr;
    memcpy(&hdr, raw.data(), sizeof(hdr));

    if (memcmp(hdr.magic, SKD_CACHE_MAGIC, sizeof(SKD_CACHE_MAGIC)) != 0
        || hdr.formatVersion != SKD_CACHE_FORMAT_VER || hdr.endianTag != SKD_CACHE_ENDIAN_TAG
        || hdr.sourceFileLen != sourceFileLen || hdr.lodFileLen != lodFileLen || hdr.sourceFlags != sourceFlags
        || hdr.sourceKeyHash != sourceKeyHash || hdr.canonicalPathLen != canonicalPath.size()
        || hdr.numSurfaces <= 0 || hdr.numSurfaces > SKD_CACHE_MAX_SURFACES || hdr.numBones < 0
        || hdr.numBones > TIKI_MAX_BONES || hdr.numBoxes < 0 || hdr.numBoxes > SKD_CACHE_MAX_BOXES
        || hdr.numMorphTargets < 0 || hdr.numMorphTargets > SKD_CACHE_MAX_MORPHS || hdr.hasLOD > 1) {
        return false;
    }

    const uint64_t lodBytes      = hdr.hasLOD ? static_cast<uint64_t>(sizeof(lodControl_t)) : 0u;
    const uint64_t boneDescsSize = static_cast<uint64_t>(hdr.numBones) * sizeof(SkdCacheBoneDesc);
    const uint64_t boxesSize     = static_cast<uint64_t>(hdr.numBoxes) * sizeof(skelHitBox_t);
    const uint64_t surfDescsSize = static_cast<uint64_t>(hdr.numSurfaces) * sizeof(SkdCacheSurfaceDesc);
    const uint64_t expectedSize  = static_cast<uint64_t>(sizeof(SkdCacheHeader))
                                 + static_cast<uint64_t>(hdr.canonicalPathLen) + lodBytes + boneDescsSize
                                 + static_cast<uint64_t>(hdr.boneNamesBytes) + boxesSize
                                 + static_cast<uint64_t>(hdr.morphTargetsBytes) + surfDescsSize
                                 + static_cast<uint64_t>(hdr.surfacesDataBytes);
    if (expectedSize != static_cast<uint64_t>(raw.size())) {
        return false;
    }

    const size_t   crcStart = offsetof(SkdCacheHeader, endianTag);
    const uint32_t crc      = skeletor_c::ComputeCRC32(raw.data() + crcStart, raw.size() - crcStart);
    if (crc != hdr.payloadCrc32) {
        return false;
    }

    const uint8_t *cursor = raw.data() + sizeof(SkdCacheHeader);
    if (memcmp(cursor, canonicalPath.data(), canonicalPath.size()) != 0) {
        return false;
    }
    cursor += hdr.canonicalPathLen;

    const uint8_t *lodPtr = NULL;
    if (hdr.hasLOD) {
        lodPtr = cursor;
        cursor += sizeof(lodControl_t);
    }

    const uint8_t *boneDescsPtr = cursor;
    cursor += static_cast<size_t>(boneDescsSize);

    const uint8_t *boneNamesPtr = cursor;
    cursor += hdr.boneNamesBytes;

    const uint8_t *boxesPtr = cursor;
    cursor += static_cast<size_t>(boxesSize);

    const uint8_t *morphTargetsPtr = cursor;
    cursor += hdr.morphTargetsBytes;

    const uint8_t *surfDescsPtr = cursor;
    cursor += static_cast<size_t>(surfDescsSize);

    const uint8_t *surfacesDataPtr = cursor;

    // Validate morph target string table.
    if (hdr.numMorphTargets == 0) {
        if (hdr.morphTargetsBytes != 0) {
            return false;
        }
    } else {
        if (hdr.morphTargetsBytes == 0 || morphTargetsPtr[hdr.morphTargetsBytes - 1] != '\0') {
            return false;
        }
        uint32_t pos = 0;
        for (int32_t m = 0; m < hdr.numMorphTargets; m++) {
            if (pos >= hdr.morphTargetsBytes) {
                return false;
            }
            const void *nul = memchr(morphTargetsPtr + pos, '\0', hdr.morphTargetsBytes - pos);
            if (!nul) {
                return false;
            }
            pos = static_cast<uint32_t>(static_cast<const uint8_t *>(nul) - morphTargetsPtr) + 1u;
        }
        if (pos != hdr.morphTargetsBytes) {
            return false;
        }
    }

    // Validate bone descriptors and bone/channel/ref name spans.
    uint32_t boneNameOff = 0;
    auto     validateBoneName = [&](bool present, uint16_t len) -> bool {
        if (!present) {
            return len == 0;
        }
        if (len == 0 || len >= MAX_CHANNEL_NAME
            || static_cast<uint64_t>(boneNameOff) + len > hdr.boneNamesBytes) {
            return false;
        }
        if (memchr(boneNamesPtr + boneNameOff, '\0', len) != NULL) {
            return false;
        }
        boneNameOff += len;
        return true;
    };

    for (int32_t b = 0; b < hdr.numBones; b++) {
        SkdCacheBoneDesc bd;
        memcpy(&bd, boneDescsPtr + static_cast<size_t>(b) * sizeof(bd), sizeof(bd));
        if (!IsValidBoneTypeValue(bd.boneType) || bd.numChannels > 2 || bd.numRefs > 2) {
            return false;
        }
        if (!validateBoneName((bd.flags & SKD_BONE_FLAG_HAS_CHANNEL) != 0, bd.channelNameLen)
            || !validateBoneName((bd.flags & SKD_BONE_FLAG_HAS_PARENT) != 0, bd.parentNameLen)) {
            return false;
        }
        for (int c = 0; c < 2; c++) {
            const uint8_t flag = (c == 0) ? SKD_BONE_FLAG_HAS_CHAN0 : SKD_BONE_FLAG_HAS_CHAN1;
            const bool    used = (c < bd.numChannels) && ((bd.flags & flag) != 0);
            if ((c >= bd.numChannels) && ((bd.flags & flag) != 0)) {
                return false;
            }
            if (!validateBoneName(used, bd.chanIdxNameLen[c])) {
                return false;
            }
        }
        for (int r = 0; r < 2; r++) {
            const uint8_t flag = (r == 0) ? SKD_BONE_FLAG_HAS_REF0 : SKD_BONE_FLAG_HAS_REF1;
            const bool    used = (r < bd.numRefs) && ((bd.flags & flag) != 0);
            if ((r >= bd.numRefs) && ((bd.flags & flag) != 0)) {
                return false;
            }
            if (!validateBoneName(used, bd.refIdxNameLen[r])) {
                return false;
            }
        }
    }
    if (boneNameOff != hdr.boneNamesBytes) {
        return false;
    }

    // Validate all surface descriptors and data spans before allocating engine memory.
    size_t   nSurfBytes      = 0;
    uint64_t surfDataCursor  = 0;
    for (int32_t s = 0; s < hdr.numSurfaces; s++) {
        SkdCacheSurfaceDesc sd;
        memcpy(&sd, surfDescsPtr + static_cast<size_t>(s) * sizeof(sd), sizeof(sd));
        if (sd.numVerts < 0 || sd.numVerts > TIKI_MAX_VERTEXES || sd.numTriangles < 0
            || sd.numTriangles > TIKI_MAX_TRIANGLES || sd.hasCollapseIndex > 1) {
            return false;
        }
        if (sd.numTriangles > 0 && sd.numVerts <= 0) {
            return false;
        }
        if (sd.numVerts == 0 && sd.vertexBytes != 0) {
            return false;
        }

        const uint64_t triBytes       = static_cast<uint64_t>(sd.numTriangles) * 3u * sizeof(skelIndex_t);
        const uint64_t vertBytes      = static_cast<uint64_t>(sd.vertexBytes);
        const uint64_t collapseBytes  = static_cast<uint64_t>(sd.numVerts) * sizeof(skelIndex_t);
        const uint64_t collapseIBytes = sd.hasCollapseIndex ? collapseBytes : 0u;
        const uint64_t surfTotal      = triBytes + vertBytes + collapseBytes + collapseIBytes;
        if (surfTotal > hdr.surfacesDataBytes - surfDataCursor) {
            return false;
        }

        const uint8_t *surfData = surfacesDataPtr + static_cast<size_t>(surfDataCursor);
        for (int32_t t = 0; t < sd.numTriangles * 3; t++) {
            skelIndex_t idx;
            memcpy(&idx, surfData + static_cast<size_t>(t) * sizeof(skelIndex_t), sizeof(idx));
            if (idx < 0 || idx >= sd.numVerts) {
                return false;
            }
        }

        const uint8_t *vertData = surfData + static_cast<size_t>(triBytes);
        if (sd.numVerts > 0
            && !ValidateSkdSurfaceVerts(vertData, sd.vertexBytes, sd.numVerts, hdr.numBones, hdr.numMorphTargets)) {
            return false;
        }

        const uint8_t *collapseData = vertData + static_cast<size_t>(vertBytes);
        for (int32_t v = 0; v < sd.numVerts; v++) {
            skelIndex_t idx;
            memcpy(&idx, collapseData + static_cast<size_t>(v) * sizeof(skelIndex_t), sizeof(idx));
            if (idx < 0 || idx >= sd.numVerts) {
                return false;
            }
        }

        surfDataCursor += surfTotal;

        nSurfBytes += sizeof(skelSurfaceGame_t);
        nSurfBytes += static_cast<size_t>(triBytes);
        nSurfBytes = PAD(nSurfBytes, sizeof(void *));
        nSurfBytes += static_cast<size_t>(vertBytes);
        nSurfBytes = PAD(nSurfBytes, sizeof(void *));
        nSurfBytes += static_cast<size_t>(collapseBytes);
        if (sd.hasCollapseIndex) {
            nSurfBytes += static_cast<size_t>(collapseIBytes);
        }
        nSurfBytes = PAD(nSurfBytes, alignof(skelSurfaceGame_t));
    }
    if (surfDataCursor != hdr.surfacesDataBytes) {
        return false;
    }

    const size_t nBoneBytes  = static_cast<size_t>(hdr.numBones) * sizeof(boneData_t);
    const size_t nBoxBytes   = static_cast<size_t>(hdr.numBoxes) * sizeof(skelHitBox_t);
    const size_t nMorphBytes = hdr.morphTargetsBytes;

    size_t slabSize = sizeof(skelHeaderGame_t);
    slabSize += nSurfBytes;
    slabSize = PAD(slabSize, sizeof(void *));
    slabSize += nBoneBytes;
    slabSize = PAD(slabSize, sizeof(void *));
    slabSize += nBoxBytes;
    slabSize = PAD(slabSize, sizeof(void *));
    slabSize += nMorphBytes;
    slabSize = PAD(slabSize, alignof(int));
    slabSize += static_cast<size_t>(hdr.numMorphTargets) * sizeof(int);

    if (slabSize > static_cast<size_t>(INT_MAX)) {
        return false;
    }

    // Allocate pLOD separately to preserve exact TIKI_FreeSkelCache ownership semantics.
    lodControl_t *pLOD = NULL;
    if (hdr.hasLOD) {
        pLOD = static_cast<lodControl_t *>(TIKI_Alloc(sizeof(lodControl_t)));
        if (!pLOD) {
            return false;
        }
        memcpy(pLOD, lodPtr, sizeof(lodControl_t));
    }

    skelHeaderGame_t *pSkel = static_cast<skelHeaderGame_t *>(TIKI_Alloc(slabSize));
    if (!pSkel) {
        if (pLOD) {
            TIKI_Free(pLOD);
        }
        return false;
    }

    byte *startPtr = reinterpret_cast<byte *>(pSkel);
    byte *ptr      = startPtr + sizeof(skelHeaderGame_t);

    pSkel->version     = hdr.skelVersion;
    pSkel->scale       = hdr.scale;
    pSkel->numSurfaces = hdr.numSurfaces;
    pSkel->numBones    = hdr.numBones;
    pSkel->pSurfaces   = reinterpret_cast<skelSurfaceGame_t *>(ptr);
    ptr += nSurfBytes;
    ptr           = static_cast<byte *>(PADP(ptr, sizeof(void *)));
    pSkel->pBones = nBoneBytes ? reinterpret_cast<boneData_t *>(ptr) : NULL;
    ptr += nBoneBytes;
    ptr             = static_cast<byte *>(PADP(ptr, sizeof(void *)));
    pSkel->numBoxes = nBoxBytes ? hdr.numBoxes : 0;
    pSkel->pBoxes   = nBoxBytes ? reinterpret_cast<skelHitBox_t *>(ptr) : NULL;
    ptr += nBoxBytes;
    ptr                    = static_cast<byte *>(PADP(ptr, sizeof(void *)));
    pSkel->pLOD            = pLOD;
    pSkel->numMorphTargets = nMorphBytes ? hdr.numMorphTargets : 0;
    pSkel->pMorphTargets   = nMorphBytes ? reinterpret_cast<char *>(ptr) : NULL;
    ptr += nMorphBytes;
    pSkel->morphSlots = nullptr;

    if (hdr.numMorphTargets > 0) {
        memcpy(pSkel->pMorphTargets, morphTargetsPtr, nMorphBytes);
        ptr             = static_cast<byte *>(PADP(ptr, alignof(int)));
        int *morphSlots = reinterpret_cast<int *>(ptr);
        const char *mName = pSkel->pMorphTargets;
        for (int32_t m = 0; m < hdr.numMorphTargets; m++) {
            morphSlots[m] = skeletor_c::MorphSlot(mName);
            mName += strlen(mName) + 1;
        }
        pSkel->morphSlots = morphSlots;
    }

    memcpy(pSkel->name, hdr.skelName, sizeof(pSkel->name));
    for (int i = 0; i < TIKI_SKEL_LOD_INDEXES; i++) {
        pSkel->lodIndex[i] = hdr.lodIndex[i];
    }

    if (nBoxBytes) {
        memcpy(pSkel->pBoxes, boxesPtr, nBoxBytes);
    }

    // Reconstruct surfaces (triangles are already post-TIKI_SortLOD).
    skelSurfaceGame_t *pGameSurf = pSkel->pSurfaces;
    const uint8_t     *srcSurf   = surfacesDataPtr;
    for (int32_t s = 0; s < hdr.numSurfaces; s++) {
        SkdCacheSurfaceDesc sd;
        memcpy(&sd, surfDescsPtr + static_cast<size_t>(s) * sizeof(sd), sizeof(sd));

        const size_t triBytes      = static_cast<size_t>(sd.numTriangles) * 3u * sizeof(skelIndex_t);
        const size_t vertBytes     = sd.vertexBytes;
        const size_t collapseBytes = static_cast<size_t>(sd.numVerts) * sizeof(skelIndex_t);

        byte *gsPtr = reinterpret_cast<byte *>(pGameSurf + 1);

        pGameSurf->ident            = sd.ident;
        pGameSurf->numTriangles     = sd.numTriangles;
        pGameSurf->numVerts         = sd.numVerts;
        pGameSurf->pStaticXyz       = NULL;
        pGameSurf->pStaticNormal    = NULL;
        pGameSurf->pStaticTexCoords = NULL;
        memcpy(pGameSurf->name, sd.name, sizeof(pGameSurf->name));

        if (sd.numTriangles > 0) {
            pGameSurf->pTriangles = reinterpret_cast<skelIndex_t *>(gsPtr);
            memcpy(pGameSurf->pTriangles, srcSurf, triBytes);
        } else {
            pGameSurf->pTriangles = NULL;
        }
        srcSurf += triBytes;
        gsPtr += triBytes;
        gsPtr = static_cast<byte *>(PADP(gsPtr, sizeof(void *)));

        pGameSurf->vertexBytes = vertBytes;
        if (sd.numVerts > 0) {
            pGameSurf->pVerts = reinterpret_cast<skeletorVertex_t *>(gsPtr);
            memcpy(pGameSurf->pVerts, srcSurf, vertBytes);

            // Remap mesh-local morph indices to current session renderer morph slots.
            if (pSkel->numMorphTargets > 0 && pSkel->morphSlots) {
                byte *vPtr = reinterpret_cast<byte *>(pGameSurf->pVerts);
                for (int32_t v = 0; v < sd.numVerts; v++) {
                    skeletorVertex_t *sv = reinterpret_cast<skeletorVertex_t *>(vPtr);
                    vPtr += sizeof(skeletorVertex_t);
                    if (sv->numMorphs > 0) {
                        skeletorMorph_t *sm = reinterpret_cast<skeletorMorph_t *>(vPtr);
                        for (int m = 0; m < sv->numMorphs; m++) {
                            sm[m].morphIndex = pSkel->morphSlots[sm[m].morphIndex];
                        }
                        vPtr += static_cast<size_t>(sv->numMorphs) * sizeof(skeletorMorph_t);
                    }
                    vPtr += static_cast<size_t>(sv->numWeights) * sizeof(skelWeight_t);
                }
            }
        } else {
            pGameSurf->pVerts = NULL;
        }
        srcSurf += vertBytes;
        gsPtr += vertBytes;
        gsPtr = static_cast<byte *>(PADP(gsPtr, sizeof(void *)));

        if (sd.numVerts > 0) {
            pGameSurf->pCollapse = reinterpret_cast<skelIndex_t *>(gsPtr);
            memcpy(pGameSurf->pCollapse, srcSurf, collapseBytes);
            srcSurf += collapseBytes;
            gsPtr += collapseBytes;

            if (sd.hasCollapseIndex) {
                pGameSurf->pCollapseIndex = reinterpret_cast<skelIndex_t *>(gsPtr);
                memcpy(pGameSurf->pCollapseIndex, srcSurf, collapseBytes);
                srcSurf += collapseBytes;
                gsPtr += collapseBytes;
            } else {
                pGameSurf->pCollapseIndex = NULL;
            }
        } else {
            pGameSurf->pCollapse      = NULL;
            pGameSurf->pCollapseIndex = NULL;
        }

        if (s != hdr.numSurfaces - 1) {
            pGameSurf->pNext = static_cast<skelSurfaceGame_t *>(PADP(gsPtr, alignof(skelSurfaceGame_t)));
            pGameSurf        = pGameSurf->pNext;
        } else {
            pGameSurf->pNext = NULL;
        }
    }

    // Reconstruct boneData_t with current session channel/bone registrations.
    uint32_t readNameOff = 0;
    auto     readBoneName = [&](uint16_t len, char *outBuf) {
        memcpy(outBuf, boneNamesPtr + readNameOff, len);
        outBuf[len] = '\0';
        readNameOff += len;
    };

    for (int32_t b = 0; b < hdr.numBones; b++) {
        SkdCacheBoneDesc bd;
        memcpy(&bd, boneDescsPtr + static_cast<size_t>(b) * sizeof(bd), sizeof(bd));

        boneData_t& dst = pSkel->pBones[b];
        memset(&dst, 0, sizeof(dst));
        dst.boneType    = static_cast<boneType_t>(bd.boneType);
        dst.numChannels = bd.numChannels;
        dst.numRefs     = bd.numRefs;

        char nameBuf[MAX_CHANNEL_NAME];
        if (bd.flags & SKD_BONE_FLAG_HAS_CHANNEL) {
            readBoneName(bd.channelNameLen, nameBuf);
            dst.channel = static_cast<short int>(skeletor_c::m_boneNames.RegisterChannel(nameBuf));
        } else {
            dst.channel = -1;
        }

        if (bd.flags & SKD_BONE_FLAG_HAS_PARENT) {
            readBoneName(bd.parentNameLen, nameBuf);
            dst.parent = static_cast<short int>(skeletor_c::m_boneNames.RegisterChannel(nameBuf));
        } else {
            dst.parent = -1;
        }

        for (int c = 0; c < bd.numChannels; c++) {
            const uint8_t flag = (c == 0) ? SKD_BONE_FLAG_HAS_CHAN0 : SKD_BONE_FLAG_HAS_CHAN1;
            if (bd.flags & flag) {
                readBoneName(bd.chanIdxNameLen[c], nameBuf);
                dst.channelIndex[c] = static_cast<short int>(skeletor_c::m_channelNames.RegisterChannel(nameBuf));
                if (dst.channelIndex[c] < 0) {
                    dst.boneType = SKELBONE_ZERO;
                }
            } else {
                dst.channelIndex[c] = -1;
            }
        }

        for (int r = 0; r < bd.numRefs; r++) {
            const uint8_t flag = (r == 0) ? SKD_BONE_FLAG_HAS_REF0 : SKD_BONE_FLAG_HAS_REF1;
            if (bd.flags & flag) {
                readBoneName(bd.refIdxNameLen[r], nameBuf);
                dst.refIndex[r] = static_cast<short int>(skeletor_c::m_boneNames.RegisterChannel(nameBuf));
            } else {
                dst.refIndex[r] = -1;
            }
        }

        dst.offset[0] = bd.offset[0];
        dst.offset[1] = bd.offset[1];
        dst.offset[2] = bd.offset[2];
        dst.length    = bd.length;
        dst.weight    = bd.weight;
        dst.bendRatio = bd.bendRatio;
        dst.bendMax   = bd.bendMax;
        dst.spinRatio = bd.spinRatio;
    }

    memset(cache, 0, sizeof(skelcache_t));
    Q_strncpyz(cache->path, path, sizeof(cache->path));
    cache->skel = pSkel;
    cache->size = slabSize;
    cache_numskel++;
    if (cache >= skelcache && cache < skelcache + TIKI_MAX_SKELCACHE) {
        const int idx = static_cast<int>(cache - skelcache);
        SkelHashInsert(idx);
        s_skelStandby[idx] = false;
    }

    return true;
}

void SaveSkelDiskCache(
    const skelcache_t *cache,
    const char        *path,
    uint32_t           sourceFileLen,
    uint32_t           lodFileLen,
    uint32_t           sourceFlags,
    uint64_t           sourceKeyHash
)
{
    const char *baseDir = tiki_cache_detail::GetDiskCacheBaseDir();
    if (!baseDir || !cache || !cache->skel || !path || !path[0]) {
        return;
    }

    const skelHeaderGame_t *pSkel = cache->skel;
    if (pSkel->numSurfaces <= 0 || pSkel->numSurfaces > SKD_CACHE_MAX_SURFACES || pSkel->numBones < 0
        || pSkel->numBones > TIKI_MAX_BONES || pSkel->numBoxes < 0 || pSkel->numBoxes > SKD_CACHE_MAX_BOXES
        || pSkel->numMorphTargets < 0 || pSkel->numMorphTargets > SKD_CACHE_MAX_MORPHS) {
        return;
    }

    std::string canonicalPath;
    tiki_cache_detail::CanonicalizePath(path, canonicalPath);
    if (canonicalPath.empty() || canonicalPath.size() > 4096) {
        return;
    }

    // Measure morph target string table.
    uint32_t morphTargetsBytes = 0;
    if (pSkel->numMorphTargets > 0) {
        if (!pSkel->pMorphTargets || !pSkel->morphSlots) {
            return;
        }
        const char *mName = pSkel->pMorphTargets;
        for (int m = 0; m < pSkel->numMorphTargets; m++) {
            const size_t bytes = strlen(mName) + 1;
            if (morphTargetsBytes + bytes > SKD_CACHE_MAX_FILE_LEN) {
                return;
            }
            morphTargetsBytes += static_cast<uint32_t>(bytes);
            mName += bytes;
        }
    }

    // Serialize bones by channel/bone string names so cache is session-independent.
    std::vector<SkdCacheBoneDesc> boneDescs(static_cast<size_t>(pSkel->numBones));
    std::vector<uint8_t>          boneNamesBlob;
    boneNamesBlob.reserve(static_cast<size_t>(pSkel->numBones) * 32u);

    auto appendBoneTableName = [&](ChannelNameTable& table, int idx, uint16_t& outLen) -> bool {
        if (idx < 0 || idx >= table.NumChannels()) {
            return false;
        }
        const char *s = table.FindName(idx);
        if (!s || !s[0]) {
            return false;
        }
        const size_t len = strlen(s);
        if (len >= MAX_CHANNEL_NAME) {
            return false;
        }
        outLen = static_cast<uint16_t>(len);
        boneNamesBlob.insert(boneNamesBlob.end(), reinterpret_cast<const uint8_t *>(s),
                             reinterpret_cast<const uint8_t *>(s) + len);
        return true;
    };

    for (int b = 0; b < pSkel->numBones; b++) {
        const boneData_t& src = pSkel->pBones[b];
        SkdCacheBoneDesc& dst = boneDescs[static_cast<size_t>(b)];
        memset(&dst, 0, sizeof(dst));

        if (!IsValidBoneTypeValue(static_cast<int32_t>(src.boneType)) || src.numChannels < 0 || src.numChannels > 2
            || src.numRefs < 0 || src.numRefs > 2) {
            return;
        }

        dst.boneType    = static_cast<int32_t>(src.boneType);
        dst.numChannels = static_cast<uint8_t>(src.numChannels);
        dst.numRefs     = static_cast<uint8_t>(src.numRefs);

        if (src.channel >= 0) {
            if (!appendBoneTableName(skeletor_c::m_boneNames, src.channel, dst.channelNameLen)) {
                return;
            }
            dst.flags |= SKD_BONE_FLAG_HAS_CHANNEL;
        }
        if (src.parent >= 0) {
            if (!appendBoneTableName(skeletor_c::m_boneNames, src.parent, dst.parentNameLen)) {
                return;
            }
            dst.flags |= SKD_BONE_FLAG_HAS_PARENT;
        }
        for (int c = 0; c < src.numChannels; c++) {
            if (src.channelIndex[c] >= 0) {
                if (!appendBoneTableName(skeletor_c::m_channelNames, src.channelIndex[c], dst.chanIdxNameLen[c])) {
                    return;
                }
                dst.flags |= (c == 0) ? SKD_BONE_FLAG_HAS_CHAN0 : SKD_BONE_FLAG_HAS_CHAN1;
            }
        }
        for (int r = 0; r < src.numRefs; r++) {
            if (src.refIndex[r] >= 0) {
                if (!appendBoneTableName(skeletor_c::m_boneNames, src.refIndex[r], dst.refIdxNameLen[r])) {
                    return;
                }
                dst.flags |= (r == 0) ? SKD_BONE_FLAG_HAS_REF0 : SKD_BONE_FLAG_HAS_REF1;
            }
        }

        dst.offset[0] = src.offset[0];
        dst.offset[1] = src.offset[1];
        dst.offset[2] = src.offset[2];
        dst.length    = src.length;
        dst.weight    = src.weight;
        dst.bendRatio = src.bendRatio;
        dst.bendMax   = src.bendMax;
        dst.spinRatio = src.spinRatio;
    }

    // Collect surface descriptors and measure surface payload size.
    std::vector<SkdCacheSurfaceDesc> surfDescs(static_cast<size_t>(pSkel->numSurfaces));
    uint64_t                         surfacesDataBytes = 0;
    const skelSurfaceGame_t         *pSurf             = pSkel->pSurfaces;
    for (int s = 0; s < pSkel->numSurfaces; s++) {
        if (!pSurf) {
            return;
        }
        if (pSurf->numVerts < 0 || pSurf->numVerts > TIKI_MAX_VERTEXES || pSurf->numTriangles < 0
            || pSurf->numTriangles > TIKI_MAX_TRIANGLES) {
            return;
        }
        if (pSurf->numTriangles > 0 && (!pSurf->pTriangles || pSurf->numVerts <= 0)) {
            return;
        }
        if (pSurf->numVerts > 0 && (!pSurf->pVerts || !pSurf->pCollapse)) {
            return;
        }

        SkdCacheSurfaceDesc& sd = surfDescs[static_cast<size_t>(s)];
        memset(&sd, 0, sizeof(sd));
        sd.ident            = pSurf->ident;
        memcpy(sd.name, pSurf->name, sizeof(sd.name));
        sd.numTriangles     = pSurf->numTriangles;
        sd.numVerts         = pSurf->numVerts;
        sd.vertexBytes      = static_cast<uint32_t>(pSurf->numVerts > 0 ? pSurf->vertexBytes : 0u);
        sd.hasCollapseIndex = (pSurf->numVerts > 0 && pSurf->pCollapseIndex != NULL) ? 1u : 0u;

        surfacesDataBytes += static_cast<uint64_t>(sd.numTriangles) * 3u * sizeof(skelIndex_t);
        surfacesDataBytes += sd.vertexBytes;
        surfacesDataBytes += static_cast<uint64_t>(sd.numVerts) * sizeof(skelIndex_t);
        if (sd.hasCollapseIndex) {
            surfacesDataBytes += static_cast<uint64_t>(sd.numVerts) * sizeof(skelIndex_t);
        }
        if (surfacesDataBytes > SKD_CACHE_MAX_FILE_LEN) {
            return;
        }
        pSurf = pSurf->pNext;
    }

    const uint8_t  hasLOD        = (pSkel->pLOD != NULL) ? 1u : 0u;
    const uint64_t lodBytes      = hasLOD ? static_cast<uint64_t>(sizeof(lodControl_t)) : 0u;
    const uint64_t boneDescsSize = static_cast<uint64_t>(boneDescs.size()) * sizeof(SkdCacheBoneDesc);
    const uint64_t boxesSize     = static_cast<uint64_t>(pSkel->numBoxes) * sizeof(skelHitBox_t);
    const uint64_t surfDescsSize = static_cast<uint64_t>(surfDescs.size()) * sizeof(SkdCacheSurfaceDesc);
    const uint64_t totalSize     = static_cast<uint64_t>(sizeof(SkdCacheHeader))
                                 + static_cast<uint64_t>(canonicalPath.size()) + lodBytes + boneDescsSize
                                 + static_cast<uint64_t>(boneNamesBlob.size()) + boxesSize
                                 + static_cast<uint64_t>(morphTargetsBytes) + surfDescsSize + surfacesDataBytes;
    if (totalSize > SKD_CACHE_MAX_FILE_LEN) {
        return;
    }

    if (!EnsureSkdCacheDirCached(baseDir)) {
        return;
    }

    std::vector<uint8_t> out(static_cast<size_t>(totalSize), 0);

    SkdCacheHeader hdr;
    memset(&hdr, 0, sizeof(hdr));
    memcpy(hdr.magic, SKD_CACHE_MAGIC, sizeof(SKD_CACHE_MAGIC));
    hdr.formatVersion     = SKD_CACHE_FORMAT_VER;
    hdr.endianTag         = SKD_CACHE_ENDIAN_TAG;
    hdr.sourceFileLen     = sourceFileLen;
    hdr.lodFileLen        = lodFileLen;
    hdr.sourceFlags       = sourceFlags;
    hdr.sourceKeyHash     = sourceKeyHash;
    hdr.canonicalPathLen  = static_cast<uint32_t>(canonicalPath.size());
    hdr.skelVersion       = pSkel->version;
    hdr.scale             = pSkel->scale;
    hdr.numSurfaces       = pSkel->numSurfaces;
    hdr.numBones          = pSkel->numBones;
    hdr.numBoxes          = pSkel->numBoxes;
    hdr.numMorphTargets   = pSkel->numMorphTargets;
    hdr.morphTargetsBytes = morphTargetsBytes;
    hdr.boneNamesBytes    = static_cast<uint32_t>(boneNamesBlob.size());
    hdr.surfacesDataBytes = static_cast<uint32_t>(surfacesDataBytes);
    hdr.hasLOD            = hasLOD;
    for (int i = 0; i < TIKI_SKEL_LOD_INDEXES; i++) {
        hdr.lodIndex[i] = pSkel->lodIndex[i];
    }
    memcpy(hdr.skelName, pSkel->name, sizeof(hdr.skelName));

    uint8_t *dst = out.data() + sizeof(SkdCacheHeader);
    memcpy(dst, canonicalPath.data(), canonicalPath.size());
    dst += canonicalPath.size();

    if (hasLOD) {
        memcpy(dst, pSkel->pLOD, sizeof(lodControl_t));
        dst += sizeof(lodControl_t);
    }

    if (!boneDescs.empty()) {
        memcpy(dst, boneDescs.data(), static_cast<size_t>(boneDescsSize));
        dst += static_cast<size_t>(boneDescsSize);
    }

    if (!boneNamesBlob.empty()) {
        memcpy(dst, boneNamesBlob.data(), boneNamesBlob.size());
        dst += boneNamesBlob.size();
    }

    if (boxesSize > 0 && pSkel->pBoxes) {
        memcpy(dst, pSkel->pBoxes, static_cast<size_t>(boxesSize));
        dst += static_cast<size_t>(boxesSize);
    }

    if (morphTargetsBytes > 0 && pSkel->pMorphTargets) {
        memcpy(dst, pSkel->pMorphTargets, morphTargetsBytes);
        dst += morphTargetsBytes;
    }

    if (!surfDescs.empty()) {
        memcpy(dst, surfDescs.data(), static_cast<size_t>(surfDescsSize));
        dst += static_cast<size_t>(surfDescsSize);
    }

    pSurf = pSkel->pSurfaces;
    for (int s = 0; s < pSkel->numSurfaces; s++, pSurf = pSurf->pNext) {
        const SkdCacheSurfaceDesc& sd       = surfDescs[static_cast<size_t>(s)];
        const size_t               triBytes = static_cast<size_t>(sd.numTriangles) * 3u * sizeof(skelIndex_t);
        if (triBytes > 0) {
            memcpy(dst, pSurf->pTriangles, triBytes);
            dst += triBytes;
        }
        if (sd.vertexBytes > 0) {
            uint8_t *vertDst = dst;
            memcpy(vertDst, pSurf->pVerts, sd.vertexBytes);

            // Convert session-global morphSlots back to mesh-local target indices before saving.
            if (pSkel->numMorphTargets > 0 && pSkel->morphSlots) {
                uint8_t *vPtr = vertDst;
                for (int v = 0; v < sd.numVerts; v++) {
                    skeletorVertex_t sv;
                    memcpy(&sv, vPtr, sizeof(sv));
                    vPtr += sizeof(skeletorVertex_t);
                    for (int m = 0; m < sv.numMorphs; m++) {
                        skeletorMorph_t sm;
                        memcpy(&sm, vPtr, sizeof(sm));
                        int localIdx = -1;
                        for (int t = 0; t < pSkel->numMorphTargets; t++) {
                            if (pSkel->morphSlots[t] == sm.morphIndex) {
                                localIdx = t;
                                break;
                            }
                        }
                        if (localIdx < 0) {
                            return;
                        }
                        sm.morphIndex = localIdx;
                        memcpy(vPtr, &sm, sizeof(sm));
                        vPtr += sizeof(skeletorMorph_t);
                    }
                    vPtr += static_cast<size_t>(sv.numWeights) * sizeof(skelWeight_t);
                }
            }
            dst += sd.vertexBytes;
        }
        if (sd.numVerts > 0) {
            const size_t collapseBytes = static_cast<size_t>(sd.numVerts) * sizeof(skelIndex_t);
            memcpy(dst, pSurf->pCollapse, collapseBytes);
            dst += collapseBytes;
            if (sd.hasCollapseIndex) {
                memcpy(dst, pSurf->pCollapseIndex, collapseBytes);
                dst += collapseBytes;
            }
        }
    }

    memcpy(out.data(), &hdr, sizeof(hdr));
    const size_t crcStart = offsetof(SkdCacheHeader, endianTag);
    hdr.payloadCrc32      = skeletor_c::ComputeCRC32(out.data() + crcStart, out.size() - crcStart);
    memcpy(out.data(), &hdr, sizeof(hdr));

    const uint64_t pathHash = tiki_cache_detail::Fnv1a64(canonicalPath.data(), canonicalPath.size());
    char           finalPath[MAX_OSPATH];
    if (!tiki_cache_detail::BuildCacheFilePath(baseDir, "skd", pathHash, "skdbin", finalPath, sizeof(finalPath))) {
        return;
    }

    tiki_cache_detail::WriteCacheFileAtomic(finalPath, out.data(), out.size());
}

} // namespace

/*
===============
LoadBoneFromBuffer2
===============
*/
void LoadBoneFromBuffer2(boneFileData_t *fileData, boneData_t *boneData)
{
    char *newChannelName;
    char *newBoneRefName;
    int   i;

    memset(boneData, 0, sizeof(boneData_t));
    boneData->channel  = skeletor_c::m_boneNames.RegisterChannel(fileData->name);
    boneData->boneType = fileData->boneType;

    if (boneData->boneType == SKELBONE_HOSEROT) {
        i = LittleLongPtr(((byte *)fileData)[fileData->ofsBaseData + 9 * sizeof(float)]);

        if (i == 1) {
            boneData->boneType = SKELBONE_HOSEROTPARENT;
        } else if (i == 2) {
            boneData->boneType = SKELBONE_HOSEROTBOTH;
        }
    }

    newChannelName        = (char *)fileData + fileData->ofsChannelNames;
    boneData->numChannels = skelBone_Base::GetNumChannels(boneData->boneType);

    for (i = 0; i < boneData->numChannels; i++) {
        boneData->channelIndex[i] = skeletor_c::m_channelNames.RegisterChannel(newChannelName);
        if (boneData->channelIndex[i] < 0) {
            SKEL_Warning("Channel named %s not added. (Bone will not work without it)\n", newChannelName);
            boneData->boneType = SKELBONE_ZERO;
        }

        newChannelName += strlen(newChannelName) + 1;
    }

    newBoneRefName    = (char *)fileData + fileData->ofsBoneNames;
    boneData->numRefs = skelBone_Base::GetNumBoneRefs(boneData->boneType);

    for (i = 0; i < boneData->numRefs; i++) {
        boneData->refIndex[i] = skeletor_c::m_boneNames.RegisterChannel(newBoneRefName);
        newBoneRefName += strlen(newBoneRefName) + 1;
    }

    if (!strcmp(fileData->parent, SKEL_BONENAME_WORLD)) {
        boneData->parent = -1;
    } else {
        boneData->parent = skeletor_c::m_boneNames.RegisterChannel(fileData->parent);
    }

    switch (boneData->boneType) {
    case SKELBONE_ROTATION:
        {
            float *baseData = (float *)((char *)fileData + fileData->ofsBaseData);
            CopyLittleLong(&boneData->offset[0], &baseData[0]);
            CopyLittleLong(&boneData->offset[1], &baseData[1]);
            CopyLittleLong(&boneData->offset[2], &baseData[2]);
            break;
        }
    case SKELBONE_IKSHOULDER:
        {
            float *baseData = (float *)((char *)fileData + fileData->ofsBaseData);
            CopyLittleLong(&boneData->offset[0], &baseData[4]);
            CopyLittleLong(&boneData->offset[1], &baseData[5]);
            CopyLittleLong(&boneData->offset[2], &baseData[6]);
            break;
        }
    case SKELBONE_IKELBOW:
    case SKELBONE_IKWRIST:
        {
            float *pBaseData = (float *)((char *)fileData + fileData->ofsBaseData);
            vec3_t baseData;
            CopyLittleLong(&baseData[0], &pBaseData[0]);
            CopyLittleLong(&baseData[1], &pBaseData[1]);
            CopyLittleLong(&baseData[2], &pBaseData[2]);
            boneData->length = VectorLength(baseData);
            break;
        }
    case SKELBONE_AVROT:
        {
            float *baseData = (float *)((char *)fileData + fileData->ofsBaseData);
            CopyLittleLong(&boneData->length, &baseData[0]);
            CopyLittleLong(&boneData->offset[0], &baseData[1]);
            CopyLittleLong(&boneData->offset[1], &baseData[2]);
            CopyLittleLong(&boneData->offset[2], &baseData[3]);
            break;
        }
    case SKELBONE_HOSEROT:
    case SKELBONE_HOSEROTBOTH:
    case SKELBONE_HOSEROTPARENT:
        {
            float *baseData = (float *)((char *)fileData + fileData->ofsBaseData);
            CopyLittleLong(&boneData->offset[0], &baseData[3]);
            CopyLittleLong(&boneData->offset[1], &baseData[4]);
            CopyLittleLong(&boneData->offset[2], &baseData[5]);
            CopyLittleLong(&boneData->bendRatio, &baseData[0]);
            CopyLittleLong(&boneData->bendMax, &baseData[1]);
            CopyLittleLong(&boneData->spinRatio, &baseData[2]);
            break;
        }
    default:
        break;
    }
}

/*
===============
TIKI_CacheFileSkel
===============
*/
void TIKI_CacheFileSkel(skelHeader_t *pHeader, skelcache_t *cache, int length)
{
    skelHeaderGame_t  *pSkel;
    skelSurfaceGame_t *pGameSurf;
    skelSurface_t     *pSurf;
    int                i, j, k;
    size_t             nSurfBytes;
    size_t             nBoneBytes;
    size_t             nBoxBytes;
    size_t             nMorphBytes;
    size_t             nVertBytes;
    size_t             nTriBytes;
    byte              *gs_ptr = NULL;

    std::vector<int> morphRemap;

    pSurf      = (skelSurface_t *)((byte *)pHeader + pHeader->ofsSurfaces);
    nSurfBytes = 0;

    for (i = 0; i < pHeader->numSurfaces; i++) {
        skeletorVertex_t *pVert    = (skeletorVertex_t *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsVerts));
        const int         numVerts = LongNoSwapPtr(&pSurf->numVerts);

        nVertBytes = 0;
        for (j = 0; j < numVerts; j++) {
            const int numMorphs  = LongNoSwapPtr(&pVert->numMorphs);
            const int numWeights = LongNoSwapPtr(&pVert->numWeights);

            int iOffset = sizeof(skeletorMorph_t) * numMorphs;
            iOffset += sizeof(skelWeight_t) * numWeights;
            iOffset += sizeof(skeletorVertex_t);

            nVertBytes += iOffset;
            pVert = (skeletorVertex_t *)((byte *)pVert + iOffset);
        }

        nSurfBytes += sizeof(skelSurfaceGame_t);
        // triangles
        nSurfBytes += LongNoSwapPtr(&pSurf->numTriangles) * sizeof(skelIndex_t) * 3;
        nSurfBytes = PAD(nSurfBytes, sizeof(void *));
        // vertices
        nSurfBytes += nVertBytes;
        nSurfBytes = PAD(nSurfBytes, sizeof(void *));
        // collapse
        nSurfBytes += numVerts * sizeof(skelIndex_t);

        if (pHeader->version > TIKI_SKB_HEADER_VER_3) {
            // collapse indices
            nSurfBytes += numVerts * sizeof(skelIndex_t);
        }

        nSurfBytes = PAD(nSurfBytes, alignof(skelSurfaceGame_t));
        pSurf = (skelSurface_t *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsEnd));
    }

    nBoneBytes  = pHeader->numBones * sizeof(boneData_t);
    nBoxBytes   = 0;
    nMorphBytes = 0;

    if (pHeader->version > TIKI_SKB_HEADER_VERSION) {
        nBoxBytes = pHeader->numBoxes * sizeof(skelHitBox_t);
        if (pHeader->numMorphTargets) {
            const char *name = (const char *)pHeader + pHeader->ofsMorphTargets;
            for (i = 0; i < pHeader->numMorphTargets; ++i) {
                morphRemap.push_back(skeletor_c::MorphSlot(name));
                size_t bytes = strlen(name) + 1;
                nMorphBytes += bytes;
                name += bytes;
            }
        }
    } else if (pHeader->version == TIKI_SKB_HEADER_VERSION) {
        nBoxBytes = pHeader->numBoxes * sizeof(skelHitBox_t);
    }

    cache->size = sizeof(skelHeaderGame_t);
    cache->size += nSurfBytes;
    cache->size = PAD(cache->size, sizeof(void *));
    cache->size += nBoneBytes;
    cache->size = PAD(cache->size, sizeof(void *));
    cache->size += nBoxBytes;
    cache->size = PAD(cache->size, sizeof(void *));
    cache->size += nMorphBytes;
    cache->size = PAD(cache->size, alignof(int));
    cache->size += morphRemap.size() * sizeof(int);

    cache->skel = pSkel = (skelHeaderGame_t *)TIKI_Alloc(cache->size);
    byte *start_ptr     = (byte *)pSkel;
    byte *ptr           = start_ptr + sizeof(skelHeaderGame_t);

    pSkel->version     = pHeader->version;

    //
    // Added in 2.0
    //
    if (pHeader->version >= TIKI_SKD_HEADER_VERSION) {
        pSkel->scale = pHeader->scale * 0.52;
    } else {
        pSkel->scale = 0.52;
    }

    pSkel->numSurfaces = pHeader->numSurfaces;
    pSkel->numBones    = pHeader->numBones;
    pSkel->pSurfaces   = (skelSurfaceGame_t *)ptr;
    ptr += nSurfBytes;
    ptr           = (byte *)PADP(ptr, sizeof(void *));
    pSkel->pBones = (boneData_t *)ptr;
    ptr += nBoneBytes;
    ptr             = (byte *)PADP(ptr, sizeof(void *));
    pSkel->numBoxes = nBoxBytes ? pHeader->numBoxes : 0;
    pSkel->pBoxes   = (skelHitBox_t *)ptr;
    ptr += nBoxBytes;
    ptr                    = (byte *)PADP(ptr, sizeof(void *));
    pSkel->pLOD            = NULL;
    pSkel->numMorphTargets = nMorphBytes ? pHeader->numMorphTargets : 0;
    pSkel->pMorphTargets   = (char *)ptr;
    ptr += nMorphBytes;
    pSkel->morphSlots = nullptr;
    if (!morphRemap.empty()) {
        ptr = (byte *)PADP(ptr, alignof(int));
        memcpy(ptr, morphRemap.data(), morphRemap.size() * sizeof(int));
        pSkel->morphSlots = (const int *)ptr;
    }
    memcpy(pSkel->name, pHeader->name, sizeof(pSkel->name));

    for (i = 0; i < sizeof(pSkel->lodIndex) / sizeof(pSkel->lodIndex[0]); i++) {
        pSkel->lodIndex[i] = pHeader->version > TIKI_SKB_HEADER_VER_3 ? LongNoSwapPtr(&pHeader->lodIndex[i]) : 0;
    }

    pSurf     = (skelSurface_t *)((byte *)pHeader + pHeader->ofsSurfaces);
    pGameSurf = pSkel->pSurfaces;

    for (i = 0; i < pHeader->numSurfaces; i++) {
        skeletorVertex_t *pVert;
        const int         numTriangles = LongNoSwapPtr(&pSurf->numTriangles);
        const int         numVerts     = LongNoSwapPtr(&pSurf->numVerts);

        nTriBytes = numTriangles * sizeof(skelIndex_t) * 3;

        pVert = (skeletorVertex_t *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsVerts));

        nVertBytes = 0;
        for (j = 0; j < numVerts; j++) {
            const int numMorphs  = LongNoSwapPtr(&pVert->numMorphs);
            const int numWeights = LongNoSwapPtr(&pVert->numWeights);

            int iOffset = sizeof(skeletorMorph_t) * numMorphs;
            iOffset += sizeof(skelWeight_t) * numWeights;
            iOffset += sizeof(skeletorVertex_t);

            nVertBytes += iOffset;
            pVert = (skeletorVertex_t *)((byte *)pVert + iOffset);
        }

        gs_ptr = (byte *)(pGameSurf + 1);

        pGameSurf->ident            = LongNoSwapPtr(&pSurf->ident);
        pGameSurf->numTriangles     = numTriangles;
        pGameSurf->numVerts         = numVerts;
        pGameSurf->pStaticXyz       = NULL;
        pGameSurf->pStaticNormal    = NULL;
        pGameSurf->pStaticTexCoords = NULL;
        pGameSurf->pTriangles       = (skelIndex_t *)gs_ptr;
        gs_ptr += nTriBytes;
        gs_ptr            = (byte *)PADP(gs_ptr, sizeof(void *));
        pGameSurf->pVerts = (skeletorVertex_t *)gs_ptr;
        pGameSurf->vertexBytes = nVertBytes;
        gs_ptr += nVertBytes;
        gs_ptr               = (byte *)PADP(gs_ptr, sizeof(void *));
        pGameSurf->pCollapse = (skelIndex_t *)gs_ptr;
        gs_ptr += sizeof(*pGameSurf->pCollapse) * numVerts;
        if (pHeader->version > TIKI_SKB_HEADER_VER_3) {
            pGameSurf->pCollapseIndex = (skelIndex_t *)gs_ptr;
            gs_ptr += sizeof(*pGameSurf->pCollapseIndex) * numVerts;
        }

        memcpy(pGameSurf->name, pSurf->name, sizeof(pGameSurf->name));

        if (pGameSurf->numTriangles) {
            const int *pTriangles = (const int *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsTriangles));
            for (j = 0; j < numTriangles; j++) {
                pGameSurf->pTriangles[j * 3 + 0] = LongNoSwapPtr(&pTriangles[j * 3 + 0]);
                pGameSurf->pTriangles[j * 3 + 1] = LongNoSwapPtr(&pTriangles[j * 3 + 1]);
                pGameSurf->pTriangles[j * 3 + 2] = LongNoSwapPtr(&pTriangles[j * 3 + 2]);
            }
        } else {
            pGameSurf->pTriangles = NULL;
        }

        if (pGameSurf->numVerts) {
            skeletorVertex_t *skelVert = pGameSurf->pVerts;
            pVert                      = (skeletorVertex_t *)((char *)pSurf + LongNoSwapPtr(&pSurf->ofsVerts));

            for (j = 0; j < pGameSurf->numVerts; j++) {
                const int numMorphs  = LongNoSwapPtr(&pVert->numMorphs);
                const int numWeights = LongNoSwapPtr(&pVert->numWeights);

                int iOffset = sizeof(skeletorMorph_t) * numMorphs;
                iOffset += sizeof(skelWeight_t) * numWeights;
                iOffset += sizeof(skeletorVertex_t);

                skelVert->normal[0]    = FloatNoSwapPtr(&pVert->normal[0]);
                skelVert->normal[1]    = FloatNoSwapPtr(&pVert->normal[1]);
                skelVert->normal[2]    = FloatNoSwapPtr(&pVert->normal[2]);
                skelVert->texCoords[0] = FloatNoSwapPtr(&pVert->texCoords[0]);
                skelVert->texCoords[1] = FloatNoSwapPtr(&pVert->texCoords[1]);
                skelVert->numWeights   = numWeights;
                skelVert->numMorphs    = numMorphs;

                // copy morphs
                skeletorMorph_t *pMorph    = (skeletorMorph_t *)((byte *)pVert + sizeof(skeletorVertex_t));
                skeletorMorph_t *skelMorph = (skeletorMorph_t *)((byte *)skelVert + sizeof(skeletorVertex_t));
                for (k = 0; k < numMorphs; k++, pMorph++, skelMorph++) {
                    skelMorph->morphIndex = pSkel->morphSlots[LongNoSwapPtr(&pMorph->morphIndex)];
                    skelMorph->offset[0]  = FloatNoSwapPtr(&pMorph->offset[0]);
                    skelMorph->offset[1]  = FloatNoSwapPtr(&pMorph->offset[1]);
                    skelMorph->offset[2]  = FloatNoSwapPtr(&pMorph->offset[2]);
                }

                skelWeight_t *pWeight    = (skelWeight_t *)((byte *)pMorph);
                skelWeight_t *skelWeight = (skelWeight_t *)((byte *)skelMorph);
                for (k = 0; k < numWeights; k++, skelWeight++, pWeight++) {
                    skelWeight->boneIndex  = LongNoSwapPtr(&pWeight->boneIndex);
                    skelWeight->boneWeight = FloatNoSwapPtr(&pWeight->boneWeight);
                    skelWeight->offset[0]  = FloatNoSwapPtr(&pWeight->offset[0]);
                    skelWeight->offset[1]  = FloatNoSwapPtr(&pWeight->offset[1]);
                    skelWeight->offset[2]  = FloatNoSwapPtr(&pWeight->offset[2]);
                }

                pVert    = (skeletorVertex_t *)((byte *)pVert + iOffset);
                skelVert = (skeletorVertex_t *)((byte *)skelVert + iOffset);
            }

            assert((byte *)skelVert - (byte *)pGameSurf <= (byte *)pGameSurf->pCollapse - (byte *)pGameSurf);

            const int *pCollapse = (const int *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsCollapse));
            for (j = 0; j < numVerts; j++) {
                pGameSurf->pCollapse[j] = LongNoSwapPtr(&pCollapse[j]);
            }

            if (pHeader->version > TIKI_SKB_HEADER_VER_3) {
                const int *pCollapseIndex = (const int *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsCollapseIndex));
                for (j = 0; j < numVerts; j++) {
                    pGameSurf->pCollapseIndex[j] = LongNoSwapPtr(&pCollapseIndex[j]);
                }
            } else {
                pGameSurf->pCollapseIndex = NULL;
            }
        } else {
            pGameSurf->pVerts         = NULL;
            pGameSurf->pCollapse      = NULL;
            pGameSurf->pCollapseIndex = NULL;
        }

        if (i != pHeader->numSurfaces - 1) {
            pGameSurf->pNext = (skelSurfaceGame_t *)PADP(gs_ptr, alignof(skelSurfaceGame_t));
            pGameSurf        = pGameSurf->pNext;
            pSurf            = (skelSurface_t *)((byte *)pSurf + LongNoSwapPtr(&pSurf->ofsEnd));
        }
    }

    pGameSurf->pNext = NULL;

    assert(((byte *)pGameSurf - (byte *)pSkel) <= cache->size);

    if (nBoneBytes) {
        if (pHeader->version <= TIKI_SKB_HEADER_VERSION) {
            skelBoneName_t *TIKI_bones = (skelBoneName_t *)((byte *)pHeader + LongNoSwapPtr(&pHeader->ofsBones));
            for (i = 0; i < pSkel->numBones; i++) {
                const skelBoneName_t& bone = TIKI_bones[i];
                const char *boneName;

                if (bone.parent == -1) {
                    boneName = SKEL_BONENAME_WORLD;
                } else {
                    boneName = TIKI_bones[bone.parent].name;
                }

                CreatePosRotBoneData(bone.name, boneName, &pSkel->pBones[i]);
            }
        } else {
            boneFileData_t *boneBuffer = (boneFileData_t *)((byte *)pHeader + LongNoSwapPtr(&pHeader->ofsBones));
            for (i = 0; i < pSkel->numBones; i++) {
                LoadBoneFromBuffer2(boneBuffer, &pSkel->pBones[i]);
                boneBuffer = (boneFileData_t *)((byte *)boneBuffer + LongNoSwapPtr(&boneBuffer->ofsEnd));
            }
        }
    } else {
        pSkel->numBones = 0;
        pSkel->pBones   = NULL;
    }

    if (pHeader->version <= TIKI_SKB_HEADER_VER_3) {
        pSkel->numBoxes        = 0;
        pSkel->pBoxes          = NULL;
        pSkel->numMorphTargets = 0;
        pSkel->pMorphTargets   = NULL;
        return;
    }

    if (nBoxBytes) {
        if (pHeader->ofsBoxes <= 0 || (nBoxBytes + pHeader->ofsBoxes) > length) {
            Com_Printf("^~^~^ Box data is corrupted for '%s'\n", cache->path);
            pSkel->numBoxes = 0;
            pSkel->pBoxes   = NULL;
        } else {
            memcpy(pSkel->pBoxes, ((byte *)pHeader + pHeader->ofsBoxes), nBoxBytes);
        }
    } else {
        pSkel->numBoxes = 0;
        pSkel->pBoxes   = NULL;
    }

    if (pHeader->version <= TIKI_SKB_HEADER_VERSION) {
        pSkel->numMorphTargets = 0;
        pSkel->pMorphTargets   = NULL;
        return;
    }

    if (nMorphBytes) {
        if (pHeader->ofsMorphTargets <= 0 || (nMorphBytes + pHeader->ofsMorphTargets) > length) {
            Com_Printf("^~^~^ Morph targets data is corrupted for '%s'\n", cache->path);
            pSkel->numMorphTargets = 0;
            pSkel->pMorphTargets   = NULL;
        } else {
            memcpy(pSkel->pMorphTargets, ((byte *)pHeader + pHeader->ofsMorphTargets), nMorphBytes);
        }
    } else {
        pSkel->numMorphTargets = 0;
        pSkel->pMorphTargets   = NULL;
    }
}

/*
===============
TIKI_SortLOD
===============
*/
void TIKI_SortLOD(skelHeaderGame_t *skelmodel)
{
    skelSurfaceGame_t *surf;
    int16_t            parent[TIKI_MAX_VERTEXES];
    int16_t            root[TIKI_MAX_VERTEXES];
    int16_t            depth[TIKI_MAX_VERTEXES];
    int16_t            step[TIKI_MAX_VERTEXES];
    int16_t            up[10][TIKI_MAX_VERTEXES];
    int16_t            triBucket[TIKI_MAX_TRIANGLES];
    int                bucketCount[TIKI_MAX_VERTEXES + 2];
    int                bucketOffset[TIKI_MAX_VERTEXES + 2];
    skelIndex_t        sortedTris[TIKI_MAX_TRIANGLES * 3];

    for (surf = skelmodel->pSurfaces; surf != NULL; surf = surf->pNext) {
        const int numVerts = surf->numVerts;
        const int numTris  = surf->numTriangles;

        if (numVerts <= 2 || numTris <= 0 || !surf->pCollapse || !surf->pCollapseIndex || !surf->pTriangles) {
            continue;
        }

        if (numVerts > TIKI_MAX_VERTEXES || numTris > TIKI_MAX_TRIANGLES) {
            continue;
        }

        // Validate that pCollapse forms a downward forest (pCollapse[v] <= v for v >= 1)
        // and compute tree roots and depths in O(V). Vertex 0 is never collapsed in the
        // reference loop (which only collapses indices >= 1), so vertex 0 is always a root.
        bool isValidForest = true;
        int  maxDepth      = 0;
        parent[0]          = 0;
        root[0]            = 0;
        depth[0]           = 0;

        for (int v = 1; v < numVerts; v++) {
            const int p = surf->pCollapse[v];
            if (p < 0 || p > v) {
                isValidForest = false;
                break;
            }
            if (p == v) {
                parent[v] = (int16_t)v;
                root[v]   = (int16_t)v;
                depth[v]  = 0;
            } else {
                parent[v] = (int16_t)p;
                root[v]   = root[p];
                depth[v]  = (int16_t)(depth[p] + 1);
                if (depth[v] > maxDepth) {
                    maxDepth = depth[v];
                }
            }
        }

        if (!isValidForest) {
            TIKI_SortLOD_Fallback(surf);
            continue;
        }

        // Partition vertices into collapse groups matching the reference loop's exact cutoffs.
        // Bucket 0 is reserved for already-degenerate input triangles (a==b || b==c || c==a).
        // Group 0 collapses first (step = 1), group numGroups-1 collapses last (step = numGroups),
        // and vertices strictly below the final cutoff never collapse (step = numGroups + 1).
        int numGroups = 0;
        int nTriVerts = numVerts - 1;
        while (nTriVerts > 1) {
            int i;
            for (i = nTriVerts; i > 1; i--) {
                if (surf->pCollapseIndex[i - 1] != surf->pCollapseIndex[i]) {
                    break;
                }
            }
            const int16_t groupBucket = (int16_t)(numGroups + 1);
            for (int v = i; v <= nTriVerts; v++) {
                step[v] = groupBucket;
            }
            numGroups++;
            nTriVerts = i - 1;
        }
        const int maxBucket = numGroups + 1;
        for (int v = 0; v <= nTriVerts; v++) {
            step[v] = (int16_t)maxBucket;
        }

        // Build binary-lifting table only up to floor(log2(maxDepth)).
        int maxLog = 0;
        while ((1 << (maxLog + 1)) <= maxDepth) {
            maxLog++;
        }
        memcpy(up[0], parent, (size_t)numVerts * sizeof(int16_t));
        for (int k = 1; k <= maxLog; k++) {
            const int16_t *prev = up[k - 1];
            int16_t       *curr = up[k];
            for (int v = 0; v < numVerts; v++) {
                curr[v] = prev[prev[v]];
            }
        }

        // Exact bucket at which collapse[u] == collapse[v] first occurs:
        //   0            : already equal (u == v)
        //   1..numGroups : collapses in group (bucket - 1)
        //   maxBucket    : never collapses
        auto pairCollapseStep = [&](int u, int v) -> int {
            if (u == v) {
                return 0;
            }
            if (root[u] != root[v]) {
                return maxBucket;
            }
            if (depth[u] < depth[v]) {
                int tmp = u;
                u       = v;
                v       = tmp;
            }
            int diff = depth[u] - depth[v];
            if (diff > 0) {
                int lift = diff - 1;
                for (int k = 0; lift > 0; k++, lift >>= 1) {
                    if (lift & 1) {
                        u = up[k][u];
                    }
                }
                if (parent[u] == v) {
                    return step[u];
                }
                u = parent[u];
            }
            for (int k = maxLog; k >= 0; k--) {
                if (up[k][u] != up[k][v]) {
                    u = up[k][u];
                    v = up[k][v];
                }
            }
            return step[u < v ? u : v];
        };

        // Single O(T) pass to classify each triangle into its exact collapse-group bucket.
        memset(bucketCount, 0, (size_t)(maxBucket + 1) * sizeof(int));
        const skelIndex_t *tris = surf->pTriangles;
        for (int t = 0; t < numTris; t++) {
            const int a = tris[t * 3 + 0];
            const int b = tris[t * 3 + 1];
            const int c = tris[t * 3 + 2];

            int s;
            if ((unsigned)a >= (unsigned)numVerts || (unsigned)b >= (unsigned)numVerts
                || (unsigned)c >= (unsigned)numVerts) {
                s = 0;
            } else {
                s = pairCollapseStep(a, b);
                if (s > 0) {
                    const int s2 = pairCollapseStep(b, c);
                    if (s2 < s) {
                        s = s2;
                    }
                    if (s > 0) {
                        const int s3 = pairCollapseStep(c, a);
                        if (s3 < s) {
                            s = s3;
                        }
                    }
                }
            }

            triBucket[t] = (int16_t)s;
            bucketCount[s]++;
        }

        // Prefix sums: non-collapsing triangles (maxBucket) first, earliest-collapsed
        // triangles (bucket 1) near the end, and already-degenerate triangles (bucket 0)
        // last, matching the renderer's early-break LOD invariant at every cutoff.
        int offset = 0;
        for (int b = maxBucket; b >= 0; b--) {
            bucketOffset[b] = offset;
            offset += bucketCount[b];
        }

        for (int t = 0; t < numTris; t++) {
            const int dst       = bucketOffset[triBucket[t]]++ * 3;
            sortedTris[dst + 0] = tris[t * 3 + 0];
            sortedTris[dst + 1] = tris[t * 3 + 1];
            sortedTris[dst + 2] = tris[t * 3 + 2];
        }

        memcpy(surf->pTriangles, sortedTris, (size_t)numTris * 3 * sizeof(skelIndex_t));
    }
}

// All offsets here are relative to a bounded file or surface. Disk records may be unaligned.
static bool SkelSpan(int offset, int count, int stride, int end)
{
    return offset >= 0 && offset <= end && count >= 0 && count <= (end - offset) / stride;
}

static bool ValidSurface(const byte *bytes, int available, int version, int bones, int targets, int& length)
{
    const bool skb = version <= TIKI_SKB_HEADER_VERSION;
    const bool hasCollapseIndex = version > TIKI_SKB_HEADER_VER_3;
    const int header = hasCollapseIndex ? sizeof(skelSurface_t) : offsetof(skelSurface_t, ofsCollapseIndex);
    if (available < header) {
        return false;
    }
    skelSurface_t disk{};
    memcpy(&disk, bytes, header);
    const int verts = LittleLong(disk.numVerts);
    const int tris = LittleLong(disk.numTriangles);
    length = LittleLong(disk.ofsEnd);
    if (length < header || length > available || verts < 0 || verts > TIKI_MAX_VERTEXES
        || tris < 0 || tris > TIKI_MAX_TRIANGLES) {
        return false;
    }
    const int offsets[] = {LittleLong(disk.ofsVerts), LittleLong(disk.ofsTriangles),
                           LittleLong(disk.ofsCollapse), LittleLong(disk.ofsCollapseIndex)};
    if (skb && offsets[0] < header) return false; // The SKB converter copies this prefix.
    const int sections = hasCollapseIndex ? 4 : 3;
    int ends[4];
    const int counts[] = {verts, tris * 3, verts, verts};
    for (int i = 0; i < sections; ++i) {
        ends[i] = length;
        if (!counts[i]) {
            if (!SkelSpan(offsets[i], 0, 1, length)) return false;
            continue;
        }
        if (offsets[i] < header || offsets[i] > length) return false;
        for (int j = 0; j < sections; ++j) {
            if (j != i && counts[j] && offsets[j] == offsets[i]) return false;
            if (offsets[j] > offsets[i] && offsets[j] < ends[i]) ends[i] = offsets[j];
        }
        if (i && !SkelSpan(offsets[i], counts[i], sizeof(int), ends[i])) return false;
    }
    for (int i = 1; i <= 2; ++i) {
        for (int j = 0; j < counts[i]; ++j) {
            const int index = LittleLongPtr(bytes[offsets[i] + j * sizeof(int)]);
            if (index < 0 || index >= verts) return false;
        }
    }
    int pos = offsets[0];
    const int prefix = skb ? offsetof(skelVertex_t, weights) : sizeof(skeletorVertex_t);
    for (int i = 0; i < verts; ++i) {
        if (!SkelSpan(pos, 1, prefix, ends[0])) return false;
        const int weights = LittleLongPtr(bytes[pos + offsetof(skelVertex_t, numWeights)]);
        const int morphs = skb ? 0 : LittleLongPtr(bytes[pos + offsetof(skeletorVertex_t, numMorphs)]);
        pos += prefix;
        if (!SkelSpan(pos, morphs, sizeof(skeletorMorph_t), ends[0])) return false;
        for (int j = 0; j < morphs; ++j, pos += sizeof(skeletorMorph_t)) {
            const int index = LittleLongPtr(bytes[pos]);
            if (index < 0 || index >= targets) return false;
        }
        if (!weights || !SkelSpan(pos, weights, sizeof(skelWeight_t), ends[0])) return false;
        for (int j = 0; j < weights; ++j, pos += sizeof(skelWeight_t)) {
            const int index = LittleLongPtr(bytes[pos]);
            if (index < 0 || index >= bones) return false;
        }
    }
    return true;
}

static bool ValidModelLayout(skelHeader_t *h, int length, int version)
{
    const bool skb = version <= TIKI_SKB_HEADER_VERSION;
    const int header = version == TIKI_SKB_HEADER_VER_3 ? offsetof(skelHeader_t, lodIndex)
                     : skb ? offsetof(skelHeader_t, numMorphTargets)
                     : version == TIKI_SKD_HEADER_OLD_VERSION ? offsetof(skelHeader_t, scale) : sizeof(*h);
    if (length < header) return false;
    int end = LittleLong(h->ofsEnd);
    const int surfaces = LittleLong(h->numSurfaces);
    const int bones = LittleLong(h->numBones);
    int surface = LittleLong(h->ofsSurfaces);
    int bone = LittleLong(h->ofsBones);
    const int targets = skb ? 0 : LittleLong(h->numMorphTargets);
    if (!skb && end > length) {
        // Some shipped v5 files omit their final hitbox array but include any trailing morph names.
        const int boxes = LittleLong(h->numBoxes);
        const int missing = end - length;
        const int boxOffset = LittleLong(h->ofsBoxes);
        if (boxes <= 0 || missing % sizeof(skelHitBox_t) || missing / sizeof(skelHitBox_t) != (size_t)boxes
            || boxOffset < header || boxOffset > length || LittleLong(h->ofsMorphTargets) - (int64_t)boxOffset != missing)
            return false;
        h->numBoxes = 0;
        h->ofsMorphTargets = h->ofsBoxes;
        h->ofsEnd = LittleLong(length);
        end = length;
    }
    if (end > length || end < header || surface < header || surface > end || bone < header || bone > end
        || surfaces <= 0 || bones < 0 || bones > TIKI_MAX_BONES || targets < 0) return false;

    const int boxes = version > TIKI_SKB_HEADER_VER_3 ? LittleLong(h->numBoxes) : 0;
    const int boxStart = boxes ? LittleLong(h->ofsBoxes) : 0;
    const int morphStart = targets ? LittleLong(h->ofsMorphTargets) : 0;
    const int starts[] = {surface, bones ? bone : 0, boxStart, morphStart};
    int ends[4];
    for (int i = 0; i < 4; ++i) {
        ends[i] = end;
        if (!starts[i]) continue;
        if (starts[i] < header || starts[i] > end) return false;
        for (int j = 0; j < 4; ++j) {
            if (i != j && starts[i] == starts[j]) return false;
            if (starts[j] > starts[i] && starts[j] < ends[i]) ends[i] = starts[j];
        }
    }
    if (boxes && (!boxStart || !SkelSpan(boxStart, boxes, sizeof(skelHitBox_t), ends[2]))) return false;
    if (targets) {
        int pos = morphStart;
        if (!pos) return false;
        for (int i = 0; i < targets; ++i) {
            const char *name = (const char *)h + pos;
            const char *nul = (const char *)memchr(name, 0, ends[3] - pos);
            if (!nul) return false;
            pos += (int)(nul - name + 1);
        }
    }

    for (int i = 0; i < surfaces; ++i) {
        int span;
        if (!ValidSurface((const byte *)h + surface, ends[0] - surface, version, bones, targets, span)) return false;
        surface += span;
    }
    if (skb) {
        if (!SkelSpan(bone, bones, sizeof(skelBoneName_t), ends[1])) return false;
        for (int i = 0; i < bones; ++i) {
            skelBoneName_t b;
            memcpy(&b, (byte *)h + bone + i * sizeof(b), sizeof(b));
            const int parent = LittleShort(b.parent);
            if (parent < -1 || parent >= bones || !memchr(b.name, 0, sizeof(b.name))) return false;
        }
        return true;
    }
    for (int i = 0; i < bones; ++i) {
        boneFileData_t b;
        if (!SkelSpan(bone, 1, sizeof(b), ends[1])) return false;
        memcpy(&b, (byte *)h + bone, sizeof(b));
        const int length = LittleLong(b.ofsEnd);
        const int base = LittleLong(b.ofsBaseData);
        const int channels = LittleLong(b.ofsChannelNames);
        const int refs = LittleLong(b.ofsBoneNames);
        if (length < (int)sizeof(b) || length > ends[1] - bone || base < (int)sizeof(b)
            || channels < base || refs < channels || refs > length || !memchr(b.name, 0, sizeof(b.name))
            || !memchr(b.parent, 0, sizeof(b.parent))) return false;
        const int kind = LittleLong(b.boneType);
        const int baseSizes[] = {12, 0, 28, 12, 12, 40, 16, 0, -1, 0, 24, 24};
        if ((unsigned)kind >= ARRAY_LEN(baseSizes) || baseSizes[kind] < 0 || baseSizes[kind] > channels - base) return false;
        const int names[] = {skelBone_Base::GetNumChannels((boneType_t)kind), skelBone_Base::GetNumBoneRefs((boneType_t)kind)};
        const int offsets[] = {channels, refs, length};
        for (int group = 0; group < 2; ++group) {
            int pos = offsets[group];
            for (int n = 0; n < names[group]; ++n) {
                const char *name = (const char *)h + bone + pos;
                const char *nul = (const char *)memchr(name, 0, offsets[group + 1] - pos);
                if (!nul) return false;
                pos += (int)(nul - name + 1);
            }
        }
        bone += length;
    }
    return true;
}

/*
===============
TIKI_LoadSKB
===============
*/
qboolean TIKI_LoadSKB(const char *path, skelcache_t *cache)
{
    int            i, j, k;
    skelHeader_t  *pheader;
    skelSurface_t *surf;
    int            version;
    unsigned int   header;
    int            length        = 0;
    char          *buf           = NULL;
    int            totalVerts;
    int            newLength;
    skelHeader_t  *newHeader;
    skelSurface_t *oldSurf;
    skelSurface_t *newSurf;
    bool           useDiskCache  = (tiki_cache_detail::GetDiskCacheBaseDir() != NULL);
    uint32_t       sourceFlags   = 0;
    uint64_t       sourceKeyHash = 0;

    if (useDiskCache) {
        const bool isLoose = TIKI_ProbeLooseFile(path, NULL, NULL) || (FS_FileIsInPAK(path, NULL) != 1);
        if (!isLoose) {
            const int probeLen = TIKI_ReadFileEx(path, NULL, qtrue);
            if (probeLen < 0) {
                TIKI_DPrintf("Tiki:LoadAnim Couldn't load %s\n", path);
                return qfalse;
            }
            if (probeLen < 8) {
                return qfalse;
            }
            sourceFlags   = 0u;
            sourceKeyHash = TIKI_GetSessionManifestHash();
            if (TryLoadSkelDiskCache(path, cache, static_cast<uint32_t>(probeLen), 0u, sourceFlags, sourceKeyHash)) {
                return qtrue;
            }
        } else {
            length = TIKI_ReadFileEx(path, (void **)&buf, true);
            if (length < 0) {
                TIKI_DPrintf("Tiki:LoadAnim Couldn't load %s\n", path);
                return qfalse;
            }
            if (length < 8) {
                TIKI_FreeFile(buf);
                return qfalse;
            }
            sourceFlags   = SKD_SRC_FLAG_LOOSE;
            sourceKeyHash = HashLooseBuffer(14695981039346656037ULL, buf, static_cast<size_t>(length));
            if (TryLoadSkelDiskCache(path, cache, static_cast<uint32_t>(length), 0u, sourceFlags, sourceKeyHash)) {
                TIKI_FreeFile(buf);
                return qtrue;
            }
        }
    }

    if (!buf) {
        length = TIKI_ReadFileEx(path, (void **)&buf, true);
        if (length < 0) {
            TIKI_DPrintf("Tiki:LoadAnim Couldn't load %s\n", path);
            return qfalse;
        }

        if (length < 8) {
            TIKI_FreeFile(buf);
            return qfalse;
        }
    }
    pheader = (skelHeader_t *)TIKI_Alloc(length);
    memcpy(pheader, buf, length);
    TIKI_FreeFile(buf);
    memset(cache, 0, sizeof(skelcache_t));
    Q_strncpyz(cache->path, path, sizeof(cache->path));

    header = pheader->ident;
    if (header != TIKI_SKB_HEADER_IDENT) {
        TIKI_Error("TIKI_LoadSKB: Tried to load '%s' as a skeletal base frame (File has invalid header)\n", path);
        TIKI_Free(pheader);
        return qfalse;
    }

    version = LittleLong(pheader->version);
    if (version != TIKI_SKB_HEADER_VER_3 && version != TIKI_SKB_HEADER_VERSION) {
        TIKI_Error(
            "TIKI_LoadSKB: %s has wrong version (%i should be %i or %i)\n",
            path,
            version,
            TIKI_SKB_HEADER_VER_3,
            TIKI_SKB_HEADER_VERSION
        );
        TIKI_Free(pheader);
        return qfalse;
    }

    if (!ValidModelLayout(pheader, length, version)) {
        TIKI_Warning("TIKI_LoadSKB: invalid model layout in %s\n", path);
        TIKI_Free(pheader);
        return qfalse;
    }
    TIKI_SwapSkel(pheader);

    totalVerts = 0;
    surf       = (skelSurface_t *)((byte *)pheader + pheader->ofsSurfaces);
    for (i = 0; i < pheader->numSurfaces; i++) {
        totalVerts += LongNoSwapPtr(&surf->numVerts);
        surf = (skelSurface_t *)((byte *)surf + LongNoSwapPtr(&surf->ofsEnd));
    }

    if (totalVerts > (INT_MAX - length) / sizeof(unsigned int)) {
        TIKI_Free(pheader);
        return qfalse;
    }
    newLength = totalVerts * sizeof(unsigned int);
    newHeader = (skelHeader_t *)TIKI_Alloc(length + newLength);
    memcpy(newHeader, pheader, pheader->ofsSurfaces);

    if (newHeader->ofsBones > newHeader->ofsSurfaces) {
        newHeader->ofsBones += newLength;
    }
    if (version >= TIKI_SKB_HEADER_VERSION && newHeader->ofsBoxes > newHeader->ofsSurfaces) {
        newHeader->ofsBoxes += newLength;
    }
    if (newHeader->ofsEnd > newHeader->ofsSurfaces) {
        newHeader->ofsEnd += newLength;
    }

    oldSurf = (skelSurface_t *)((byte *)pheader + pheader->ofsSurfaces);
    newSurf = (skelSurface_t *)((byte *)newHeader + newHeader->ofsSurfaces);

    for (i = 0; i < pheader->numSurfaces; i++) {
        skeletorVertex_t *newVerts;
        skelVertex_t     *oldVerts;
        int               numVerts;

        memcpy(newSurf, oldSurf, oldSurf->ofsVerts);
        if (newSurf->ofsCollapse > LongNoSwapPtr(&newSurf->ofsVerts)) {
            int newOffset =
                LongNoSwapPtr(&newSurf->ofsCollapse) + sizeof(unsigned int) * LongNoSwapPtr(&newSurf->numVerts);
            memcpy(&newSurf->ofsCollapse, &newOffset, sizeof(newSurf->ofsCollapse));
        }
        if (version >= TIKI_SKB_HEADER_VERSION && newSurf->ofsCollapseIndex > LongNoSwapPtr(&newSurf->ofsVerts)) {
            int newOffset =
                LongNoSwapPtr(&newSurf->ofsCollapseIndex) + sizeof(unsigned int) * LongNoSwapPtr(&newSurf->numVerts);
            memcpy(&newSurf->ofsCollapseIndex, &newOffset, sizeof(newSurf->ofsCollapseIndex));
        }
        if (newSurf->ofsTriangles > LongNoSwapPtr(&newSurf->ofsVerts)) {
            int newOffset =
                LongNoSwapPtr(&newSurf->ofsTriangles) + sizeof(unsigned int) * LongNoSwapPtr(&newSurf->numVerts);
            memcpy(&newSurf->ofsTriangles, &newOffset, sizeof(newSurf->ofsTriangles));
        }
        if (newSurf->ofsEnd > LongNoSwapPtr(&newSurf->ofsVerts)) {
            int newOffset = LongNoSwapPtr(&newSurf->ofsEnd) + sizeof(unsigned int) * LongNoSwapPtr(&newSurf->numVerts);
            memcpy(&newSurf->ofsEnd, &newOffset, sizeof(newSurf->ofsEnd));
        }

        oldVerts = (skelVertex_t *)((byte *)oldSurf + oldSurf->ofsVerts);
        newVerts = (skeletorVertex_t *)((byte *)newSurf + newSurf->ofsVerts);

        numVerts = LongNoSwapPtr(&oldSurf->numVerts);
        for (j = 0; j < numVerts; j++) {
            int numMorphs, numWeights;

            memcpy(newVerts->normal, oldVerts->normal, sizeof(newVerts->normal));
            memcpy(newVerts->texCoords, oldVerts->texCoords, sizeof(newVerts->texCoords));

            numMorphs  = 0;
            numWeights = LongNoSwapPtr(&oldVerts->numWeights);
            memcpy(&newVerts->numMorphs, &numMorphs, sizeof(newVerts->numMorphs));
            memcpy(&newVerts->numWeights, &numWeights, sizeof(newVerts->numWeights));

            skelWeight_t *newWeights = (skelWeight_t *)((byte *)newVerts + sizeof(skeletorVertex_t));

            for (k = 0; k < numWeights; k++) {
                memcpy(newWeights, &oldVerts->weights[k], sizeof(skelWeight_t));
                newWeights++;
            }

            oldVerts = (skelVertex_t *)((byte *)oldVerts + sizeof(skelWeight_t) * numWeights
                                        + (sizeof(skelVertex_t) - sizeof(skelWeight_t)));
            newVerts =
                (skeletorVertex_t *)((byte *)newVerts + sizeof(skeletorVertex_t) + sizeof(skelWeight_t) * numWeights);
        }

        memcpy(newVerts, oldVerts, LongNoSwapPtr(&oldSurf->ofsEnd) - ((byte *)oldVerts - (byte *)oldSurf));
        oldSurf = (skelSurface_t *)((byte *)oldSurf + LongNoSwapPtr(&oldSurf->ofsEnd));
        newSurf = (skelSurface_t *)((byte *)newSurf + LongNoSwapPtr(&newSurf->ofsEnd));
    }

    memcpy(newSurf, oldSurf, pheader->ofsEnd - ((char *)oldSurf - (char *)pheader));
    TIKI_Free(pheader);
    TIKI_CacheFileSkel(newHeader, cache, length + newLength);
    TIKI_Free(newHeader);
    cache_numskel++;
    if (cache >= skelcache && cache < skelcache + TIKI_MAX_SKELCACHE) {
        const int idx = (int)(cache - skelcache);
        SkelHashInsert(idx);
        s_skelStandby[idx] = false;
    }

    if (useDiskCache) {
        SaveSkelDiskCache(cache, path, static_cast<uint32_t>(length), 0u, sourceFlags, sourceKeyHash);
    }

    return qtrue;
}

/*
===============
SaveLODFile
===============
*/
void SaveLODFile(const char *path, lodControl_t *LOD)
{
    fileHandle_t file = FS_FOpenFileWrite_HomeData(path);
    if (!file) {
        TIKI_Warning("SaveLODFile: Failed to open file %s\n", path);
        return;
    }

    FS_Write(LOD, sizeof(lodControl_t), file);
}

/*
===============
GetLODFile
===============
*/
void GetLODFile(skelcache_t *cache)
{
    lodControl_t      *LOD;
    char               pathLOD[256];
    char              *buf;
    int                i;
    skelSurfaceGame_t *pSurf;
    bool               bCanLod = false;
    char              *ext;
    int                length;

    pSurf = cache->skel->pSurfaces;

    for (i = 0; i < cache->skel->numSurfaces; i++) {
        if (pSurf->numVerts > 0 && pSurf->pCollapseIndex && pSurf->pCollapseIndex[0] != pSurf->pCollapseIndex[pSurf->numVerts - 1]) {
            bCanLod = true;
            break;
        }

        pSurf = pSurf->pNext;
    }

    if (!bCanLod) {
        return;
    }

    Q_strncpyz(pathLOD, cache->path, sizeof(pathLOD));
    ext = strrchr(pathLOD, '.');
    if (!ext || strlen(ext) != 4) {
        return;
    }
    ++ext;
    strcpy(ext, "lod");

    length = TIKI_ReadFileEx(pathLOD, (void **)&buf, true);
    if (length == sizeof(lodControl_t)) {
        LOD = (lodControl_t *)TIKI_Alloc(sizeof(lodControl_t));
        memcpy(LOD, buf, sizeof(*LOD));
        TIKI_FreeFile(buf);

        LOD->minMetric = LittleFloat(LOD->minMetric);
        LOD->maxMetric = LittleFloat(LOD->maxMetric);

        for (i = 0; i < MAX_LOD_CURVE_POINTS; i++) {
            LOD->curve[i].pos = LittleFloat(LOD->curve[i].pos);
            LOD->curve[i].val = LittleFloat(LOD->curve[i].val);
        }

        for (i = 0; i < MAX_LOD_CURVE_CONSTS; i++) {
            LOD->consts[i].base   = LittleFloat(LOD->consts[i].base);
            LOD->consts[i].scale  = LittleFloat(LOD->consts[i].scale);
            LOD->consts[i].cutoff = LittleFloat(LOD->consts[i].cutoff);
        }
    } else {
        if (length >= 0) {
            TIKI_FreeFile(buf);
        }
        LOD               = (lodControl_t *)TIKI_Alloc(sizeof(lodControl_t));
        LOD->minMetric    = 1.0f;
        LOD->maxMetric    = 0.2f;
        LOD->curve[0].pos = 0.0f;
        LOD->curve[0].val = 0.0f;
        LOD->curve[1].pos = 0.5f;
        LOD->curve[1].val = (float)cache->skel->lodIndex[1];
        LOD->curve[2].pos = 0.8f;
        LOD->curve[2].val = (float)cache->skel->lodIndex[1];
        LOD->curve[3].pos = 0.95f;
        LOD->curve[3].val = (float)cache->skel->lodIndex[1];
        LOD->curve[4].pos = 1.0f;

        for (i = TIKI_SKEL_LOD_INDEXES - 1; cache->skel->lodIndex[i] > cache->skel->lodIndex[3]; i--) {
            if (i <= 2) {
                break;
            }
        }

        LOD->curve[4].val = (float)cache->skel->lodIndex[i];

        for (i = 1; i < MAX_LOD_CURVE_POINTS - 1; i++) {
            if (LOD->curve[i].pos < LOD->curve[i - 1].pos) {
                LOD->curve[i].val = LOD->curve[i - 1].pos;
            }
        }
    }

    TIKI_CalcLodConsts(LOD);
    cache->skel->pLOD = LOD;
}

/*
===============
TIKI_CalcLodConsts
===============
*/
void TIKI_CalcLodConsts(lodControl_t *LOD)
{
    int i;

    for (i = 0; i < 4; i++) {
        float common =
            (LOD->curve[i + 1].val - LOD->curve[i + 0].val) / (LOD->curve[i + 1].pos - LOD->curve[i + 0].pos);

        LOD->consts[i].base = LOD->curve[i + 0].val
                            + (LOD->minMetric / (LOD->minMetric - LOD->maxMetric) - LOD->curve[i + 0].pos) * common;
        LOD->consts[i].scale  = common / (LOD->maxMetric - LOD->minMetric);
        LOD->consts[i].cutoff = LOD->minMetric + (LOD->maxMetric - LOD->minMetric) * LOD->curve[i + 0].pos;
    }
}

/*
===============
TIKI_LoadSKD
===============
*/
qboolean TIKI_LoadSKD(const char *path, skelcache_t *cache)
{
    skelHeader_t *pheader = NULL;
    int           version;
    unsigned int  header;
    int           length        = 0;
    bool          useDiskCache  = (tiki_cache_detail::GetDiskCacheBaseDir() != NULL);
    uint32_t      lodFileLen    = 0;
    uint32_t      sourceFlags   = SKD_SRC_FLAG_IS_SKD;
    uint64_t      sourceKeyHash = 0;

    if (useDiskCache) {
        char       pathLOD[256];
        const bool hasLodPath   = BuildLodPath(path, pathLOD, sizeof(pathLOD));
        const bool skelHasLoose = TIKI_ProbeLooseFile(path, NULL, NULL);
        const bool skelInPak    = (FS_FileIsInPAK(path, NULL) == 1);
        const bool skelIsLoose  = skelHasLoose || !skelInPak;
        const bool lodHasLoose  = hasLodPath && TIKI_ProbeLooseFile(pathLOD, NULL, NULL);
        const bool lodInPak     = hasLodPath && (FS_FileIsInPAK(pathLOD, NULL) == 1);

        if (!skelIsLoose && !lodHasLoose) {
            const int probeLen = TIKI_ReadFileEx(path, NULL, qtrue);
            if (probeLen < 0) {
                TIKI_DPrintf("Tiki:LoadAnim Couldn't load %s\n", path);
                return qfalse;
            }
            if (probeLen < 8) {
                return qfalse;
            }
            if (lodInPak) {
                const int lodProbe = TIKI_ReadFileEx(pathLOD, NULL, qtrue);
                if (lodProbe > 0) {
                    lodFileLen = static_cast<uint32_t>(lodProbe);
                }
            }
            sourceFlags = SKD_SRC_FLAG_IS_SKD
                        | ((lodFileLen == static_cast<uint32_t>(sizeof(lodControl_t))) ? SKD_SRC_FLAG_HAS_LOD : 0u);
            sourceKeyHash = TIKI_GetSessionManifestHash();
            if (TryLoadSkelDiskCache(
                    path, cache, static_cast<uint32_t>(probeLen), lodFileLen, sourceFlags, sourceKeyHash
                )) {
                return qtrue;
            }
        } else {
            length = TIKI_ReadFileEx(path, (void **)&pheader, qtrue);
            if (length < 0) {
                TIKI_DPrintf("Tiki:LoadAnim Couldn't load %s\n", path);
                return qfalse;
            }
            if (length < 8) {
                TIKI_FreeFile(pheader);
                return qfalse;
            }

            sourceKeyHash = HashLooseBuffer(14695981039346656037ULL, pheader, static_cast<size_t>(length));
            if (hasLodPath) {
                if (lodHasLoose) {
                    void     *lodBuf = NULL;
                    const int lodLen = TIKI_ReadFileEx(pathLOD, &lodBuf, qtrue);
                    if (lodLen > 0) {
                        lodFileLen    = static_cast<uint32_t>(lodLen);
                        sourceKeyHash = HashLooseBuffer(sourceKeyHash, lodBuf, static_cast<size_t>(lodLen));
                    }
                    if (lodLen >= 0 && lodBuf) {
                        TIKI_FreeFile(lodBuf);
                    }
                } else if (lodInPak) {
                    const int lodProbe = TIKI_ReadFileEx(pathLOD, NULL, qtrue);
                    if (lodProbe > 0) {
                        lodFileLen = static_cast<uint32_t>(lodProbe);
                        const uint64_t pakHash = TIKI_GetSessionManifestHash();
                        sourceKeyHash = tiki_cache_detail::Fnv1a64Update(sourceKeyHash, &pakHash, sizeof(pakHash));
                    }
                }
            }
            sourceFlags = SKD_SRC_FLAG_IS_SKD | SKD_SRC_FLAG_LOOSE
                        | ((lodFileLen == static_cast<uint32_t>(sizeof(lodControl_t))) ? SKD_SRC_FLAG_HAS_LOD : 0u);
            if (TryLoadSkelDiskCache(
                    path, cache, static_cast<uint32_t>(length), lodFileLen, sourceFlags, sourceKeyHash
                )) {
                TIKI_FreeFile(pheader);
                return qtrue;
            }
        }
    }

    if (!pheader) {
        length = TIKI_ReadFileEx(path, (void **)&pheader, qtrue);
        if (length < 0) {
            TIKI_DPrintf("Tiki:LoadAnim Couldn't load %s\n", path);
            return qfalse;
        }

        if (length < 8) {
            TIKI_FreeFile(pheader);
            return qfalse;
        }
    }

    memset(cache, 0, sizeof(skelcache_t));
    Q_strncpyz(cache->path, path, sizeof(cache->path));

    // Check the signature
    header = pheader->ident;
    if (header != TIKI_SKD_HEADER_IDENT) {
        TIKI_Error("TIKI_LoadSKD: Tried to load '%s' as a skeletal base frame (File has invalid header)\n", path);
        TIKI_FreeFile(pheader);
        return qfalse;
    }

    // Check the version
    version = LittleLong(pheader->version);
    if (version != TIKI_SKD_HEADER_OLD_VERSION && version != TIKI_SKD_HEADER_VERSION) {
        TIKI_Error("TIKI_LoadSKD: %s has wrong version (%i should be %i)\n", path, version, TIKI_SKD_HEADER_VERSION);
        TIKI_FreeFile(pheader);
        return qfalse;
    }

    if (!ValidModelLayout(pheader, length, version)) {
        TIKI_Warning("TIKI_LoadSKD: invalid model layout in %s\n", path);
        TIKI_FreeFile(pheader);
        return qfalse;
    }
    TIKI_SwapSkel(pheader);

    // Cache the skeleton
    TIKI_CacheFileSkel(pheader, cache, length);
    TIKI_FreeFile(pheader);
    cache_numskel++;
    if (cache >= skelcache && cache < skelcache + TIKI_MAX_SKELCACHE) {
        const int idx = (int)(cache - skelcache);
        SkelHashInsert(idx);
        s_skelStandby[idx] = false;
    }

    // Get the lod file associated with the skeleton
    GetLODFile(cache);
    TIKI_SortLOD(cache->skel);

    if (useDiskCache) {
        SaveSkelDiskCache(cache, path, static_cast<uint32_t>(length), lodFileLen, sourceFlags, sourceKeyHash);
    }

    return true;
}

/*
===============
TIKI_GetSkel
===============
*/
skelHeaderGame_t *TIKI_GetSkel(int index)
{
    return skelcache[index].skel;
}

/*
===============
TIKI_GetSkelCache
===============
*/
int TIKI_GetSkelCache(skelHeaderGame_t *pSkel)
{
    skelcache_t *cache = TIKI_FindSkelByHeader(pSkel);
    if (cache) {
        return (int)(cache - skelcache);
    }

    return -1;
}

/*
===============
TIKI_FreeSkel
===============
*/
void TIKI_FreeSkel(int index)
{
    if (index < 0 || index >= cache_maxskel) {
        TIKI_Error("TIKI_FreeSkel: handle %d out of range\n", index);
        return;
    }

    if (!skelcache[index].skel) {
        TIKI_Error("TIKI_FreeSkel: NULL pointer for %s\n", skelcache[index].path);
        return;
    }

    TIKI_FreeSkelCache(&skelcache[index]);
    cache_numskel--;
}

/*
===============
TIKI_FreeSkelCache
===============
*/
void TIKI_FreeSkelCache(skelcache_t *cache)
{
    skelSurfaceGame_t *pSurf;

    if (cache->skel == NULL) {
        return;
    }

    if (cache >= skelcache && cache < skelcache + TIKI_MAX_SKELCACHE) {
        SkelHashRemove((int)(cache - skelcache));
    }

    for (pSurf = cache->skel->pSurfaces; pSurf != NULL; pSurf = pSurf->pNext) {
        if (pSurf->pStaticXyz) {
            TIKI_Free(pSurf->pStaticXyz);
        }
    }

    if (cache->skel->pLOD) {
        TIKI_Free(cache->skel->pLOD);
    }

    TIKI_Free(cache->skel);
    cache->skel    = NULL;
    cache->size    = 0;
    cache->path[0] = 0;
    cache->numuses = 0;
}

/*
===============
TIKI_FindSkel
===============
*/
skelcache_t *TIKI_FindSkel(const char *path)
{
    if (!path || !s_skelHashInit || cache_numskel <= 0) {
        return NULL;
    }

    uint32_t slot = SkelHashPath(path) & SKEL_HASH_MASK;
    while (s_skelPathHash[slot] >= 0) {
        skelcache_t *cache = &skelcache[s_skelPathHash[slot]];
        if (cache->skel && !strcmp(path, cache->path)) {
            return cache;
        }
        slot = (slot + 1) & SKEL_HASH_MASK;
    }

    return NULL;
}

/*
===============
TIKI_FindSkelByHeader

Added in OPM
Return the skelcache associated with the specified skelmodel
===============
*/
skelcache_t *TIKI_FindSkelByHeader(skelHeaderGame_t *skelmodel)
{
    if (!skelmodel || !s_skelHashInit || cache_numskel <= 0) {
        return NULL;
    }

    uint32_t slot = SkelHashPtr(skelmodel) & SKEL_HASH_MASK;
    while (s_skelHeaderHash[slot] >= 0) {
        skelcache_t *cache = &skelcache[s_skelHeaderHash[slot]];
        if (cache->skel == skelmodel) {
            return cache;
        }
        slot = (slot + 1) & SKEL_HASH_MASK;
    }

    return NULL;
}

/*
===============
TIKI_FindFreeSkel
===============
*/
skelcache_t *TIKI_FindFreeSkel(void)
{
    int i;

    SkelHashEnsureInit();

    for (int attempt = 0; attempt < 2; attempt++) {
        for (i = s_skelFreeHint; i < TIKI_MAX_SKELCACHE; i++) {
            if (!skelcache[i].skel) {
                s_skelFreeHint = (i + 1 < TIKI_MAX_SKELCACHE) ? i + 1 : 0;
                return &skelcache[i];
            }
        }
        for (i = 0; i < s_skelFreeHint; i++) {
            if (!skelcache[i].skel) {
                s_skelFreeHint = (i + 1 < TIKI_MAX_SKELCACHE) ? i + 1 : 0;
                return &skelcache[i];
            }
        }

        if (attempt == 0) {
            TIKI_PurgeStandbyCache();
        }
    }

    return NULL;
}

void TIKI_MarkAllSkelsStandby(void)
{
    SkelHashEnsureInit();
    for (int i = 0; i < cache_maxskel; i++) {
        if (!skelcache[i].skel) {
            s_skelStandby[i] = false;
            continue;
        }
        s_skelStandby[i] = true;
        // Release renderer-baked static model buffers so the next map re-bakes cleanly.
        for (skelSurfaceGame_t *pSurf = skelcache[i].skel->pSurfaces; pSurf != NULL; pSurf = pSurf->pNext) {
            if (pSurf->pStaticXyz) {
                TIKI_Free(pSurf->pStaticXyz);
                pSurf->pStaticXyz       = NULL;
                pSurf->pStaticNormal    = NULL;
                pSurf->pStaticTexCoords = NULL;
            }
        }
    }
}

void TIKI_MarkSkelActive(int index)
{
    if (index >= 0 && index < TIKI_MAX_SKELCACHE) {
        s_skelStandby[index] = false;
    }
}

void TIKI_PurgeStandbySkels(void)
{
    for (int i = 0; i < cache_maxskel; i++) {
        if (skelcache[i].skel && s_skelStandby[i] && skelcache[i].numuses <= 0) {
            TIKI_FreeSkel(i);
        }
    }
}

/*
===============
TIKI_RegisterSkel
===============
*/
int TIKI_RegisterSkel(const char *path, dtiki_t *tiki)
{
    char         tempName[257];
    skelcache_t *cache;
    const char  *extension;

    // Find a skel with the same name
    cache = TIKI_FindSkel(path);
    if (cache) {
        const int idx = (int)(cache - skelcache);
        s_skelStandby[idx] = false;
        return idx;
    }

    // Find a free skel
    cache = TIKI_FindFreeSkel();
    if (!cache) {
        TIKI_Error("TIKI_RegisterSkel: No free spots open in skel cache for %s\n", path);
        return -1;
    }
    
    cache->numuses = 0;

    if (cache - skelcache + 1 > cache_maxskel) {
        cache_maxskel = cache - skelcache + 1;
    }

    extension = TIKI_FileExtension(path);
    if (!strcmp(extension, "skb")) {
        if (!TIKI_LoadSKB(path, cache)) {
            return -1;
        }
    } else if (!strcmp(extension, "skd")) {
        if (!TIKI_LoadSKD(path, cache)) {
            return -1;
        }
    } else {
        TIKI_Error("TIKI_RegisterSkel: Unknown extension %s\n", extension);
        return -1;
    }

#ifndef DEDICATED
    tempName[0] = 'l';
    Q_strncpyz(tempName + 1, path, sizeof(tempName) - 1);
    UI_LoadResource(tempName);
#else
    (void)tempName;
#endif

    return cache - skelcache;
}
