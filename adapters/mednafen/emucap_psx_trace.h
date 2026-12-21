#pragma once
#include "emucap_trace_position.h"
#include <limits>
#include <array>

// Native R3000A dispatch position. The frame scheduler presents pscpu_timestamp_t
// relative to its current frame, while clients compare positions within one epoch.
struct EmucapPsxTimeline {
  std::uint64_t frame_base = 0;
  std::uint64_t next_ordinal = 0;
  bool valid = true;

  EmucapTracePosition position(std::int32_t timestamp) const {
    bool ok = valid && timestamp >= 0 &&
        static_cast<std::uint64_t>(timestamp) <= std::numeric_limits<std::uint64_t>::max() - frame_base;
    return {next_ordinal, ok ? frame_base + static_cast<std::uint64_t>(timestamp) : 0, ok};
  }

  void rebase(std::int32_t timestamp) {
    const auto end = position(timestamp);
    valid = end.valid;
    frame_base = end.tick;
  }

  EmucapTracePosition dispatch(std::int32_t timestamp) {
    const auto current = position(timestamp);
    if (next_ordinal == std::numeric_limits<std::uint64_t>::max()) valid = false;
    else ++next_ordinal;
    return current;
  }
};

struct EmucapPsxInstruction {
  EmucapTracePosition position;
  std::uint32_t pc, opcode, next_pc, branch_delay, hi, lo;
  std::uint32_t load_target, load_value, sr, cause, epc;
  const std::uint32_t* gpr;
};

using EmucapPsxObserver = void (*)(const EmucapPsxInstruction&);
namespace MDFN_IEN_PSX {
const std::array<std::uint8_t,32>& emucap_psx_bios_digest();
const std::uint8_t* emucap_psx_executable_digest();
std::int32_t emucap_psx_callback_timestamp();
}
void emucap_psx_first_after_load(EmucapPsxObserver observer);
void emucap_psx_set_observer(EmucapPsxObserver observer);
EmucapTracePosition emucap_psx_position();
void emucap_psx_new_epoch();
void emucap_psx_rebase(std::int32_t timestamp);

// These observations are actual COP0 mutations. A fetched instruction displaced
// by an interrupt and a misaligned fetch do not own a guest dispatch ordinal.
enum class EmucapPsxTransitionKind { instruction_exception, interrupt, fetch_address_error, rfe };
struct EmucapPsxTransition {
  EmucapPsxTransitionKind kind;
  EmucapTracePosition cursor;
  std::uint64_t fetch_tick;
  std::uint32_t code, pc, next_pc, opcode, branch_delay, sr_before, sr_after,
                cause, epc, tar, bad_address, handler;
};
struct EmucapPsxTransitions {
  std::array<EmucapPsxTransition,32> recent{};
  std::uint64_t count = 0;
  bool valid = true;
};
struct EmucapPsxTransitionEvent {
  std::uint64_t index;
  EmucapPsxTransition transition;
};
using EmucapPsxTransitionObserver = void (*)(const EmucapPsxTransitionEvent&);
void emucap_psx_set_transition_observer(EmucapPsxTransitionObserver);
const EmucapPsxTransitions& emucap_psx_transitions();

// Bytes completed by a selected directly connected digital pad at the eighth SIO clock.
struct EmucapPsxPadByte {
  unsigned port;
  std::int32_t phase;
  std::uint8_t received, transmitted;
  unsigned queued_before, queued_after;
  bool poll, replayed;
  std::uint16_t buttons, reply;
};
EmucapTracePosition emucap_psx_position_at(std::int32_t timestamp);
void emucap_psx_pad_byte(std::int32_t edge, std::int32_t service, const EmucapPsxPadByte&);
namespace MDFN_IEN_PSX { bool emucap_psx_direct_pad(unsigned port); }
bool emucap_psx_supply_pad(std::uint16_t& applied);
void emucap_psx_clear_pad_plan();
