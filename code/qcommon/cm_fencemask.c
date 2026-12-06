/*
===========================================================================
Copyright (C) 2008 Leszek Godlewski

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

#include "cm_local.h"
#include <limits.h>
#ifdef _WIN32
#include <process.h>
#else
#include <unistd.h>
#endif
#include "../client/client.h"

#define CM_FCM_CACHE_MAGIC         "OMFCM001"
#define CM_FCM_CACHE_MAGIC_LEN     8
#define CM_FCM_CACHE_VERSION       1u
#define CM_FCM_CACHE_FLAG_HAS_MASK 1u
#define CM_FCM_CACHE_HEADER_SIZE   32
#define CM_FCM_CACHE_MAX_DATA_SIZE (64u * 1024u * 1024u)
#define CM_FCM_CACHE_PATH_MAX      1024
#define CM_FCM_CACHE_STACK_BUF     4096

byte         cmf_dummy_trans_data;
cfencemask_t cmf_dummy_trans;

static cvar_t      *cm_assetCache = NULL;
static char         cm_lastCacheDir[CM_FCM_CACHE_PATH_MAX];
static unsigned int cm_tmpFileCounter = 0;
static uint32_t     cm_crc32Table[256];
static qboolean     cm_crc32Initialized = qfalse;

static void CM_InitCrc32Table(void)
{
    uint32_t i, j, c;

    if (cm_crc32Initialized) {
        return;
    }

    for (i = 0; i < 256u; i++) {
        c = i;
        for (j = 0; j < 8u; j++) {
            c = (c & 1u) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
        }
        cm_crc32Table[i] = c;
    }

    cm_crc32Initialized = qtrue;
}

static uint32_t CM_Crc32Update(uint32_t crc, const byte *data, size_t len)
{
    size_t i;

    CM_InitCrc32Table();
    for (i = 0; i < len; i++) {
        crc = cm_crc32Table[(crc ^ data[i]) & 0xFFu] ^ (crc >> 8);
    }
    return crc;
}

static void CM_WriteLE32(byte *dst, uint32_t v)
{
    dst[0] = (byte)(v & 0xFFu);
    dst[1] = (byte)((v >> 8) & 0xFFu);
    dst[2] = (byte)((v >> 16) & 0xFFu);
    dst[3] = (byte)((v >> 24) & 0xFFu);
}

static uint32_t CM_ReadLE32(const byte *src)
{
    return ((uint32_t)src[0]) | ((uint32_t)src[1] << 8) | ((uint32_t)src[2] << 16) | ((uint32_t)src[3] << 24);
}

static uint64_t CM_Fnv1aByte(uint64_t h, byte b)
{
    return (h ^ (uint64_t)b) * 1099511628211ULL;
}

static uint64_t CM_Fnv1aStr(uint64_t h, const char *s)
{
    if (!s) {
        return h;
    }
    while (*s) {
        h = CM_Fnv1aByte(h, (byte)*s++);
    }
    return h;
}

static uint64_t CM_Fnv1aCanonicalPath(uint64_t h, const char *s)
{
    if (!s) {
        return h;
    }
    while (*s) {
        unsigned char c = (unsigned char)*s++;
        if (c >= 'A' && c <= 'Z') {
            c = (unsigned char)(c - 'A' + 'a');
        } else if (c == '\\') {
            c = '/';
        }
        h = CM_Fnv1aByte(h, (byte)c);
    }
    return h;
}

static unsigned int CM_HashFenceMaskName(const char *s)
{
    uint32_t h = 2166136261u;
    while (*s) {
        h ^= (uint32_t)(byte)*s++;
        h *= 16777619u;
    }
    return (unsigned int)h;
}

uint64_t CM_ComputePakManifestHash(void)
{
    const char *manifestCvar = Cvar_VariableString("fs_pak_manifest_hash");
    const char *gamedir      = FS_Gamedir();
    uint64_t    h            = 14695981039346656037ULL;

    h = CM_Fnv1aStr(h, gamedir ? gamedir : "");
    h = CM_Fnv1aByte(h, 0xFF);
    if (manifestCvar && manifestCvar[0]) {
        h = CM_Fnv1aStr(h, manifestCvar);
    } else {
        const char *checksums = FS_LoadedPakChecksums();
        const char *names     = FS_LoadedPakNames();
        h                     = CM_Fnv1aStr(h, checksums ? checksums : "");
        h                     = CM_Fnv1aByte(h, 0xFF);
        h                     = CM_Fnv1aStr(h, names ? names : "");
    }
    return h;
}

static uint64_t CM_GetMapPakManifestHash(void)
{
    if (!cm.pakManifestHashValid) {
        cm.pakManifestHash      = CM_ComputePakManifestHash();
        cm.pakManifestHashValid = qtrue;
    }
    return cm.pakManifestHash;
}

void CM_ClearFenceMasks(void)
{
    cm.fencemasks = NULL;
    Com_Memset(cm.fencemaskHash, 0, sizeof(cm.fencemaskHash));
    cm.pakManifestHash      = 0;
    cm.pakManifestHashValid = qfalse;
}

static void CM_InsertFenceMask(cfencemask_t *pMask, unsigned int bucket)
{
    pMask->pNext             = cm.fencemasks;
    cm.fencemasks            = pMask;
    pMask->pHashNext         = cm.fencemaskHash[bucket];
    cm.fencemaskHash[bucket] = pMask;
}

static qboolean CM_AssetCacheEnabled(void)
{
    if (!cm_assetCache) {
        cm_assetCache = Cvar_Get("com_assetCache", "1", CVAR_ARCHIVE);
    }
    return cm_assetCache && cm_assetCache->integer != 0;
}

static qboolean CM_BuildFenceMaskCachePath(
    const char *szMaskName,
    char       *outPath,
    size_t      outPathSize,
    char       *outHomeDir,
    size_t      outHomeDirSize,
    char       *outFcmDir,
    size_t      outFcmDirSize
)
{
    const char *homeStatePath;
    char        homeDir[CM_FCM_CACHE_PATH_MAX];
    char        fcmDir[CM_FCM_CACHE_PATH_MAX];
    char        sanitized[65];
    size_t      homeLen;
    size_t      sanLen;
    uint64_t    manifestHash;
    uint64_t    keyHash;
    int         i, n;

    homeStatePath = Cvar_VariableString("fs_homestatepath");
    if (!homeStatePath || !homeStatePath[0]) {
        return qfalse;
    }

    homeLen = strlen(homeStatePath);
    if (homeLen >= sizeof(homeDir)) {
        return qfalse;
    }
    Com_Memcpy(homeDir, homeStatePath, homeLen + 1);
    while (homeLen > 1 && (homeDir[homeLen - 1] == '/' || homeDir[homeLen - 1] == '\\')) {
        if (homeLen == 3 && homeDir[1] == ':') {
            break;
        }
        homeDir[--homeLen] = '\0';
    }

    n = snprintf(fcmDir, sizeof(fcmDir), "%s%ccache%cv1%cfcm", homeDir, PATH_SEP, PATH_SEP, PATH_SEP);
    if (n < 0 || (size_t)n >= sizeof(fcmDir)) {
        return qfalse;
    }

    sanLen = 0;
    for (i = 0; szMaskName[i] && sanLen < sizeof(sanitized) - 1; i++) {
        unsigned char c = (unsigned char)szMaskName[i];
        if (c >= 'A' && c <= 'Z') {
            sanitized[sanLen++] = (char)(c - 'A' + 'a');
        } else if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-' || c == '_') {
            sanitized[sanLen++] = (char)c;
        } else {
            sanitized[sanLen++] = '_';
        }
    }
    if (sanLen == 0) {
        Q_strncpyz(sanitized, "mask", sizeof(sanitized));
    } else {
        sanitized[sanLen] = '\0';
    }

    manifestHash = CM_GetMapPakManifestHash();
    keyHash      = 14695981039346656037ULL;
    keyHash      = CM_Fnv1aStr(keyHash, CM_FCM_CACHE_MAGIC);
    keyHash      = CM_Fnv1aByte(keyHash, 0xFF);
    for (i = 0; i < 8; i++) {
        keyHash = CM_Fnv1aByte(keyHash, (byte)((manifestHash >> (i * 8)) & 0xFFu));
    }
    keyHash = CM_Fnv1aByte(keyHash, 0xFF);
    keyHash = CM_Fnv1aCanonicalPath(keyHash, szMaskName);

    n = snprintf(
        outPath,
        outPathSize,
        "%s%c%s_%016llx.fcm",
        fcmDir,
        PATH_SEP,
        sanitized,
        (unsigned long long)keyHash
    );
    if (n < 0 || (size_t)n >= outPathSize) {
        return qfalse;
    }
    outPath[outPathSize - 1] = '\0';

    if (outHomeDir && outHomeDirSize > 0) {
        if (homeLen >= outHomeDirSize) {
            return qfalse;
        }
        Com_Memcpy(outHomeDir, homeDir, homeLen + 1);
    }
    if (outFcmDir && outFcmDirSize > 0) {
        size_t fcmDirLen = strlen(fcmDir);
        if (fcmDirLen >= outFcmDirSize) {
            return qfalse;
        }
        Com_Memcpy(outFcmDir, fcmDir, fcmDirLen + 1);
    }

    return qtrue;
}

static qboolean CM_EnsureFenceMaskCacheDir(const char *homeDir, const char *fcmDir)
{
    char dirBuf[CM_FCM_CACHE_PATH_MAX];
    int  n;

    if (cm_lastCacheDir[0] && !strcmp(cm_lastCacheDir, fcmDir)) {
        return qtrue;
    }

    (void)Sys_Mkdir(homeDir);

    n = snprintf(dirBuf, sizeof(dirBuf), "%s%ccache", homeDir, PATH_SEP);
    if (n < 0 || (size_t)n >= sizeof(dirBuf) || !Sys_Mkdir(dirBuf)) {
        return qfalse;
    }

    n = snprintf(dirBuf, sizeof(dirBuf), "%s%ccache%cv1", homeDir, PATH_SEP, PATH_SEP);
    if (n < 0 || (size_t)n >= sizeof(dirBuf) || !Sys_Mkdir(dirBuf)) {
        return qfalse;
    }

    if (!Sys_Mkdir(fcmDir)) {
        return qfalse;
    }

    Q_strncpyz(cm_lastCacheDir, fcmDir, sizeof(cm_lastCacheDir));
    return qtrue;
}

static qboolean CM_LoadCachedFCM(const char *szName, cfencemask_t **pMask)
{
    char          cachePath[CM_FCM_CACHE_PATH_MAX];
    byte          hdr[CM_FCM_CACHE_HEADER_SIZE];
    byte          stackBuf[CM_FCM_CACHE_STACK_BUF];
    byte         *dataBuf;
    qboolean      heapAllocated;
    FILE         *f;
    uint32_t      version, flags, width, height, dataSize, storedCrc, expectedSize, crc;
    cfencemask_t *m;

    *pMask = NULL;

    if (!CM_BuildFenceMaskCachePath(szName, cachePath, sizeof(cachePath), NULL, 0, NULL, 0)) {
        return qfalse;
    }

    f = Sys_FOpen(cachePath, "rb");
    if (!f) {
        return qfalse;
    }

    if (fread(hdr, 1, sizeof(hdr), f) != sizeof(hdr)) {
        fclose(f);
        return qfalse;
    }

    if (memcmp(hdr, CM_FCM_CACHE_MAGIC, CM_FCM_CACHE_MAGIC_LEN) != 0) {
        fclose(f);
        return qfalse;
    }

    version   = CM_ReadLE32(hdr + 8);
    flags     = CM_ReadLE32(hdr + 12);
    width     = CM_ReadLE32(hdr + 16);
    height    = CM_ReadLE32(hdr + 20);
    dataSize  = CM_ReadLE32(hdr + 24);
    storedCrc = CM_ReadLE32(hdr + 28);

    if (version != CM_FCM_CACHE_VERSION || (flags & ~CM_FCM_CACHE_FLAG_HAS_MASK) != 0u) {
        fclose(f);
        return qfalse;
    }

    if ((flags & CM_FCM_CACHE_FLAG_HAS_MASK) == 0u) {
        if (width != 0u || height != 0u || dataSize != 0u || fgetc(f) != EOF) {
            fclose(f);
            return qfalse;
        }
        fclose(f);

        crc = CM_Crc32Update(0xFFFFFFFFu, hdr + 8, 20) ^ 0xFFFFFFFFu;
        if (crc != storedCrc) {
            return qfalse;
        }

        *pMask = NULL;
        return qtrue;
    }

    if (width == 0u || height == 0u || width > (uint32_t)INT_MAX || height > (uint32_t)INT_MAX ||
        width > (uint32_t)((INT_MAX - 7) / (int)height)) {
        fclose(f);
        return qfalse;
    }
    expectedSize = (width * height + 7u) >> 3;
    if (dataSize != expectedSize || dataSize == 0u || dataSize > CM_FCM_CACHE_MAX_DATA_SIZE) {
        fclose(f);
        return qfalse;
    }

    if (dataSize <= sizeof(stackBuf)) {
        dataBuf       = stackBuf;
        heapAllocated = qfalse;
    } else {
        dataBuf       = (byte *)Hunk_AllocateTempMemory((int)dataSize);
        heapAllocated = qtrue;
    }

    if (fread(dataBuf, 1, dataSize, f) != dataSize || fgetc(f) != EOF) {
        fclose(f);
        if (heapAllocated) {
            Hunk_FreeTempMemory(dataBuf);
        }
        return qfalse;
    }
    fclose(f);

    crc = CM_Crc32Update(0xFFFFFFFFu, hdr + 8, 20);
    crc = CM_Crc32Update(crc, dataBuf, dataSize) ^ 0xFFFFFFFFu;
    if (crc != storedCrc) {
        if (heapAllocated) {
            Hunk_FreeTempMemory(dataBuf);
        }
        return qfalse;
    }

    m      = (cfencemask_t *)Hunk_Alloc((int)(sizeof(cfencemask_t) + dataSize), h_dontcare);
    *pMask = m;
    Q_strncpyz(m->name, szName, sizeof(m->name));
    m->iWidth  = (int)width;
    m->iHeight = (int)height;
    m->pData   = (byte *)(m + 1);
    Com_Memcpy(m->pData, dataBuf, dataSize);

    if (heapAllocated) {
        Hunk_FreeTempMemory(dataBuf);
    }

    return qtrue;
}

static void CM_SaveCachedFCM(const char *szName, const cfencemask_t *pMask)
{
    char     cachePath[CM_FCM_CACHE_PATH_MAX];
    char     homeDir[CM_FCM_CACHE_PATH_MAX];
    char     fcmDir[CM_FCM_CACHE_PATH_MAX];
    char     tmpPath[CM_FCM_CACHE_PATH_MAX + 64];
    byte     hdr[CM_FCM_CACHE_HEADER_SIZE];
    FILE    *f;
    uint32_t flags, width, height, dataSize, crc;
    int      pid, n;
    qboolean ok;

    if (!CM_BuildFenceMaskCachePath(
            szName,
            cachePath,
            sizeof(cachePath),
            homeDir,
            sizeof(homeDir),
            fcmDir,
            sizeof(fcmDir)
        )) {
        return;
    }

    if (pMask) {
        if (!pMask->pData || pMask->iWidth <= 0 || pMask->iHeight <= 0 ||
            pMask->iWidth > (INT_MAX - 7) / pMask->iHeight) {
            return;
        }
        flags    = CM_FCM_CACHE_FLAG_HAS_MASK;
        width    = (uint32_t)pMask->iWidth;
        height   = (uint32_t)pMask->iHeight;
        dataSize = (width * height + 7u) >> 3;
        if (dataSize == 0u || dataSize > CM_FCM_CACHE_MAX_DATA_SIZE) {
            return;
        }
    } else {
        flags    = 0u;
        width    = 0u;
        height   = 0u;
        dataSize = 0u;
    }

    if (!CM_EnsureFenceMaskCacheDir(homeDir, fcmDir)) {
        return;
    }

#ifdef _WIN32
    pid = _getpid();
#else
    pid = (int)getpid();
#endif
    n = snprintf(tmpPath, sizeof(tmpPath), "%s.tmp.%d.%u", cachePath, pid, ++cm_tmpFileCounter);
    if (n < 0 || (size_t)n >= sizeof(tmpPath)) {
        return;
    }
    tmpPath[sizeof(tmpPath) - 1] = '\0';

    Com_Memcpy(hdr, CM_FCM_CACHE_MAGIC, CM_FCM_CACHE_MAGIC_LEN);
    CM_WriteLE32(hdr + 8, CM_FCM_CACHE_VERSION);
    CM_WriteLE32(hdr + 12, flags);
    CM_WriteLE32(hdr + 16, width);
    CM_WriteLE32(hdr + 20, height);
    CM_WriteLE32(hdr + 24, dataSize);

    crc = CM_Crc32Update(0xFFFFFFFFu, hdr + 8, 20);
    if (dataSize > 0u) {
        crc = CM_Crc32Update(crc, pMask->pData, dataSize);
    }
    crc ^= 0xFFFFFFFFu;
    CM_WriteLE32(hdr + 28, crc);

    f = Sys_FOpen(tmpPath, "wb");
    if (!f) {
        cm_lastCacheDir[0] = '\0';
        if (!CM_EnsureFenceMaskCacheDir(homeDir, fcmDir)) {
            return;
        }
        f = Sys_FOpen(tmpPath, "wb");
        if (!f) {
            return;
        }
    }

    ok = (fwrite(hdr, 1, sizeof(hdr), f) == sizeof(hdr));
    if (ok && dataSize > 0u) {
        ok = (fwrite(pMask->pData, 1, dataSize, f) == dataSize);
    }
    if (fclose(f) != 0) {
        ok = qfalse;
    }

    if (!ok) {
        remove(tmpPath);
        return;
    }

    if (rename(tmpPath, cachePath) != 0) {
#ifdef _WIN32
        remove(cachePath);
        if (rename(tmpPath, cachePath) != 0) {
            remove(tmpPath);
        }
#else
        remove(tmpPath);
#endif
    }
}

/*
====================
CM_LoadFTX
====================
*/
qboolean CM_LoadFTX(const char *name, byte **pic, int *width, int *height)
{
    long   length;
    int    numPixels;
    byte  *buffer;
    ftx_t  header;

    *pic   = NULL;
    length = FS_ReadFileEx(name, (void **)&buffer, qtrue);
    if (length < 0 || !buffer) {
        if (buffer) {
            FS_FreeFile(buffer);
        }
        return qtrue;
    }
    if (length < (long)sizeof(header)) {
        FS_FreeFile(buffer);
        return qfalse;
    }

    Com_Memcpy(&header, buffer, sizeof(header));
    header.has_alpha = LittleLong(header.has_alpha);
    header.height    = LittleLong(header.height);
    header.width     = LittleLong(header.width);

    if (!header.has_alpha) {
        FS_FreeFile(buffer);
        return qfalse;
    }

    if (header.width <= 0 || header.height <= 0 || header.width > INT_MAX / 4 / header.height ||
        header.width > (length - (long)sizeof(header)) / 4 / header.height) {
        FS_FreeFile(buffer);
        return qfalse;
    }
    // Load the FTX data
    numPixels = header.width * header.height;
    *height   = header.height;
    *width    = header.width;
    *pic      = Hunk_AllocateTempMemory(numPixels * 4);

    Com_Memcpy(*pic, buffer + sizeof(header), numPixels * 4);
    FS_FreeFile(buffer);

    return qtrue;
}

