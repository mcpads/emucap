#pragma once
#include "emucap_trace_position.h"
#include <array>
#include <limits>

namespace MDFN_IEN_SS {
struct SaturnSharedRow {
 std::uint64_t sequence, dispatch, dispatch_tick;
 std::uint32_t pc, address, value;
 std::uint16_t opcode;
 std::uint8_t cpu;
 bool write;
};
struct SaturnSharedWindow {
 static constexpr unsigned capacity = 256;
 std::array<SaturnSharedRow, capacity> rows{};
 std::uint64_t total[2][2]{}, next = 0, unknown = 0;
 bool valid = true;
};
using SaturnSharedObserver = void (*)(const SaturnSharedRow&);
void emucap_ss_set_shared_observer(SaturnSharedObserver);
EmucapTracePosition emucap_ss_joint_position();
std::array<std::uint8_t,32> emucap_ss_shared_digest();
const SaturnSharedWindow& emucap_ss_shared_window();
}
