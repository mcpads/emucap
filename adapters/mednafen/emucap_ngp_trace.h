#pragma once
#include "emucap_trace_position.h"

namespace TLCS900H {
struct EmucapNgpInputCounts { std::uint64_t samples, reads; };
struct EmucapNgpInputEvent {
  EmucapTracePosition next;
  EmucapNgpInputCounts before;
  std::uint32_t address, value, pc;
  std::uint8_t width, opcode;
  bool frame_sample;
};
using EmucapNgpInputObserver = void (*)(const EmucapNgpInputEvent&);
struct EmucapNgpInputFence {
  EmucapNgpInputCounts counts;
  std::array<std::uint8_t,32> digest;
};
EmucapNgpInputFence emucap_ngp_input_fence();
void emucap_ngp_set_input_observer(EmucapNgpInputObserver observer);
void emucap_ngp_input_sampled(std::uint8_t value);
void emucap_ngp_input_read(std::uint32_t address, std::uint8_t width, std::uint32_t value);
struct EmucapNgpInstruction {
  EmucapTracePosition position;
  std::uint32_t pc;
  std::uint16_t sr;
  std::uint8_t opcode, f_dash;
  const std::uint32_t (*banks)[4]; // XWA, XBC, XDE, XHL in each bank.
  const std::uint32_t* index;      // XIX, XIY, XIZ, XSP.
  const std::uint8_t* bytes;
  const std::uint8_t* sources;
  std::uint8_t count;
};
using EmucapNgpObserver = void (*)(const EmucapNgpInstruction&);
EmucapTracePosition emucap_ngp_position();
void emucap_ngp_first_after_load(EmucapNgpObserver observer);
std::array<std::uint32_t,23> emucap_ngp_parked_registers();
struct EmucapNgpProgramFence { std::uint64_t rows, bytes; std::array<std::uint8_t,32> digest; };
EmucapNgpProgramFence emucap_ngp_program_fence();
void emucap_ngp_set_program_observer(EmucapNgpObserver observer);
void emucap_ngp_set_observer(EmucapNgpObserver observer);
void emucap_ngp_advance_clock(unsigned ticks);
void emucap_ngp_new_epoch();
}

#include "emucap_md_clock.h"
namespace MDFN_IEN_NGP {
struct EmucapNgpFrameState {
  bool active;
  std::uint8_t pad, shadow;
};
const std::array<std::uint8_t,32>& emucap_ngp_source_digest();
EmucapNgpFrameState emucap_ngp_frame_state();
struct EmucapNgpZ80Status {
  EmucapTracePosition position;
  std::uint64_t halt_refreshes, irq_entries, nmi_entries, chip_resets;
  bool enabled, halted;
};
using EmucapNgpZ80Observer = void (*)(const EmucapFuseZ80Instruction&);
EmucapNgpZ80Status emucap_ngp_z80_status();
void emucap_ngp_z80_set_observer(EmucapNgpZ80Observer observer);
void emucap_ngp_z80_new_epoch();
}