/*
====================
CM_LoadTGA
====================
*/
qboolean CM_LoadTGA(const char *name, byte **pic, int *width, int *height)
{
    int         columns, rows, numPixels;
    byte       *pixbuf;
    int         row, column;
    byte       *buf_p;
    byte       *buffer;
    int         length;
    TargaHeader targa_header;
    byte       *targa_rgba;

    *pic = NULL;

    //
    // load the file
    //
    length = FS_ReadFile(name, (void **)&buffer);
    if (!buffer) {
        return qfalse;
    }

    if (length < 18) {
        FS_FreeFile(buffer);
        return qfalse;
    }
    buf_p = buffer;

    targa_header.id_length     = *buf_p++;
    targa_header.colormap_type = *buf_p++;
    targa_header.image_type    = *buf_p++;

    targa_header.colormap_index = LittleShort(*((short *)buf_p));
    buf_p += 2;
    targa_header.colormap_length = LittleShort(*((short *)buf_p));
    buf_p += 2;
    targa_header.colormap_size = *buf_p++;
    targa_header.x_origin      = LittleShort(*((short *)buf_p));
    buf_p += 2;
    targa_header.y_origin = LittleShort(*((short *)buf_p));
    buf_p += 2;
    targa_header.width = LittleShort(*((short *)buf_p));
    buf_p += 2;
    targa_header.height = LittleShort(*((short *)buf_p));
    buf_p += 2;
    targa_header.pixel_size = *buf_p++;
    targa_header.attributes = *buf_p++;

    if (targa_header.image_type != 2 && targa_header.image_type != 10 && targa_header.image_type != 3) {
        Com_Error(ERR_DROP, "LoadTGA: Only type 2 (RGB), 3 (gray), and 10 (RGB) TGA images supported\n");
    }

    if (targa_header.colormap_type != 0) {
        Com_Error(ERR_DROP, "LoadTGA: colormaps not supported\n");
    }

    if (targa_header.pixel_size != 32) {
        if (targa_header.pixel_size != 24 && targa_header.image_type != 3) {
            Com_Error(ERR_DROP, "LoadTGA: Only 32 or 24 bit images supported (no colormaps)\n");
        }

        FS_FreeFile(buffer);
        return qfalse;
    }
    columns   = targa_header.width;
    rows      = targa_header.height;
    if (columns <= 0 || rows <= 0 || columns > INT_MAX / 4 / rows) {
        FS_FreeFile(buffer);
        return qfalse;
    }
    numPixels = columns * rows;

    if (width) {
        *width = columns;
    }
    if (height) {
        *height = rows;
    }

    targa_rgba = Hunk_AllocateTempMemory(numPixels * 4);
    *pic       = targa_rgba;

    if (targa_header.id_length != 0) {
        buf_p += targa_header.id_length; // skip TARGA image comment
    }

    if (targa_header.image_type == 2 || targa_header.image_type == 3) { // Uncompressed, RGB images
        for (row = rows - 1; row >= 0; row--) {
            pixbuf = targa_rgba + row * columns * 4;
            for (column = 0; column < columns; column++) {
                unsigned char red, green, blue, alphabyte;
                switch (targa_header.pixel_size) {
                case 24:

                    blue      = *buf_p++;
                    green     = *buf_p++;
                    red       = *buf_p++;
                    *pixbuf++ = red;
                    *pixbuf++ = green;
                    *pixbuf++ = blue;
                    *pixbuf++ = 255;
                    break;
                case 32:
                    blue      = *buf_p++;
                    green     = *buf_p++;
                    red       = *buf_p++;
                    alphabyte = *buf_p++;
                    *pixbuf++ = red;
                    *pixbuf++ = green;
                    *pixbuf++ = blue;
                    *pixbuf++ = alphabyte;
                    break;
                }
            }
        }
    } else if (targa_header.image_type == 10) { // Runlength encoded RGB images
        unsigned char red, green, blue, alphabyte, packetHeader, packetSize, j;
        for (row = rows - 1; row >= 0; row--) {
            pixbuf = targa_rgba + row * columns * 4;
            for (column = 0; column < columns;) {
                packetHeader = *buf_p++;
                packetSize   = 1 + (packetHeader & 0x7f);
                if (packetHeader & 0x80) { // run-length packet
                    switch (targa_header.pixel_size) {
                    case 24:
                        blue      = *buf_p++;
                        green     = *buf_p++;
                        red       = *buf_p++;
                        alphabyte = 255;
                        break;
                    case 32:
                        blue      = *buf_p++;
                        green     = *buf_p++;
                        red       = *buf_p++;
                        alphabyte = *buf_p++;
                        break;
                    }

                    for (j = 0; j < packetSize; j++) {
                        *pixbuf++ = red;
                        *pixbuf++ = green;
                        *pixbuf++ = blue;
                        *pixbuf++ = alphabyte;
                        column++;
                        if (column == columns) { // run spans across rows
                            column = 0;
                            if (row > 0) {
                                row--;
                            } else {
                                goto breakOut;
                            }
                            pixbuf = targa_rgba + row * columns * 4;
                        }
                    }
                } else { // non run-length packet
                    for (j = 0; j < packetSize; j++) {
                        switch (targa_header.pixel_size) {
                        case 24:
                            blue      = *buf_p++;
                            green     = *buf_p++;
                            red       = *buf_p++;
                            *pixbuf++ = red;
                            *pixbuf++ = green;
                            *pixbuf++ = blue;
                            *pixbuf++ = 255;
                            break;
                        case 32:
                            blue      = *buf_p++;
                            green     = *buf_p++;
                            red       = *buf_p++;
                            alphabyte = *buf_p++;
                            *pixbuf++ = red;
                            *pixbuf++ = green;
                            *pixbuf++ = blue;
                            *pixbuf++ = alphabyte;
                            break;
                        }
                        column++;
                        if (column == columns) { // pixel packet run spans across rows
                            column = 0;
                            if (row > 0) {
                                row--;
                            } else {
                                goto breakOut;
                            }
                            pixbuf = targa_rgba + row * columns * 4;
                        }
                    }
                }
            }
        breakOut:;
        }
    }

    FS_FreeFile(buffer);
    return qtrue;
}

