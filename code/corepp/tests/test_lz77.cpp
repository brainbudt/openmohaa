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

#include "../lz77.h"

#include <algorithm>
#include <cstdint>
#include <iostream>
#include <vector>

using Buffer = std::vector<unsigned char>;

static bool round_trip(const Buffer& expected)
{
    Buffer input = expected; // The legacy encoder takes a mutable pointer.
    cLZ77 codec;
    Buffer encoded(input.size() * 2 + 64);
    size_t written = 0;
    if (codec.Compress(input.data(), input.size(), encoded.data(), encoded.size(), &written)
        || written == 0 || written > encoded.size()) {
        return false;
    }
    encoded.resize(written);

    Buffer decoded(input.size());
    if (codec.Decompress(encoded.data(), encoded.size(), decoded.data(), decoded.size(), &written)
        || written != input.size() || decoded != expected) {
        return false;
    }

    // Keep a guard after the advertised capacity to detect writes on error.
    static constexpr unsigned char guard = 0xa5;
    Buffer scratch(std::max(encoded.size(), input.size()) + 16, guard);
#ifdef USE_RUST_CORE
    // The legacy encoder still requires a worst-case-sized destination.
    const size_t capacity = 4;
    if (!codec.Compress(input.data(), input.size(), scratch.data(), capacity, &written)
        || written != 0 || !std::all_of(scratch.begin() + capacity, scratch.end(),
                                        [](unsigned char b) { return b == guard; })) {
        return false;
    }

    std::fill(scratch.begin(), scratch.end(), guard);
#endif
    if (!codec.Decompress(encoded.data(), encoded.size(), scratch.data(), input.size() - 1, &written)
        || written != 0 || !std::all_of(scratch.begin() + input.size() - 1, scratch.end(),
                                        [](unsigned char b) { return b == guard; })) {
        return false;
    }
    return true;
}

int main()
{
    const unsigned char record[] = {0x00, 0x2a, 0x00, 0xff, 0xfe, 0x10, 0x10, 0x80, 0x02};
    Buffer repetitive(256 * 1024);
    Buffer random(repetitive.size());
    uint32_t state = 0x12345678u;
    for (size_t i = 0; i < repetitive.size(); ++i) {
        repetitive[i] = record[i % sizeof(record)];
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        random[i] = static_cast<unsigned char>(state);
    }
    if (!round_trip(repetitive) || !round_trip(random)) {
        std::cerr << "LZ77 round-trip or output capacity check failed\n";
        return 1;
    }
    return 0;
}
