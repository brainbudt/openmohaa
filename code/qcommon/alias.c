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

#include "q_shared.h"
#include "qcommon.h"
#include "alias.h"
#include <stddef.h>

#define ALIAS_HASH_INITIAL_CAP        16
#define ALIAS_ARENA_INITIAL_CHUNK_CAP 16
#define ALIAS_ARENA_MAX_CHUNK_CAP     512

struct AliasNodeArenaChunk_s {
    struct AliasNodeArenaChunk_s *next;
    int                           used;
    int                           capacity;
    AliasListNode_t               nodes[1];
};

static AliasList_t *Aliases;
//static AliasListNode_t* foundlist[64];
// Changed in 2.0
//static AliasListNode_t* foundlist[128];
// Changed in OPM
static AliasListNode_t *foundlist[256];

static size_t Alias_NormalizeName(const char *alias, char out[MAX_ALIAS_NAME_LENGTH])
{
    size_t i = 0;

    while (i < MAX_ALIAS_NAME_LENGTH - 1 && alias[i]) {
        out[i] = (char)tolower((unsigned char)alias[i]);
        i++;
    }
    out[i] = '\0';
    return i;
}

static uint32_t Alias_HashString(const char *str)
{
    uint32_t hash = 2166136261u;

    while (*str) {
        hash ^= (unsigned char)*str++;
        hash *= 16777619u;
    }

    return hash;
}

static AliasListNode_t *Alias_HashFind(const AliasList_t *list, const char *lower_alias, uint32_t hash)
{
    uint32_t mask;
    uint32_t idx;

    if (!list->hash_buckets || list->hash_capacity <= 0) {
        return NULL;
    }

    mask = (uint32_t)(list->hash_capacity - 1);
    idx  = hash & mask;

    for (;;) {
        AliasListNode_t *entry = list->hash_buckets[idx];
        if (!entry) {
            return NULL;
        }
        if (!strcmp(entry->alias_name, lower_alias)) {
            return entry;
        }
        idx = (idx + 1) & mask;
    }
}

static void Alias_HashGrow(AliasList_t *list)
{
    int               old_cap     = list->hash_capacity;
    AliasListNode_t **old_buckets = list->hash_buckets;
    int               new_cap     = old_cap > 0 ? old_cap * 2 : ALIAS_HASH_INITIAL_CAP;
    AliasListNode_t **new_buckets;
    uint32_t          mask = (uint32_t)(new_cap - 1);
    int               i;

    new_buckets = (AliasListNode_t **)Z_TagMalloc(new_cap * (int)sizeof(AliasListNode_t *), TAG_TIKI);
    memset(new_buckets, 0, (size_t)new_cap * sizeof(AliasListNode_t *));

    if (old_buckets) {
        for (i = 0; i < old_cap; i++) {
            AliasListNode_t *entry = old_buckets[i];
            if (entry) {
                uint32_t idx = Alias_HashString(entry->alias_name) & mask;
                while (new_buckets[idx]) {
                    idx = (idx + 1) & mask;
                }
                new_buckets[idx] = entry;
            }
        }
        Z_Free(old_buckets);
    }

    list->hash_buckets  = new_buckets;
    list->hash_capacity = new_cap;
}

static void Alias_HashInsert(AliasList_t *list, AliasListNode_t *node, uint32_t hash)
{
    uint32_t mask;
    uint32_t idx;

    if (!list->hash_buckets || (list->num_in_list + 1) * 2 > list->hash_capacity) {
        Alias_HashGrow(list);
    }

    mask = (uint32_t)(list->hash_capacity - 1);
    idx  = hash & mask;
    while (list->hash_buckets[idx]) {
        idx = (idx + 1) & mask;
    }
    list->hash_buckets[idx] = node;
}

static AliasListNode_t *AliasListNode_Alloc(AliasList_t *list)
{
    AliasNodeArenaChunk_t *chunk = list->arena_head;
    AliasListNode_t       *node;

    if (!chunk || chunk->used >= chunk->capacity) {
        int    cap = chunk ? chunk->capacity * 2 : ALIAS_ARENA_INITIAL_CHUNK_CAP;
        size_t alloc_size;

        if (cap > ALIAS_ARENA_MAX_CHUNK_CAP) {
            cap = ALIAS_ARENA_MAX_CHUNK_CAP;
        }

        alloc_size       = offsetof(AliasNodeArenaChunk_t, nodes) + (size_t)cap * sizeof(AliasListNode_t);
        chunk            = (AliasNodeArenaChunk_t *)Z_TagMalloc((int)alloc_size, TAG_TIKI);
        chunk->next      = list->arena_head;
        chunk->used      = 0;
        chunk->capacity  = cap;
        list->arena_head = chunk;
    }

    node = &chunk->nodes[chunk->used++];
    memset(node, 0, sizeof(AliasListNode_t));
    node->weight = 1.0f;
    node->next   = NULL;

    return node;
}