/*
====================
CM_LoadFCM
====================
*/
qboolean CM_LoadFCM(const char *szName, cfencemask_t **pMask)
{
    unsigned int  version;
    long          length;
    int           iDataSize;
    byte         *buffer;
    fcm_t         header;
    cfencemask_t *m;
    char          tempName[256];

    *pMask = NULL;

    COM_StripExtension(szName, tempName, sizeof(tempName));
    Q_strcat(tempName, sizeof(tempName), ".fcm");

    length = FS_ReadFileEx(tempName, (void **)&buffer, qtrue);
    if (length <= 0 || !buffer) {
        if (buffer) {
            FS_FreeFile(buffer);
        }
        return qfalse;
    }

    if (length < (long)(sizeof(version) + sizeof(header))) {
        FS_FreeFile(buffer);
        return qfalse;
    }
    Com_Memcpy(&version, buffer, sizeof(unsigned int));

    if (LittleLong(version) != FENCEMASK_VERSION) {
        FS_FreeFile(buffer);
        Com_Printf("CM_LoadFCM: %s is not correct version, skipping\n", tempName);
        return qfalse;
    }

    Com_Memcpy(&header, buffer + sizeof(unsigned int), sizeof(fcm_t));

    header.iWidth  = LittleLong(header.iWidth);
    header.iHeight = LittleLong(header.iHeight);

    if (header.iWidth <= 0 || header.iHeight <= 0 || header.iWidth > (INT_MAX - 7) / header.iHeight) {
        FS_FreeFile(buffer);
        return qfalse;
    }
    iDataSize = (header.iWidth * header.iHeight + 7) >> 3;

    if ((long)iDataSize != (length - (long)sizeof(fcm_t) - (long)sizeof(unsigned int))) {
        FS_FreeFile(buffer);
        Com_Printf("CM_LoadFCM: size mismatch in %s, skipping\n", tempName);
        return qfalse;
    }

    m      = (cfencemask_t *)Hunk_Alloc(sizeof(cfencemask_t) + iDataSize, h_dontcare);
    *pMask = m;
    Q_strncpyz(m->name, szName, sizeof(m->name));
    m->iWidth  = header.iWidth;
    m->iHeight = header.iHeight;
    m->pData   = (byte *)(m + 1);
    Com_Memcpy(m->pData, buffer + sizeof(unsigned int) + sizeof(fcm_t), iDataSize);
    FS_FreeFile(buffer);

    Com_sprintf(tempName, sizeof(tempName), "f%s", szName);
    UI_LoadResource(tempName);

    return qtrue;
}

