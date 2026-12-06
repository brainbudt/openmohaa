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

// tiki_files.cpp : TIKI File Loader

#include <climits>
#include <cstddef>
#include <stdint.h>
#include <sys/stat.h>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <vector>
#include "q_shared.h"
#include "qcommon.h"
#include "../skeletor/skeletor.h"
#include "../skeletor/tokenizer.h"
#include "../client/client.h"
#include "../corepp/tiki.h"
#include "../corepp/mem_tempalloc.h"
#include "tiki_disk_cache.h"

qboolean g_tikiLoadHasLooseSource = qfalse;

qboolean tiki_loading;
cvar_t  *dumploadedanims;
cvar_t  *low_anim_memory;
cvar_t  *showLoad;
cvar_t  *convertAnims;

typedef struct {
    char                      path[100];
    skelAnimDataGameHeader_t *data;
    int                       numusers;
    int                       lookup;
} skeletorCacheEntry_t;

static int m_numInCache;

class InitSkelCache
{
public:
    static class InitSkelCache init;

    InitSkelCache();
};

static constexpr uint32_t ANIM_CACHE_HASH_SIZE = 16384;
static constexpr uint32_t ANIM_CACHE_HASH_MASK = ANIM_CACHE_HASH_SIZE - 1;

static int                  m_cachedDataLookup[MAX_TIKI_ALIASES];
static skeletorCacheEntry_t m_cachedData[MAX_TIKI_ALIASES];
static int16_t              m_cachedDataHash[ANIM_CACHE_HASH_SIZE];
static int16_t              m_cachedFreeStack[MAX_TIKI_ALIASES];
static int                  m_cachedFreeCount = 0;
InitSkelCache               InitSkelCache::init;
MEM_TempAlloc               TIKI_allocator;

static uint64_t s_newAnimManifestHash = 0;
static bool     s_newAnimChecked      = false;
static bool     s_hasNewAnimDir       = true;

static inline uint32_t HashAnimPathCI(const char *path)
{
    uint32_t hash = 2166136261u;
    for (const unsigned char *p = (const unsigned char *)path; *p; ++p) {
        unsigned char c = *p;
        if (c >= 'A' && c <= 'Z') {
            c = (unsigned char)(c + ('a' - 'A'));
        }
        hash ^= c;
        hash *= 16777619u;
    }
    return hash;
}

static void AnimCacheHashInsert(int dataIdx)
{
    uint32_t slot = HashAnimPathCI(m_cachedData[dataIdx].path) & ANIM_CACHE_HASH_MASK;
    while (m_cachedDataHash[slot] >= 0) {
        if (m_cachedDataHash[slot] == dataIdx) {
            return;
        }
        slot = (slot + 1) & ANIM_CACHE_HASH_MASK;
    }
    m_cachedDataHash[slot] = (int16_t)dataIdx;
}

static void AnimCacheHashRemove(int dataIdx)
{
    uint32_t slot = HashAnimPathCI(m_cachedData[dataIdx].path) & ANIM_CACHE_HASH_MASK;
    while (m_cachedDataHash[slot] >= 0) {
        if (m_cachedDataHash[slot] == dataIdx) {
            uint32_t hole = slot;
            uint32_t cur  = (hole + 1) & ANIM_CACHE_HASH_MASK;
            while (m_cachedDataHash[cur] >= 0) {
                const uint32_t ideal =
                    HashAnimPathCI(m_cachedData[m_cachedDataHash[cur]].path) & ANIM_CACHE_HASH_MASK;
                if (((hole - ideal) & ANIM_CACHE_HASH_MASK) < ((cur - ideal) & ANIM_CACHE_HASH_MASK)) {
                    m_cachedDataHash[hole] = m_cachedDataHash[cur];
                    hole                   = cur;
                }
                cur = (cur + 1) & ANIM_CACHE_HASH_MASK;
            }
            m_cachedDataHash[hole] = -1;
            return;
        }
        slot = (slot + 1) & ANIM_CACHE_HASH_MASK;
    }
}

static inline void MixHashStr(uint64_t& hash, const char *s)
{
    if (!s) {
        s = "";
    }
    for (const unsigned char *p = (const unsigned char *)s; *p; ++p) {
        hash ^= *p;
        hash *= 1099511628211ULL;
    }
    hash ^= 0xffu;
    hash *= 1099511628211ULL;
}

uint64_t TIKI_GetPakManifestHash(void)
{
    static cvar_t  *s_manifestCvar     = NULL;
    static int      s_lastModCount     = -1;
    static uint64_t s_cachedCvarHash   = 0;

    if (!FS_Initialized()) {
        return 14695981039346656037ULL;
    }

    if (!s_manifestCvar) {
        s_manifestCvar = Cvar_FindVar("fs_pak_manifest_hash");
    }

    if (s_manifestCvar && s_manifestCvar->string && s_manifestCvar->string[0]) {
        if (s_lastModCount == s_manifestCvar->modificationCount) {
            return s_cachedCvarHash;
        }
        uint64_t hash = 14695981039346656037ULL;
        MixHashStr(hash, s_manifestCvar->string);
        s_cachedCvarHash = hash;
        s_lastModCount   = s_manifestCvar->modificationCount;
        return hash;
    }

    uint64_t hash = 14695981039346656037ULL;
    MixHashStr(hash, FS_GetCurrentGameDir());
    MixHashStr(hash, FS_LoadedPakChecksums());
    MixHashStr(hash, FS_LoadedPakNames());
    MixHashStr(hash, Cvar_VariableString("fs_game"));
    MixHashStr(hash, Cvar_VariableString("fs_basegame"));
    MixHashStr(hash, Cvar_VariableString("fs_basepath"));
    return hash;
}

uint64_t TIKI_GetSessionManifestHash(void)
{
    static cvar_t *s_svPureCvar = NULL;
    uint64_t       hash         = TIKI_GetPakManifestHash();
    if (!FS_Initialized()) {
        return hash;
    }

    if (!s_svPureCvar) {
        s_svPureCvar = Cvar_FindVar("sv_pure");
    }
    const int pureFlag = s_svPureCvar ? s_svPureCvar->integer : Cvar_VariableIntegerValue("sv_pure");
    if (pureFlag) {
        MixHashStr(hash, FS_LoadedPakPureChecksums());
        hash ^= (uint64_t)pureFlag;
        hash *= 1099511628211ULL;
    }
    return hash;
}

namespace {

static inline void TIKI_NotifyUIResource(char prefix, const char *path)
{
#ifndef DEDICATED
    char tempName[257];
    tempName[0] = prefix;
    Q_strncpyz(tempName + 1, path, sizeof(tempName) - 1);
    UI_LoadResource(tempName);
#else
    (void)prefix;
    (void)path;
#endif
}

struct LooseSearchDir {
    std::string root;
    std::string gameDir;
};

struct LooseFileCacheState {
    uint64_t                                          manifestHash = 0;
    bool                                              initialized  = false;
    std::vector<LooseSearchDir>                       dirs;
    std::unordered_map<std::string, std::vector<int>> topDirMatches;
};

LooseFileCacheState& GetLooseFileCacheState()
{
    static LooseFileCacheState s_state;
    return s_state;
}

bool OsPathIsDir(const char *ospath)
{
#ifdef _WIN32
    struct _stat64 st;
    if (_stat64(ospath, &st) != 0) {
        return false;
    }
    return (st.st_mode & _S_IFDIR) != 0;
#else
    struct stat st;
    if (stat(ospath, &st) != 0) {
        return false;
    }
    return S_ISDIR(st.st_mode);
#endif
}

bool OsPathStatRegFile(const char *ospath, uint64_t *outSize, int64_t *outMtime)
{
#ifdef _WIN32
    struct _stat64 st;
    if (_stat64(ospath, &st) != 0 || (st.st_mode & _S_IFREG) == 0) {
        return false;
    }
    if (outSize) {
        *outSize = static_cast<uint64_t>(st.st_size);
    }
    if (outMtime) {
        *outMtime = static_cast<int64_t>(st.st_mtime);
    }
    return true;
#else
    struct stat st;
    if (stat(ospath, &st) != 0 || !S_ISREG(st.st_mode)) {
        return false;
    }
    if (outSize) {
        *outSize = static_cast<uint64_t>(st.st_size);
    }
    if (outMtime) {
        *outMtime = static_cast<int64_t>(st.st_mtime);
    }
    return true;
#endif
}

void AddUniqueDirStr(std::vector<std::string>& out, const char *val)
{
    if (!val || !val[0]) {
        return;
    }
    char cleaned[MAX_OSPATH];
    if (!tiki_cache_detail::StripTrailingSlashes(val, cleaned, sizeof(cleaned))) {
        return;
    }
    for (const std::string& existing : out) {
#if defined(_WIN32) || defined(__APPLE__)
        if (!Q_stricmp(existing.c_str(), cleaned)) {
            return;
        }
#else
        if (existing == cleaned) {
            return;
        }
#endif
    }
    out.emplace_back(cleaned);
}

void AddUniqueGameDirStr(std::vector<std::string>& out, const char *val)
{
    if (!val || !val[0]) {
        return;
    }
    for (const std::string& existing : out) {
        if (!Q_stricmp(existing.c_str(), val)) {
            return;
        }
    }
    out.emplace_back(val);
}

void EnsureLooseDirsInitialized(LooseFileCacheState& state)
{
    const uint64_t manifest = TIKI_GetSessionManifestHash();
    if (state.initialized && state.manifestHash == manifest) {
        return;
    }

    state.dirs.clear();
    state.topDirMatches.clear();
    state.manifestHash = manifest;
    state.initialized  = true;

    std::vector<std::string> roots;
    roots.reserve(10);
    AddUniqueDirStr(roots, Cvar_VariableString("fs_homeconfigpath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_homedatapath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_homestatepath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_homepath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_basepath"));
#ifdef __APPLE__
    AddUniqueDirStr(roots, Cvar_VariableString("fs_apppath"));
#endif
    AddUniqueDirStr(roots, Cvar_VariableString("fs_steampath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_gogpath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_microsoftstorepath"));
    AddUniqueDirStr(roots, Cvar_VariableString("fs_cdpath"));

    std::vector<std::string> gameDirs;
    gameDirs.reserve(8);
    AddUniqueGameDirStr(gameDirs, FS_GetCurrentGameDir());
    AddUniqueGameDirStr(gameDirs, Cvar_VariableString("fs_game"));
    AddUniqueGameDirStr(gameDirs, Cvar_VariableString("fs_basegame"));
    AddUniqueGameDirStr(gameDirs, Cvar_VariableString("com_basegame"));
    AddUniqueGameDirStr(gameDirs, "main");
    AddUniqueGameDirStr(gameDirs, "mainta");
    AddUniqueGameDirStr(gameDirs, "maintt");

    for (const std::string& root : roots) {
        for (const std::string& gd : gameDirs) {
            char dirPath[MAX_OSPATH];
            const int n = Q_snprintf(dirPath, sizeof(dirPath), "%s%c%s", root.c_str(), PATH_SEP, gd.c_str());
            if (n > 0 && static_cast<size_t>(n) < sizeof(dirPath) && OsPathIsDir(dirPath)) {
                state.dirs.push_back(LooseSearchDir {root, gd});
            }
        }
    }
}

bool StatLooseInDir(const LooseSearchDir& dir, const char *cleanQpath, uint64_t *outSize, int64_t *outMtime)
{
    const char *built = FS_BuildOSPath(dir.root.c_str(), dir.gameDir.c_str(), cleanQpath);
    if (!built || !built[0]) {
        return false;
    }

    char ospath[MAX_OSPATH];
    Q_strncpyz(ospath, built, sizeof(ospath));
    if (OsPathStatRegFile(ospath, outSize, outMtime)) {
        return true;
    }
#if !defined(_WIN32) && !defined(__APPLE__)
    FS_CorrectCase(ospath);
    if (OsPathStatRegFile(ospath, outSize, outMtime)) {
        return true;
    }
#endif
    return false;
}

} // namespace

void TIKI_ResetLooseFileCache(void)
{
    LooseFileCacheState& state = GetLooseFileCacheState();
    state.dirs.clear();
    state.topDirMatches.clear();
    state.initialized = false;
}

