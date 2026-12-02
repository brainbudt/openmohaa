// Test-only driver for byte parity and bounded decoding.
#include "lz77.h"
#include <algorithm>
#include <chrono>
#include <cstdio>
#include <fstream>
#include <iterator>
#include <stdexcept>
#include <string>
#include <vector>

using Bytes = std::vector<unsigned char>;

static Bytes read_file(const std::string& name) {
    std::ifstream file(name, std::ios::binary);
    if (!file) throw std::runtime_error(name);
    return Bytes(std::istreambuf_iterator<char>(file), {});
}

static double now() {
    return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
}

int main(int argc, char** argv) {
    const bool benchmark = std::string(argv[1]) == "bench";
    cLZ77 codec;
    for (int i = 2; i < argc; ++i) {
        const std::string path = argv[i];
        auto src = read_file(path);
        auto rust = read_file(path + ".rust");
        Bytes packed(src.size() * 2 + 64), raw(src.size() + 1);
        size_t size = 0, decoded = 0;
        codec.Compress(src.data(), src.size(), packed.data(), &size);
        if (size != rust.size() || !std::equal(rust.begin(), rust.end(), packed.begin())) {
            std::fprintf(stderr, "compressed bytes differ for %s\n", argv[i]);
            return 1;
        }
        std::ofstream(path + ".cpp", std::ios::binary).write(
            reinterpret_cast<const char*>(packed.data()), size);
        if (!src.empty()) {
            raw[src.size() - 1] = 0xa5;
            if (!codec.Decompress(rust.data(), rust.size(), raw.data(), src.size() - 1, &decoded)
                || decoded != 0 || raw[src.size() - 1] != 0xa5) return 3;
        }
        if (codec.Decompress(rust.data(), rust.size(), raw.data(), src.size(), &decoded)
            || decoded != src.size() || !std::equal(src.begin(), src.end(), raw.begin())) return 2;
        if (benchmark) {
            constexpr int repeats = 128;
            const double mib = src.size() * repeats / 1048576.0;
            double enc[5], dec[5];
            for (int round = 0; round < 5; ++round) {
                double start = now();
                for (int r = 0; r < repeats; ++r)
                    codec.Compress(src.data(), src.size(), packed.data(), &size);
                enc[round] = mib / (now() - start);
                start = now();
                for (int r = 0; r < repeats; ++r)
                    codec.Decompress(rust.data(), rust.size(), raw.data(), src.size(), &decoded);
                dec[round] = mib / (now() - start);
            }
            std::sort(enc, enc+5);
            std::sort(dec, dec+5);
            std::printf("C++ compress %.2f decompress %.2f MiB/s\n", enc[2], dec[2]);
        }
    }
}

