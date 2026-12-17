#pragma once
#include "emucap_trace_position.h"

#include <array>

// kind: 0 = no primary-file source; 1 = direct; 2 = MCGenjin reversed data lines.
struct EmucapPceFetch { std::uint32_t file_offset; std::uint8_t raw_byte, kind; };
using EmucapPceFetchFence = EmucapCartridgeFetchFence;
EmucapPceFetchFence emucap_pce_fetch_fence();
namespace MDFN_IEN_PCE { bool HuC_HasPrimarySource(); }
struct EmucapPceInstruction {
  EmucapTracePosition position;
  std::uint32_t physical;
  std::uint16_t pc;
  std::uint8_t opcode, a, x, y, s, p, speed;
  const std::uint8_t* mpr;
  EmucapPceFetch fetch;
  const std::uint8_t* program;
  unsigned program_size;
};
// Bounded diagnostic history. next_ordinal counts only actual opcodes, not interrupt service.
struct EmucapPceAcceptedIrq {
  EmucapTracePosition before, after;
  std::uint16_t interrupted_pc, vector, handler_pc;
  std::uint8_t sp, pushed_p, handler_sp, handler_p, stack_bank, vector_bank, speed;
};
struct EmucapPceIrqHistory {
  std::array<EmucapPceAcceptedIrq,16> recent{};
  std::uint64_t accepted = 0;
  bool valid = true;
};
// Each completed RTI is independent of the origin of its three stack bytes.
struct EmucapPceRtiReturn {
  EmucapTracePosition before, after;
  std::uint16_t pc, restored_pc;
  std::uint8_t sp, restored_sp, p, restored_p, popped_p, popped_lo, popped_hi, stack_bank, speed;
};
struct EmucapPceRtiHistory {
  std::array<EmucapPceRtiReturn,16> recent{};
  std::uint64_t completed = 0;
  bool valid = true;
};
struct EmucapPceRtiEvent {
  std::uint64_t index;
  EmucapPceRtiReturn result;
};
using EmucapPceRtiObserver = void (*)(const EmucapPceRtiEvent&);
void emucap_pce_set_rti_observer(EmucapPceRtiObserver);
const EmucapPceRtiHistory& emucap_pce_rti_history();
struct EmucapPceIrqEvent {
  std::uint64_t index;
  EmucapPceAcceptedIrq service;
};
using EmucapPceIrqObserver = void (*)(const EmucapPceIrqEvent&);
void emucap_pce_set_irq_observer(EmucapPceIrqObserver);
const EmucapPceIrqHistory& emucap_pce_irq_history();
namespace MDFN_IEN_PCE { bool PCE_HuCardIrqAvailable(); }

using EmucapPceObserver = void (*)(const EmucapPceInstruction&);
EmucapTracePosition emucap_pce_position();
void emucap_pce_new_epoch();
void emucap_pce_first_after_load(EmucapPceObserver observer);
namespace MDFN_IEN_PCE {
 bool PCE_HuCardFrameOwner();
 std::array<std::uint8_t,32> HuC_ImageDigest();
}
void emucap_pce_set_observer(EmucapPceObserver observer, bool fetches = false, bool program = false);

struct EmucapPcePadRead {
  EmucapTracePosition position, owner;
  std::uint16_t pc;
  std::uint8_t opcode;
  std::uint16_t logical;
  std::uint32_t physical;
  std::uint8_t value;
  bool sel, clr;
};
using EmucapPcePadObserver = void (*)(const EmucapPcePadRead&);
EmucapTracePosition emucap_pce_pad_position();
void emucap_pce_pad_set_observer(EmucapPcePadObserver observer);

struct EmucapPcePortPosition {
  std::uint64_t reads, topology;
  bool direct, cd_attached, valid;
};
struct EmucapPceControllerRead {
  EmucapPcePortPosition port;
  EmucapPcePadRead read;
  std::uint8_t native_word, applied_word;
  bool owned, sampled;
};
using EmucapPceControllerObserver = void (*)(const EmucapPceControllerRead&);
using EmucapPceControllerSupply = std::uint8_t (*)(std::uint8_t selector, std::uint8_t word);
EmucapPcePortPosition emucap_pce_port_position();
void emucap_pce_port_set_observer(EmucapPceControllerObserver, EmucapPceControllerSupply);
void emucap_pce_port_reconfigured();
void emucap_pce_port_begin();
std::uint8_t emucap_pce_port_sample(bool sel, bool clr, std::uint8_t word);
void emucap_pce_port_end(std::uint8_t actual);
