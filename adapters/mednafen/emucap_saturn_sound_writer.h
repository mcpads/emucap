#pragma once
#include <array>
#include <cstdint>
#include <memory>

namespace MDFN_IEN_SS {
// kind 1/2: master/slave SH-2 external bus; 3/4/5: SCU DMA levels 0/1/2; 6: local sound CPU bus; 7: SCSP register-to-RAM DMA.
// A byte retains the transaction that last serviced it, even for equal data.
struct SoundRamWriter {
 std::uint64_t order = 0, tick = 0;
 std::uint64_t owner_ordinal = UINT64_MAX;
 std::uint32_t bus_address = 0, owner_pc = 0;
 std::uint16_t owner_opcode = 0, scsp_register = 0, register_value = 0;
 bool dma_gate = false;
 std::uint16_t value = 0;
 std::uint8_t kind = 0, bytes = 0;
};
struct SoundFetchOrigin {
 std::uint64_t order = 0;
 SoundRamWriter byte[2]{};
};
class SoundRamWriters {
 using Page = std::array<SoundRamWriter, 256>;
 std::array<std::unique_ptr<Page>, 2048> pages{};
 std::uint64_t sequence = 0;
 bool advance() { return sequence != UINT64_MAX && ++sequence != UINT64_MAX; }
public:
 void clear() {
  for(auto& page : pages) page.reset();
  sequence = 0;
 }
 void invalidate(std::uint32_t addr, unsigned n) {
  while(n-- && addr < 0x80000) {
   if(auto& page = pages[addr >> 8]) (*page)[addr & 255] = {};
   ++addr;
  }
 }
 void store(unsigned kind, std::uint32_t bus, unsigned n, unsigned value, std::uint64_t tick,
            std::uint64_t ordinal = UINT64_MAX, std::uint32_t pc = 0, std::uint16_t opcode = 0) {
  SoundRamWriter writer;
  writer.kind = kind;
  writer.bytes = n;
  writer.bus_address = bus;
  writer.value = value;
  writer.tick = tick;
  writer.owner_ordinal = ordinal;
  writer.owner_pc = pc;
  writer.owner_opcode = opcode;
  record(writer, n);
 }
 void store_dma(std::uint32_t address, std::uint16_t committed, std::uint16_t reg,
                std::uint16_t supplied, bool gate, std::uint32_t counter) {
  SoundRamWriter writer;
  writer.kind = 7;
  writer.bytes = 2;
  writer.bus_address = address;
  writer.value = committed;
  writer.tick = counter;
  writer.scsp_register = reg;
  writer.register_value = supplied;
  writer.dma_gate = gate;
  record(writer, 2);
 }
private:
 void record(const SoundRamWriter& writer, unsigned n) {
  const auto bus = writer.bus_address;
  const auto kind = writer.kind;
  const unsigned addr = bus & 0x1fffff;
  if(addr >= 0x80000) return;
  // Never cross the real RAM aperture or invent an aligned word transfer.
  const bool local = (kind == 6 || kind == 7) && bus < 0x80000;
  const bool external = kind >= 1 && kind <= 5 && bus >= 0x05a00000 && bus < 0x05a80000;
  if((n != 1 && n != 2) || addr + n > 0x80000 || (n == 2 && (addr & 1))
     || (!local && !external) || !advance()) {
   invalidate(addr, n);
   return;
  }
  for(unsigned i = 0; i < n; i++) {
   auto& page = pages[(addr + i) >> 8];
   if(!page) page.reset(new Page());
   auto& w = (*page)[(addr + i) & 255];
   w = writer;
   w.order = sequence;
  }
 }
public:
 SoundFetchOrigin fetch(std::uint32_t pc, std::uint16_t opcode) {
  SoundFetchOrigin out;
  if(pc >= 0x80000 || (pc & 1) || !advance()) return out;
  out.order = sequence;
  for(unsigned i = 0; i < 2; i++) {
   if(auto& page = pages[(pc + i) >> 8]) {
    const auto& w = (*page)[(pc + i) & 255];
    const unsigned shift = (w.bytes == 2 && !i) ? 8 : 0;
    if(w.kind && ((w.value >> shift) & 255) == ((opcode >> (8 * (1-i))) & 255)) out.byte[i] = w;
   }
  }
  return out;
 }
};
void emucap_ss_sound_ram_invalidate(std::uint32_t address, unsigned bytes);
void emucap_ss_sound_ram_store(unsigned kind, std::uint32_t address, unsigned bytes, unsigned value, std::uint64_t tick);
const SoundFetchOrigin& emucap_ss_sound_origin(std::uint64_t ordinal);
}
