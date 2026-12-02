// Emit the complete wire image for differential comparison of Rust-on/off
// builds. Include the real tables to exercise each protocol field in isolation.
#include "../../../../code/qcommon/msg.cpp"
#include <array>
#include <cassert>
#include <cstdio>
#include <cstdlib>

static cvar_t version{};
cvar_t *com_protocol = &version;
void QDECL Com_Error(int, const char *, ...) { std::abort(); }

int main() {
    for (int protocol : {6, 8, 15}) {
        version.integer = protocol;
        size_t count;
        auto *fields = MSG_GetEntityStateFields(count);
#ifdef USE_RUST_CORE
        assert(MSG_EntityLayoutMatches(6, entityStateFields_ver_6));
        assert(MSG_EntityLayoutMatches(8, entityStateFields_ver_8));
        assert(MSG_EntityLayoutMatches(15, entityStateFields_ver_15));
#endif
        for (size_t i = 0; i <= count; ++i) {
            for (float value : {-1.f, 0.01f, 0.125f, 0.5f, 128.f}) {
                entityState_t from{}, to{};
                from.number = to.number = 17;
                if (i < count) {
                    const auto &f = fields[i];
                    auto *target = reinterpret_cast<byte *>(&to) + f.offset;
                    if (f.type == netFieldType_e::regular && f.bits != 0) {
                        unsigned int bits = 13;
                        memcpy(target, LittleOffset(&bits, sizeof(bits), f.size), f.size);
                    } else {
                        memcpy(target, &value, sizeof(value));
                    }
                }
                for (int force : {0, 1}) {
                    std::array<byte, 1024> packet{};
                    msg_t msg{};
                    MSG_Init(&msg, packet.data(), packet.size());
                    MSG_WriteDeltaEntity(&msg, &from, &to, force, 0.05f);
                    assert(!msg.overflowed);
                    fwrite(&msg.bit, sizeof(msg.bit), 1, stdout);
                    fwrite(packet.data(), 1, msg.cursize, stdout);
                }
            }
        }
    }
    return ferror(stdout);
}
