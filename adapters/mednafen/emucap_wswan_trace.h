#pragma once
#include <array>
#include "emucap_trace_position.h"

namespace MDFN_IEN_WSWAN {
struct EmucapWsFetch { std::uint32_t file_offset; std::uint8_t raw_byte, kind; };
bool emucap_ws_has_cartridge();
bool emucap_ws_cpu_ready();
bool emucap_ws_frame_ready();
void emucap_ws_rom_written(std::uint32_t index);
void emucap_ws_source(std::uint32_t index, std::uint8_t value, EmucapWsFetch& fetch);
std::uint8_t emucap_ws_read_opcode(std::uint32_t address, EmucapWsFetch& fetch);
EmucapCartridgeFetchFence emucap_ws_image();
EmucapCartridgeFetchFence emucap_ws_fetch_fence();

inline unsigned emucap_ws_latch_mask(unsigned selector) {
  return selector & 3 ? 15 : selector & 4 ? 14 : 0;
}
struct EmucapWsLatch {
  std::uint64_t ordinal, tick;
  std::uint32_t pc;
  std::uint8_t opcode, selector, native_latch;
  std::uint16_t buttons;
};
extern "C" std::uint8_t emucap_ws_latched(const EmucapWsLatch& event);
std::uint8_t emucap_ws_keypad_latch(std::uint8_t selector, std::uint16_t buttons, std::uint8_t latch);

struct EmucapWsInstruction {
  EmucapTracePosition position;
  std::uint32_t pc; // 20-bit physical bus address
  std::uint16_t ip, flags;
  std::uint8_t opcode;
  bool rep_refetch;
  const std::uint16_t* regs;     // AX CX DX BX SP BP SI DI
  const std::uint16_t* segments; // ES CS SS DS
  const std::uint8_t* banks;     // ports C0 through C3
  EmucapWsFetch fetch;
  const std::uint8_t* stream;
  unsigned stream_size;
};
using EmucapWsObserver = void (*)(const EmucapWsInstruction&);
EmucapTracePosition emucap_ws_position();
void emucap_ws_new_epoch();
void emucap_ws_first_after_load(EmucapWsObserver observer);
void emucap_ws_end_frame();
void emucap_ws_set_observer(EmucapWsObserver observer, bool fetches = false, bool stream = false);
const std::uint8_t* emucap_ws_banks();
}

namespace MDFN_IEN_WSWAN {
struct EmucapWsSoundOwner {
  std::uint64_t ordinal, tick;
  std::uint32_t pc;
  std::uint8_t opcode;
  bool valid;
};
struct EmucapWsSoundWrite {
  EmucapWsSoundOwner cpu;
  std::uint64_t tick, samples;
  std::uint16_t stored;
  std::uint8_t port, data;
};
struct EmucapWsWaveSample {
  std::uint64_t tick, volume_write;
  std::uint16_t address, period;
  std::uint8_t index, raw, nibble, volume, left, right;
  bool volume_known;
};
struct EmucapWsWaveHistory {
  std::array<EmucapWsSoundWrite,64> writes;
  std::array<EmucapWsWaveSample,64> samples;
  std::uint64_t write_count, sample_count, volume_index;
  bool volume_known, valid;
};
EmucapWsSoundOwner emucap_ws_sound_owner();
const EmucapWsWaveHistory& emucap_ws_wave_history();
void emucap_ws_wave_new_epoch();
struct EmucapWsDmaSink {
  std::uint8_t port, stored, serviced;
  std::int16_t left, right;
};
struct EmucapWsDmaHistory {
  std::array<std::array<std::uint8_t,59>,512> rows;
  std::array<std::uint8_t,32> digest;
  std::uint64_t count;
  bool valid;
};
using EmucapWsDmaRow = std::array<std::uint8_t,59>;
void emucap_ws_dma_set_observer(void (*observer)(const EmucapWsDmaRow&));
const EmucapWsDmaHistory& emucap_ws_dma_history();
void emucap_ws_dma_new_epoch();
void emucap_ws_dma_register_write(std::uint8_t port, std::uint8_t value, EmucapWsDmaSink& sink);

}
