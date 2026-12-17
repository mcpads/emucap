#include "emucap_pcfx.h"
#include "emucap_pcfx_trace.h"

#include <cassert>

static EmucapPcfxInstruction last{};
static unsigned encoded_rows, direct_rows;
static void capture_encoded(const EmucapPcfxInstruction& op) {
  last = op;
  ++encoded_rows;
}
static void capture_direct(const EmucapPcfxInstruction&) { ++direct_rows; }

static void test_decoder_program_fetch() {
  EmucapV810Trace trace;
  std::uint32_t regs[32] = {};
  trace.select_observer(capture_encoded, true);
  trace.next = capture_direct;
  trace.dispatch(10, 0x10000, 0xa140, true, regs, regs);
  assert(direct_rows == 1 && encoded_rows == 0);
  assert(trace.extension(0xfedc) == 0xfedc);
  trace.decoded();
  assert(last.position.ordinal == 0 && last.position.tick == 10 &&
         last.pc == 0x10000 && last.opcode == 0xa140 && last.extension == 0xfedc &&
         last.program_bytes == 4 && last.gpr == regs && encoded_rows == 1);
  trace.decoded();  // A resumed bit-string has no second dispatch.
  assert(encoded_rows == 1);
  trace.dispatch(12, 0x10004, 0x8a00, false, regs, regs);
  trace.decoded();
  assert(last.position.ordinal == 1 && last.program_bytes == 2 && !last.extension);
  trace.dispatch(14, 0x10006, 0xa140, true, regs, regs);
  trace.new_epoch();
  trace.decoded();
  assert(encoded_rows == 2);
  trace.select_observer(capture_direct, false);
  trace.dispatch(2, 0x10000, 0xa140, true, regs, regs);
  trace.extension(0x7777);
  trace.decoded();
  assert(encoded_rows == 2 && direct_rows == 2);
}

int main() {
  test_decoder_program_fetch();
  assert(emucap_pcfx_cpu_peek_range(0, 1));
  assert(emucap_pcfx_cpu_peek_range(0x7FFFFFFF, 1));
  assert(!emucap_pcfx_cpu_peek_range(0x7FFFFFFF, 2));
  assert(!emucap_pcfx_cpu_peek_range(0x80000000, 1));
  assert(!emucap_pcfx_cpu_peek_range(0x8077FFFF, 2));
  assert(emucap_pcfx_cpu_peek_range(0x80780000, 1));
  assert(emucap_pcfx_cpu_peek_range(0xFFFFFFFF, 1));
  assert(!emucap_pcfx_cpu_peek_range(0xFFFFFFFF, 2));
  assert(!emucap_pcfx_cpu_peek_range(0, 0));
  assert(!emucap_pcfx_cpu_peek_range(0, UINT64_MAX));
  assert(emucap_v810_classify(0xAC00) == EmucapV810CallKind::call);
  assert(emucap_v810_classify(0x181F) == EmucapV810CallKind::return_from_call);
  assert(emucap_v810_classify(0x1803) == EmucapV810CallKind::other);

  EmucapPcfxAuxRange range{};
  assert(emucap_pcfx_aux_range("kram0", 0, 1, range)
         == EmucapPcfxAuxMapStatus::mapped);
  assert(range.start == 0 && range.end == 0);
  assert(emucap_pcfx_aux_range("kram1", 0x7FFFE, 0x7FFFF, range)
         == EmucapPcfxAuxMapStatus::mapped);
  assert(range.start == 0x7FFFF && range.end == 0x7FFFF);
  assert(emucap_pcfx_aux_range("vdcvram0", 0, 3, range)
         == EmucapPcfxAuxMapStatus::mapped);
  assert(range.start == 0x80000 && range.end == 0x80001);
  assert(emucap_pcfx_aux_range("vdcvram1", 1, 2, range)
         == EmucapPcfxAuxMapStatus::unaligned);
  assert(emucap_pcfx_aux_range("vdcvram1", 0, 0x20001, range)
         == EmucapPcfxAuxMapStatus::out_of_range);

  std::string memory_type;
  std::uint32_t address = 0;
  std::uint32_t length = 0;
  assert(emucap_pcfx_aux_public_range(
      0x40002, 2, memory_type, address, length));
  assert(memory_type == "kram1" && address == 4 && length == 4);
  assert(emucap_pcfx_aux_public_range(
      0x90001, 1, memory_type, address, length));
  assert(memory_type == "vdcvram1" && address == 2 && length == 2);
  assert(!emucap_pcfx_aux_public_range(
      0xA0000, 1, memory_type, address, length));

  std::vector<EmucapSnapshotSpec> snapshots;
  std::string error;
  assert(emucap_parse_snapshot_specs(
             R"({"snapshot":["ram:0x40:4","kram0:$20:2"]})",
             snapshots,
             error)
         == EmucapSnapshotParseStatus::valid);
  assert(snapshots.size() == 2);
  assert(snapshots[0].memory_type == "ram"
         && snapshots[0].address == 0x40
         && snapshots[0].length == 4);
  assert(snapshots[1].memory_type == "kram0"
         && snapshots[1].address == 0x20
         && snapshots[1].length == 2);
  assert(emucap_parse_snapshot_specs(
             R"({"snapshot":["ram:0x40:0"]})",
             snapshots,
             error)
         == EmucapSnapshotParseStatus::invalid);
  assert(emucap_parse_snapshot_specs(
             R"({"snapshot":["ram:0x40:4",]})",
             snapshots,
             error)
         == EmucapSnapshotParseStatus::invalid);
  return 0;
}