/*
====================
CM_SaveFCM
====================
*/
void CM_SaveFCM(const char *szName, cfencemask_t **pMask)
{
    fileHandle_t h;
    unsigned int version;
    byte        *pData;
    int          i, j;
    int          iMaskPos;
    char         endline, solid, clear;
    char         tempName[256];

    COM_StripExtension(szName, tempName, sizeof(tempName));
    strcat(tempName, ".fcm");
    h = FS_FOpenFileWrite_HomeData(tempName);

    if (!h) {
        return;
    }

    version = FENCEMASK_VERSION;
    FS_Write(&version, sizeof(unsigned int), h);
    FS_Write(&(*pMask)->iWidth, sizeof(int), h);
    FS_Write(&(*pMask)->iHeight, sizeof(int), h);

    iMaskPos = (*pMask)->iHeight * (*pMask)->iWidth + 7;
    if (iMaskPos < 0) {
        iMaskPos = (*pMask)->iHeight * (*pMask)->iWidth + 7 * 2;
    }
    FS_Write((*pMask)->pData, iMaskPos >> 3, h);
    FS_FCloseFile(h);

    // save debug info
    if (developer->integer && cm_FCMdebug->integer) {
        endline = '\n';
        solid   = 'X';
        clear   = '.';

        Q_strcat(tempName, sizeof(tempName), ".txt");
        h = FS_FOpenFileWrite_HomeData(tempName);
        if (!h) {
            return;
        }

        pData = (*pMask)->pData;
        for (i = 0; i < (*pMask)->iHeight; i++) {
            for (j = 0; j < (*pMask)->iWidth; j++) {
                int b1, b2;

                b1 = (j + (*pMask)->iWidth * i) & 7;
                b2 = pData[(j + (*pMask)->iWidth * i) >> 3];

                if (b2 & (1 << b1)) {
                    FS_Write(&solid, 1, h);
                } else {
                    FS_Write(&clear, 1, h);
                }
            }

            FS_Write(&endline, 1, h);
        }

        FS_FCloseFile(h);
    }
}

