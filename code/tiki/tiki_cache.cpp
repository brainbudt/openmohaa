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

// tiki_cache.cpp : TIKI's fast implementation

#include <stdint.h>
#include <string>
#include <string_view>
#include <unordered_map>
#include <vector>
#include "q_shared.h"
#include "qcommon.h"
#include "alias.h"
#include "../skeletor/skeletor.h"
#include "../corepp/mem_blockalloc.h"
#include "../corepp/con_set.h"
#include "tiki_files.h"
#include "tiki_skel.h"
#include "tiki_disk_cache.h"

struct pchar {
    const char *m_Value;

    pchar() { m_Value = NULL; }

    pchar(const char *value) { m_Value = value; }

    friend bool operator==(const pchar& l, const pchar& r) { return !strcmp(l.m_Value, r.m_Value); }
};

con_map<pchar, dtikianim_t *> *tikianimcache;
con_map<pchar, dtiki_t *>     *tikicache;
static skeletor_c             *skel_entity_cache[TIKI_MAX_ENTITY_CACHE];

struct TikiAnimCondition {
    bool        hasMapConditional        = false;
    bool        hasServerTypeConditional = false;
    bool        hasLooseSource           = false;
    int         serverTypeMode           = 0;
    int         targetGame               = 0;
    std::string mapNameLower;
};

static std::unordered_map<std::string_view, dtiki_t *>            s_standbyTikiCache;
static std::unordered_map<std::string_view, dtikianim_t *>        s_standbyTikiAnimCache;
static std::unordered_map<const dtikianim_t *, TikiAnimCondition> s_animConditions;
static bool                                                       s_tikiEnded             = false;
static bool                                                       s_canDeferFreeAll       = false;
static uint64_t                                                   s_tikiCacheManifestHash = 0;
static bool                                                       s_hasCacheManifestHash  = false;

static std::string TIKI_GetMapNameLowerStr()
{
    const char *mapName = TIKI_GetCurrentMapName();
    std::string out;
    if (!mapName) {
        return out;
    }
    out.reserve(strlen(mapName));
    for (const unsigned char *p = reinterpret_cast<const unsigned char *>(mapName); *p; ++p) {
        unsigned char c = *p;
        if (c >= 'A' && c <= 'Z') {
            c = static_cast<unsigned char>(c + ('a' - 'A'));
        }
        out.push_back(static_cast<char>(c));
    }
    return out;
}

static bool TIKI_IsAnimLooseSource(const dtikianim_t *anim)
{
    auto it = s_animConditions.find(anim);
    return it != s_animConditions.end() && it->second.hasLooseSource;
}

static bool TIKI_IsStandbyAnimValid(const dtikianim_t *anim)
{
    if (!anim) {
        return false;
    }

    auto it = s_animConditions.find(anim);
    if (it == s_animConditions.end()) {
        return true;
    }

    const TikiAnimCondition& cond = it->second;
    if (cond.hasLooseSource) {
        return false;
    }
    if (cond.targetGame != Cvar_VariableIntegerValue("com_target_game")) {
        return false;
    }
    if (cond.hasServerTypeConditional && cond.serverTypeMode != TIKI_GetServerTypeMode()) {
        return false;
    }
    if (cond.hasMapConditional && cond.mapNameLower != TIKI_GetMapNameLowerStr()) {
        return false;
    }
    return true;
}

static bool TIKI_HasLooseSkelOverride(const dtiki_t *tiki)
{
    if (!tiki) {
        return false;
    }
    for (int i = 0; i < tiki->numMeshes; i++) {
        const int mesh = tiki->mesh[i];
        if (mesh >= 0 && mesh < cache_maxskel && skelcache[mesh].skel) {
            if (TIKI_ProbeLooseFile(skelcache[mesh].path, NULL, NULL)) {
                return true;
            }
        }
    }
    return false;
}

