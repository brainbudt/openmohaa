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
 * @file navigation_bsp_lump.cpp
 * @brief Provide functions for loading lumps from BSP.
 * 
 */

#include "g_local.h"
#include "navigation_bsp_lump.h"
#include "../script/scriptexception.h"

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <vector>

namespace {

struct BspMemoryBuffer {
    const bspMap_c *owner;
    byte           *data;
    int             length;
};

static std::vector<BspMemoryBuffer> s_bspMemoryBuffers;

static const BspMemoryBuffer *FindBspMemoryBuffer(const bspMap_c *owner)
{
    for (size_t i = s_bspMemoryBuffers.size(); i > 0; i--) {
        if (s_bspMemoryBuffers[i - 1].owner == owner) {
            return &s_bspMemoryBuffers[i - 1];
        }
    }
    return NULL;
}

static bool IsBorrowedLumpBuffer(const void *ptr)
{
    if (!ptr || s_bspMemoryBuffers.empty()) {
        return false;
    }

    const uintptr_t addr = reinterpret_cast<uintptr_t>(ptr);
    for (size_t i = 0; i < s_bspMemoryBuffers.size(); i++) {
        const uintptr_t begin = reinterpret_cast<uintptr_t>(s_bspMemoryBuffers[i].data);
        const uintptr_t end   = begin + static_cast<uintptr_t>(s_bspMemoryBuffers[i].length);
        if (addr >= begin && addr < end) {
            return true;
        }
    }
    return false;
}

} // namespace

/*
============
gameLump_c::gameLump_c
============
*/
gameLump_c::gameLump_c(gameLump_c&& other) noexcept
    : buffer(other.buffer)
    , length(other.length)
{
    other.buffer = NULL;
    other.length = 0;
}

/*
============
gameLump_c::operator=
============
*/
gameLump_c& gameLump_c::operator=(gameLump_c&& other) noexcept
{
    if (this != &other) {
        FreeLump();

        buffer       = other.buffer;
        length       = other.length;
        other.buffer = NULL;
        other.length = 0;
    }

    return *this;
}

/*
============
gameLump_c::~gameLump_c
============
*/
gameLump_c::~gameLump_c()
{
    FreeLump();
}

/*
============
gameLump_c::LoadLump
============
*/
gameLump_c gameLump_c::LoadLump(fileHandle_t handle, const lump_t& lump)
{
    if (lump.filelen) {
        void *buffer = gi.Malloc(lump.filelen);

        if (gi.FS_Seek(handle, lump.fileofs, FS_SEEK_SET) < 0) {
            gi.Free(buffer);
            throw ScriptException("CM_LoadLump: Error seeking to lump.");
        }

        gi.FS_Read(buffer, lump.filelen, handle);

        return gameLump_c(buffer, lump.filelen);
    }

    return gameLump_c();
}

/*
============
gameLump_c::FreeLump
============
*/
void gameLump_c::FreeLump()
{
    if (buffer) {
        if (!IsBorrowedLumpBuffer(buffer)) {
            gi.Free(buffer);
        }
        buffer = NULL;
        length = 0;
    }
}

bspMap_c::bspMap_c()
    : mapname(NULL)
    , h(0)
    , length(0)
{
    memset(&header, 0, sizeof(header));
}

bspMap_c::bspMap_c(const char *inMapName, fileHandle_t inHandle, int inLength)
    : mapname(inMapName)
    , h(inHandle)
    , length(inLength)
{
    memset(&header, 0, sizeof(header));

    if (!h && inMapName && inMapName[0]) {
        void      *fileBuf = NULL;
        const long fileLen = gi.FS_ReadFile(inMapName, &fileBuf, qtrue);

        if (fileLen <= 0 || !fileBuf) {
            if (fileBuf) {
                gi.FS_FreeFile(fileBuf);
            }
            length = 0;
            return;
        }

        if (fileLen < static_cast<long>(sizeof(dheader_t))) {
            gi.FS_FreeFile(fileBuf);
            length = 0;
            throw ScriptException("NavigationBSP: truncated BSP header in %s", inMapName);
        }

        length = static_cast<int>(fileLen);
        memcpy(&header, fileBuf, sizeof(dheader_t));

        for (size_t i = 0; i < sizeof(dheader_t) / 4; i++) {
            ((int *)&header)[i] = LittleLong(((int *)&header)[i]);
        }

        s_bspMemoryBuffers.push_back({this, static_cast<byte *>(fileBuf), length});
    }
}

bspMap_c::~bspMap_c()
{
    for (size_t i = s_bspMemoryBuffers.size(); i > 0; i--) {
        if (s_bspMemoryBuffers[i - 1].owner == this) {
            byte *data = s_bspMemoryBuffers[i - 1].data;
            s_bspMemoryBuffers.erase(s_bspMemoryBuffers.begin() + static_cast<ptrdiff_t>(i - 1));
            gi.FS_FreeFile(data);
            break;
        }
    }

    if (h) {
        gi.FS_FCloseFile(h);
        h = 0;
    }
}

/*
============
bspMap_c::LoadLump
============
*/
gameLump_c bspMap_c::LoadLump(int index)
{
    const lump_t& lump = *Q_GetLumpByVersion(&header, index);

    if (const BspMemoryBuffer *mem = FindBspMemoryBuffer(this)) {
        if (!lump.filelen) {
            return gameLump_c();
        }

        if (lump.filelen < 0 || lump.fileofs < 0
            || static_cast<uint64_t>(lump.fileofs) + static_cast<uint64_t>(lump.filelen)
                > static_cast<uint64_t>(mem->length)) {
            throw ScriptException("CM_LoadLump: Lump out of bounds.");
        }

        return gameLump_c(mem->data + lump.fileofs, lump.filelen);
    }

    if (lump.filelen) {
        void *buffer = gi.Malloc(lump.filelen);

        if (gi.FS_Seek(h, lump.fileofs, FS_SEEK_SET) < 0) {
            gi.Free(buffer);
            throw ScriptException("CM_LoadLump: Error seeking to lump.");
        }

        gi.FS_Read(buffer, lump.filelen, h);

        return gameLump_c(buffer, lump.filelen);
    }

    return gameLump_c();
}