bool TIKI_ProbeLooseFile(const char *qpath, uint64_t *outSize, int64_t *outMtime)
{
    if (!FS_Initialized() || !qpath || !qpath[0]) {
        return false;
    }

    LooseFileCacheState& state = GetLooseFileCacheState();
    EnsureLooseDirsInitialized(state);
    if (state.dirs.empty()) {
        return false;
    }

    while (*qpath == '/' || *qpath == '\\') {
        ++qpath;
    }
    if (!qpath[0]) {
        return false;
    }

    // Extract top-level directory segment (lowercased) to skip stat() completely when that subtree doesn't exist.
    const char *slash = qpath;
    while (*slash && *slash != '/' && *slash != '\\') {
        ++slash;
    }

    if (*slash == '/' || *slash == '\\') {
        std::string topDir;
        topDir.reserve(static_cast<size_t>(slash - qpath));
        for (const char *p = qpath; p < slash; ++p) {
            unsigned char c = static_cast<unsigned char>(*p);
            if (c >= 'A' && c <= 'Z') {
                c = static_cast<unsigned char>(c + ('a' - 'A'));
            }
            topDir.push_back(static_cast<char>(c));
        }

        auto it = state.topDirMatches.find(topDir);
        if (it == state.topDirMatches.end()) {
            std::vector<int> matches;
            for (size_t i = 0; i < state.dirs.size(); i++) {
                const LooseSearchDir& dir   = state.dirs[i];
                const char           *built = FS_BuildOSPath(dir.root.c_str(), dir.gameDir.c_str(), topDir.c_str());
                if (!built || !built[0]) {
                    continue;
                }
                char topPath[MAX_OSPATH];
                Q_strncpyz(topPath, built, sizeof(topPath));
                bool exists = OsPathIsDir(topPath);
#if !defined(_WIN32) && !defined(__APPLE__)
                if (!exists) {
                    FS_CorrectCase(topPath);
                    exists = OsPathIsDir(topPath);
                }
#endif
                if (exists) {
                    matches.push_back(static_cast<int>(i));
                }
            }
            it = state.topDirMatches.emplace(std::move(topDir), std::move(matches)).first;
        }

        if (it->second.empty()) {
            return false;
        }

        for (int idx : it->second) {
            if (StatLooseInDir(state.dirs[static_cast<size_t>(idx)], qpath, outSize, outMtime)) {
                return true;
            }
        }
        return false;
    }

    for (const LooseSearchDir& dir : state.dirs) {
        if (StatLooseInDir(dir, qpath, outSize, outMtime)) {
            return true;
        }
    }
    return false;
}

void TIKI_ResetNewAnimCache(void)
{
    s_newAnimChecked = false;
}

static bool TIKI_HasNewAnimDirectory(void)
{
    if (!FS_Initialized()) {
        return true;
    }

    const uint64_t manifest = TIKI_GetSessionManifestHash();
    if (s_newAnimChecked && s_newAnimManifestHash == manifest) {
        return s_hasNewAnimDir;
    }

    int    numFiles = 0;
    char **files    = FS_ListFilteredFiles("newanim", "", NULL, qtrue, &numFiles, qtrue);
    if (files) {
        FS_FreeFileList(files);
    }

    s_hasNewAnimDir       = (numFiles > 0);
    s_newAnimManifestHash = manifest;
    s_newAnimChecked      = true;
    return s_hasNewAnimDir;
}

/*
===============
InitSkelCache::InitSkelCache
===============
*/
InitSkelCache::InitSkelCache()
{
    int i;

    for (i = 0; i < MAX_TIKI_ALIASES; i++) {
        m_cachedData[i].lookup = -1;
        m_cachedFreeStack[i]   = (int16_t)(MAX_TIKI_ALIASES - 1 - i);
    }
    m_cachedFreeCount = MAX_TIKI_ALIASES;

    for (uint32_t h = 0; h < ANIM_CACHE_HASH_SIZE; h++) {
        m_cachedDataHash[h] = -1;
    }
}

/*
===============
TIKI_FreeStorage
===============
*/
void TIKI_FreeStorage(dloaddef_t *ld)
{
    TIKI_allocator.FreeAll();
    ld->tikiFile.Close();
}

/*
===============
TIKI_AllocateLoadData
===============
*/
void *TIKI_AllocateLoadData(size_t length)
{
    return TIKI_allocator.Alloc(length);
}

/*
===============
TIKI_AliasExists
===============
*/
qboolean TIKI_AliasExists(dloaddef_t *ld, const char *name)
{
    int i;

    for (i = 0; i < ld->numanims; i++) {
        if (!TIKI_Anim_Compare(ld->loadanims[i]->alias, name)) {
            return true;
        }
    }

    return false;
}

/*
===============
TIKI_AddDefaultIdleAnim
===============
*/
void TIKI_AddDefaultIdleAnim(dloaddef_t *ld)
{
    const char  *ext;
    dloadanim_t *panim;

    if (ld->numskels != 1) {
        return;
    }

    ext = strstr(ld->idleSkel, ".");
    if (!ext) {
        return;
    }

    if (TIKI_AliasExists(ld, "idle")) {
        return;
    }

    panim        = TIKI_AllocAnim(ld);
    panim->alias = TIKI_CopyString("idle");
    Q_strncpyz(panim->name, ld->idleSkel, ext - ld->idleSkel + 1);
    panim->name[ext - ld->idleSkel] = 0;
    Q_strcat(panim->name, sizeof(panim->name), ".skc");
}

/*
===============
TIKI_CopyString
===============
*/
char *TIKI_CopyString(const char *s)
{
    char *result = (char *)TIKI_AllocateLoadData(strlen(s) + 1);
    strcpy(result, s);
    return result;
}

/*
===============
TIKI_LoadTikiAnim
===============
*/
qboolean loadtikicommands = true;