static void TIKI_FreeSingleTiki(dtiki_t *tiki)
{
    if (!tiki) {
        return;
    }

    skeletor_c *skeletor = (skeletor_c *)tiki->skeletor;
    if (skeletor) {
        delete skeletor;
        tiki->skeletor = NULL;
    }

    for (int i = 0; i < tiki->numMeshes; i++) {
        const int mesh = tiki->mesh[i];
        if (mesh >= 0 && mesh < cache_maxskel && skelcache[mesh].skel && skelcache[mesh].numuses > 0) {
            skelcache[mesh].numuses--;
        }
    }

    tiki->m_boneList.CleanUpChannels();
    TIKI_Free(tiki);
}

static void TIKI_FreeSingleTikiAnim(dtikianim_t *tikianim)
{
    if (!tikianim) {
        return;
    }

    s_animConditions.erase(tikianim);
    TIKI_RemoveTiki(tikianim);

    if (tikianim->alias_list) {
        Alias_ListDelete((AliasList_t *)tikianim->alias_list);
        tikianim->alias_list = NULL;
    }

    if (tikianim->m_aliases) {
        TIKI_Free(tikianim->m_aliases);
        tikianim->m_aliases = NULL;
        tikianim->num_anims = 0;
    }

    TIKI_Free(tikianim);
}

static void TIKI_EvictStandbyAnimAndDependents(dtikianim_t *anim)
{
    if (!anim) {
        return;
    }

    // Collect and erase all standby dtiki_t entries referencing anim before freeing any string_view keys.
    std::vector<dtiki_t *> doomedTikis;
    for (auto it = s_standbyTikiCache.begin(); it != s_standbyTikiCache.end();) {
        if (it->second && it->second->a == anim) {
            doomedTikis.push_back(it->second);
            it = s_standbyTikiCache.erase(it);
        } else {
            ++it;
        }
    }

    auto animIt = s_standbyTikiAnimCache.find(std::string_view(anim->name));
    const bool animWasStandby = (animIt != s_standbyTikiAnimCache.end() && animIt->second == anim);
    if (animWasStandby) {
        s_standbyTikiAnimCache.erase(animIt);
    }

    for (dtiki_t *doomed : doomedTikis) {
        TIKI_FreeSingleTiki(doomed);
    }

    if (animWasStandby) {
        TIKI_FreeSingleTikiAnim(anim);
    }

    TIKI_PurgeStandbySkels();
}

static void TIKI_ResetTikiImages(dtiki_t *tiki)
{
    for (int k = 0; k < tiki->num_surfaces; k++) {
        dtikisurface_t *dsurf = &tiki->surfaces[k];
        for (int j = 0; j < dsurf->numskins; j++) {
            dsurf->hShader[j] = 0;
        }
    }
}

void TIKI_PurgeStandbyCache(void)
{
    if (s_standbyTikiCache.empty() && s_standbyTikiAnimCache.empty()) {
        TIKI_PurgeStandbySkels();
        return;
    }

    std::unordered_map<std::string_view, dtiki_t *> doomedTikis;
    doomedTikis.swap(s_standbyTikiCache);
    for (auto& kv : doomedTikis) {
        TIKI_FreeSingleTiki(kv.second);
    }

    std::unordered_map<std::string_view, dtikianim_t *> doomedAnims;
    doomedAnims.swap(s_standbyTikiAnimCache);
    for (auto& kv : doomedAnims) {
        TIKI_FreeSingleTikiAnim(kv.second);
    }

    TIKI_PurgeStandbySkels();
}

template<>
int HashCode<pchar>(const pchar& key)
{
    return HashCode<const char *>(key.m_Value);
}

/*
===============
TIKI_FindTikiAnim
===============
*/
dtikianim_t *TIKI_FindTikiAnim(const char *path)
{
    char filename[1024];

    if (!path) {
        return NULL;
    }

    if (tikianimcache) {
        dtikianim_t **t;

        Q_strncpyz(filename, path, sizeof(filename));
        FS_CanonicalFilename(filename);

        t = tikianimcache->find(filename);
        if (t) {
            return *t;
        }
    }

    return NULL;
}

