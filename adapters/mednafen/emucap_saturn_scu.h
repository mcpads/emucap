#pragma once
#include <array>
#include <cstdint>

namespace MDFN_IEN_SS {
struct ScuWordService {
 std::uint64_t ordinal, source_ordinal, next_dispatch, next_shared;
 std::uint32_t source, destination, word;
 unsigned level;
 bool write;
};
struct ScuWordFence {
 std::uint64_t reads, writes;
 std::array<std::uint8_t,32> digest;
 bool valid, idle;
};
using ScuWordObserver = void (*)(const ScuWordService&);
void emucap_scu_observe_words(ScuWordObserver);
ScuWordFence emucap_scu_word_fence();
}