namespace {

constexpr char     TIK_CACHE_MAGIC[8]     = {'O', 'M', 'T', 'I', 'K', 'B', '0', '1'};
constexpr uint32_t TIK_CACHE_FORMAT_VER   = 1u;
constexpr uint32_t TIK_CACHE_ENDIAN_TAG   = 0x01020304u;
constexpr size_t   TIK_CACHE_MAX_FILE_LEN = 32u * 1024u * 1024u;
constexpr uint32_t TIK_CACHE_MAX_DEPS     = 256u;

struct TikCacheHeader {
    char     magic[8];
    uint32_t formatVersion;
    uint32_t payloadCrc32;
    uint32_t endianTag;
    uint32_t sourceFileLen;
    int32_t  targetGame;
    uint32_t serverTypeMode;
    uint64_t pakManifestHash;
    uint32_t canonicalPathLen;
    uint32_t mapNameLen;
    uint8_t  hasMapConditional;
    uint8_t  hasServerTypeCond;
    uint8_t  bIsCharacter;
    uint8_t  hasSkel;
    uint32_t numDeps;
    uint32_t depBlobBytes;
    uint32_t numServerInitCmds;
    uint32_t numClientInitCmds;
    uint32_t numAnims;
    uint32_t totalCmds;
    uint32_t totalArgs;
    uint32_t modelDataSize;
    uint32_t headmodelsOff;
    uint32_t headskinsOff;
    uint32_t runtimeStringsBytes;
    uint32_t loadStringsBytes;
    uint32_t reserved0;
};

struct TikCacheAnimDesc {
    uint32_t aliasOff;
    uint32_t skcPathOff;
    float    weight;
    float    blendtime;
    int32_t  flags;
    uint32_t numServerCmds;
    uint32_t firstServerCmd;
    uint32_t numClientCmds;
    uint32_t firstClientCmd;
};

struct TikCacheCmdDesc {
    int32_t  frameNum;
    uint32_t numArgs;
    uint32_t firstArg;
};

static_assert(sizeof(TikCacheHeader) == 104, "Unexpected TikCacheHeader layout");
static_assert(offsetof(TikCacheHeader, endianTag) == 16, "Unexpected TikCacheHeader CRC offset");
static_assert(sizeof(TikCacheAnimDesc) == 36, "Unexpected TikCacheAnimDesc layout");
static_assert(sizeof(TikCacheCmdDesc) == 12, "Unexpected TikCacheCmdDesc layout");

bool EnsureTikCacheDirCached(const char *baseDir)
{
    static std::string s_lastBase;
    static bool        s_lastOk = false;

    if (s_lastBase == baseDir) {
        return s_lastOk;
    }

    s_lastOk   = tiki_cache_detail::EnsureCacheSubdir(baseDir, "tik");
    s_lastBase = baseDir;
    return s_lastOk;
}

void GetCurrentMapNameLower(std::string& out)
{
    const char *mapName = TIKI_GetCurrentMapName();
    out.clear();
    if (!mapName) {
        return;
    }
    out.reserve(strlen(mapName));
    for (const unsigned char *p = reinterpret_cast<const unsigned char *>(mapName); *p; ++p) {
        unsigned char c = *p;
        if (c >= 'A' && c <= 'Z') {
            c = static_cast<unsigned char>(c + ('a' - 'A'));
        }
        out.push_back(static_cast<char>(c));
    }
}

uint32_t InternCacheString(
    std::vector<char>& blob, std::unordered_map<std::string, uint32_t>& table, const char *s
)
{
    if (!s) {
        s = "";
    }
    std::string key(s);
    auto        it = table.find(key);
    if (it != table.end()) {
        return it->second;
    }
    const uint32_t off = static_cast<uint32_t>(blob.size());
    blob.insert(blob.end(), key.data(), key.data() + key.size());
    blob.push_back('\0');
    table.emplace(std::move(key), off);
    return off;
}

void ScanIncludesInBuffer(const char *buf, int len, std::vector<std::string>& outPaths)
{
    if (!buf || len <= 0) {
        return;
    }

    int i = 0;
    while (i < len) {
        const char c = buf[i];

        if (c == ';' || c == '#') {
            while (i < len && buf[i] != '\n') {
                i++;
            }
            continue;
        }
        if (c == '/' && i + 1 < len) {
            if (buf[i + 1] == '/') {
                i += 2;
                while (i < len && buf[i] != '\n') {
                    i++;
                }
                continue;
            }
            if (buf[i + 1] == '*') {
                i += 2;
                while (i + 1 < len && !(buf[i] == '*' && buf[i + 1] == '/')) {
                    i++;
                }
                i = (i + 1 < len) ? (i + 2) : len;
                continue;
            }
        }
        if (c == '"') {
            i++;
            while (i < len && buf[i] != '"' && buf[i] != '\n') {
                if (buf[i] == '\\' && i + 1 < len) {
                    i += 2;
                } else {
                    i++;
                }
            }
            if (i < len && buf[i] == '"') {
                i++;
            }
            continue;
        }

        if (c == '$' && i + 8 < len && buf[i + 1] != '$') {
            // Check for "$include" followed by horizontal whitespace.
            const char kw[7] = {'i', 'n', 'c', 'l', 'u', 'd', 'e'};
            bool       match = true;
            for (int k = 0; k < 7; k++) {
                char ch = buf[i + 1 + k];
                if (ch >= 'A' && ch <= 'Z') {
                    ch = static_cast<char>(ch + ('a' - 'A'));
                }
                if (ch != kw[k]) {
                    match = false;
                    break;
                }
            }
            if (match && (buf[i + 8] == ' ' || buf[i + 8] == '\t')) {
                i += 8;
                while (i < len && (buf[i] == ' ' || buf[i] == '\t')) {
                    i++;
                }
                const int argStart = i;
                while (i < len && static_cast<unsigned char>(buf[i]) > ' ') {
                    if (buf[i] == ';' || buf[i] == '#') {
                        break;
                    }
                    if (buf[i] == '/' && i + 1 < len && (buf[i + 1] == '/' || buf[i + 1] == '*')) {
                        break;
                    }
                    i++;
                }
                if (i > argStart) {
                    outPaths.emplace_back(buf + argStart, static_cast<size_t>(i - argStart));
                }
                while (i < len && buf[i] != '\n') {
                    i++;
                }
                continue;
            }
        }

        i++;
    }
}

bool CollectTikDependencies(
    const char               *rootPath,
    const char               *rootBuf,
    int                       rootLen,
    std::vector<std::string>& outDeps,
    bool&                     outAnyLoose
)
{
    outDeps.clear();
    outAnyLoose = false;

    if (!rootPath || !rootPath[0]) {
        return false;
    }

    std::string canonicalRoot;
    tiki_cache_detail::CanonicalizePath(rootPath, canonicalRoot);
    if (canonicalRoot.empty()) {
        return false;
    }

    std::unordered_set<std::string> visited;
    visited.insert(canonicalRoot);
    outDeps.push_back(canonicalRoot);

    if (TIKI_ProbeLooseFile(canonicalRoot.c_str(), NULL, NULL) || FS_FileIsInPAK(canonicalRoot.c_str(), NULL) != 1) {
        outAnyLoose = true;
        return true;
    }

    std::vector<std::string> pending;
    ScanIncludesInBuffer(rootBuf, rootLen, pending);

    size_t cursor = 0;
    while (cursor < pending.size()) {
        std::string rawInc = std::move(pending[cursor++]);
        std::string canonInc;
        tiki_cache_detail::CanonicalizePath(rawInc.c_str(), canonInc);
        if (canonInc.empty() || visited.find(canonInc) != visited.end()) {
            continue;
        }
        if (outDeps.size() >= TIK_CACHE_MAX_DEPS) {
            return false;
        }
        visited.insert(canonInc);
        outDeps.push_back(canonInc);

        if (TIKI_ProbeLooseFile(canonInc.c_str(), NULL, NULL)) {
            outAnyLoose = true;
            return true;
        }

        if (FS_FileIsInPAK(canonInc.c_str(), NULL) == 1) {
            // Hits TikiScript's in-memory LRU cache with zero PK3 inflate for already-loaded includes.
            TikiScript incScript;
            if (incScript.LoadFile(canonInc.c_str(), qtrue)) {
                ScanIncludesInBuffer(incScript.buffer, incScript.length, pending);
            }
        } else if (TIKI_ReadFileEx(canonInc.c_str(), NULL, qtrue) >= 0) {
            outAnyLoose = true;
            return true;
        }
    }

    return true;
}

size_t TIKI_CalcExactAnimDefSize(const dloaddef_t *ld)
{
    size_t defsize = sizeof(dtikianim_t) - sizeof(dtikianimdef_t *)
                   + sizeof(dtikianimdef_t *) * static_cast<size_t>(ld->numanims);
    defsize += strlen(ld->path) + 1;
    defsize = PAD(defsize, sizeof(void *));

    defsize += static_cast<size_t>(ld->numserverinitcmds) * sizeof(dtikicmd_t);
    for (int i = 0; i < ld->numserverinitcmds; i++) {
        const dloadinitcmd_t *initcmd = ld->loadserverinitcmds[i];
        defsize += sizeof(*initcmd->args) * static_cast<size_t>(initcmd->num_args);
        for (int j = 0; j < initcmd->num_args; j++) {
            defsize += strlen(initcmd->args[j]) + 1;
        }
        defsize = PAD(defsize, sizeof(void *));
    }

    defsize += static_cast<size_t>(ld->numclientinitcmds) * sizeof(dtikicmd_t);
    for (int i = 0; i < ld->numclientinitcmds; i++) {
        const dloadinitcmd_t *initcmd = ld->loadclientinitcmds[i];
        defsize += sizeof(*initcmd->args) * static_cast<size_t>(initcmd->num_args);
        for (int j = 0; j < initcmd->num_args; j++) {
            defsize += strlen(initcmd->args[j]) + 1;
        }
        defsize = PAD(defsize, sizeof(void *));
    }

    for (int i = 0; i < ld->numanims; i++) {
        const dloadanim_t *loadanim = ld->loadanims[i];
        defsize += sizeof(dtikianimdef_t);

        if (loadtikicommands) {
            defsize += static_cast<size_t>(loadanim->num_server_cmds) * sizeof(dtikicmd_t);
            for (int j = 0; j < loadanim->num_server_cmds; j++) {
                const dloadframecmd_t *cmd = loadanim->loadservercmds[j];
                defsize += sizeof(*cmd->args) * static_cast<size_t>(cmd->num_args);
                for (int k = 0; k < cmd->num_args; k++) {
                    defsize += strlen(cmd->args[k]) + 1;
                }
                defsize = PAD(defsize, sizeof(void *));
            }

            defsize += static_cast<size_t>(loadanim->num_client_cmds) * sizeof(dtikicmd_t);
            for (int j = 0; j < loadanim->num_client_cmds; j++) {
                const dloadframecmd_t *cmd = loadanim->loadclientcmds[j];
                defsize += sizeof(*cmd->args) * static_cast<size_t>(cmd->num_args);
                for (int k = 0; k < cmd->num_args; k++) {
                    defsize += strlen(cmd->args[k]) + 1;
                }
                defsize = PAD(defsize, sizeof(void *));
            }
        }
    }

    defsize += static_cast<size_t>(ld->modelBuf->cursize);
    defsize += strlen(ld->headmodels) + 1;
    defsize += strlen(ld->headskins) + 1;
    defsize = PAD(defsize, sizeof(void *)) + sizeof(void *);
    return defsize;
}

dtikianim_t *TryLoadTikDiskCache(const char *path, uint32_t sourceFileLen)
{
    const char *baseDir = tiki_cache_detail::GetDiskCacheBaseDir();
    if (!baseDir || !path || !path[0]) {
        return NULL;
    }

    std::string canonicalPath;
    tiki_cache_detail::CanonicalizePath(path, canonicalPath);
    if (canonicalPath.empty()) {
        return NULL;
    }

    const uint64_t pathHash = tiki_cache_detail::Fnv1a64(canonicalPath.data(), canonicalPath.size());
    char           filePath[MAX_OSPATH];
    if (!tiki_cache_detail::BuildCacheFilePath(baseDir, "tik", pathHash, "tikbin", filePath, sizeof(filePath))) {
        return NULL;
    }

    std::vector<uint8_t> raw;
    if (!tiki_cache_detail::ReadWholeOsFile(filePath, raw, sizeof(TikCacheHeader), TIK_CACHE_MAX_FILE_LEN)) {
        return NULL;
    }

    TikCacheHeader hdr;
    memcpy(&hdr, raw.data(), sizeof(hdr));

    const int32_t  targetGame      = Cvar_VariableIntegerValue("com_target_game");
    const uint32_t serverTypeMode  = static_cast<uint32_t>(TIKI_GetServerTypeMode());
    const uint64_t pakManifestHash = TIKI_GetSessionManifestHash();

    if (memcmp(hdr.magic, TIK_CACHE_MAGIC, sizeof(TIK_CACHE_MAGIC)) != 0
        || hdr.formatVersion != TIK_CACHE_FORMAT_VER || hdr.endianTag != TIK_CACHE_ENDIAN_TAG
        || hdr.sourceFileLen != sourceFileLen || hdr.targetGame != targetGame
        || hdr.serverTypeMode != serverTypeMode || hdr.pakManifestHash != pakManifestHash
        || hdr.canonicalPathLen != canonicalPath.size() || hdr.hasMapConditional > 1
        || hdr.hasServerTypeCond > 1 || hdr.bIsCharacter > 1 || hdr.hasSkel > 1
        || hdr.numDeps > TIK_CACHE_MAX_DEPS || hdr.numServerInitCmds > MAX_TIKI_LOAD_SERVER_INIT_COMMANDS
        || hdr.numClientInitCmds > MAX_TIKI_LOAD_CLIENT_INIT_COMMANDS || hdr.numAnims == 0
        || hdr.numAnims > MAX_TIKI_LOAD_ANIMS || hdr.modelDataSize > MAX_TIKI_LOAD_MODEL_BUFFER
        || hdr.runtimeStringsBytes == 0 || hdr.loadStringsBytes == 0
        || hdr.totalCmds < hdr.numServerInitCmds + hdr.numClientInitCmds) {
        return NULL;
    }

    std::string currentMapLower;
    if (hdr.hasMapConditional) {
        GetCurrentMapNameLower(currentMapLower);
        if (hdr.mapNameLen != currentMapLower.size()) {
            return NULL;
        }
    } else if (hdr.mapNameLen != 0) {
        return NULL;
    }

    const uint64_t animsBytes   = static_cast<uint64_t>(hdr.numAnims) * sizeof(TikCacheAnimDesc);
    const uint64_t cmdsBytes    = static_cast<uint64_t>(hdr.totalCmds) * sizeof(TikCacheCmdDesc);
    const uint64_t argsBytes    = static_cast<uint64_t>(hdr.totalArgs) * sizeof(uint32_t);
    const uint64_t expectedSize = static_cast<uint64_t>(sizeof(TikCacheHeader))
                                + static_cast<uint64_t>(hdr.canonicalPathLen)
                                + static_cast<uint64_t>(hdr.mapNameLen)
                                + static_cast<uint64_t>(hdr.depBlobBytes)
                                + static_cast<uint64_t>(hdr.modelDataSize) + animsBytes + cmdsBytes + argsBytes
                                + static_cast<uint64_t>(hdr.runtimeStringsBytes)
                                + static_cast<uint64_t>(hdr.loadStringsBytes);
    if (expectedSize != static_cast<uint64_t>(raw.size())) {
        return NULL;
    }

    const size_t   crcStart = offsetof(TikCacheHeader, endianTag);
    const uint32_t crc      = skeletor_c::ComputeCRC32(raw.data() + crcStart, raw.size() - crcStart);
    if (crc != hdr.payloadCrc32) {
        return NULL;
    }

    const uint8_t *cursor = raw.data() + sizeof(TikCacheHeader);
    if (memcmp(cursor, canonicalPath.data(), canonicalPath.size()) != 0) {
        return NULL;
    }
    cursor += hdr.canonicalPathLen;

    if (hdr.hasMapConditional) {
        if (hdr.mapNameLen > 0 && memcmp(cursor, currentMapLower.data(), hdr.mapNameLen) != 0) {
            return NULL;
        }
        cursor += hdr.mapNameLen;
    }

    const uint8_t *depBlobPtr = cursor;
    cursor += hdr.depBlobBytes;

    // Validate dependency table and ensure no loose override exists on disk for any root or $include file.
    if (hdr.numDeps > 0) {
        if (hdr.depBlobBytes == 0 || depBlobPtr[hdr.depBlobBytes - 1] != '\0') {
            return NULL;
        }
        uint32_t depPos = 0;
        for (uint32_t d = 0; d < hdr.numDeps; d++) {
            if (depPos >= hdr.depBlobBytes) {
                return NULL;
            }
            const char *depStr = reinterpret_cast<const char *>(depBlobPtr + depPos);
            const void *nul    = memchr(depStr, '\0', hdr.depBlobBytes - depPos);
            if (!nul) {
                return NULL;
            }
            if (TIKI_ProbeLooseFile(depStr, NULL, NULL)) {
                return NULL;
            }
            depPos = static_cast<uint32_t>(static_cast<const uint8_t *>(nul) - depBlobPtr) + 1u;
        }
        if (depPos != hdr.depBlobBytes) {
            return NULL;
        }
    } else if (hdr.depBlobBytes != 0) {
        return NULL;
    }

    const uint8_t *modelDataPtr = cursor;
    cursor += hdr.modelDataSize;

    const uint8_t *animsPtr = cursor;
    cursor += static_cast<size_t>(animsBytes);

    const uint8_t *cmdsPtr = cursor;
    cursor += static_cast<size_t>(cmdsBytes);

    const uint8_t *argOffsPtr = cursor;
    cursor += static_cast<size_t>(argsBytes);

    const char *runtimeStringsPtr = reinterpret_cast<const char *>(cursor);
    cursor += hdr.runtimeStringsBytes;

    const char *loadStringsPtr = reinterpret_cast<const char *>(cursor);

    if (runtimeStringsPtr[hdr.runtimeStringsBytes - 1] != '\0'
        || loadStringsPtr[hdr.loadStringsBytes - 1] != '\0') {
        return NULL;
    }
    if (hdr.headmodelsOff >= hdr.runtimeStringsBytes || hdr.headskinsOff >= hdr.runtimeStringsBytes) {
        return NULL;
    }

    // Validate every anim descriptor, command descriptor, and string offset before allocating.
    for (uint32_t a = 0; a < hdr.numAnims; a++) {
        TikCacheAnimDesc ad;
        memcpy(&ad, animsPtr + static_cast<size_t>(a) * sizeof(ad), sizeof(ad));
        if (ad.aliasOff >= hdr.loadStringsBytes || ad.skcPathOff >= hdr.loadStringsBytes
            || ad.numServerCmds > MAX_TIKI_LOAD_FRAME_SERVER_COMMANDS
            || ad.numClientCmds > MAX_TIKI_LOAD_FRAME_CLIENT_COMMANDS
            || static_cast<uint64_t>(ad.firstServerCmd) + ad.numServerCmds > hdr.totalCmds
            || static_cast<uint64_t>(ad.firstClientCmd) + ad.numClientCmds > hdr.totalCmds) {
            return NULL;
        }
        if (strlen(loadStringsPtr + ad.aliasOff) >= 48 || strlen(loadStringsPtr + ad.skcPathOff) >= MAX_QPATH) {
            return NULL;
        }
    }

    for (uint32_t c = 0; c < hdr.totalCmds; c++) {
        TikCacheCmdDesc cd;
        memcpy(&cd, cmdsPtr + static_cast<size_t>(c) * sizeof(cd), sizeof(cd));
        if (cd.numArgs > 256u || static_cast<uint64_t>(cd.firstArg) + cd.numArgs > hdr.totalArgs) {
            return NULL;
        }
    }

    for (uint32_t g = 0; g < hdr.totalArgs; g++) {
        uint32_t off;
        memcpy(&off, argOffsPtr + static_cast<size_t>(g) * sizeof(off), sizeof(off));
        if (off >= hdr.runtimeStringsBytes) {
            return NULL;
        }
    }

    const size_t   nameLen    = strlen(path);
    const uint32_t initCmds   = hdr.numServerInitCmds + hdr.numClientInitCmds;
    const size_t   activeCmds = loadtikicommands ? hdr.totalCmds : initCmds;
    size_t         activeArgs = 0;
    if (loadtikicommands) {
        activeArgs = hdr.totalArgs;
    } else {
        for (uint32_t c = 0; c < initCmds; c++) {
            TikCacheCmdDesc cd;
            memcpy(&cd, cmdsPtr + static_cast<size_t>(c) * sizeof(cd), sizeof(cd));
            activeArgs += cd.numArgs;
        }
    }

    const size_t hdrBytes     = sizeof(dtikianim_t) - sizeof(dtikianimdef_t *)
                              + sizeof(dtikianimdef_t *) * static_cast<size_t>(hdr.numAnims);
    const size_t animDefsOff  = PAD(hdrBytes, alignof(dtikianimdef_t));
    const size_t cmdsOff      = PAD(animDefsOff + static_cast<size_t>(hdr.numAnims) * sizeof(dtikianimdef_t), alignof(dtikicmd_t));
    const size_t argPtrsOff   = PAD(cmdsOff + activeCmds * sizeof(dtikicmd_t), alignof(char *));
    const size_t modelDataOff = argPtrsOff + activeArgs * sizeof(char *);
    const size_t nameOff      = modelDataOff + hdr.modelDataSize;
    const size_t stringsOff   = nameOff + nameLen + 1;
    const size_t slabSize     = PAD(stringsOff + hdr.runtimeStringsBytes, sizeof(void *));

    if (slabSize > static_cast<size_t>(INT_MAX)) {
        return NULL;
    }

    TIKI_NotifyUIResource('a', path);

    byte *slab = static_cast<byte *>(TIKI_Alloc(slabSize));
    if (!slab) {
        return NULL;
    }

    memset(slab, 0, hdrBytes);
    dtikianim_t *panim = reinterpret_cast<dtikianim_t *>(slab);
    ClearBounds(panim->mins, panim->maxs);

    panim->num_server_initcmds = static_cast<int>(hdr.numServerInitCmds);
    panim->num_client_initcmds = static_cast<int>(hdr.numClientInitCmds);
    panim->bIsCharacter        = hdr.bIsCharacter ? qtrue : qfalse;
    panim->name                = reinterpret_cast<char *>(slab + nameOff);
    memcpy(panim->name, path, nameLen + 1);

    panim->modelData     = slab + modelDataOff;
    panim->modelDataSize = hdr.modelDataSize;
    if (hdr.modelDataSize > 0) {
        memcpy(panim->modelData, modelDataPtr, hdr.modelDataSize);
    }

    char *slabStrings = reinterpret_cast<char *>(slab + stringsOff);
    memcpy(slabStrings, runtimeStringsPtr, hdr.runtimeStringsBytes);
    panim->headmodels = slabStrings + hdr.headmodelsOff;
    panim->headskins  = slabStrings + hdr.headskinsOff;

    dtikicmd_t *cmdsCursor   = reinterpret_cast<dtikicmd_t *>(slab + cmdsOff);
    char      **argPtrCursor = reinterpret_cast<char **>(slab + argPtrsOff);

    auto populateCmdRange = [&](uint32_t firstCmd, uint32_t count, bool isInitCmd) -> dtikicmd_t * {
        dtikicmd_t *start = cmdsCursor;
        for (uint32_t c = 0; c < count; c++) {
            TikCacheCmdDesc cd;
            memcpy(&cd, cmdsPtr + static_cast<size_t>(firstCmd + c) * sizeof(cd), sizeof(cd));
            dtikicmd_t& dst = *cmdsCursor++;
            dst.frame_num   = isInitCmd ? 0 : cd.frameNum;
            dst.num_args    = static_cast<int>(cd.numArgs);
            dst.args        = argPtrCursor;
            for (uint32_t k = 0; k < cd.numArgs; k++) {
                uint32_t strOff;
                memcpy(&strOff, argOffsPtr + static_cast<size_t>(cd.firstArg + k) * sizeof(strOff), sizeof(strOff));
                *argPtrCursor++ = slabStrings + strOff;
            }
        }
        return start;
    };

    panim->server_initcmds = populateCmdRange(0u, hdr.numServerInitCmds, true);
    panim->client_initcmds = populateCmdRange(hdr.numServerInitCmds, hdr.numClientInitCmds, true);

    TIKI_NotifyUIResource('e', path);

    const bool      bPrecache    = (!low_anim_memory || !low_anim_memory->integer);
    const bool      doFixFrames  = (low_anim_memory && (!low_anim_memory->integer || !tiki_loading));
    qboolean        bModelBounds = qfalse;
    int             numLoaded    = 0;
    short           tempAliases[MAX_TIKI_ALIASES];
    dtikianimdef_t *animDefCursor = reinterpret_cast<dtikianimdef_t *>(slab + animDefsOff);

    for (uint32_t i = 0; i < hdr.numAnims; i++) {
        TikCacheAnimDesc ad;
        memcpy(&ad, animsPtr + static_cast<size_t>(i) * sizeof(ad), sizeof(ad));
        const char *skcPath  = loadStringsPtr + ad.skcPathOff;
        const char *rawAlias = loadStringsPtr + ad.aliasOff;

        int index;
        if (!SkeletorCacheFindFilename(skcPath, &index)) {
            if (m_numInCache >= MAX_TIKI_ALIASES) {
                TIKI_PurgeStandbyCache();
                SkeletorCacheCleanCache();
                if (SkeletorCacheFindFilename(skcPath, &index)) {
                    goto tikbin_anim_cached;
                }
            }

            if (!SkeletorCacheLoadData(skcPath, bPrecache, index)) {
                if (hdr.hasSkel) {
                    TIKI_DPrintf("^~^~^ TIKI_InitTiki: Couldn't load %s\n", path);
                    for (int u = 0; u < numLoaded; u++) {
                        m_cachedData[tempAliases[u]].numusers--;
                    }
                    TIKI_Free(panim);
                    return NULL;
                }

                TIKI_Error("TIKI_InitTiki: Failed to load animation '%s' at %s\n", skcPath, path);
                continue;
            }
        }

    tikbin_anim_cached:
        const int aliasIndex = m_cachedDataLookup[index];
        m_cachedData[aliasIndex].numusers++;

        dtikianimdef_t *panimdef   = animDefCursor++;
        panim->animdefs[numLoaded] = panimdef;
        tempAliases[numLoaded]     = static_cast<short>(aliasIndex);

        Q_strncpyz(panimdef->alias, rawAlias, sizeof(panimdef->alias));
        panimdef->weight    = ad.weight;
        panimdef->blendtime = ad.blendtime;
        panimdef->flags     = ad.flags;

        if ((panimdef->alias[0] | 0x20) == 'i' && !TIKI_Anim_Compare(panimdef->alias, "idle")) {
            skelAnimDataGameHeader_t *idleData = SkeletorCacheGetData(aliasIndex);
            if (idleData) {
                VectorCopy(idleData->bounds[0].val, panim->mins);
                VectorCopy(idleData->bounds[1].val, panim->maxs);
                bModelBounds = qtrue;
            }
        }

        if (ad.flags & TAF_RANDOM) {
            size_t len = strlen(panimdef->alias);
            if (len > 0 && isdigit(static_cast<unsigned char>(panimdef->alias[len - 1]))) {
                do {
                    len--;
                } while (len > 0 && isdigit(static_cast<unsigned char>(panimdef->alias[len - 1])));
                panimdef->alias[len] = '\0';
            } else {
                TIKI_DPrintf("TIKI_InitTiki: Random animation name '%s' should end with a number\n", panimdef->alias);
            }
        }

        if (loadtikicommands) {
            panimdef->num_server_cmds = static_cast<int>(ad.numServerCmds);
            panimdef->num_client_cmds = static_cast<int>(ad.numClientCmds);
            panimdef->server_cmds     = populateCmdRange(ad.firstServerCmd, ad.numServerCmds, false);
            panimdef->client_cmds     = populateCmdRange(ad.firstClientCmd, ad.numClientCmds, false);
        } else {
            panimdef->num_server_cmds = 0;
            panimdef->num_client_cmds = 0;
            panimdef->server_cmds     = NULL;
            panimdef->client_cmds     = NULL;
        }

        if (doFixFrames) {
            skelAnimDataGameHeader_t *animData = SkeletorCacheGetData(aliasIndex);
            if (animData) {
                for (int c = 0; c < panimdef->num_server_cmds; c++) {
                    TIKI_FixFrameNum(panim, animData, &panimdef->server_cmds[c], panimdef->alias);
                }
                for (int c = 0; c < panimdef->num_client_cmds; c++) {
                    TIKI_FixFrameNum(panim, animData, &panimdef->client_cmds[c], panimdef->alias);
                }
            }
        }

        numLoaded++;
    }

    if (numLoaded <= 0) {
        TIKI_Error("TIKI_InitTiki: No valid animations found in %s.\n", path);
        TIKI_Free(panim);
        return NULL;
    }

    if (!bModelBounds) {
        TIKI_DPrintf("TIKI_InitTiki: no 'idle' animation found, model bounds not set for %s\n", path);
    }

    panim->num_anims = numLoaded;
    panim->m_aliases = static_cast<short *>(TIKI_Alloc(static_cast<size_t>(panim->num_anims) * sizeof(short)));
    memcpy(panim->m_aliases, tempAliases, static_cast<size_t>(panim->num_anims) * sizeof(short));

    vec3_t tempVec;
    VectorSubtract(panim->maxs, panim->mins, tempVec);
    if (VectorLength(tempVec) > 100000.0f) {
        VectorSet(panim->mins, -4.0f, -4.0f, -4.0f);
        VectorSet(panim->maxs, 4.0f, 4.0f, 4.0f);
    }

    g_tikiLoadHasMapConditional        = hdr.hasMapConditional ? qtrue : qfalse;
    g_tikiLoadHasServerTypeConditional = hdr.hasServerTypeCond ? qtrue : qfalse;
    g_tikiLoadHasLooseSource           = qfalse;

    TIKI_NotifyUIResource('h', path);
    TIKI_NotifyUIResource('b', path);
    TIKI_NotifyUIResource('c', path);
    TIKI_NotifyUIResource('d', path);

    return panim;
}

void SaveTikDiskCache(
    const dloaddef_t               *ld,
    const int                      *order,
    uint32_t                        sourceFileLen,
    const std::vector<std::string>& deps
)
{
    const char *baseDir = tiki_cache_detail::GetDiskCacheBaseDir();
    if (!baseDir || !ld || !ld->path || !ld->path[0] || !order || ld->numanims <= 0
        || ld->numanims > MAX_TIKI_LOAD_ANIMS || ld->numserverinitcmds < 0
        || ld->numserverinitcmds > MAX_TIKI_LOAD_SERVER_INIT_COMMANDS || ld->numclientinitcmds < 0
        || ld->numclientinitcmds > MAX_TIKI_LOAD_CLIENT_INIT_COMMANDS || !ld->modelBuf
        || ld->modelBuf->cursize < 0 || ld->modelBuf->cursize > MAX_TIKI_LOAD_MODEL_BUFFER
        || deps.size() > TIK_CACHE_MAX_DEPS) {
        return;
    }

    std::string canonicalPath;
    tiki_cache_detail::CanonicalizePath(ld->path, canonicalPath);
    if (canonicalPath.empty() || canonicalPath.size() > 4096) {
        return;
    }

    std::string mapNameLower;
    if (g_tikiLoadHasMapConditional) {
        GetCurrentMapNameLower(mapNameLower);
        if (mapNameLower.size() > 256) {
            return;
        }
    }

    std::vector<uint8_t> depBlob;
    for (const std::string& dep : deps) {
        depBlob.insert(depBlob.end(), reinterpret_cast<const uint8_t *>(dep.data()),
                       reinterpret_cast<const uint8_t *>(dep.data()) + dep.size());
        depBlob.push_back(0);
    }

    std::vector<char>                        runtimeStrings;
    std::unordered_map<std::string, uint32_t> runtimeStrTable;
    std::vector<char>                        loadStrings;
    std::unordered_map<std::string, uint32_t> loadStrTable;
    runtimeStrings.reserve(4096);
    loadStrings.reserve(4096);

    const uint32_t headmodelsOff = InternCacheString(runtimeStrings, runtimeStrTable, ld->headmodels);
    const uint32_t headskinsOff  = InternCacheString(runtimeStrings, runtimeStrTable, ld->headskins);

    std::vector<TikCacheCmdDesc>  cmds;
    std::vector<uint32_t>         argOffsets;
    std::vector<TikCacheAnimDesc> anims;
    anims.reserve(static_cast<size_t>(ld->numanims));

    auto appendCmd = [&](int frameNum, int numArgs, char *const *args) -> bool {
        if (numArgs < 0 || numArgs > 256) {
            return false;
        }
        TikCacheCmdDesc cd;
        cd.frameNum = frameNum;
        cd.numArgs  = static_cast<uint32_t>(numArgs);
        cd.firstArg = static_cast<uint32_t>(argOffsets.size());
        for (int k = 0; k < numArgs; k++) {
            argOffsets.push_back(InternCacheString(runtimeStrings, runtimeStrTable, args[k]));
        }
        cmds.push_back(cd);
        return true;
    };

    for (int i = 0; i < ld->numserverinitcmds; i++) {
        const dloadinitcmd_t *cmd = ld->loadserverinitcmds[i];
        if (!cmd || !appendCmd(0, cmd->num_args, cmd->args)) {
            return;
        }
    }

    for (int i = 0; i < ld->numclientinitcmds; i++) {
        const dloadinitcmd_t *cmd = ld->loadclientinitcmds[i];
        if (!cmd || !appendCmd(0, cmd->num_args, cmd->args)) {
            return;
        }
    }

    // Store animations in exact TIKI_GetAnimOrder sorted order so warm loads need zero qsort.
    for (int i = 0; i < ld->numanims; i++) {
        const dloadanim_t *anim = ld->loadanims[order[i]];
        if (!anim || !anim->alias || strlen(anim->alias) >= 48 || strlen(anim->name) >= MAX_QPATH
            || anim->num_server_cmds < 0 || anim->num_server_cmds > MAX_TIKI_LOAD_FRAME_SERVER_COMMANDS
            || anim->num_client_cmds < 0 || anim->num_client_cmds > MAX_TIKI_LOAD_FRAME_CLIENT_COMMANDS) {
            return;
        }

        TikCacheAnimDesc ad;
        ad.aliasOff       = InternCacheString(loadStrings, loadStrTable, anim->alias);
        ad.skcPathOff     = InternCacheString(loadStrings, loadStrTable, anim->name);
        ad.weight         = anim->weight;
        ad.blendtime      = anim->blendtime;
        ad.flags          = anim->flags;
        ad.numServerCmds  = static_cast<uint32_t>(anim->num_server_cmds);
        ad.firstServerCmd = static_cast<uint32_t>(cmds.size());
        for (int j = 0; j < anim->num_server_cmds; j++) {
            const dloadframecmd_t *cmd = anim->loadservercmds[j];
            if (!cmd || !appendCmd(cmd->frame_num, cmd->num_args, cmd->args)) {
                return;
            }
        }
        ad.numClientCmds  = static_cast<uint32_t>(anim->num_client_cmds);
        ad.firstClientCmd = static_cast<uint32_t>(cmds.size());
        for (int j = 0; j < anim->num_client_cmds; j++) {
            const dloadframecmd_t *cmd = anim->loadclientcmds[j];
            if (!cmd || !appendCmd(cmd->frame_num, cmd->num_args, cmd->args)) {
                return;
            }
        }
        anims.push_back(ad);
    }

    const uint64_t animsBytes = static_cast<uint64_t>(anims.size()) * sizeof(TikCacheAnimDesc);
    const uint64_t cmdsBytes  = static_cast<uint64_t>(cmds.size()) * sizeof(TikCacheCmdDesc);
    const uint64_t argsBytes  = static_cast<uint64_t>(argOffsets.size()) * sizeof(uint32_t);
    const uint64_t totalSize  = static_cast<uint64_t>(sizeof(TikCacheHeader))
                              + static_cast<uint64_t>(canonicalPath.size())
                              + static_cast<uint64_t>(mapNameLower.size())
                              + static_cast<uint64_t>(depBlob.size())
                              + static_cast<uint64_t>(ld->modelBuf->cursize) + animsBytes + cmdsBytes + argsBytes
                              + static_cast<uint64_t>(runtimeStrings.size())
                              + static_cast<uint64_t>(loadStrings.size());
    if (totalSize > TIK_CACHE_MAX_FILE_LEN) {
        return;
    }

    if (!EnsureTikCacheDirCached(baseDir)) {
        return;
    }

    std::vector<uint8_t> out(static_cast<size_t>(totalSize), 0);

    TikCacheHeader hdr;
    memset(&hdr, 0, sizeof(hdr));
    memcpy(hdr.magic, TIK_CACHE_MAGIC, sizeof(TIK_CACHE_MAGIC));
    hdr.formatVersion       = TIK_CACHE_FORMAT_VER;
    hdr.endianTag           = TIK_CACHE_ENDIAN_TAG;
    hdr.sourceFileLen       = sourceFileLen;
    hdr.targetGame          = Cvar_VariableIntegerValue("com_target_game");
    hdr.serverTypeMode      = static_cast<uint32_t>(TIKI_GetServerTypeMode());
    hdr.pakManifestHash     = TIKI_GetSessionManifestHash();
    hdr.canonicalPathLen    = static_cast<uint32_t>(canonicalPath.size());
    hdr.mapNameLen          = static_cast<uint32_t>(mapNameLower.size());
    hdr.hasMapConditional   = g_tikiLoadHasMapConditional ? 1u : 0u;
    hdr.hasServerTypeCond   = g_tikiLoadHasServerTypeConditional ? 1u : 0u;
    hdr.bIsCharacter        = ld->bIsCharacter ? 1u : 0u;
    hdr.hasSkel             = ld->hasSkel ? 1u : 0u;
    hdr.numDeps             = static_cast<uint32_t>(deps.size());
    hdr.depBlobBytes        = static_cast<uint32_t>(depBlob.size());
    hdr.numServerInitCmds   = static_cast<uint32_t>(ld->numserverinitcmds);
    hdr.numClientInitCmds   = static_cast<uint32_t>(ld->numclientinitcmds);
    hdr.numAnims            = static_cast<uint32_t>(anims.size());
    hdr.totalCmds           = static_cast<uint32_t>(cmds.size());
    hdr.totalArgs           = static_cast<uint32_t>(argOffsets.size());
    hdr.modelDataSize       = static_cast<uint32_t>(ld->modelBuf->cursize);
    hdr.headmodelsOff       = headmodelsOff;
    hdr.headskinsOff        = headskinsOff;
    hdr.runtimeStringsBytes = static_cast<uint32_t>(runtimeStrings.size());
    hdr.loadStringsBytes    = static_cast<uint32_t>(loadStrings.size());

    uint8_t *dst = out.data() + sizeof(TikCacheHeader);
    memcpy(dst, canonicalPath.data(), canonicalPath.size());
    dst += canonicalPath.size();

    if (!mapNameLower.empty()) {
        memcpy(dst, mapNameLower.data(), mapNameLower.size());
        dst += mapNameLower.size();
    }

    if (!depBlob.empty()) {
        memcpy(dst, depBlob.data(), depBlob.size());
        dst += depBlob.size();
    }

    if (hdr.modelDataSize > 0) {
        memcpy(dst, ld->modelData, hdr.modelDataSize);
        dst += hdr.modelDataSize;
    }

    if (!anims.empty()) {
        memcpy(dst, anims.data(), static_cast<size_t>(animsBytes));
        dst += static_cast<size_t>(animsBytes);
    }

    if (!cmds.empty()) {
        memcpy(dst, cmds.data(), static_cast<size_t>(cmdsBytes));
        dst += static_cast<size_t>(cmdsBytes);
    }

    if (!argOffsets.empty()) {
        memcpy(dst, argOffsets.data(), static_cast<size_t>(argsBytes));
        dst += static_cast<size_t>(argsBytes);
    }

    if (!runtimeStrings.empty()) {
        memcpy(dst, runtimeStrings.data(), runtimeStrings.size());
        dst += runtimeStrings.size();
    }

    if (!loadStrings.empty()) {
        memcpy(dst, loadStrings.data(), loadStrings.size());
    }

    memcpy(out.data(), &hdr, sizeof(hdr));
    const size_t crcStart = offsetof(TikCacheHeader, endianTag);
    hdr.payloadCrc32      = skeletor_c::ComputeCRC32(out.data() + crcStart, out.size() - crcStart);
    memcpy(out.data(), &hdr, sizeof(hdr));

    const uint64_t pathHash = tiki_cache_detail::Fnv1a64(canonicalPath.data(), canonicalPath.size());
    char           finalPath[MAX_OSPATH];
    if (!tiki_cache_detail::BuildCacheFilePath(baseDir, "tik", pathHash, "tikbin", finalPath, sizeof(finalPath))) {
        return;
    }

    tiki_cache_detail::WriteCacheFileAtomic(finalPath, out.data(), out.size());
}

} // namespace