/*
====================
CM_GenerateDummyFenceMask
====================
*/
cfencemask_t *CM_GenerateDummyFenceMask(const char *szName, qboolean bOpaque)
{
    cfencemask_t *pMask;

    pMask          = Hunk_Alloc(sizeof(cfencemask_t) + sizeof(byte), h_dontcare);
    Q_strncpyz(pMask->name, szName, sizeof(pMask->name));
    pMask->iWidth  = 2;
    pMask->iHeight = 2;
    pMask->pData   = (byte *)((char *)pMask + sizeof(cfencemask_t));

    if (bOpaque) {
        *(byte *)pMask->pData = -1;
    } else {
        *(byte *)pMask->pData = 0;
    }

    return pMask;
}

/*
====================
CM_GenerateFenceMask
====================
*/
qboolean CM_GenerateFenceMask(const char *szName, cfencemask_t **pMask)
{
    int      i;
    int      iImageWidth;
    int      iImageHeight;
    int      iImageSize;
    int      iMaskSize;
    int      iWidth;
    int      iHeight;
    byte    *pImage;
    byte    *pCurrImage;
    byte    *pCurrMask;
    qboolean bHasTrans  = qfalse;
    qboolean bHasOpaque = qfalse;
    char     tempName[256];

    *pMask = NULL;

    COM_StripExtension(szName, tempName, sizeof(tempName));
    strcat(tempName, ".ftx");

    if (!CM_LoadFTX(tempName, &pImage, &iImageWidth, &iImageHeight)) {
        return qfalse;
    }

    if (!pImage) {
        if (!CM_LoadTGA(szName, &pImage, &iImageWidth, &iImageHeight)) {
            return qfalse;
        }

        if (!pImage) {
            return qfalse;
        }
    }

    iWidth     = iImageWidth;
    iHeight    = iImageHeight;
    iImageSize = iImageWidth * iImageHeight;
    iMaskSize  = iImageSize + 7;
    if (iMaskSize < 0) {
        iMaskSize = iImageSize + 7 * 2;
    }

    pCurrImage = pImage + 3;

    for (i = 0; i < iImageSize; i++, pCurrImage += sizeof(unsigned int)) {
        if (*pCurrImage >= 128) {
            // Treat pixels with > 128 alpha value as opaque
            bHasOpaque = qtrue;
        } else {
            bHasTrans = qtrue;
        }

        if (bHasOpaque && bHasTrans) {
            break;
        }
    }

    // load the mask if it has transparence and is opaque
    if (bHasOpaque && bHasTrans) {
        *pMask = Hunk_Alloc((iMaskSize >> 3) + sizeof(cfencemask_t), h_dontcare);
        Q_strncpyz((*pMask)->name, szName, sizeof((*pMask)->name));
        (*pMask)->iWidth  = iWidth;
        (*pMask)->iHeight = iHeight;
        (*pMask)->pData   = (byte *)((byte *)*pMask + sizeof(**pMask));

        pCurrMask  = (*pMask)->pData;
        pCurrImage = pImage + 3;
        for (i = 0; i < iImageSize; i++, pCurrImage += sizeof(unsigned int)) {
            if (*pCurrImage >= 128) {
                pCurrMask[i >> 3] |= 1 << (i & 7);
            }
        }
    } else {
        *pMask = CM_GenerateDummyFenceMask(szName, bHasOpaque);
    }

    Hunk_FreeTempMemory(pImage);
    return qtrue;
}

