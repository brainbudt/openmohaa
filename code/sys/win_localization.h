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

// localization.h : Localization for different languages
// TODO

#pragma once

#include "q_shared.h"
#include "qcommon.h"
#include "../qcommon/localization.h"

#ifdef __cplusplus
#    include <cstddef>
#    include <cstdint>
#    include <string>
#    include <unordered_set>
#    include <vector>

struct LocBinHeader;
struct LocExactEntry;
struct LocHashSlot;
struct LocTemplateEntry;
struct LocTmplBucket;

class cLocalization
{
    const LocBinHeader     *m_header         = nullptr;
    const LocExactEntry    *m_exactEntries   = nullptr;
    const LocHashSlot      *m_hashSlots      = nullptr;
    const uint32_t         *m_wsExactIndices = nullptr;
    const LocTemplateEntry *m_templates      = nullptr;
    const LocTmplBucket    *m_prefixBuckets  = nullptr;
    const LocTmplBucket    *m_suffixBuckets  = nullptr;
    const uint32_t         *m_tmplIndexList  = nullptr;
    const char             *m_stringPool     = nullptr;

    uint32_t m_exactCount       = 0;
    size_t   m_hashMask         = 0;
    uint32_t m_wsExactCount     = 0;
    uint64_t m_wsExactLenMask   = 0;
    uint32_t m_templateCount    = 0;
    size_t   m_prefixBucketMask = 0;
    size_t   m_suffixBucketMask = 0;
    uint32_t m_unindexedStart   = 0;
    uint32_t m_unindexedCount   = 0;

    void                *m_mmapPtr  = nullptr;
    size_t               m_mmapSize = 0;
    std::vector<uint8_t> m_ownedBlob;

    std::unordered_set<std::string> m_missing;

public:
    cLocalization();
    ~cLocalization();

    cLocalization(const cLocalization &)            = delete;
    cLocalization &operator=(const cLocalization &) = delete;

    const char *ConvertString(const char *var);

private:
    void BindBlob(const uint8_t *data);
    bool TryLoadFromDiskCache(const std::vector<std::string> &cacheDirs, uint64_t sourceHash);
    bool TryLoadCacheFile(const std::string &path, uint64_t expectedHash);
    void UnmapBlob();

    const char *TryMatchSingleTemplate(
        const LocTemplateEntry &t,
        const char             *pVar,
        size_t                  o,
        const char             *var,
        size_t                  l,
        const char             *pRef,
        size_t                  m,
        size_t                  n,
        char                   *buf
    ) const;

    const char *MatchTemplates(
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
    ) const;
};
#endif