static dtikianim_t *TIKI_InitTikiWithOrder(dloaddef_t *ld, size_t defsize, int *order);

dtikianim_t *TIKI_LoadTikiAnim(const char *path)
{
    g_tikiLoadHasMapConditional        = qfalse;
    g_tikiLoadHasServerTypeConditional = qfalse;
    g_tikiLoadHasLooseSource           = qfalse;

    // Warm .tikbin fast-path before allocating/zeroing dloaddef_t or inflating .tik from PK3.
    if (path && path[0] && tiki_cache_detail::GetDiskCacheBaseDir() != NULL) {
        const bool rootHasLoose = TIKI_ProbeLooseFile(path, NULL, NULL);
        const bool rootInPak    = (FS_FileIsInPAK(path, NULL) == 1);
        if (!rootHasLoose && rootInPak) {
            const int probeLen = TIKI_ReadFileEx(path, NULL, qtrue);
            if (probeLen > 0) {
                dtikianim_t *cached = TryLoadTikDiskCache(path, static_cast<uint32_t>(probeLen));
                if (cached) {
                    return cached;
                }
            }
        }
    }

    dloaddef_t   loaddef;
    dtikianim_t *tiki = NULL;
    const char  *token;
    float        tempVec[3];
    msg_t        modelBuf;
    char         tempName[257];
    const char  *ext;

    memset(&loaddef, 0, sizeof(dloaddef_t));
    loaddef.modelBuf = &modelBuf;

    TIKI_InitSetup(&loaddef);

    loaddef.path              = path;
    loaddef.numanims          = 0;
    loaddef.numserverinitcmds = 0;
    loaddef.numclientinitcmds = 0;

    if (loaddef.tikiFile.LoadFile(path, qfalse)) {
        loaddef.bInIncludesSection = false;

        token = loaddef.tikiFile.GetToken(true);
        if (strcmp(token, "TIKI")) {
            TIKI_Error(
                "TIKI_LoadTIKIfile: def file %s has wrong header (%s should be TIKI)\n",
                loaddef.tikiFile.Filename(),
                token
            );
            loaddef.tikiFile.Close();
            return NULL;
        }

        while (loaddef.tikiFile.TokenAvailable(true)) {
            token = loaddef.tikiFile.GetToken(true);

            if (!Q_stricmp(token, "setup")) {
                if (!TIKI_ParseSetup(&loaddef)) {
                    TIKI_FreeStorage(&loaddef);
                    return NULL;
                }
            } else if (!Q_stricmp(token, "init")) {
                TIKI_ParseInit(&loaddef);
            } else if (!Q_stricmp(token, "animations")) {
                TIKI_ParseAnimations(&loaddef);
            } else if (!Q_stricmp(token, "includes")) {
                if (!loaddef.bInIncludesSection) {
                    loaddef.bInIncludesSection = TIKI_ParseIncludes(&loaddef);
                } else {
                    TIKI_Error(
                        "TIKI_LoadTIKIfile: Nested Includes section in %s on line %d, the animations will be fubar\n",
                        token,
                        loaddef.tikiFile.GetLineNumber(),
                        loaddef.tikiFile.Filename()
                    );
                }
            } else if (!Q_stricmp(token, "}") && loaddef.bInIncludesSection) {
                loaddef.bInIncludesSection = false;
            } else {
                TIKI_Error(
                    "TIKI_LoadTIKIfile: unknown section %s in %s online %d, skipping line.\n",
                    token,
                    loaddef.tikiFile.Filename(),
                    loaddef.tikiFile.GetLineNumber()
                );

                // skip the current line
                while (loaddef.tikiFile.TokenAvailable(false)) {
                    loaddef.tikiFile.GetToken(false);
                }
            }
        }

        if (loaddef.bInIncludesSection) {
            TIKI_Error("TIKI_LoadTIKIfile: Include section in %s did not terminate\n", loaddef.tikiFile.Filename());
        }
    } else {
        loaddef.tikiFile.Close();

        ext = strstr(path, ".");
        if (!ext) {
            return NULL;
        }

        Q_strncpyz(tempName, path, ext - path + 1);
        tempName[ext - path] = 0;
        Q_strcat(tempName, sizeof(tempName), ".skd");
        WriteSkelmodel(&loaddef, tempName);

        loaddef.hasSkel = true;
    }

    TIKI_AddDefaultIdleAnim(&loaddef);
    if (loaddef.numanims) {
        TIKI_NotifyUIResource('a', path);

        int          order[MAX_TIKI_ALIASES];
        const size_t exactDefSize = TIKI_CalcExactAnimDefSize(&loaddef);
        tiki                      = TIKI_InitTikiWithOrder(&loaddef, exactDefSize, order);
        if (tiki) {
            TIKI_NotifyUIResource('b', path);
            TIKI_NotifyUIResource('c', path);

            VectorSubtract(tiki->maxs, tiki->mins, tempVec);
            if (VectorLength(tempVec) > 100000.0f) {
                VectorSet(tiki->mins, -4.0f, -4.0f, -4.0f);
                VectorSet(tiki->maxs, 4.0f, 4.0f, 4.0f);
            }

            if (!loaddef.hasSkel && loaddef.tikiFile.buffer && loaddef.tikiFile.length > 0) {
                std::vector<std::string> deps;
                bool                     anyLoose = false;
                const bool               depsOk =
                    CollectTikDependencies(path, loaddef.tikiFile.buffer, loaddef.tikiFile.length, deps, anyLoose);
                g_tikiLoadHasLooseSource = anyLoose ? qtrue : qfalse;

                if (depsOk && !anyLoose && tiki_cache_detail::GetDiskCacheBaseDir() != NULL) {
                    SaveTikDiskCache(&loaddef, order, static_cast<uint32_t>(loaddef.tikiFile.length), deps);
                }
            } else if (loaddef.hasSkel) {
                g_tikiLoadHasLooseSource =
                    (TIKI_ProbeLooseFile(loaddef.idleSkel, NULL, NULL) || FS_FileIsInPAK(loaddef.idleSkel, NULL) != 1)
                        ? qtrue
                        : qfalse;
            }

            TIKI_FreeStorage(&loaddef);
            TIKI_NotifyUIResource('d', path);
        } else {
            TIKI_FreeStorage(&loaddef);
        }
    } else {
        TIKI_Error("TIKI_LoadTIKIfile: No valid animations found in %s.\n", loaddef.tikiFile.Filename());
        TIKI_FreeStorage(&loaddef);
    }

    return tiki;
}