AliasListNode_t *AliasListNode_New()
{
    AliasListNode_t *node = (AliasListNode_t *)Z_TagMalloc(sizeof(AliasListNode_t), TAG_TIKI);

    memset(node, 0, sizeof(AliasListNode_t));
    node->weight = 1.0f;
    node->next   = NULL;

    return node;
}

AliasList_t *AliasList_New(const char *name)
{
    AliasList_t *list = (AliasList_t *)Z_TagMalloc(sizeof(AliasList_t), TAG_TIKI);

    memset(list, 0, sizeof(AliasList_t));

    if (name) {
        Q_strncpyz(list->name, name, sizeof(list->name));
    }

    return list;
}

void Alias_ListClear(AliasList_t *list)
{
    AliasListNode_t       *node;
    AliasNodeArenaChunk_t *chunk;
    AliasNodeArenaChunk_t *next_chunk;

    if (!list) {
        return;
    }

    if (list->sorted_list) {
        Z_Free(list->sorted_list);
    }

    if (list->hash_buckets) {
        Z_Free(list->hash_buckets);
    }

    for (node = list->data_list; node != NULL; node = node->next) {
        if (node->subtitle) {
            // Added in OPM
            Z_Free(node->subtitle);
            node->subtitle = NULL;
        }
    }

    for (chunk = list->arena_head; chunk != NULL; chunk = next_chunk) {
        next_chunk = chunk->next;
        Z_Free(chunk);
    }

    list->num_in_list     = 0;
    list->dirty           = qfalse;
    list->sorted_list     = NULL;
    list->data_list       = NULL;
    list->hash_buckets    = NULL;
    list->hash_capacity   = 0;
    list->arena_head      = NULL;
    list->sorted_capacity = 0;
}

void Alias_ListDelete(AliasList_t *list)
{
    if (!list) {
        return;
    }

    Alias_ListClear(list);
    Z_Free(list);
}

float getTokenFloat(const char **parameters, char *parmName, AliasListNode_t *node)
{
    const char *token;
    float       temp_float = 0.0f;

    token = COM_GetToken((char **)parameters, 1);

    if (token && *token) {
        temp_float = (float)atof(token);
        if (temp_float < 0.0f) {
            Com_Printf("ERROR getTokenFloat: %s value out of range in %s alias\n", parmName, node->alias_name);
        }

        return temp_float;
    } else {
        Com_Printf("ERROR getTokenFloat: %s value is hosed or wasn't found for %s\n", parmName, node->alias_name);
    }

    return 0.0f;
}

int S_ChannelNameToNum(const char *pszName)
{
    if (!Q_stricmp(pszName, "auto")) {
        return CHAN_AUTO;
    } else if (!Q_stricmp(pszName, "local")) {
        return CHAN_LOCAL;
    } else if (!Q_stricmp(pszName, "weapon")) {
        return CHAN_WEAPON;
    } else if (!Q_stricmp(pszName, "voice")) {
        return CHAN_VOICE;
    } else if (!Q_stricmp(pszName, "item")) {
        return CHAN_ITEM;
    } else if (!Q_stricmp(pszName, "body")) {
        return CHAN_BODY;
    } else if (!Q_stricmp(pszName, "dialog")) {
        return CHAN_DIALOG;
    } else if (!Q_stricmp(pszName, "dialog_secondary")) {
        return CHAN_DIALOG_SECONDARY;
    } else if (!Q_stricmp(pszName, "weaponidle")) {
        return CHAN_WEAPONIDLE;
    } else if (!Q_stricmp(pszName, "menu")) {
        return CHAN_MENU;
    } else {
        return -1;
    }
}

const char *S_ChannelNumToName(int iChannel)
{
    switch (iChannel) {
    case CHAN_AUTO:
        return "auto";
    case CHAN_LOCAL:
        return "local";
    case CHAN_WEAPON:
        return "weapon";
    case CHAN_VOICE:
        return "voice";
    case CHAN_ITEM:
        return "item";
    case CHAN_BODY:
        return "body";
    case CHAN_DIALOG:
        return "dialog";
    case CHAN_DIALOG_SECONDARY:
        return "dialog_secondary";
    case CHAN_WEAPONIDLE:
        return "weaponidle";
    case CHAN_MENU:
        return "menu";
    default:
        return NULL;
    }
}

