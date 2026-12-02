// Link with USE_RUST_CORE, qcommon/msg.cpp, huffman.cpp and libmohaa_ffi.
// Use the engine's scalar byte operations as an oracle, including on failure.
#include "q_shared.h"
#include "qcommon.h"
#include <array>
#include <cassert>
#include <cstdlib>

cvar_t *com_protocol;
void QDECL Com_Error(int, const char *, ...) { std::abort(); }
extern int huffstats[256], oldsize;

int main() {
    std::array<byte, 32> body{};
    for (size_t i = 0; i < body.size(); ++i)
        body[i] = i % 3 ? static_cast<byte>(i * 73) : 0;
    for (int oob : {0, 1}) {
        for (int start = 0; start < 8; ++start) {
            for (size_t capacity = 0; capacity <= 40; ++capacity) {
                for (int len = 0; len <= int(body.size()); ++len) {
                    std::array<byte, 42> slow, fast;
                    slow.fill(0xa5);
                    fast = slow;
                    msg_t a{}, b{};
                    a.data = slow.data();
                    a.maxsize = capacity;
                    a.oob = oob;
                    a.bit = start;
                    b = a;
                    b.data = fast.data();
                    std::array<int, 256> histogram;
                    memset(huffstats, 0, sizeof(huffstats));
                    oldsize = 0;
                    for (int i = 0; i < len; ++i) MSG_WriteByte(&a, body[i]);
                    memcpy(histogram.data(), huffstats, sizeof(huffstats));
                    memset(huffstats, 0, sizeof(huffstats));
                    oldsize = 0;
                    MSG_WriteData(&b, body.data(), len);
                    assert(oldsize == 8 * len && !memcmp(histogram.data(), huffstats, sizeof(huffstats)));
                    assert(a.bit == b.bit && a.cursize == b.cursize && a.overflowed == b.overflowed);
                    assert(slow == fast);

                    // Include extra bytes in the request to force partial reads.
                    std::array<byte, 34> expected{}, actual{};
                    a.bit = b.bit = start;
                    for (int i = 0; i < len + 2; ++i) expected[i] = MSG_ReadByte(&a);
                    MSG_ReadData(&b, actual.data(), len + 2);
                    assert(expected == actual && a.bit == b.bit && a.readcount == b.readcount);
                    // Successful reads exercise the non-fallback path too.
                    a.readcount = b.readcount = 0;
                    a.bit = b.bit = start;
                    for (int i = 0; i < len; ++i) expected[i] = MSG_ReadByte(&a);
                    MSG_ReadData(&b, actual.data(), len);
                    assert(expected == actual && a.bit == b.bit && a.readcount == b.readcount);
                }
            }
        }
    }
}