/*
===============
TIKI_LoadTikiModel
===============
*/
dtiki_t *TIKI_LoadTikiModel(dtikianim_t *tikianim, const char *name, con_map<str, str> *keyValues)
{
    dtiki_t *tiki;
    //byte *start_ptr;
    //byte *ptr;
    int    i, j, k;
    char  *strptr;
    size_t defsize;

    struct {
        dtiki_t   tiki;
        short int buffer[32];
    } temp;
    dtiki_t* temp_tiki;

    //int skel;
    dloadsurface_t     loadsurfaces[24];
    int                numSurfacesSetUp;
    dtikisurface_t    *tikiSurf;
    dloadsurface_t    *loadsurf;
    int                mesh;
    skelHeaderGame_t  *skelmodel;
    skelSurfaceGame_t *surf;
    int                surfOffset;
    qboolean           found;
    byte              *start_ptr, *max_ptr, *ptr;

    // Use a pointer directly to avoid compiler wrongly optimizing out loops
    // as the mesh field of the tiki is an array of 1 element
    temp_tiki = &temp.tiki;

    TIKI_LoadSetup(
        temp_tiki,
        tikianim->name,
        loadsurfaces,
        &numSurfacesSetUp,
        tikianim->modelData,
        tikianim->modelDataSize,
        keyValues
    );
    if (!temp_tiki->numMeshes) {
        Com_DPrintf("^~^~^ Model '%s' has no skelmodel\n", tikianim->name);
        return NULL;
    }

    defsize = sizeof(dtiki_t) - sizeof(tiki->mesh);
    defsize += temp_tiki->numMeshes * sizeof(short);
    defsize += strlen(name) + 1;
    defsize = PAD(defsize, sizeof(void *));
    defsize += temp_tiki->num_surfaces * sizeof(dtikisurface_t);

    tiki = (dtiki_t *)TIKI_Alloc(defsize);
    memset(tiki, 0, defsize);

    start_ptr = (byte *)tiki;
    max_ptr   = start_ptr + defsize;
    ptr       = start_ptr + sizeof(dtiki_t) - sizeof(tiki->mesh) + temp_tiki->numMeshes * sizeof(tiki->mesh[0]);

    tiki->a = tikianim;
    tiki->m_boneList.InitChannels();
    tiki->skeletor     = NULL;
    tiki->load_scale   = temp_tiki->load_scale;
    tiki->lod_scale    = temp_tiki->lod_scale;
    tiki->lod_bias     = temp_tiki->lod_bias;
    tiki->num_surfaces = temp_tiki->num_surfaces;
    tiki->numMeshes    = temp_tiki->numMeshes;
    tiki->radius       = temp_tiki->radius;
    tiki->name         = (char *)ptr;
    strcpy(tiki->name, name);
    ptr += strlen(tiki->name) + 1;
    ptr      = (byte *)PADP(ptr, sizeof(void *));
    tikiSurf = (dtikisurface_t *)ptr;
    tiki->m_boneList.ZeroChannels();

    assert((byte *)(tikiSurf + temp_tiki->num_surfaces) <= max_ptr);

    for (i = 0; i < temp_tiki->numMeshes; i++) {
        mesh          = temp_tiki->mesh[i];
        tiki->mesh[i] = mesh;

        skelmodel = skelcache[mesh].skel;
        skelcache[mesh].numuses++;

        for (j = 0; j < skelmodel->numBones; j++) {
            tiki->m_boneList.AddChannel(skelmodel->pBones[j].channel);
        }
    }

    tiki->m_boneList.PackChannels();
    VectorCopy(temp_tiki->light_offset, tiki->light_offset);
    VectorCopy(temp_tiki->load_origin, tiki->load_origin);
    tiki->surfaces = tikiSurf;

    for (i = 0; i < numSurfacesSetUp; i++) {
        loadsurf = &loadsurfaces[i];
        found    = false;
        strptr   = strchr(loadsurf->name, '*');

        surfOffset = 0;

        if (strptr || !Q_stricmp(loadsurf->name, "all")) {
            for (j = 0; j < temp_tiki->numMeshes; j++) {
                mesh      = temp_tiki->mesh[j];
                skelmodel = TIKI_GetSkel(mesh);
                surf      = skelmodel->pSurfaces;

                for (k = 0; k < skelmodel->numSurfaces; k++) {
                    tikiSurf = &tiki->surfaces[surfOffset + k];

                    if ((strptr && strptr != loadsurf->name
                         && !strnicmp(loadsurf->name, surf->name, strptr - loadsurf->name))
                        || !Q_stricmp(loadsurf->name, "all")) {
                        TIKI_SetupIndividualSurface(tikianim->name, tikiSurf, surf->name, loadsurf);
                        found = true;
                    }

                    surf = surf->pNext;
                }

                surfOffset += skelmodel->numSurfaces;
            }
        } else {
            for (j = 0; j < temp_tiki->numMeshes; j++) {
                mesh      = temp_tiki->mesh[j];
                skelmodel = TIKI_GetSkel(mesh);
                surf      = skelmodel->pSurfaces;

                tikiSurf = &tiki->surfaces[surfOffset];

                for (k = 0; k < skelmodel->numSurfaces; k++) {
                    if (!Q_stricmp(loadsurf->name, surf->name)) {
                        TIKI_SetupIndividualSurface(tikianim->name, tikiSurf, surf->name, loadsurf);
                        if (!tikiSurf->name[0]) {
                            TIKI_Warning(
                                "TIKI_InitTiki: Surface %i in %s(referenced in %s) has no name!  Please investigate "
                                "and fix\n",
                                k,
                                skelmodel->name,
                                name
                            );
                        }
                        found = true;
                    }

                    surf = surf->pNext;
                    tikiSurf++;
                }

                surfOffset += skelmodel->numSurfaces;
            }
        }

        if (!found) {
            TIKI_Warning(
                "TIKI_InitTiki: could not find surface '%s' in '%s' (check referenced skb/skd files).\n",
                loadsurf->name,
                tikianim->name
            );
        }
    }

    // Added in 2.0
    //  For surfaces without shader
    //  assign them the shader with the same name
    surfOffset = 0;
    for (i = 0; i < temp_tiki->numMeshes; i++, surfOffset += skelmodel->numSurfaces) {
        skelmodel = TIKI_GetSkel(temp_tiki->mesh[i]);

        surf = skelmodel->pSurfaces;

        for (j = 0; j < skelmodel->numSurfaces; j++, surf = surf->pNext) {
            tikiSurf = &tiki->surfaces[surfOffset + j];

            if (tikiSurf->numskins) {
                // Skip surfaces with skins
                continue;
            }

            Q_strncpyz(tikiSurf->name, surf->name, sizeof(tikiSurf->name));

            if (strlen(surf->name) != 9 || Q_strncmp(surf->name, "material", 8)) {
                Q_strncpyz(tikiSurf->shader[0], surf->name, sizeof(tikiSurf->shader[0]));
            }

            tikiSurf->numskins = 1;
        }
    }

    if (!tiki->radius) {
        TIKI_CalcRadius(tiki);
    }

    return tiki;
}