/*
====================
CM_CheckFCMFileRefresh
====================
*/
qboolean CM_CheckFCMFileRefresh(const char *szFile)
{
    char tempName[256];

    COM_StripExtension(szFile, tempName, sizeof(tempName));
    strcat(tempName, ".fcm");
    return FS_FileNewer(szFile, tempName) > 0;
}

/*
====================
CM_GetFenceMask
====================
*/
cfencemask_t *CM_GetFenceMask(const char *szMaskName)
{
    qboolean      save;
    qboolean      useDiskCache;
    cfencemask_t *pMask;
    unsigned int  bucket;

    if (!szMaskName || !*szMaskName) {
        return NULL;
    }

    if (!strcmp(szMaskName, "nomask")) {
        return NULL;
    }

    if (!strcmp(szMaskName, "ignore")) {
        return &cmf_dummy_trans;
    }

    bucket = CM_HashFenceMaskName(szMaskName) & (CM_FENCEMASK_HASH_SIZE - 1);
    for (pMask = cm.fencemaskHash[bucket]; pMask != NULL; pMask = pMask->pHashNext) {
        if (!strcmp(szMaskName, pMask->name)) {
            if (pMask->pData) {
                return pMask;
            } else {
                return NULL;
            }
        }
    }

    save = qfalse;

    if (developer && developer->integer) {
        if (cm_FCMcacheall && cm_FCMcacheall->integer) {
            save = qtrue;
        } else {
            if (CM_CheckFCMFileRefresh(szMaskName)) {
                save = qtrue;
            }
        }
    }

    useDiskCache = CM_AssetCacheEnabled();

    pMask = NULL;
    if (!save && CM_LoadFCM(szMaskName, &pMask)) {
        CM_InsertFenceMask(pMask, bucket);
        return pMask;
    }

    if (!save && useDiskCache && CM_LoadCachedFCM(szMaskName, &pMask)) {
        if (!pMask) {
            pMask = (cfencemask_t *)Hunk_Alloc(sizeof(cfencemask_t), h_dontcare);
            Q_strncpyz(pMask->name, szMaskName, sizeof(pMask->name));
            pMask->pData = NULL;
            CM_InsertFenceMask(pMask, bucket);
            return NULL;
        }
        CM_InsertFenceMask(pMask, bucket);
        return pMask;
    }

    if (!CM_GenerateFenceMask(szMaskName, &pMask)) {
        if (useDiskCache) {
            CM_SaveCachedFCM(szMaskName, NULL);
        }
        pMask = (cfencemask_t *)Hunk_Alloc(sizeof(cfencemask_t), h_dontcare);
        Q_strncpyz(pMask->name, szMaskName, sizeof(pMask->name));
        pMask->pData = NULL;
        CM_InsertFenceMask(pMask, bucket);
        return NULL;
    }

    if (useDiskCache) {
        CM_SaveCachedFCM(szMaskName, pMask);
    }

    if (save) {
        CM_SaveFCM(szMaskName, &pMask);
    }

    CM_InsertFenceMask(pMask, bucket);
    return pMask;
}