void Alias_ListAddParms(AliasListNode_t *node, const char *parameters)
{
    const char *token;
    float       temp_float;
    const char *nptr;

    if (!node || !parameters) {
        return;
    }

    for (;;) {
        token = nptr = COM_GetToken((char **)&parameters, qtrue);
        if (!token || !token[0]) {
            break;
        }

        if (!Q_stricmp(token, "stop")) {
            node->stop_flag = 1;
        } else if (!Q_stricmp(token, "soundparms")) {
            node->volume    = getTokenFloat(&parameters, "volume", node);
            node->volumeMod = getTokenFloat(&parameters, "volumeMod", node);
            node->pitch     = getTokenFloat(&parameters, "pitch", node);
            node->pitchMod  = getTokenFloat(&parameters, "pitchMod", node);
            node->dist      = getTokenFloat(&parameters, "dist", node);
            node->maxDist   = getTokenFloat(&parameters, "maxDist", node);

            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                return;
            }

            node->channel = S_ChannelNameToNum(token);
            if (node->channel == -1) {
                Com_Printf("%s is not avalid channel on %s alias.\n", token, node->alias_name);
                node->channel = 0;
            }

            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                Com_Printf("ERROR: defaulting %s to not streamed - please setup alias properly.\n", node->alias_name);
                return;
            }

            if (!Q_stricmp(token, "streamed")) {
                node->streamed = qtrue;
            } else if (!Q_stricmp(token, "loaded")) {
                node->streamed = qfalse;
            } else {
                Com_Printf(
                    "ERROR: Expecting streamed or loaded in ubersound and got %s on alias %s\n", token, node->alias_name
                );
                continue;
            }
        } else if (!Q_stricmp(token, "subtitle") || !Q_stricmp(token, "forcesubtitle")) {
            size_t size;

            if (!Q_stricmp(token, "subtitle")) {
                node->forcesubtitle = qfalse;
            } else {
                node->forcesubtitle = qtrue;
            }

            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                Com_Printf("NULL subtitle on %s alias.\n", node->alias_name);
                return;
            }

            if (node->subtitle) {
                Z_Free(node->subtitle);
            }
            size           = strlen(token) + 1;
            node->subtitle = (char *)Z_TagMalloc((int)size, TAG_TIKI);
            memcpy(node->subtitle, token, size);
        } else if (!Q_stricmp(token, "pitch")) {
            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                return;
            }

            temp_float = (float)atof(token);
            if (temp_float < 0.0f) {
                Com_Printf("Pitch value out of range in %s alias\n", node->alias_name);
                continue;
            }

            node->pitch = temp_float;
        } else if (!Q_stricmp(token, "pitchmod")) {
            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                return;
            }

            temp_float = (float)atof(token);
            if (temp_float < 0.0f) {
                Com_Printf("PitchMod value out of range in %s alias\n", node->alias_name);
                continue;
            }

            node->pitchMod = temp_float;
        } else if (!Q_stricmp(token, "volumemod")) {
            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                return;
            }

            temp_float = (float)atof(token);
            if (temp_float < 0.0f) {
                Com_Printf("volumeMod value out of range in %s alias\n", node->alias_name);
                continue;
            }

            node->volumeMod = temp_float;
        } else if (!Q_stricmp(token, "dist")) {
            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                Com_Printf("\n\n BAD DISTANCE\n\n");
                return;
            }

            temp_float = (float)atof(token);
            if (temp_float < 0.0f) {
                Com_Printf("dist value out of range in %s alias\n", node->alias_name);
                continue;
            }

            node->dist = temp_float;
        } else if (!Q_stricmp(token, "channel")) {
            token = COM_GetToken((char **)&parameters, qtrue);
            if (!token || !*token) {
                Com_Printf("\n\n BAD DISTANCE\n\n");
                return;
            }

            node->channel = S_ChannelNameToNum(token);
            if (node->channel == -1) {
                Com_Printf("%s is not a valid channel on %s alias.\n", token, node->alias_name);
                node->channel = CHAN_AUTO;
            }
        } else {
            Com_Printf("Unknown parameter for %s alias\n", node->alias_name);
            continue;
        }
    }
}