/*
===============
TIKI_CalcRadius
===============
*/
void TIKI_CalcRadius(dtiki_t *tiki)
{
    int    j;
    float  radius;
    float  tmpVec[3];
    float *bounds[2];

    tiki->radius = 0.0f;

    bounds[0] = &tiki->a->mins[0];
    bounds[1] = &tiki->a->maxs[0];

    for (j = 0; j < 4; j++) {
        tmpVec[0] = bounds[j & 1][0];
        tmpVec[1] = bounds[j & 1][1];
        tmpVec[2] = bounds[j & 1][2];

        radius = VectorLength(tmpVec);
        if (radius > tiki->radius) {
            tiki->radius = radius;
        }
    }

    radius       = tiki->radius * 0.7f;
    tiki->radius = radius * tiki->lod_scale;
}

/*
===============
SkeletorCacheFileCallback
===============
*/
static skelAnimDataGameHeader_t *SkeletorDecodeSKCBuffer(const char *path, skelAnimDataFileHeader_t *pHeader, int iBuffLength)
{
    if (iBuffLength < (int)(sizeof(int) + sizeof(int))) {
        return NULL;
    }

    int ident   = LittleLong(pHeader->ident);
    int version = LittleLong(pHeader->version);
    if (LittleLong(ident) != TIKI_SKC_HEADER_IDENT
        || (version != TIKI_SKC_HEADER_OLD_VERSION && version != TIKI_SKC_HEADER_VERSION)) {
        Com_DPrintf(
            "Skeletor CacheAnimSkel: anim %s has wrong header ([ident,version] = [%i,%i] should be [%i,%i])\n",
            path,
            ident,
            version,
            TIKI_SKC_HEADER_IDENT,
            TIKI_SKC_HEADER_VERSION
        );
        return NULL;
    }

    if (version == TIKI_SKC_HEADER_OLD_VERSION) {
        Com_DPrintf("WARNING- DOWNGRADING TO OLD ANIMATION FORMAT FOR FILE: %s\n", path);

        //
        // Handle the endianness
        //
        pHeader->flags           = LittleLong(pHeader->flags);
        pHeader->nBytesUsed      = LittleLong(pHeader->nBytesUsed);
        pHeader->frameTime       = LittleFloat(pHeader->frameTime);
        pHeader->totalDelta.x    = LittleFloat(pHeader->totalDelta.x);
        pHeader->totalDelta.y    = LittleFloat(pHeader->totalDelta.y);
        pHeader->totalDelta.z    = LittleFloat(pHeader->totalDelta.z);
        pHeader->totalAngleDelta = LittleFloat(pHeader->totalAngleDelta);
        pHeader->numChannels     = LittleLong(pHeader->numChannels);
        pHeader->ofsChannelNames = LittleLong(pHeader->ofsChannelNames);
        pHeader->numFrames       = LittleLong(pHeader->numFrames);

        skelAnimDataGameHeader_t *finishedHeader = skeletor_c::ConvertSkelFileToGame(pHeader, iBuffLength, path);
        if (convertAnims && convertAnims->integer) {
            skeletor_c::SaveProcessedAnim(finishedHeader, path, pHeader);
        }
        return finishedHeader;
    }

    // looks like SKC version 14 and above are processed animations
    char *buffer = (char *)pHeader + sizeof(int) + sizeof(int);
    iBuffLength -= sizeof(int) + sizeof(int);

    // loads the processed animation
    return skeletor_c::LoadProcessedAnimEx(path, buffer, iBuffLength, path);
}