/*
===============
TIKI_FindTiki
===============
*/
dtiki_t *TIKI_FindTiki(const char *path)
{
    char filename[1024];

    if (tikicache) {
        dtiki_t **t;

        Q_strncpyz(filename, path, sizeof(filename));
        FS_CanonicalFilename(filename);

        t = tikicache->find(filename);
        if (t) {
            return *t;
        }
    }

    return NULL;
}

/*
===============
TIKI_RegisterTikiAnimFlags
===============
*/
dtikianim_t *TIKI_RegisterTikiAnimFlags(const char *path, qboolean use)
{
    dtikianim_t *tiki;
    char         filename[1024];

    s_canDeferFreeAll = false;

    Q_strncpyz(filename, path, sizeof(filename));
    FS_CanonicalFilename(filename);

    if (tikianimcache) {
        dtikianim_t **t;

        t = tikianimcache->find(filename);
        if (t) {
            return *t;
        }
    } else {
        tikianimcache = new con_map<pchar, dtikianim_t *>;
    }

    auto standbyIt = s_standbyTikiAnimCache.find(std::string_view(filename));
    if (standbyIt != s_standbyTikiAnimCache.end()) {
        tiki = standbyIt->second;
        if (TIKI_IsStandbyAnimValid(tiki) && !TIKI_ProbeLooseFile(filename, NULL, NULL)) {
            s_standbyTikiAnimCache.erase(standbyIt);
            (*tikianimcache)[tiki->name] = tiki;
            return tiki;
        }
        TIKI_EvictStandbyAnimAndDependents(tiki);
    }

    tiki = TIKI_LoadTikiAnim(filename);
    if (tiki) {
        if (g_tikiLoadHasMapConditional || g_tikiLoadHasServerTypeConditional || g_tikiLoadHasLooseSource) {
            TikiAnimCondition cond;
            cond.hasMapConditional        = (g_tikiLoadHasMapConditional != qfalse);
            cond.hasServerTypeConditional = (g_tikiLoadHasServerTypeConditional != qfalse);
            cond.hasLooseSource           = (g_tikiLoadHasLooseSource != qfalse);
            cond.serverTypeMode           = TIKI_GetServerTypeMode();
            cond.targetGame               = Cvar_VariableIntegerValue("com_target_game");
            if (cond.hasMapConditional) {
                cond.mapNameLower = TIKI_GetMapNameLowerStr();
            }
            s_animConditions[tiki] = std::move(cond);
        }

        if (!s_hasCacheManifestHash && FS_Initialized()) {
            s_tikiCacheManifestHash = TIKI_GetSessionManifestHash();
            s_hasCacheManifestHash  = true;
        }

        if (use) {
            Com_DPrintf("^~^~^ Add the following line to the *_precache.scr map script:\n");
            Com_DPrintf("cache %s\n", filename);
        }

        (*tikianimcache)[tiki->name] = tiki;
    }

    return tiki;
}

/*
===============
TIKI_RegisterTikiAnim
===============
*/
dtikianim_t *TIKI_RegisterTikiAnim(const char *path)
{
    return TIKI_RegisterTikiAnimFlags(path, qfalse);
}

