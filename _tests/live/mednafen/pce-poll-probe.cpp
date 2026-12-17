#include "emucap_pce_trace.h"
#include <cstdio>
#include <cstdlib>

namespace {
unsigned reads;
const unsigned words[] = {1, 2, 0x10, 0x20, 4, 0x40};
const unsigned selectors[] = {0, 0, 1, 1, 2, 3};
std::uint8_t supply(std::uint8_t selector, std::uint8_t native) {
  if (native || reads >= 6 || selectors[reads] != selector) std::abort();
  return words[reads++];
}
void poll(const EmucapPceControllerRead& t) {
  if (!t.owned) {
    if (!t.sampled || t.applied_word != t.native_word) std::abort();
    std::printf("UNOWNED %llu %u\n", (unsigned long long)t.port.reads, reads);
    std::fflush(stdout); std::_Exit(0);
  }
  const auto& r = t.read;
  if (!(t.owned && t.sampled && t.port.direct && t.port.valid && r.position.valid &&
        r.owner.valid && r.owner.tick <= r.position.tick && t.port.reads + 1 == reads &&
        r.position.ordinal == t.port.reads && t.native_word == 0 && r.opcode == 0xad &&
        t.applied_word == words[t.port.reads] && !t.port.cd_attached)) std::abort();
  std::printf("PORT %llu %llu %llu %u %u %u %u\n", (unsigned long long)t.port.reads,
    (unsigned long long)r.owner.ordinal, (unsigned long long)r.position.tick, r.logical,
    r.physical, unsigned(r.sel) | (unsigned(r.clr) << 1), r.value);
}
void instruction(const EmucapPceInstruction& op) {
  if (op.pc >= 0xe100 && op.pc <= 0xe120 && op.opcode == 0xea)
    std::printf("RAM %u\n", op.a);
  if (op.pc != 0xe120) return;
  const auto p = emucap_pce_port_position();
  std::printf("FENCE %llu %u\n", (unsigned long long)p.reads, unsigned(p.direct));
  std::fflush(stdout); std::_Exit(0);
}
struct Register {
  Register() {
    emucap_pce_port_set_observer(poll, supply);
    emucap_pce_set_observer(instruction);
  }
} reg;
}