skelAnimDataGameHeader_t *SkeletorCacheFileCallback(const char *path)
{
    skelAnimDataFileHeader_t *pHeader;
    int                       iBuffLength;
    char                      tempName[100];
    char                      extension[100];
    skelAnimDataGameHeader_t *finishedHeader = NULL;
    char                     *buffer;
    char                      npath[256];

    Skel_ExtractFileExtension(path, extension);

    if (strcmp(extension, "skc")) {
        Com_DPrintf("Skeletor CacheAnimSkel: %s: File extension unknown.  Attempting to open as skc file\n", path);
    }

    const bool hasNewAnimDir = TIKI_HasNewAnimDirectory();
    const bool useDiskCache  = skeletor_c::SkelDiskCacheEnabled() && FS_Initialized();

    if (useDiskCache) {
        bool        isNewAnim     = false;
        const char *effectivePath = path;
        int         probeLen      = -1;

        if (hasNewAnimDir) {
            Q_strncpyz(npath, "newanim/", sizeof(npath));
            Q_strcat(npath, sizeof(npath), path);
            probeLen = TIKI_ReadFileEx(npath, NULL, qtrue);
            if (probeLen > 0) {
                isNewAnim     = true;
                effectivePath = npath;
            }
        }

        if (!isNewAnim) {
            probeLen = TIKI_ReadFileEx(path, NULL, qtrue);
            if (probeLen <= 0) {
                Com_DPrintf("Skeletor CacheAnimSkel: Could not open binary file %s\n", path);
                return NULL;
            }
        }

        bool isLoose = TIKI_ProbeLooseFile(effectivePath, NULL, NULL) || (FS_FileIsInPAK(effectivePath, NULL) != 1);

        if (!isLoose) {
            const uint32_t sourceFlags   = isNewAnim ? 1u : 0u;
            const uint64_t sourceKeyHash = TIKI_GetPakManifestHash();

            finishedHeader = skeletor_c::LoadCachedAnim(path, (uint32_t)probeLen, sourceFlags, sourceKeyHash);
            if (finishedHeader) {
                if (dumploadedanims && dumploadedanims->integer) {
                    Com_Printf("+loadanim: %s\n", path);
                }
                TIKI_NotifyUIResource('g', path);
                return finishedHeader;
            }
        }

        void *rawPtr = NULL;
        iBuffLength  = TIKI_ReadFileEx(effectivePath, &rawPtr, qtrue);
        if (iBuffLength <= 0 && isNewAnim) {
            if (iBuffLength == 0 && rawPtr) {
                TIKI_FreeFile(rawPtr);
                rawPtr = NULL;
            }
            isNewAnim     = false;
            effectivePath = path;
            iBuffLength   = TIKI_ReadFileEx(path, &rawPtr, qtrue);
            isLoose       = TIKI_ProbeLooseFile(effectivePath, NULL, NULL) || (FS_FileIsInPAK(effectivePath, NULL) != 1);
        }
        if (iBuffLength <= 0) {
            if (iBuffLength == 0 && rawPtr) {
                TIKI_FreeFile(rawPtr);
            }
            Com_DPrintf("Skeletor CacheAnimSkel: Could not open binary file %s\n", path);
            return NULL;
        }

        uint32_t sourceFlags;
        uint64_t sourceKeyHash;
        if (isLoose) {
            sourceFlags          = (isNewAnim ? 1u : 0u) | 2u;
            const uint32_t crc32 = skeletor_c::ComputeCRC32(rawPtr, (size_t)iBuffLength);
            uint32_t       fnv32 = 2166136261u;
            const uint8_t *bytes = (const uint8_t *)rawPtr;
            for (int bi = 0; bi < iBuffLength; bi++) {
                fnv32 ^= bytes[bi];
                fnv32 *= 16777619u;
            }
            sourceKeyHash = ((uint64_t)fnv32 << 32) | (uint64_t)crc32;

            finishedHeader = skeletor_c::LoadCachedAnim(path, (uint32_t)iBuffLength, sourceFlags, sourceKeyHash);
            if (finishedHeader) {
                TIKI_FreeFile(rawPtr);
                if (dumploadedanims && dumploadedanims->integer) {
                    Com_Printf("+loadanim: %s\n", path);
                }
                TIKI_NotifyUIResource('g', path);
                return finishedHeader;
            }
        } else {
            sourceFlags   = isNewAnim ? 1u : 0u;
            sourceKeyHash = TIKI_GetPakManifestHash();
        }

        const uint32_t origFileLen = (uint32_t)iBuffLength;

        if (isNewAnim) {
            finishedHeader = skeletor_c::LoadProcessedAnim(npath, rawPtr, iBuffLength, path);
        } else {
            finishedHeader = SkeletorDecodeSKCBuffer(path, (skelAnimDataFileHeader_t *)rawPtr, iBuffLength);
        }

        TIKI_FreeFile(rawPtr);

        if (!finishedHeader) {
            return NULL;
        }

        skeletor_c::SaveCachedAnim(finishedHeader, path, origFileLen, sourceFlags, sourceKeyHash);
    } else {
        iBuffLength = -1;
        buffer      = NULL;
        if (hasNewAnimDir) {
            Q_strncpyz(npath, "newanim/", sizeof(npath));
            Q_strcat(npath, sizeof(npath), path);
            iBuffLength = TIKI_ReadFileEx(npath, (void **)&buffer, qtrue);
        }

        if (iBuffLength > 0) {
            finishedHeader = skeletor_c::LoadProcessedAnim(npath, buffer, iBuffLength, path);
            TIKI_FreeFile(buffer);
        } else {
            if (iBuffLength == 0 && buffer) {
                TIKI_FreeFile(buffer);
            }
            pHeader     = NULL;
            iBuffLength = TIKI_ReadFileEx(path, (void **)&pHeader, qtrue);
            if (iBuffLength <= 0) {
                if (iBuffLength == 0 && pHeader) {
                    TIKI_FreeFile(pHeader);
                }
                Com_DPrintf("Skeletor CacheAnimSkel: Could not open binary file %s\n", path);
                return NULL;
            }

            finishedHeader = SkeletorDecodeSKCBuffer(path, pHeader, iBuffLength);
            TIKI_FreeFile(pHeader);
            if (!finishedHeader) {
                return NULL;
            }
        }
    }

    if (dumploadedanims && dumploadedanims->integer) {
        Com_Printf("+loadanim: %s\n", path);
    }

    (void)tempName;
    TIKI_NotifyUIResource('g', path);

    return finishedHeader;
}

/*
===============
SkeletorCacheGetData
===============
*/
skelAnimDataGameHeader_t *SkeletorCacheGetData(int index)
{
    if (index < 0) {
        return NULL;
    }

    skelAnimDataGameHeader_t *data = m_cachedData[index].data;
    if (!data) {
        data                     = SkeletorCacheFileCallback(m_cachedData[index].path);
        m_cachedData[index].data = data;
    }

    return data;
}

/*
===============
SkeletorCacheFindFilename
===============
*/
bool SkeletorCacheFindFilename(const char *path, int *indexPtr)
{
    if (!path) {
        if (indexPtr) {
            *indexPtr = m_numInCache;
        }
        return false;
    }

    uint32_t slot = HashAnimPathCI(path) & ANIM_CACHE_HASH_MASK;
    while (m_cachedDataHash[slot] >= 0) {
        const int dataIdx = m_cachedDataHash[slot];
        if (!Q_stricmp(path, m_cachedData[dataIdx].path)) {
            if (indexPtr) {
                *indexPtr = m_cachedData[dataIdx].lookup;
            }
            return true;
        }
        slot = (slot + 1) & ANIM_CACHE_HASH_MASK;
    }

    if (indexPtr) {
        *indexPtr = m_numInCache;
    }
    return false;
}

/*
===============
SkeletorCacheLoadData
===============
*/
bool SkeletorCacheLoadData(const char *path, bool precache, int newIndex)
{
    int                       i;
    skelAnimDataGameHeader_t *data;
    int                       lookup;

    if (m_numInCache >= MAX_TIKI_ALIASES || m_cachedFreeCount <= 0) {
        Com_Printf("Skeletor CacheData, Cache full, can't load %s\n", path);
        return false;
    }

    if (strlen(path) >= 100) {
        Com_Printf("^~^~^ SkeletorCache: File name over %i characters will be ignored.\n(%s)\n", 99, path);
        return false;
    }

    if (precache) {
        data = SkeletorCacheFileCallback(path);
        if (!data) {
            return false;
        }
    } else {
        data = 0;
    }

    lookup = m_cachedFreeStack[--m_cachedFreeCount];

    if (newIndex < 0 || newIndex > m_numInCache) {
        newIndex = m_numInCache;
    }

    for (i = m_numInCache - 1; i >= newIndex; i--) {
        m_cachedData[m_cachedDataLookup[i]].lookup = i + 1;
        m_cachedDataLookup[i + 1]                  = m_cachedDataLookup[i];
    }

    m_cachedDataLookup[newIndex] = lookup;
    m_cachedData[lookup].lookup  = newIndex;
    m_cachedData[lookup].data    = data;
    Q_strncpyz(m_cachedData[lookup].path, path, sizeof(m_cachedData[lookup].path));
    m_cachedData[lookup].numusers = 0;
    m_numInCache++;
    AnimCacheHashInsert(lookup);

    return true;
}

/*
===============
SkeletorCacheUnloadData
===============
*/
void SkeletorCacheUnloadData(int index)
{
    const int dataIdx = m_cachedDataLookup[index];

    m_numInCache--;

    if (dumploadedanims && dumploadedanims->integer) {
        Com_Printf("-loadanim: %s\n", m_cachedData[dataIdx].path);
    }

    AnimCacheHashRemove(dataIdx);

    if (m_cachedData[dataIdx].data) {
        skelAnimDataGameHeader_s::DeallocAnimData(m_cachedData[dataIdx].data);
        m_cachedData[dataIdx].data = NULL;
    }

    m_cachedData[dataIdx].lookup  = -1;
    m_cachedData[dataIdx].path[0] = '\0';
    m_cachedFreeStack[m_cachedFreeCount++] = (int16_t)dataIdx;

    if (index < m_numInCache) {
        const int movedIdx            = m_cachedDataLookup[m_numInCache];
        m_cachedDataLookup[index]     = movedIdx;
        m_cachedData[movedIdx].lookup = index;
    }
}

/*
===============
SkeletorCacheCleanCache
===============
*/
void SkeletorCacheCleanCache()
{
    int i;

    // Fixed in OPM
    //  In original, i starts from 0 up to m_numInCache
    //  the problem is that m_numInCache can decrement
    for (i = m_numInCache; i > 0; i--) {
        if (!m_cachedData[m_cachedDataLookup[i - 1]].numusers) {
            SkeletorCacheUnloadData(i - 1);
        }
    }
}

/*
===============
TikiAddToBounds
===============
*/
void TikiAddToBounds(dtikianim_t *tiki, SkelVec3 *newBounds)
{
    int i;

    for (i = 0; i < 3; i++) {
        if (newBounds[0].val[i] < tiki->mins[i]) {
            tiki->mins[i] = newBounds[0].val[i];
        }

        if (newBounds[1].val[i] > tiki->maxs[i]) {
            tiki->maxs[i] = newBounds[1].val[i];
        }
    }
}

/*
===============
TIKI_AnimList_f
===============
*/
void TIKI_AnimList_f()
{
    skeletorCacheEntry_t *entry;
    int                   i;

    Com_Printf("\nanimlist:\n");
    for (i = 0; i < m_numInCache; i++) {
        entry = &m_cachedData[m_cachedDataLookup[i]];
        if (entry->path[0]) {
            Com_Printf("%s\n", entry->path);
        } else {
            Com_Printf("*** EMPTY PATH ERROR\n");
        }
    }
}

/*
===============
TIKI_FixFrameNum
===============
*/
void TIKI_FixFrameNum(dtikianim_t *ptiki, skelAnimDataGameHeader_t *animData, dtikicmd_t *cmd, const char *alias)
{
    if (cmd->frame_num >= TIKI_FRAME_LAST && cmd->frame_num < animData->numFrames) {
        if (cmd->frame_num <= TIKI_FRAME_END) {
            cmd->frame_num = animData->numFrames - 1;
        }
    } else {
        TIKI_Error(
            "TIKI_FixFrameNum: illegal frame number %d (total: %d) in anim '%s' in '%s'\n",
            cmd->frame_num,
            animData->numFrames,
            alias,
            ptiki->name
        );
        cmd->frame_num = 0;
    }
}

