#pragma once
#include <array>
#include <cstdint>
struct EmucapCartridgeFetchFence;

// Native observations; deliberately excluded from guest save states.
struct EmucapMdClock {
  std::uint64_t value = 0;
  std::uint64_t exceptions = 0;
  std::uint64_t interrupts = 0;
  std::uint64_t idle_clocks = 0;
  std::uint64_t reset_entries = 0;
  bool valid = true;
};
EmucapMdClock emucap_md_clock();
void emucap_md_clock_new_epoch();
void emucap_md_exception(const void* cpu, bool interrupt);

struct EmucapMdTracePosition {
  std::uint64_t ordinal;
  std::uint64_t tick;
  bool valid;
};
struct EmucapMdFetch {
  std::uint32_t bus = 0, offset = 0;
  std::uint8_t kind = 0, bank = 0;
};
extern bool emucap_md_stream_enabled;
void emucap_md_trace_stream(bool enable);
void emucap_md_stream_read(const void* cpu, std::int32_t before, std::uint16_t word, bool discarded);
void emucap_md_stream_finish(const void* cpu);
extern bool emucap_md_fetch_enabled;
extern EmucapMdFetch emucap_md_last_fetch;
std::uint32_t emucap_md_image_size();
void emucap_md_trace_fetches(bool enable);
EmucapCartridgeFetchFence emucap_md_fetch_fence();
struct EmucapMdInstruction {
  EmucapMdTracePosition position;
  std::uint32_t pc, usp, ssp;
  std::uint16_t opcode, sr;
  std::uint32_t d[8], a[8];
  EmucapMdFetch fetch;
  const std::uint8_t* stream_bytes = nullptr;
  unsigned stream_size = 0;
};
using EmucapMdInstructionObserver = void (*)(const EmucapMdInstruction&);
const std::uint8_t* emucap_md_source_digest();
bool emucap_md_frame_clocks_rebased();
void emucap_md_first_after_load(EmucapMdInstructionObserver observer);
void emucap_md_set_instruction_observer(EmucapMdInstructionObserver observer);
EmucapMdTracePosition emucap_md_trace_position();
void emucap_md_opcode_dispatch(const void* cpu, std::int32_t before_fetch,
                               std::uint32_t pc, std::uint16_t opcode);

// Bounded diagnostic history, cleared with the clock epoch. An accepted interrupt carries the
// ordinal of the handler's first dispatch; an RTE carries its own dispatch ordinal.
struct EmucapMdAcceptedIrq {
  EmucapMdTracePosition before, after;
  std::uint32_t interrupted_pc, handler_pc, frame;
  std::uint16_t saved_sr, handler_sr;
  std::uint8_t level, vector;
};
struct EmucapMdRte {
  EmucapMdTracePosition position;
  std::uint32_t frame, return_pc;
  std::uint16_t sr_before, restored_sr;
};
struct EmucapMdIrqHistory {
  std::array<EmucapMdAcceptedIrq, 16> accepted_recent{};
  std::array<EmucapMdRte, 16> rte_recent{};
  std::uint64_t accepted = 0, returns = 0;
  bool valid = true;
};
const EmucapMdIrqHistory& emucap_md_irq_history();
// Exactly one of accepted and rte is set; index counts that kind within the clock epoch.
struct EmucapMdServiceEvent {
  std::uint64_t index;
  const EmucapMdAcceptedIrq* accepted;
  const EmucapMdRte* rte;
};
using EmucapMdServiceObserver = void (*)(const EmucapMdServiceEvent&);
void emucap_md_set_service_observer(EmucapMdServiceObserver observer);
void emucap_md_interrupt_accepted(const void* cpu, std::int32_t start, std::int32_t end, unsigned vector,
                                  std::uint32_t interrupted_pc, std::uint16_t saved_sr,
                                  std::uint32_t handler_pc, std::uint16_t handler_sr, std::uint32_t frame);
void emucap_md_rte(const void* cpu, std::int32_t end, std::uint32_t frame, std::uint16_t sr_before,
                   std::uint16_t restored_sr, std::uint32_t return_pc);

