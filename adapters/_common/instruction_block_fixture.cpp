// Generate length-prefixed EIB1 test blocks for the independent Rust reader.
#include "emucap_instruction_block.h"
#include <cassert>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif

int main(int argc, char **argv) {
    if (argc != 3) return 2;
#ifdef _WIN32
    if (_setmode(_fileno(stdout), _O_BINARY) == -1) return 1;
#endif
    const auto rows = std::strtoull(argv[1], nullptr, 10);
    const unsigned partition = std::strtoul(argv[2], nullptr, 10);
    emucap::instruction_block::Encoder<237> enc;
    std::array<uint32_t,237> s{};
    auto flush = [&] {
        assert(enc.rows());
        uint32_t size = uint32_t(enc.bytes().size());
        for (int j = 0; j < 4; ++j) std::putchar(uint8_t(size >> (8*j)));
        assert(std::fwrite(enc.bytes().data(), 1, size, stdout) == size);
        enc.clear();
    };
    auto begin = std::chrono::steady_clock::now();
    uint64_t tick = 100;
    for (uint64_t i = 0; i < rows; ++i) {
        tick += i%5;
        s[0] = s[2] = 0x1000 + 4*(i%97);
        s[1] = 0xaabb0011 ^ (i%13);
        s[12 + i%32] = uint32_t(i * 2654435761u);
        if (enc.rows() == partition && partition != 0) flush();
        if (!enc.append(500+i,tick,s.data())) {
            flush();
            assert(enc.append(500+i,tick,s.data()));
        }
        if (i == 0) {
            auto before = enc.bytes();
            assert(!enc.append(999,tick,s.data()) && !enc.append(501,tick-1,s.data()));
            assert(before == enc.bytes());
        }
    }
    if (enc.rows()) flush();
    std::fprintf(stderr,"encoded %llu rows in %.3f s\n",(unsigned long long)rows,
        std::chrono::duration<double>(std::chrono::steady_clock::now()-begin).count());
}
