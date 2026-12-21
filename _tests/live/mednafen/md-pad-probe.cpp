// Link only into the native fixture executable. The shipped frontend never installs this observer.
#include "emucap_md_clock.h"
#include <mednafen/md/shared.h>
#include <mednafen/md/input/gamepad.h>
#include <memory>
#include <cstdio>
#include <cstdlib>

namespace {
unsigned reads;
unsigned transactions;
unsigned selector;
const unsigned words[] = {1, 2, 0x100, 0x200, 0, 0x400, 3};
std::uint16_t supply(std::uint16_t phase, std::uint16_t native) {
  if (reads >= sizeof(words) / sizeof(*words) || native) std::abort();
  selector = phase;
  return words[reads++];
}
void transaction(const EmucapMdPadTransaction& op) {
  std::printf("PAD %llu %llu %llu %u %u %u %u %u %u %u %u %u %u %u %u %u\n",
      (unsigned long long) op.position.transactions, (unsigned long long) op.position.reads,
      (unsigned long long) op.owner.ordinal, unsigned(op.master_tick), op.pc, op.opcode,
      op.kind, op.width, op.value, op.bus, op.after.count, op.after.th, op.after.timeout,
      op.applied, selector, unsigned(op.owner_valid && op.position.valid && op.position.direct && op.response_seen == !op.kind));
  ++transactions;
}
void instruction(const EmucapMdInstruction& op) {
  if (op.pc != 0x500) return;
  auto position = emucap_md_pad_position();
  // Exercise the original device's power-on Mode latch independently of the cartridge pad.
  std::unique_ptr<MDFN_IEN_MD::MD_Input_Device> pad(MDFN_IEN_MD::MDInput_MakeMD6B());
  uint8_t physical[] = {0, 8};
  pad->UpdatePhysicalState(physical);
  pad->Power();
  pad->BeginTimePeriod(0);
  for (int i = 0; i < 10; ++i) {
    uint8_t bus = (i & 1) << 6;
    pad->UpdateBus(i * 16, bus, 0x40);
    EmucapMdPadState state;
    if (!pad->EmucapPadState(state) || !state.compat || state.count != 0 ||
        state.th != bool(i & 1) || (bus & 63) != ((i & 1) ? 63 : 0x33))
      std::abort();
  }
  if (position.direct) {
    MDFN_IEN_MD::MDINPUT_SetMultitap(MDFN_IEN_MD::MTAP_TP_PRT1);
    const auto mapped = emucap_md_pad_position();
    if (mapped.direct || mapped.topology <= position.topology) std::abort();
  }
  std::printf("RAM %08x %08x %llu %llu %u %u\n", op.d[0], op.d[1],
      (unsigned long long)position.transactions, (unsigned long long)position.reads,
      unsigned(position.direct), transactions);
  std::fflush(stdout);
  std::_Exit(0);
}
struct Register {
  Register() {
    emucap_md_pad_set_observer(transaction, supply);
    emucap_md_set_instruction_observer(instruction);
  }
} registration;
}