qboolean Alias_ListAdd(AliasList_t *list, const char *alias, const char *name, const char *parameters)
{
    char             convalias[MAX_ALIAS_NAME_LENGTH];
    size_t           alias_len;
    uint32_t         hash;
    AliasListNode_t *ptr;
    AliasListNode_t *node;

    if (!list || !alias || !name) {
        return qfalse;
    }

    alias_len = Alias_NormalizeName(alias, convalias);
    hash      = Alias_HashString(convalias);
    ptr       = Alias_HashFind(list, convalias, hash);

    if (!ptr) {
        node = AliasListNode_Alloc(list);
        memcpy(node->alias_name, convalias, alias_len + 1);
        Q_strncpyz(node->real_name, name, sizeof(node->real_name));
        node->stop_flag = 0;
        Alias_ListAddParms(node, parameters);
        Alias_HashInsert(list, node, hash);
        list->dirty = qtrue;
        list->num_in_list++;
        node->next      = list->data_list;
        list->data_list = node;
    } else if (strcmp(name, ptr->real_name)) {
        Com_DPrintf("Duplicate Aliases for %s in list %s.\n", alias, name);
    } else {
        Com_DPrintf("DUPLICATE ALIASES: %s and %s\n", ptr->alias_name, alias);
    }

    return qtrue;
}

static int Alias_ListCompareNodes(const void *a1, const void *a2)
{
    const AliasListNode_t *ptr1 = *(const AliasListNode_t **)a1;
    const AliasListNode_t *ptr2 = *(const AliasListNode_t **)a2;

    return strcmp(ptr1->alias_name, ptr2->alias_name);
}

void Alias_ListSort(AliasList_t *list)
{
    AliasListNode_t *ptr;
    int              num;
    int              i;

    if (!list || !list->dirty) {
        return;
    }

    num = list->num_in_list;
    if (num <= 0) {
        if (list->sorted_list) {
            Z_Free(list->sorted_list);
            list->sorted_list     = NULL;
            list->sorted_capacity = 0;
        }
        list->dirty = qfalse;
        return;
    }

    if (num > list->sorted_capacity) {
        if (list->sorted_list) {
            Z_Free(list->sorted_list);
        }
        list->sorted_list     = (AliasListNode_t **)Z_TagMalloc(num * (int)sizeof(AliasListNode_t *), TAG_TIKI);
        list->sorted_capacity = num;
    }

    for (i = 0, ptr = list->data_list; i < num && ptr != NULL; i++, ptr = ptr->next) {
        list->sorted_list[i] = ptr;
    }

    qsort(list->sorted_list, i, sizeof(AliasListNode_t *), Alias_ListCompareNodes);
    list->dirty = qfalse;
}

const char *Alias_ListFind(AliasList_t *list, const char *alias)
{
    AliasListNode_t *node = Alias_ListFindNode(list, alias);

    if (node) {
        return node->real_name;
    } else {
        return NULL;
    }
}

void Alias_ListUpdateDialog(AliasList_t *list, const char *alias)
{
    int   min_index;
    int   max_index;
    float total_weight;

    Alias_ListFindRandomRange(list, alias, &min_index, &max_index, &total_weight);
}

AliasListNode_t *Alias_ListFindNode(AliasList_t *list, const char *alias)
{
    char   convalias[MAX_ALIAS_NAME_LENGTH];
    int    index;
    int    l;
    int    r;
    int    diff;
    size_t length;
    int    __res;

    if (!list || !alias) {
        return NULL;
    }

    if (list->dirty) {
        Alias_ListSort(list);
    }

    if (list->num_in_list <= 0 || !list->sorted_list) {
        return NULL;
    }

    length = strlen(alias);
    if (length >= MAX_ALIAS_NAME_LENGTH) {
        return NULL;
    }

    for (index = 0; index < (int)length; index++) {
        convalias[index] = (char)tolower((unsigned char)alias[index]);
    }

    convalias[length] = 0;

    l = 0;
    r = list->num_in_list - 1;
    while (l <= r) {
        __res = (l + r) >> 1;
        diff  = strcmp(convalias, list->sorted_list[__res]->alias_name);

        if (diff == 0) {
            return list->sorted_list[__res];
        } else if (diff > 0) {
            l = __res + 1;
        } else {
            r = __res - 1;
        }
    }

    return NULL;
}

float randweight()
{
    return ((float)(rand() & 0x7fff)) / ((float)0x8000);
}

const char *Alias_ListFindRandom(AliasList_t *list, const char *alias, AliasListNode_t **ret)
{
    int   min_index;
    int   max_index;
    float total_weight;
    int   i;
    int   numfound;
    float weight;
    float num;

    if (!list || !alias || !*alias) {
        return NULL;
    }

    Alias_ListFindRandomRange(list, alias, &min_index, &max_index, &total_weight);

    if (min_index == -1 || max_index == -1) {
        return NULL;
    }

    num      = 0.0f;
    numfound = max_index - min_index + 1;
    weight   = randweight() * total_weight;

    for (i = 0; i < numfound; i++) {
        num += list->sorted_list[i + min_index]->weight;
        if (num > weight) {
            if (ret) {
                *ret = list->sorted_list[i + min_index];
            }

            return list->sorted_list[i + min_index]->real_name;
        }
    }

    return NULL;
}