/*
====================
CM_TraceThroughFence
====================
*/
qboolean CM_TraceThroughFence(traceWork_t *tw, cbrush_t *brush, cbrushside_t *side, float fTraceFraction)
{
    int           i;
    int           iMaskPos;
    float         fS;
    float         fT;
    float        *vNorm;
    vec3_t        vPos;
    cfencemask_t *pMask;

    pMask = cm.shaders[side->shaderNum].mask;
    if (!pMask) {
        return qtrue;
    }

    if (pMask == &cmf_dummy_trans) {
        return qfalse;
    }

    if (!side->pEq) {
        return qtrue;
    }

    for (i = 0; i < 3; i++) {
        vNorm   = side->plane->normal;
        vPos[i] = tw->start[i] + fTraceFraction * (tw->end[i] - tw->start[i]) - SURFACE_CLIP_EPSILON * vNorm[i];
    }

    fS = DotProduct(vPos, side->pEq->fSeq) + side->pEq->fSeq[3];
    fS = fS - floor(fS);
    fT = DotProduct(vPos, side->pEq->fTeq) + side->pEq->fTeq[3];
    fT = fT - floor(fT);

    if (cm_FCMdebug->integer) {
        Com_Printf(
            "Trace ST coords: (%.2f %.2f) or (%i %i)\n",
            fS,
            fT,
            (int)((float)pMask->iWidth * fS),
            (int)((float)pMask->iHeight * fT)
        );
    }

    iMaskPos = (int)((float)pMask->iWidth * fS) + pMask->iWidth * (int)((float)pMask->iHeight * fT);
    return (1 << (iMaskPos & 7)) & pMask->pData[iMaskPos >> 3];
}