/*
===============
TIKI_RegisterTikiFlags
===============
*/
dtiki_t *TIKI_RegisterTikiFlags(const char *path, qboolean use)
{
    dtiki_t          *tiki     = NULL;
    dtikianim_t      *tikianim = NULL;
    con_map<str, str> keyValues;
    const char       *next_path;
    str               key;
    str               value;
    const char       *name;
    char              filename[1024];
    char              full_filename[1024];

    full_filename[0] = 0;

    name = path;
    for (next_path = strstr(name, "|"); next_path; next_path = strstr(name, "|")) {
        key                   = name;
        key[next_path - name] = 0;

        name      = next_path + 1;
        next_path = strstr(name, "|");
        if (!next_path) {
            break;
        }

        value                   = name;
        value[next_path - name] = 0;
        name                    = next_path + 1;

        // add it to the entry
        keyValues[key] = value;

        strcat(full_filename, key.c_str());
        strcat(full_filename, "|");
        strcat(full_filename, value.c_str());
        strcat(full_filename, "|");
    }

    Q_strncpyz(filename, name, sizeof(filename));
    FS_CanonicalFilename(filename);
    Q_strcat(full_filename, sizeof(full_filename), filename);

    s_canDeferFreeAll = false;

    if (!tikicache) {
        tikicache = new con_map<pchar, dtiki_t *>;
    } else {
        dtiki_t **t;

        t = tikicache->find(full_filename);
        if (t) {
            return *t;
        }
    }

    auto standbyIt = s_standbyTikiCache.find(std::string_view(full_filename));
    if (standbyIt != s_standbyTikiCache.end()) {
        tiki = standbyIt->second;
        const bool animValid =
            tiki->a && TIKI_IsStandbyAnimValid(tiki->a) && !TIKI_ProbeLooseFile(filename, NULL, NULL);
        const bool skelValid = animValid && !TIKI_HasLooseSkelOverride(tiki);

        if (skelValid) {
            s_standbyTikiCache.erase(standbyIt);
            (*tikicache)[tiki->name] = tiki;

            auto animStandbyIt = s_standbyTikiAnimCache.find(std::string_view(tiki->a->name));
            if (animStandbyIt != s_standbyTikiAnimCache.end()) {
                s_standbyTikiAnimCache.erase(animStandbyIt);
                if (!tikianimcache) {
                    tikianimcache = new con_map<pchar, dtikianim_t *>;
                }
                (*tikianimcache)[tiki->a->name] = tiki->a;
            }

            for (int i = 0; i < tiki->numMeshes; i++) {
                TIKI_MarkSkelActive(tiki->mesh[i]);
            }

            return tiki;
        }

        if (!animValid && tiki->a) {
            TIKI_EvictStandbyAnimAndDependents(tiki->a);
        } else {
            s_standbyTikiCache.erase(standbyIt);
            TIKI_FreeSingleTiki(tiki);
            TIKI_PurgeStandbySkels();
        }
        tiki = NULL;
    }

    tikianim = TIKI_RegisterTikiAnimFlags(filename, use);
    if (tikianim) {
        tiki = TIKI_LoadTikiModel(tikianim, full_filename, &keyValues);
        if (tiki) {
            // cache the tiki
            (*tikicache)[tiki->name] = tiki;
        }
    }

    return tiki;
}

/*
===============
TIKI_RegisterTiki
===============
*/
dtiki_t *TIKI_RegisterTiki(const char *path)
{
    return TIKI_RegisterTikiFlags(path, qfalse);
}

