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

// lz77.cpp: LZ77 Compression Algorithm

#include "lz77.h"
#include "../qcommon/q_shared.h"

#include <cstdint>
#include <cstdio>
#include <cstring>

#if defined(USE_RUST_CORE) && !defined(GAME_DLL)
#    include "mohaa_rust.h"
#    include <mutex>
#    ifdef APP_MODULE
#        include "../sys/sys_loadlib.h"
#    endif
#endif

cLZ77 g_lz77;

cLZ77::cLZ77() {}

#if defined(USE_RUST_CORE) && !defined(GAME_DLL)
namespace {
struct RustLzOwner {
    mohaa_lz_t *ptr = nullptr;
    ~RustLzOwner() {
        if (ptr) {
            mohaa_lz_free(ptr);
            ptr = nullptr;
        }
    }
};
} // namespace

int cLZ77::Compress(unsigned char *in, size_t in_len, unsigned char *out, size_t out_capacity, size_t *out_len)
{
    static std::mutex mutex;
    static RustLzOwner encoder;
    const std::lock_guard<std::mutex> lock(mutex);

    *out_len = 0;
    if (!encoder.ptr) {
        const auto status = mohaa_lz_create(&encoder.ptr);
        if (status != MOHAA_OK) {
            return status;
        }
    }
    return mohaa_lz_compress(encoder.ptr, in, in_len, out, out_capacity, out_len);
}

int cLZ77::Decompress(unsigned char *in, size_t in_len, unsigned char *out, size_t out_capacity, size_t *out_len)
{
    *out_len = 0;
    return mohaa_lz_decompress(in, in_len, out, out_capacity, out_len);
}

#ifdef APP_MODULE
using LzCodec = int (*)(unsigned char *, size_t, unsigned char *, size_t, size_t *);

extern "C" void Sys_BindRustLz(void *module)
{
    using BindCodec = void (*)(LzCodec, LzCodec);
    const auto bind = reinterpret_cast<BindCodec>(Sys_LoadFunction(module, "G_BindRustLz"));
    if (bind) {
        bind(
            [](unsigned char *in, size_t len, unsigned char *out, size_t capacity, size_t *written) {
                return g_lz77.Compress(in, len, out, capacity, written);
            },
            [](unsigned char *in, size_t len, unsigned char *out, size_t capacity, size_t *written) {
                return g_lz77.Decompress(in, len, out, capacity, written);
            }
        );
    }
}
#endif
#else
#ifdef USE_RUST_CORE
// Rust's thread-local storage would pin game.dylib on macOS. Keep the
// codec in the engine so module destructors run before the game zone is freed.
using LzCodec = int (*)(unsigned char *, size_t, unsigned char *, size_t, size_t *);
static LzCodec rustCompress;
static LzCodec rustDecompress;

static void WarnUnboundRustLz()
{
    static const bool warned = [] {
        std::fputs("WARNING: Rust LZ77 host callbacks are unbound; using the legacy codec.\n", stderr);
        return true;
    }();
    (void)warned;
}

extern "C" Q_EXPORT void G_BindRustLz(LzCodec compress, LzCodec decompress)
{
    rustCompress = compress;
    rustDecompress = decompress;
}
#endif
unsigned int cLZ77::m_pDictionary[0xffff];

static void copy_bytes(unsigned char *dest, unsigned char *from, size_t length)
{
    size_t i;

    for (i = 0; i < length; i++) {
        dest[i] = from[i];
    }
}