struct EmucapFuseZ80Instruction {
  EmucapMdTracePosition position;
  std::uint16_t pc, af, bc, de, hl, af2, bc2, de2, hl2, ix, iy, sp;
  std::uint8_t opcode, i, r, im;
  bool iff1, iff2;
  std::uint32_t bank;
};
using EmucapMdZ80Instruction = EmucapFuseZ80Instruction;
struct EmucapMdZ80Status {
  EmucapMdTracePosition position;
  std::uint64_t halt_refreshes, irq_entries;
  bool reset_asserted, bus_requested, halted;
};
using EmucapMdZ80Observer = void (*)(const EmucapMdZ80Instruction&);
EmucapMdZ80Status emucap_md_z80_status();
void emucap_md_z80_set_observer(EmucapMdZ80Observer observer);

struct EmucapMdSchedulerPosition {
  EmucapMdTracePosition frontier;
  EmucapMdTracePosition m68k;
  EmucapMdZ80Status z80;
};
EmucapMdSchedulerPosition emucap_md_scheduler_position();

struct EmucapMdPadState {
  std::uint16_t buttons = 0;
  std::uint32_t timeout = 0;
  std::int32_t previous_master_timestamp = 0;
  std::uint8_t count = 0;
  bool th = false, compat = false;
};
struct EmucapMdPadPosition {
  std::uint64_t transactions = 0, reads = 0, topology = 0;
  bool direct = false, valid = false;
};
struct EmucapMdPadTransaction {
  EmucapMdPadPosition position;
  EmucapMdTracePosition owner;
  std::uint64_t master_tick = 0;
  std::uint32_t pc = 0, address = 0;
  std::uint16_t opcode = 0, applied = 0;
  EmucapMdPadState before, after;
  std::uint8_t kind = 0, width = 0, value = 0, bus = 0, data = 0, control = 0;
  bool owner_valid = false, response_seen = false;
};
using EmucapMdPadObserver = void (*)(const EmucapMdPadTransaction &);
using EmucapMdPadSupply = std::uint16_t (*)(std::uint16_t selector, std::uint16_t native_word);
void emucap_md_pad_set_observer(EmucapMdPadObserver, EmucapMdPadSupply);
EmucapMdPadPosition emucap_md_pad_position();
void emucap_md_pad_new_epoch();
void emucap_md_pad_dispatch(const void*, EmucapMdTracePosition, std::uint32_t, std::uint16_t);
void emucap_md_pad_leave(const void*);

struct EmucapMdBusEvent {
  std::uint64_t ordinal, next_scheduler_ordinal, owner_ordinal, m68k_tick;
  std::uint32_t pc, address;
  std::uint16_t opcode, data;
  std::uint8_t kind, width, before, after;
  bool valid;
};
struct EmucapMdBusFence {
  std::uint64_t ordinal;
  std::array<std::uint8_t, 32> digest;
  std::uint8_t state;
  bool valid;
};
using EmucapMdBusObserver = void (*)(const EmucapMdBusEvent&);
void emucap_md_set_bus_observer(EmucapMdBusObserver observer);
EmucapMdBusFence emucap_md_bus_fence();

struct EmucapMdFmWrite {
  std::uint64_t ordinal, owner_ordinal, scheduler_ordinal, owner_tick, master_tick;
  std::uint16_t pc, address, latch;
  std::uint8_t opcode, data, kind;
  std::int32_t frame_tick, samples_run, next_sample_in;
  int stored; // actual YM backing byte, or -1 when nothing was stored
  bool owner_valid;
};
struct EmucapMdFmHistory {
  std::array<EmucapMdFmWrite,64> recent;
  std::uint64_t count;
  bool valid;
};
const EmucapMdFmHistory& emucap_md_fm_history();
void emucap_md_fm_write(std::uint16_t address, std::uint8_t data, std::uint16_t latch,
                        std::uint8_t kind, int stored, int samples_run, int next_sample_in);

struct EmucapMdFmFence {
  std::uint64_t ordinal;
  std::array<std::uint8_t,32> digest;
  bool valid;
};
using EmucapMdFmObserver = void (*)(const EmucapMdFmWrite&);
void emucap_md_set_fm_observer(EmucapMdFmObserver observer);
EmucapMdFmFence emucap_md_fm_fence();
