// Build with engine_reference.py, which supplies the checkout's real field
// tables, C layouts, packers and delta predicates. No engine linking required.
#include <algorithm>
#include <array>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <vector>
#include "reference.inc"
#include "../mohaa_net.h"

static_assert(sizeof(entityState_t) == 612 && alignof(entityState_t) == 4);
static_assert(sizeof(mohaa_net_field_mask) == 24);
using Scanner = mohaa_net_field_mask (*)(const entityState_t*, const entityState_t*, int);

static mohaa_net_field_mask legacy(const entityState_t *a, const entityState_t *b, int version) {
    const auto *fields = version >= 15 ? entityStateFields_ver_15 :
                         version >= 8 ? entityStateFields_ver_8 : entityStateFields_ver_6;
    size_t count = version >= 15 ? numEntityStateFields_ver_15 :
                   version >= 8 ? numEntityStateFields_ver_8 : numEntityStateFields_ver_6;
    mohaa_net_field_mask mask{};
    for (size_t i = 0; i < count; ++i) {
        const auto &f = fields[i];
        const auto *x = reinterpret_cast<const byte*>(a) + f.offset;
        const auto *y = reinterpret_cast<const byte*>(b) + f.offset;
        bool changed = version >= 15 ? MSG_DeltaNeeded_ver_15(x, y, f.type, f.bits, f.size)
                                     : MSG_DeltaNeeded_ver_6(x, y, f.type, f.bits, f.size);
        if (changed) mask.bits[i / 64] |= UINT64_C(1) << (i % 64);
    }
    return mask;
}

static void compare(const entityState_t &a, const entityState_t &b, int version) {
    auto expected = legacy(&a, &b, version);
    auto actual = mohaa_net_changed_field_mask(&a, &b, version);
    if (memcmp(&actual, &expected, sizeof actual)) {
        fprintf(stderr, "mask mismatch, protocol %d, entity %d\n", version, a.number);
        exit(1);
    }
}

static void mutate(entityState_t &e, size_t i) {
    e.eType ^= 1;
    e.netorigin[i % 3] += 0.3f;
    e.surfaces[i % 32] ^= 1;
    e.frameInfo[i % 16].time += (i % 2 ? 0.001f : 0.11f);
}

static void differential() {
    // Each field independently. Include signed angles, sub-quantum moves,
    // rounding boundaries and clamp limits, within the packers' C cast domains.
    for (const auto &f : entityStateFields_ver_15) {
        for (float base : { -2.0f, 0.0f, 0.125f, 0.5f, 100.0f, 360.0f }) {
            for (float step : { -0.001f, 0.001f, 0.125f, 0.5f, 1.0f }) {
                entityState_t a{}, b{};
                float to = base + step;
                memcpy(reinterpret_cast<byte*>(&a) + f.offset, &base, f.size);
                memcpy(reinterpret_cast<byte*>(&b) + f.offset, &to, f.size);
                for (int version : {6, 8, 15}) compare(a, b, version);
            }
        }
    }
    for (size_t churn : {0, 5, 25, 100}) {
        std::vector<entityState_t> old(1024);
        for (size_t i = 0; i < old.size(); ++i) {
            old[i].number = int(i);
            old[i].netorigin[1] = float(i) * 0.5f;
            old[i].surfaces[i % 32] = byte(i);
        }
        auto next = old;
        for (size_t i = 0; i < old.size() * churn / 100; ++i)
            mutate(next[(i * 433) % old.size()], i);
        for (size_t i = 0; i < old.size(); ++i)
            for (int version : {6, 8, 15}) compare(old[i], next[i], version);
    }
    puts("C++ differential passed: 146 isolated fields, 3 tables, 1024 entities at 4 churn levels");
}

static volatile uint64_t sink;

static double sample(Scanner scan, const std::vector<entityState_t>& old,
                     const std::vector<entityState_t>& next) {
    constexpr int ticks = 5;
    auto start = std::chrono::steady_clock::now();
    for (int t = 0; t < ticks; ++t) {
        uint64_t checksum = 0;
        for (size_t i = 0; i < old.size(); ++i) {
            auto mask = scan(&old[i], &next[i], 8);
            checksum += mask.bits[0] ^ mask.bits[1] ^ mask.bits[2];
        }
        sink = checksum;
    }
    return std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - start).count() / ticks;
}

int main() {
    differential();
    std::vector<entityState_t> old(64 * 256);
    for (size_t i = 0; i < old.size(); ++i) {
        auto &e = old[i];
        e.number = int(i % 256);
        e.netorigin[0] = float(i % 1000);
    }
    puts("protocol 8, 64 distinct client histories x 256 entities, median us/tick");
    puts("churn   C++ field scan    Rust mask    speedup");
    for (size_t churn : {0, 5, 25, 100}) {
        auto next = old;
        for (size_t i = 0; i < old.size() * churn / 100; ++i)
            mutate(next[(i * 7919) % old.size()], i);
        std::array<double, 9> slow{}, fast{};
        sample(legacy, old, next);
        sample(mohaa_net_changed_field_mask, old, next);
        for (size_t i = 0; i < slow.size(); ++i) {
            if (i % 2) fast[i] = sample(mohaa_net_changed_field_mask, old, next);
            slow[i] = sample(legacy, old, next);
            if (!(i % 2)) fast[i] = sample(mohaa_net_changed_field_mask, old, next);
        }
        std::sort(slow.begin(), slow.end());
        std::sort(fast.begin(), fast.end());
        printf("%3zu%% %16.2f %12.2f %9.2fx\n", churn, slow[4], fast[4], slow[4]/fast[4]);
    }
}
