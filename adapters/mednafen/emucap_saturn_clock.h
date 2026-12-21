#pragma once
#include "emucap_trace_position.h"
#include <limits>

// SH-2 timestamps are signed offsets from the current frame's scheduler origin.
namespace MDFN_IEN_SS {
struct EmucapMasterClock {
  std::int32_t frame_timestamp;
  std::uint64_t tick;
  bool valid;
};

struct EmucapSaturnInstruction {
  EmucapTracePosition position;
  std::uint32_t pc;
  std::uint16_t opcode;
  bool delay_slot;
  const std::uint32_t* r;
  std::uint32_t sr, gbr, vbr, mach, macl, pr;
};
using EmucapSaturnObserver = void (*)(const EmucapSaturnInstruction&);

struct EmucapSaturnDispatch {
  std::uint64_t ordinal = 0;
  // 0 = fresh, 1 = native SLEEP already dispatched, 2 = legacy state at SLEEP.
  std::uint8_t sleep_phase = 0;

  bool begin(std::uint8_t decoded, bool stay_asleep) {
    const unsigned normal = decoded & 0x7f;
    if (normal >= 0x7e) return false;  // Pipeline pseudo-op, including IRQ and DMA.
    if (normal == 0x78) {
      const bool first = sleep_phase == 0;
      if (!stay_asleep) sleep_phase = 0;
      else if (first) sleep_phase = 1;
      return first;
    }
    sleep_phase = 0;
    return true;
  }
  bool valid() const { return sleep_phase != 2 && ordinal < std::numeric_limits<std::uint64_t>::max(); }
  void advance() { if (ordinal < std::numeric_limits<std::uint64_t>::max()) ++ordinal; }
};

struct EmucapSaturnSlaveStatus {
  EmucapTracePosition position;
  std::uint64_t enables, disables;
  bool enabled;
};
EmucapSaturnSlaveStatus emucap_ss_slave_status();
void emucap_ss_set_slave_observer(EmucapSaturnObserver observer);
EmucapTracePosition emucap_ss_master_position();
bool emucap_ss_between_frames();
const std::uint8_t* emucap_ss_inserted_bios();
void emucap_ss_observe_next_master(EmucapSaturnObserver observer);
void emucap_ss_set_observer(EmucapSaturnObserver observer);
void emucap_ss_clock_new_epoch();
bool emucap_ss_master_selected();
EmucapMasterClock emucap_ss_master_clock();
EmucapMasterClock emucap_ss_scheduler_clock(std::int32_t local);
bool emucap_ss_direct_digital_pad0();
void emucap_ss_pad_stage(std::uint8_t& stage, std::uint16_t& packed);
}
