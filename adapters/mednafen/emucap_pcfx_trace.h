#pragma once
#include "emucap_trace_position.h"
#include <array>
#include <limits>

struct EmucapPcfxInstruction {
  EmucapTracePosition position;
  std::uint32_t pc;
  std::uint16_t opcode;
  bool accurate;
  const std::uint32_t* gpr;
  const std::uint32_t* sys;
  std::uint16_t extension;
  unsigned program_bytes;
};
struct EmucapPcfxProgramFence {
  std::uint64_t rows, halfwords;
  std::array<std::uint8_t,32> digest;
};
using EmucapPcfxObserver = void (*)(const EmucapPcfxInstruction&);

// The V810's working timestamp is rebased by the frame scheduler after sound output.
class EmucapV810Trace {
 public:
  EmucapPcfxObserver observer = nullptr;

  EmucapPcfxObserver next = nullptr;

  void new_epoch() { base_ = ordinal_ = 0; next = nullptr; pending_ = false; }
  void select_observer(EmucapPcfxObserver fn, bool complete_encoding) {
    pending_ = false;
    observer = complete_encoding ? nullptr : fn;
    encoded_ = complete_encoding ? fn : nullptr;
  }
  std::uint16_t extension(std::uint16_t value) {
    if (pending_) {
      instruction_.extension = value;
      instruction_.program_bytes += 2;
    }
    return value;
  }
  void decoded() {
    if (pending_) {
      pending_ = false;
      encoded_(instruction_);
    }
  }
  void rebase(std::int32_t old_tick, std::int32_t new_tick) {
    if (new_tick < 0 || old_tick < new_tick) {
      base_ = max();
      return;
    }
    const auto delta = static_cast<std::uint64_t>(old_tick - new_tick);
    base_ = base_ <= max() - delta ? base_ + delta : max();
  }
  EmucapTracePosition position(std::int32_t tick) const {
    const bool valid = tick >= 0 && ordinal_ < max() && base_ < max() - static_cast<std::uint64_t>(tick);
    return {ordinal_, valid ? base_ + static_cast<std::uint64_t>(tick) : 0, valid};
  }
  void dispatch(std::int32_t tick, std::uint32_t pc, std::uint16_t opcode, bool accurate,
                const std::uint32_t* gpr, const std::uint32_t* sys) {
    if (next || observer || encoded_) {
      const EmucapPcfxInstruction op{position(tick), pc, opcode, accurate, gpr, sys, 0, 2};
      if (next) { const auto once = next; next = nullptr; once(op); }
      if (observer) observer(op);
      if (encoded_) {
        instruction_ = op;
        pending_ = true;
      }
    }
    if (ordinal_ < max()) ++ordinal_;
  }

 private:
  static constexpr std::uint64_t max() { return std::numeric_limits<std::uint64_t>::max(); }
  EmucapPcfxObserver encoded_ = nullptr;
  EmucapPcfxInstruction instruction_{};
  bool pending_ = false;
  std::uint64_t base_ = 0, ordinal_ = 0;
};

struct EmucapPcfxPadState {
  std::uint64_t publications, reads;
  std::uint32_t latch;
  bool ready, valid;
};
using EmucapPcfxPadHook = std::uint32_t (*)(const EmucapTracePosition&, const EmucapPcfxPadState&,
                                            unsigned width, std::uint32_t address, std::uint32_t word, std::uint16_t value);
namespace MDFN_IEN_PCFX {
void emucap_pcfx_pad_new_epoch();
bool emucap_pcfx_direct_pad0();
EmucapPcfxPadState emucap_pcfx_pad_state();
void emucap_pcfx_set_pad_hook(EmucapPcfxPadHook);

EmucapPcfxProgramFence emucap_pcfx_program_fence();
EmucapTracePosition emucap_pcfx_position();
std::uint64_t emucap_pcfx_local_tick();
bool emucap_pcfx_accurate();
bool emucap_pcfx_between_frames();
const std::uint8_t* emucap_pcfx_inserted_bios();
void emucap_pcfx_observe_next(EmucapPcfxObserver);
void emucap_pcfx_new_epoch();
void emucap_pcfx_set_observer(EmucapPcfxObserver observer, bool complete_encoding = false);
}