void Alias_ListFindRandomRange(
    AliasList_t *list, const char *alias, int *min_index, int *max_index, float *total_weight
)
{
    char              convalias[MAX_ALIASLIST_NAME_LENGTH];
    int               index;
    int               l;
    int               r;
    int               diff;
    int               i;
    size_t            length;
    int               numfound;
    float             totalfoundweight = 0.0f;
    AliasListNode_t **ptr;

    *min_index = -1;
    *max_index = -1;

    if (!list || !alias || !*alias) {
        return;
    }

    if (list->dirty) {
        Alias_ListSort(list);
    }

    if (list->num_in_list <= 0 || !list->sorted_list) {
        return;
    }

    length = strlen(alias);

    if (length + 1 > MAX_ALIASLIST_NAME_LENGTH) {
        return;
    }

    for (i = 0; i < (int)length; i++) {
        convalias[i] = (char)tolower((unsigned char)alias[i]);
    }

    convalias[length] = 0;

    l = 0;
    r = list->num_in_list - 1;
    while (r >= l) {
        index = (l + r) >> 1;
        diff  = strncmp(convalias, list->sorted_list[index]->alias_name, length);

        if (diff == 0) {
            break;
        } else if (diff > 0) {
            l = index + 1;
        } else {
            r = index - 1;
        }
    }

    if (r < l) {
        return;
    }

    numfound         = 0;
    *min_index       = index;
    *max_index       = index;
    totalfoundweight = 0.f;

    ptr = &list->sorted_list[index];
    for (i = index + 1; i > 0; i--, ptr--) {
        if (strncmp(convalias, (*ptr)->alias_name, length)) {
            break;
        }

        if (numfound < ARRAY_LEN(foundlist) && (*ptr)->alias_name[length] != '_') {
            foundlist[numfound++] = *ptr;
            totalfoundweight += (*ptr)->weight;
            *min_index = i - 1;
        }
    }

    ptr = &list->sorted_list[index + 1];
    for (i = index + 1; i < list->num_in_list; i++, ptr++) {
        if (strncmp(convalias, (*ptr)->alias_name, length)) {
            break;
        }

        if (numfound < ARRAY_LEN(foundlist) && (*ptr)->alias_name[length] != '_') {
            foundlist[numfound++] = *ptr;
            totalfoundweight += (*ptr)->weight;
            *max_index = i;
        }
    }

    if (!numfound) {
        *min_index = -1;
        *max_index = -1;
        return;
    }

    *total_weight = totalfoundweight;
}

void Alias_ListDump(AliasList_t *list)
{
    AliasListNode_t *ptr;
    int              i;

    if (!list) {
        return;
    }

    if (list->dirty) {
        Alias_ListSort(list);
    }

    Com_DPrintf("Alias List: %s\n", list->name);
    Com_DPrintf("Alias Name / Weight / Real Name\n");

    for (i = 0; i < list->num_in_list; ++i) {
        ptr = list->sorted_list[i];
        Com_DPrintf("%32s %3.2f %s\n", ptr->alias_name, ptr->weight, ptr->real_name);
    }

    Com_DPrintf("%d total aliases\n", list->num_in_list);
}

const char *Alias_Find(const char *alias)
{
    if (!Aliases) {
        Aliases = AliasList_New("Global");
    }
    return Alias_ListFind(Aliases, alias);
}

qboolean Alias_Add(const char *alias, const char *name, const char *parameters)
{
    if (!Aliases) {
        Aliases = AliasList_New("Global");
    }
    return Alias_ListAdd(Aliases, alias, name, parameters);
}

qboolean Alias_Delete(const char *alias)
{
    return qtrue;
}

const char *Alias_FindRandom(const char *alias, AliasListNode_t **ret)
{
    if (!Aliases) {
        Aliases = AliasList_New("Global");
    }
    return Alias_ListFindRandom(Aliases, alias, ret);
}

void Alias_Dump()
{
    if (!Aliases) {
        Aliases = AliasList_New("Global");
    }
    Alias_ListDump(Aliases);
}

void Alias_Clear()
{
    if (!Aliases) {
        Aliases = AliasList_New("Global");
    }
    Alias_ListClear(Aliases);
}

AliasList_t *Alias_GetGlobalList()
{
    return Aliases;
}
