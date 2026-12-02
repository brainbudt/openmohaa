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

// lz77.h: LZ77 Compression Algorithm

#pragma once

#include <cstddef>

class cLZ77
{
#if !defined(USE_RUST_CORE) || defined(GAME_DLL)
    static unsigned int m_pDictionary[];

    unsigned char *ip;
    unsigned char *op;
    unsigned char *in_end;
    unsigned char *ip_end;
    unsigned char *ii;
    unsigned char *m_pos;
    unsigned int   m_off;
    unsigned int   m_len;
    unsigned int   dindex;
#endif

public:
    cLZ77();

    /**
     * @brief Compress a block of data using an LZ77 coder.
     * 
     * @param in Input (uncompressed) buffer.
     * @param in_len Number of input bytes.
     * @param out Output (compressed) buffer.
     * @param out_capacity Size of the output buffer.
     * @param out_len Output length.
     * @return 0 on success.
     */
    int Compress(unsigned char *in, size_t in_len, unsigned char *out, size_t out_capacity, size_t *out_len);

    /**
     * @brief Uncompress a block of data using an LZ77 decoder.
     * 
     * @param in Input (compressed) buffer.
     * @param in_len Number of input bytes.
     * @param out Output (uncompressed) buffer. Writes are bounded by out_capacity.
     * @param out_capacity Size of the output buffer.
     * @param out_len Output length.
     * @return 0 on success, a negative value on failure.
     */
    int Decompress(unsigned char *in, size_t in_len, unsigned char *out, size_t out_capacity, size_t *out_len);

#ifndef USE_RUST_CORE
    // The standalone C++ codec oracle also uses the original unbounded API.
    int Compress(unsigned char *in, size_t in_len, unsigned char *out, size_t *out_len)
    {
        return Compress(in, in_len, out, 0, out_len);
    }
#endif

#if !defined(USE_RUST_CORE) || defined(GAME_DLL)
private:
    unsigned int CompressData(unsigned char *in, size_t in_len, unsigned char *out, size_t *out_len);
#endif
};

extern cLZ77 g_lz77;