/*
===============
TIKI_LoadAnim
===============
*/
void TIKI_LoadAnim(dtikianim_t *ptiki)
{
    int                       i, j;
    dtikianimdef_t           *panim;
    skelAnimDataGameHeader_t *animData;

    for (i = 0; i < ptiki->num_anims; i++) {
        animData = SkeletorCacheGetData(ptiki->m_aliases[i]);
        if (animData) {
            panim = ptiki->animdefs[i];
            for (j = 0; j < panim->num_server_cmds; j++) {
                TIKI_FixFrameNum(ptiki, animData, &ptiki->animdefs[i]->server_cmds[j], ptiki->animdefs[i]->alias);
            }

            for (j = 0; j < panim->num_client_cmds; j++) {
                TIKI_FixFrameNum(ptiki, animData, &ptiki->animdefs[i]->client_cmds[j], ptiki->animdefs[i]->alias);
            }
        }
    }
}

/*
===============
TIKI_InitTikiWithOrder / TIKI_InitTiki
===============
*/
static dtikianim_t *TIKI_InitTikiWithOrder(dloaddef_t *ld, size_t defsize, int *order)
{
    byte       *ptr;
    byte       *start_ptr;
    byte       *max_ptr;
    dtikicmd_t *pcmds;
    int         i, k;
    int         numLoadedAnims;
    size_t      j;
    size_t      size;
    int                       alias_index;
    dtikianim_t              *panim;
    dtikianimdef_t           *panimdef;
    dloadanim_t              *anim;
    skelAnimDataGameHeader_t *data;
    qboolean                  bModelBoundsSet = false;
    bool                      bPrecache;
    const bool                doFixFrames = (low_anim_memory && (!low_anim_memory->integer || !tiki_loading));
    int                       index;
    short                     temp_aliases[MAX_TIKI_ALIASES];

    panim = (dtikianim_t *)TIKI_Alloc(defsize);

    start_ptr = (byte *)panim;
    max_ptr   = start_ptr + defsize;
    ptr       = start_ptr;

    const size_t headerBytes =
        sizeof(dtikianim_t) - sizeof(dtikianimdef_t *) + sizeof(dtikianimdef_t *) * static_cast<size_t>(ld->numanims);
    memset(panim, 0, headerBytes);
    ClearBounds(panim->mins, panim->maxs);
    panim->num_client_initcmds = ld->numclientinitcmds;
    panim->num_server_initcmds = ld->numserverinitcmds;
    panim->bIsCharacter        = ld->bIsCharacter;

    ptr += headerBytes;
    panim->name = (char *)ptr;
    size        = strlen(ld->path) + 1;
    memcpy(panim->name, ld->path, size);

    ptr += size;
    ptr                    = (byte *)PADP(ptr, sizeof(void *));
    panim->server_initcmds = (dtikicmd_t *)ptr;

    ptr += sizeof(*panim->server_initcmds) * panim->num_server_initcmds;

    // Process server init commands
    for (i = 0; i < ld->numserverinitcmds; i++) {
        const dloadinitcmd_t *srcCmd = ld->loadserverinitcmds[i];
        pcmds                        = &panim->server_initcmds[i];
        pcmds->frame_num             = 0;
        pcmds->num_args              = srcCmd->num_args;
        pcmds->args                  = (char **)ptr;

        ptr += sizeof(*pcmds->args) * pcmds->num_args;

        for (j = 0; j < static_cast<size_t>(srcCmd->num_args); j++) {
            pcmds->args[j] = (char *)ptr;
            size           = strlen(srcCmd->args[j]) + 1;
            memcpy(pcmds->args[j], srcCmd->args[j], size);

            ptr += size;
        }

        ptr = (byte *)PADP(ptr, sizeof(void *));
    }

    panim->client_initcmds = (dtikicmd_t *)ptr;

    ptr += sizeof(*panim->client_initcmds) * ld->numclientinitcmds;

    // Process client init commands
    for (i = 0; i < ld->numclientinitcmds; i++) {
        const dloadinitcmd_t *srcCmd = ld->loadclientinitcmds[i];
        pcmds                        = &panim->client_initcmds[i];
        pcmds->frame_num             = 0;
        pcmds->num_args              = srcCmd->num_args;
        pcmds->args                  = (char **)ptr;

        ptr += sizeof(*pcmds->args) * pcmds->num_args;

        for (j = 0; j < static_cast<size_t>(srcCmd->num_args); j++) {
            pcmds->args[j] = (char *)ptr;
            size           = strlen(srcCmd->args[j]) + 1;
            memcpy(pcmds->args[j], srcCmd->args[j], size);

            ptr += size;
        }

        ptr = (byte *)PADP(ptr, sizeof(void *));
    }

    TIKI_GetAnimOrder(ld, order);
    TIKI_NotifyUIResource('e', ld->path);

    panim->m_aliases = temp_aliases;
    assert(ptr <= max_ptr);

    bPrecache = (!low_anim_memory || !low_anim_memory->integer);

    // Process anim commands
    numLoadedAnims = 0;
    for (i = 0; i < ld->numanims; i++) {
        anim = ld->loadanims[order[i]];
        if (!SkeletorCacheFindFilename(anim->name, &index)) {
            if (m_numInCache >= MAX_TIKI_ALIASES) {
                TIKI_PurgeStandbyCache();
                SkeletorCacheCleanCache();
                if (SkeletorCacheFindFilename(anim->name, &index)) {
                    goto anim_cached;
                }
            }

            if (!SkeletorCacheLoadData(anim->name, bPrecache, index)) {
                if (ld->hasSkel) {
                    TIKI_DPrintf("^~^~^ TIKI_InitTiki: Couldn't load %s\n", ld->path);
                    for (int u = 0; u < numLoadedAnims; u++) {
                        m_cachedData[temp_aliases[u]].numusers--;
                    }
                    // Fixed in OPM
                    //  The original game doesn't free the animation on error
                    TIKI_Free(panim);
                    return NULL;
                }

                TIKI_Error("TIKI_InitTiki: Failed to load animation '%s' at %s\n", anim->name, anim->location);
                continue;
            }
        }

    anim_cached:
        alias_index = m_cachedDataLookup[index];
        m_cachedData[alias_index].numusers++;
        panimdef = (dtikianimdef_t *)ptr;
        ptr += sizeof(dtikianimdef_t);
        panim->animdefs[numLoadedAnims]  = panimdef;
        panim->m_aliases[numLoadedAnims] = alias_index;
        Q_strncpyz(panimdef->alias, anim->alias, sizeof(panimdef->alias));
        panimdef->weight    = anim->weight;
        panimdef->flags     = anim->flags;
        panimdef->blendtime = anim->blendtime;

        if ((panimdef->alias[0] | 0x20) == 'i' && !TIKI_Anim_Compare(panimdef->alias, "idle")) {
            data = SkeletorCacheGetData(alias_index);
            if (data) {
                VectorCopy(data->bounds[0].val, panim->mins);
                VectorCopy(data->bounds[1].val, panim->maxs);
                bModelBoundsSet = true;
            }
        }

        if (anim->flags & TAF_RANDOM) {
            j = strlen(panimdef->alias);
            if (j > 0 && isdigit(static_cast<unsigned char>(panimdef->alias[j - 1]))) {
                do {
                    j--;
                } while (j > 0 && isdigit(static_cast<unsigned char>(panimdef->alias[j - 1])));

                panimdef->alias[j] = 0;
            } else {
                TIKI_DPrintf("TIKI_InitTiki: Random animation name '%s' should end with a number\n", panimdef->alias);
            }
        }

        if (loadtikicommands) {
            panimdef->num_server_cmds = anim->num_server_cmds;
            panimdef->num_client_cmds = anim->num_client_cmds;

            panimdef->server_cmds = (dtikicmd_t *)ptr;
            ptr                   = (byte *)(panimdef->server_cmds + anim->num_server_cmds);

            // Process server anim commands
            for (j = 0; j < static_cast<size_t>(anim->num_server_cmds); j++) {
                const dloadframecmd_t *srcCmd = anim->loadservercmds[j];
                pcmds                         = &panimdef->server_cmds[j];
                pcmds->num_args               = srcCmd->num_args;
                pcmds->frame_num              = srcCmd->frame_num;
                pcmds->args                   = (char **)ptr;

                ptr += pcmds->num_args * sizeof(*pcmds->args);

                for (k = 0; k < srcCmd->num_args; k++) {
                    pcmds->args[k] = (char *)ptr;
                    size           = strlen(srcCmd->args[k]) + 1;
                    memcpy(pcmds->args[k], srcCmd->args[k], size);

                    ptr += size;
                }

                ptr = (byte *)PADP(ptr, sizeof(void *));
            }

            panimdef->client_cmds = (dtikicmd_t *)ptr;
            ptr += anim->num_client_cmds * sizeof(dtikicmd_t);

            // Process client anim commands
            for (j = 0; j < static_cast<size_t>(anim->num_client_cmds); j++) {
                const dloadframecmd_t *srcCmd = anim->loadclientcmds[j];
                pcmds                         = &panimdef->client_cmds[j];
                pcmds->num_args               = srcCmd->num_args;
                pcmds->frame_num              = srcCmd->frame_num;
                pcmds->args                   = (char **)ptr;

                ptr += pcmds->num_args * sizeof(*pcmds->args);

                for (k = 0; k < srcCmd->num_args; k++) {
                    pcmds->args[k] = (char *)ptr;
                    size           = strlen(srcCmd->args[k]) + 1;
                    memcpy(pcmds->args[k], srcCmd->args[k], size);

                    ptr += size;
                }

                ptr = (byte *)PADP(ptr, sizeof(void *));
            }
        } else {
            panimdef->num_server_cmds = 0;
            panimdef->num_client_cmds = 0;
            panimdef->server_cmds     = NULL;
            panimdef->client_cmds     = NULL;
        }

        if (doFixFrames) {
            skelAnimDataGameHeader_t *animData = SkeletorCacheGetData(alias_index);
            if (animData) {
                for (int c = 0; c < panimdef->num_server_cmds; c++) {
                    TIKI_FixFrameNum(panim, animData, &panimdef->server_cmds[c], panimdef->alias);
                }
                for (int c = 0; c < panimdef->num_client_cmds; c++) {
                    TIKI_FixFrameNum(panim, animData, &panimdef->client_cmds[c], panimdef->alias);
                }
            }
        }

        assert(ptr <= max_ptr);

        numLoadedAnims++;
    }

    panim->m_aliases = NULL;
    if (numLoadedAnims) {
        if (!bModelBoundsSet) {
            TIKI_DPrintf("TIKI_InitTiki: no 'idle' animation found, model bounds not set for %s\n", ld->path);
        }

        panim->num_anims = numLoadedAnims;
        panim->m_aliases = (short *)TIKI_Alloc(panim->num_anims * sizeof(short));
        memcpy(panim->m_aliases, temp_aliases, panim->num_anims * sizeof(short));
        panim->modelData     = ptr;
        panim->modelDataSize = ld->modelBuf->cursize;
        memcpy(panim->modelData, ld->modelData, panim->modelDataSize);
        ptr += panim->modelDataSize;

        size              = strlen(ld->headmodels) + 1;
        panim->headmodels = (char *)ptr;
        memcpy(panim->headmodels, ld->headmodels, size);
        ptr += size;

        size             = strlen(ld->headskins) + 1;
        panim->headskins = (char *)ptr;
        memcpy(panim->headskins, ld->headskins, size);
        ptr += size;

        TIKI_NotifyUIResource('h', ld->path);
    } else {
        TIKI_Error("TIKI_InitTiki: No valid animations found in %s.\n", ld->path);
        // Fixed in OPM
        //  The original game doesn't free the animation on error
        TIKI_Free(panim);
        panim = NULL;
    }

    assert(ptr <= max_ptr);
    return panim;
}

dtikianim_t *TIKI_InitTiki(dloaddef_t *ld, size_t defsize)
{
    int order[MAX_TIKI_ALIASES];
    return TIKI_InitTikiWithOrder(ld, defsize, order);
}

/*
===============
TIKI_RemoveTiki
===============
*/
void TIKI_RemoveTiki(dtikianim_t *ptiki)
{
    int i;
    int alias_index;

    for (i = 0; i < ptiki->num_anims; i++) {
        alias_index = ptiki->m_aliases[i];
        m_cachedData[alias_index].numusers--;
    }
}