/*
===============
TIKI_FreeAll
===============
*/
void TIKI_FreeAll()
{
    dtiki_t      **entry;
    dtikianim_t  **entryanim;
    dtiki_t       *tiki;
    dtikianim_t   *tikianim;
    int            i;
    const qboolean fsReady         = FS_Initialized();
    const uint64_t currentManifest = fsReady ? TIKI_GetSessionManifestHash() : 0;
    const bool     manifestChanged = !s_hasCacheManifestHash || (s_tikiCacheManifestHash != currentManifest);
    const bool     lowMem          = (low_anim_memory && low_anim_memory->integer != 0);
    const bool     canDefer        = s_canDeferFreeAll && !manifestChanged && !lowMem && fsReady;

    s_canDeferFreeAll = false;
    s_tikiEnded       = false;
    TIKI_ResetLooseFileCache();

    if (canDefer) {
        // Evict any stale standby entries left over from an aborted previous map load.
        TIKI_PurgeStandbyCache();

        // Clear renderer shader handles on every TIKI before retaining across map change.
        TIKI_FreeImages();

        if (tikicache) {
            con_map_enum<pchar, dtiki_t *> en = *tikicache;

            for (entry = en.NextValue(); entry != NULL; entry = en.NextValue()) {
                tiki = *entry;

                skeletor_c *skeletor = (skeletor_c *)tiki->skeletor;
                if (skeletor) {
                    delete skeletor;
                    tiki->skeletor = NULL;
                }

                if (!tiki->a || TIKI_IsAnimLooseSource(tiki->a)) {
                    TIKI_FreeSingleTiki(tiki);
                } else {
                    s_standbyTikiCache.emplace(std::string_view(tiki->name), tiki);
                }
            }

            tikicache->clear();
        }

        if (tikianimcache) {
            con_map_enum<pchar, dtikianim_t *> en = *tikianimcache;

            for (entryanim = en.NextValue(); entryanim != NULL; entryanim = en.NextValue()) {
                tikianim = *entryanim;

                if (tikianim->alias_list) {
                    Alias_ListDelete((AliasList_t *)tikianim->alias_list);
                    tikianim->alias_list = NULL;
                }

                if (TIKI_IsAnimLooseSource(tikianim)) {
                    TIKI_FreeSingleTikiAnim(tikianim);
                } else {
                    s_standbyTikiAnimCache.emplace(std::string_view(tikianim->name), tikianim);
                }
            }

            tikianimcache->clear();
        }

        TIKI_MarkAllSkelsStandby();
        TIKI_PurgeStandbySkels();

        TikiScript::ClearFileCache(false);

        tiki_loading = true;
        return;
    }

    TIKI_PurgeStandbyCache();

    if (tikicache) {
        con_map_enum<pchar, dtiki_t *> en = *tikicache;

        for (entry = en.NextValue(); entry != NULL; entry = en.NextValue()) {
            TIKI_FreeSingleTiki(*entry);
        }

        tikicache->clear();
    }

    if (tikianimcache) {
        con_map_enum<pchar, dtikianim_t *> en = *tikianimcache;

        for (entryanim = en.NextValue(); entryanim != NULL; entryanim = en.NextValue()) {
            TIKI_FreeSingleTikiAnim(*entryanim);
        }

        tikianimcache->clear();
    }

    s_animConditions.clear();
    tiki_loading = true;

    for (i = 0; i < cache_maxskel; i++) {
        if (skelcache[i].skel) {
            TIKI_FreeSkel(i);
        }
    }

    TikiScript::ClearFileCache(true);
    TIKI_ResetNewAnimCache();

    if (fsReady) {
        s_tikiCacheManifestHash = currentManifest;
        s_hasCacheManifestHash  = true;
    } else {
        s_hasCacheManifestHash = false;
    }
}

/*
===============
TIKI_GetSkeletor
===============
*/
static qboolean tiki_started;

void *TIKI_GetSkeletor(dtiki_t *tiki, int entnum)
{
    skeletor_c *skel;
    int         i;
    int         index;

    if (entnum == ENTITYNUM_NONE) {
        if (!tiki->skeletor) {
            tiki->skeletor = new skeletor_c(tiki);
        }
        skel = (skeletor_c *)tiki->skeletor;
    } else {
        // Added in 2.30
        //  Multiple caches per entity
        for (i = 0; i < TIKI_MAX_ENTITY_CACHE_PER_ENT; i++) {
            index = ((entnum % TIKI_MAX_ENTITIES) * TIKI_MAX_ENTITY_CACHE_PER_ENT) + i;

            skel = skel_entity_cache[index];
            if (!skel) {
                break;
            }

            if (skel->m_Tiki == tiki) {
                return skel;
            }
        }

        if (i == TIKI_MAX_ENTITY_CACHE_PER_ENT) {
            i = 0;
        }

        index = ((entnum % TIKI_MAX_ENTITIES) * TIKI_MAX_ENTITY_CACHE_PER_ENT) + i;
        skel  = skel_entity_cache[index];

        if (skel) {
            delete skel;
        }

        skel                     = new skeletor_c(tiki);
        skel_entity_cache[index] = skel;
    }

    return skel;
}