unsigned int cLZ77::CompressData(unsigned char *in, size_t in_len, unsigned char *out, size_t *out_len)
{
    this->in_end = &in[in_len];
    this->ip_end = &in[in_len - 13];
    this->op     = out;
    this->ip     = in;
    this->ii     = this->ip;
    this->ip += 4;

    while (this->ip < this->ip_end) {
        bool match_found = false;

        while (this->ip < this->ip_end) {
            // Primary hash index
            this->dindex =
                ((33 * (this->ip[0] ^ (32 * ((32 * ((this->ip[3] << 6) ^ this->ip[2])) ^ (unsigned int)this->ip[1]))))
                 >> 5)
                & 0x3FFF;
            this->m_off = cLZ77::m_pDictionary[this->dindex];

            if (this->ip - in <= this->m_off) {
                cLZ77::m_pDictionary[this->dindex] = this->ip - in;
                this->ip++;
                continue;
            }

            this->m_off = this->ip - in - this->m_off;
            if (this->m_off > 0xBFFF) {
                cLZ77::m_pDictionary[this->dindex] = this->ip - in;
                this->ip++;
                continue;
            }

            this->m_pos = this->ip - this->m_off;

            if (this->m_off <= 0x800 || (this->m_pos[3] == this->ip[3])) {
                if (*this->m_pos == *this->ip && this->m_pos[1] == this->ip[1] && this->m_pos[2] == this->ip[2]) {
                    match_found = true;
                    break;
                }
            }

            // Fallback hash index
            this->dindex = (this->dindex & 0x7FF) ^ 0x201F;
            this->m_off  = cLZ77::m_pDictionary[this->dindex];

            if (this->ip - in <= this->m_off) {
                cLZ77::m_pDictionary[this->dindex] = this->ip - in;
                this->ip++;
                continue;
            }

            this->m_off = this->ip - in - this->m_off;
            if (this->m_off > 0xBFFF) {
                cLZ77::m_pDictionary[this->dindex] = this->ip - in;
                this->ip++;
                continue;
            }

            this->m_pos = this->ip - this->m_off;

            if (this->m_off <= 0x800 || (this->m_pos[3] == this->ip[3])) {
                if (this->m_pos[0] == this->ip[0] && this->m_pos[1] == this->ip[1] && this->m_pos[2] == this->ip[2]) {
                    match_found = true;
                    break;
                }
            }

            cLZ77::m_pDictionary[this->dindex] = this->ip - in;
            this->ip++;
        }

        if (!match_found) {
            break;
        }

        cLZ77::m_pDictionary[this->dindex] = this->ip - in;

        unsigned int t = this->ip - this->ii;
        if (t > 0) {
            if (t <= 3) {
                *(this->op - 2) |= t;
            } else if (t <= 18) {
                *this->op++ = t - 3;
            } else {
                unsigned int tt = t - 18;

                *this->op++ = 0;
                while (tt > 255) {
                    tt -= 255;
                    *this->op++ = 0;
                }
                *this->op++ = tt;
            }

            copy_bytes(op, ii, t);
            ii += t;
            op += t;
        }

        this->ip += 3;

        for (t = 0; ip < in_end; t++, this->ip++) {
            if (this->m_pos[t + 3] != *this->ip) {
                break;
            }
        }

        this->m_len = this->ip - this->ii;

        if (this->m_off > 0x4000) {
            this->m_off -= 0x4000;
            if (this->m_len > 9) {
                this->m_len -= 9;
                *this->op++ = ((this->m_off & 0x4000) >> 11) | 0x10;
                while (this->m_len > 0xFF) {
                    this->m_len -= 255;
                    *this->op++ = 0;
                }
                *this->op++ = this->m_len;
            } else {
                *this->op++ = ((this->m_off & 0x4000) >> 11) | ((this->m_len & 0xFF) - 2) | 0x10;
            }
        } else {
            --this->m_off;
            if (this->m_len > 33) {
                this->m_len -= 33;
                *this->op++ = 32;
                while (this->m_len > 255) {
                    this->m_len -= 255;
                    *this->op++ = 0;
                }
                *this->op++ = this->m_len;
            } else {
                *this->op++ = ((this->m_len & 0xFF) - 2) | 0x20;
            }
        }

        *this->op++ = 4 * (this->m_off & 63);
        *this->op++ = this->m_off >> 6;
        this->ii    = this->ip;
    }

    *out_len = this->op - out;
    return this->in_end - this->ii;
}

int cLZ77::Compress(unsigned char *in, size_t in_len, unsigned char *out, size_t out_capacity, size_t *out_len)
{
#ifdef USE_RUST_CORE
    if (rustCompress) {
        return rustCompress(in, in_len, out, out_capacity, out_len);
    }
    WarnUnboundRustLz();
#else
    (void)out_capacity;
#endif
    byte  *op = out;
    size_t t  = 0;

    if (in_len == 0) {
        *out_len = 0;
        return 0;
    }

    if (in_len > 13) {
        t  = CompressData(in, in_len, out, out_len);
        op = out + *out_len;
    } else {
        t = in_len;
    }

    if (t) {
        if (op == out && t <= 238) {
            *op++ = t + 17;
        } else if (t <= 3) {
            *(op - 2) |= t;
        } else if (t <= 18) {
            *op++ = t - 3;
        } else {
            unsigned int tt;

            *op++ = 0;

            tt = t - 18;
            while (tt > 255) {
                tt -= 255;
                *op++ = 0;
            }

            *op++ = tt;
        }

        copy_bytes(op, &in[in_len - t], t);
        op += t;
    }

    *op++    = 17;
    *op++    = 0;
    *op++    = 0;
    *out_len = op - out;

    return 0;
}