/*
===============
TIKI_DeleteSkeletor
===============
*/
static void TIKI_DeleteSkeletor(int entnum)
{
    skeletor_c *skel;
    int         i;

    if (entnum == ENTITYNUM_NONE) {
        return;
    }

    for (i = 0; i < TIKI_MAX_ENTITY_CACHE_PER_ENT; i++) {
        skel = skel_entity_cache[entnum * TIKI_MAX_ENTITY_CACHE_PER_ENT + i];
        if (skel) {
            delete skel;
            skel_entity_cache[entnum * TIKI_MAX_ENTITY_CACHE_PER_ENT + i] = NULL;
        }
    }
}

/*
===============
TIKI_Begin
===============
*/
void TIKI_Begin(void)
{
    int i;

    for (i = 0; i < TIKI_MAX_ENTITY_CACHE; i++) {
        skel_entity_cache[i] = 0;
    }

    s_canDeferFreeAll = s_tikiEnded;
    s_tikiEnded       = false;
    tiki_started      = true;
}

/*
===============
TIKI_End
===============
*/
void TIKI_End(void)
{
    int i;

    for (i = 0; i < MAX_GENTITIES; i++) {
        TIKI_DeleteSkeletor(i);
    }

    s_tikiEnded       = true;
    s_canDeferFreeAll = false;
    tiki_started      = false;
}

/*
===============
TIKI_FinishLoad
===============
*/
void TIKI_FinishLoad(void)
{
    con_map_enum<pchar, dtikianim_t *> en;
    dtikianim_t                      **entry;

    s_canDeferFreeAll = false;

    if (!tiki_loading) {
        TIKI_PurgeStandbyCache();
        return;
    }

    tiki_loading = false;
    TIKI_PurgeStandbyCache();
    SkeletorCacheCleanCache();

    if (!low_anim_memory || !low_anim_memory->integer) {
        return;
    }

    if (tikianimcache) {
        en = *tikianimcache;
        for (entry = en.NextValue(); entry != NULL; entry = en.NextValue()) {
            TIKI_LoadAnim(*entry);
        }
    }
}

/*
===============
TIKI_FreeImages
===============
*/
void TIKI_FreeImages(void)
{
    dtiki_t                      **entry;
    con_map_enum<pchar, dtiki_t *> en;

    if (tikicache) {
        en = *tikicache;
        for (entry = en.NextValue(); entry != NULL; entry = en.NextValue()) {
            TIKI_ResetTikiImages(*entry);
        }
    }

    for (auto& kv : s_standbyTikiCache) {
        TIKI_ResetTikiImages(kv.second);
    }
}

/*
===============
TIKI_TikiAnimList_f
===============
*/
void TIKI_TikiAnimList_f(void)
{
    con_map_enum<pchar, dtikianim_t *> en;
    dtikianim_t                      **entry;

    Com_Printf("\ntikianimlist:\n");
    if (tikianimcache) {
        en = *tikianimcache;
        for (entry = en.NextValue(); entry != NULL; entry = en.NextValue()) {
            Com_Printf("%s\n", (*entry)->name);
        }
    }
}

/*
===============
TIKI_TikiList_f
===============
*/
void TIKI_TikiList_f(void)
{
    con_map_enum<pchar, dtiki_t *> en;
    dtiki_t                      **entry;

    Com_Printf("\ntikilist:\n");
    if (tikicache) {
        en = *tikicache;
        for (entry = en.NextValue(); entry != NULL; entry = en.NextValue()) {
            Com_Printf("%s\n", (*entry)->name);
        }
    }
}