int cLZ77::Decompress(unsigned char *in, size_t in_len, unsigned char *out, size_t out_capacity, size_t *out_len)
{
    if (!out_len) return -1;
    *out_len = 0;
#ifdef USE_RUST_CORE
    if (rustDecompress) {
        return rustDecompress(in, in_len, out, out_capacity, out_len);
    }
    WarnUnboundRustLz();
#endif
    if (!in_len) return 0;
    if (!in || (!out && out_capacity)) return -1;

    size_t src = 0, dst = 0;
    auto literals = [&](size_t len) {
        if (len > in_len - src || len > out_capacity - dst) return false;
        memcpy(out + dst, in + src, len);
        src += len;
        dst += len;
        return true;
    };
    auto match = [&](size_t distance, size_t len) {
        if (distance > dst || len > out_capacity - dst) return false;
        // Overlapping matches repeat their own prefix (including distance 1).
        size_t copied = distance < len ? distance : len;
        memcpy(out + dst, out + dst - distance, copied);
        while (copied < len) {
            size_t chunk = copied < len - copied ? copied : len - copied;
            memcpy(out + dst + copied, out + dst, chunk);
            copied += chunk;
        }
        dst += len;
        return true;
    };
    auto length = [&](unsigned field, size_t base, size_t extra, size_t &len) {
        len = extra + (field ? field : base);
        if (field) return true;
        while (src < in_len) {
            unsigned value = in[src++];
            unsigned increment = value ? value : 255;
            if (len > SIZE_MAX - increment) return false;
            len += increment;
            if (value) return true;
        }
        return false;
    };

    unsigned tag = in[src++];
    if (tag > 17) {
        if (!literals(tag - 17) || src == in_len) return -1;
        tag = in[src++];
    }
    for (;;) {
        size_t len;
        if (tag <= 15) {
            if (!length(tag, 15, 3, len) || !literals(len) || src == in_len) return -1;
            tag = in[src++];
            if (tag <= 15) {
                if (src == in_len || !match(2049 + (tag >> 2) + 4 * in[src++], 3)) return -1;
                continue; // The legacy format reuses this tag for the next literal run.
            }
        }

        unsigned tail;
        if (tag >= 64) {
            if (src == in_len || !match(1 + ((tag >> 2) & 7) + 8 * in[src++], (tag >> 5) + 1)) return -1;
            tail = tag & 3;
        } else {
            bool nearMatch = tag >= 32;
            unsigned mask = nearMatch ? 31 : 7;
            if (!length(tag & mask, mask, 2, len) || in_len - src < 2) return -1;
            unsigned offset = in[src] | (in[src + 1] << 8);
            src += 2;
            size_t distance = offset >> 2;
            if (nearMatch) {
                ++distance;
            } else {
                distance += (tag & 8) << 11;
                if (!distance) {
                    *out_len = dst;
                    return 0;
                }
                distance += 0x4000;
            }
            if (!match(distance, len)) return -1;
            tail = offset & 3;
        }
        if ((tail && !literals(tail)) || src == in_len) return -1;
        tag = in[src++];
    }
}
#endif

static unsigned char in[0x40000];
static unsigned char out[0x41013];

static void test_compression()
{
    size_t in_len;
    size_t out_len;
    size_t new_len;
    cLZ77  lz77;

    memset(&in, 0, 0x40000);

    if (lz77.Compress(in, sizeof(in), out, sizeof(out), &out_len)) {
        puts("Compression Failed!");
        return;
    }

    printf("Compressed %i bytes into %zi bytes\n", 0x40000, out_len);

    if (lz77.Decompress(out, out_len, in, sizeof(in), &in_len)) {
        new_len = in_len;
    } else {
        new_len = in_len;

        if (in_len == 0x40000) {
            printf("Decompressed %zi bytes into %i bytes\n", out_len, 0x40000);
            puts("Compression Test: Passed");
            return;
        }
    }

    printf("Decompression got FuBar'd... %i != %zi\n", 0x40000, new_len);
}
