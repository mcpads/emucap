#ifndef EMUCAP_SNAPSHOT_H
#define EMUCAP_SNAPSHOT_H
#include <mednafen/mednafen.h>
#include <mednafen/hash/sha256.h>
#include "emucap_state_file.h"
#include <algorithm>
#include <array>
#include <vector>

// Native prefix followed by one bounded, digest-bound history record. Blocks are
// raster, filters, completed observation and optional active-frame output.
// Decode stages bytes only; participant preparation must precede guest mutation.
class EmucapSnapshot {
 public:
  using Blocks = std::array<std::vector<std::uint8_t>, 4>;
  using Identity = std::array<std::uint8_t, 32>;
  static constexpr std::size_t max_bytes = 512ULL * 1024 * 1024;
  std::size_t native_size = 0;
  bool history = false;
  bool md_frame_owner = false;
  bool pce_frame_owner = false;
  struct BoundaryOrigin {
    enum class Phase { None, Cpu, Frame };
    Phase phase = Phase::None;
    std::uint64_t tick = 0, frame = 0;
  } origin;
  Blocks blocks;
  Identity source_launch{};

  static Identity identity(const char* module, const std::uint8_t* content) {
    Identity result{};
    const auto length = std::strlen(module);
    if (!length || length >= 16) throw std::runtime_error("invalid snapshot module identity");
    std::memcpy(result.data(), module, length);
    std::memcpy(result.data() + 16, content, 16);
    return result;
  }

  static std::vector<std::uint8_t> encode(const std::uint8_t* native, std::size_t size,
                                         const Identity& identity, const Blocks& blocks, const std::uint8_t* frame_content = nullptr,
                                         const BoundaryOrigin* origin = nullptr,
                                         const Identity* pcfx_graph = nullptr, bool pcfx_accurate = false,
                                         const char* source_launch_id = nullptr) {
    EmucapStateFile::validate(native, size);
    const bool ngp = !std::memcmp(identity.data(), "ngp", 4);
    const bool psx = !std::memcmp(identity.data(), "psx", 4);
    const bool saturn = !std::memcmp(identity.data(), "ss", 3);
    const bool pcfx = !std::memcmp(identity.data(), "pcfx", 5) && origin;
    if (pcfx && (!source_launch_id || !*source_launch_id)) fail();
    if (pcfx != bool(pcfx_graph)) fail();
    if ((saturn || pcfx) && origin && origin->phase != BoundaryOrigin::Phase::Frame) fail();
    if (origin && (!frame_content || (!pcfx && !saturn && !psx && !ngp && std::memcmp(identity.data(), "wswan", 6)) ||
                   origin->phase == BoundaryOrigin::Phase::None)) fail();
    std::size_t total = size + header_size + 32 + (frame_content ? 32 : 0) + (origin ? 16 : 0) + (pcfx ? 65 : 0);
    for (unsigned i = 0; i < blocks.size(); ++i) {
      check_size(i, blocks[i].size());
      if (blocks[i].size() > max_bytes - total) fail();
      total += blocks[i].size();
    }
    std::vector<std::uint8_t> bytes;
    bytes.reserve(total);
    bytes.insert(bytes.end(), native, native + size);
    const char* magic = frame_content ? (identity[0] == 'p' ? "ECHPCFRM" : "ECHMDFRM") : "ECHSTATE";
    if (origin) {
      const bool cpu = origin->phase == BoundaryOrigin::Phase::Cpu;
      magic = pcfx ? "ECHFXFRM" : saturn ? "ECHSSFRM" : psx ? (cpu ? "ECHPSCPU" : "ECHPSFRM") : ngp ? (cpu ? "ECHNGCPU" : "ECHNGFRM") : (cpu ? "ECHWSCPU" : "ECHWSFRM");
    }
    bytes.insert(bytes.end(), magic, magic + 8);
    bytes.insert(bytes.end(), identity.begin(), identity.end());
    for (const auto& block : blocks)
      for (unsigned i = 0; i < 8; ++i) bytes.push_back(std::uint64_t(block.size()) >> (i * 8));
    if (frame_content) bytes.insert(bytes.end(), frame_content, frame_content + 32);
    if (origin) {
      for (auto value : {origin->tick, origin->frame})
        for (unsigned i = 0; i < 8; ++i) bytes.push_back(value >> (i * 8));
    }
    if (pcfx) {
      bytes.insert(bytes.end(), pcfx_graph->begin(), pcfx_graph->end());
      bytes.push_back(pcfx_accurate);
      const auto launch = Mednafen::sha256(source_launch_id, std::strlen(source_launch_id));
      bytes.insert(bytes.end(),launch.begin(),launch.end());
    }
    for (const auto& block : blocks) bytes.insert(bytes.end(), block.begin(), block.end());
    const auto digest = Mednafen::sha256(bytes.data(), bytes.size());
    bytes.insert(bytes.end(), digest.begin(), digest.end());
    return bytes;
  }

  static EmucapSnapshot decode(const std::uint8_t* bytes, std::size_t size,
                                const Identity& identity, const std::uint8_t* frame_content = nullptr,
                                const Identity* pcfx_graph = nullptr, bool pcfx_accurate = false) {
    if (size < 32 || size > max_bytes) fail();
    EmucapSnapshot result;
    result.native_size = word(bytes + 20, 4) & 0x7fffffff;
    if (result.native_size > size) fail();
    EmucapStateFile::validate(bytes, result.native_size);
    if (size == result.native_size) return result; // Explicit legacy native-only path.
    const auto* header = bytes + result.native_size;
    if (size - result.native_size < header_size + 32) fail();
    result.md_frame_owner = !std::memcmp(header, "ECHMDFRM", 8) && identity[0] == 'm' && identity[1] == 'd' && !identity[2];
    result.pce_frame_owner = !std::memcmp(header, "ECHPCFRM", 8) && !std::memcmp(identity.data(), "pce", 4);
    const bool pcfx = !std::memcmp(identity.data(), "pcfx", 5) && !std::memcmp(header, "ECHFXFRM", 8);
    if (pcfx) result.origin.phase = BoundaryOrigin::Phase::Frame;
    if (!std::memcmp(identity.data(), "ss", 3) && !std::memcmp(header, "ECHSSFRM", 8))
      result.origin.phase = BoundaryOrigin::Phase::Frame;
    if (!std::memcmp(identity.data(), "wswan", 6)) {
      if (!std::memcmp(header, "ECHWSCPU", 8)) result.origin.phase = BoundaryOrigin::Phase::Cpu;
      if (!std::memcmp(header, "ECHWSFRM", 8)) result.origin.phase = BoundaryOrigin::Phase::Frame;
    }
    if (!std::memcmp(identity.data(), "ngp", 4)) {
      if (!std::memcmp(header, "ECHNGCPU", 8)) result.origin.phase = BoundaryOrigin::Phase::Cpu;
      if (!std::memcmp(header, "ECHNGFRM", 8)) result.origin.phase = BoundaryOrigin::Phase::Frame;
    }
    if (!std::memcmp(identity.data(), "psx", 4)) {
      if (!std::memcmp(header, "ECHPSCPU", 8)) result.origin.phase = BoundaryOrigin::Phase::Cpu;
      if (!std::memcmp(header, "ECHPSFRM", 8)) result.origin.phase = BoundaryOrigin::Phase::Frame;
    }
    const bool phase_bound = result.origin.phase != BoundaryOrigin::Phase::None;
    const bool content_bound = result.md_frame_owner || result.pce_frame_owner || phase_bound;
    if ((!content_bound && std::memcmp(header, "ECHSTATE", 8))
        || std::memcmp(header + 8, identity.data(), identity.size())) fail();
    const auto digest = Mednafen::sha256(bytes, size - 32);
    if (std::memcmp(bytes + size - 32, digest.data(), 32))
      throw std::runtime_error("snapshot history digest differs");
    std::array<std::size_t, 4> lengths{};
    const std::size_t data_offset = result.native_size + header_size + (content_bound ? 32 : 0) + (phase_bound ? 16 : 0) + (pcfx ? 65 : 0);
    if (data_offset > size - 32 || (content_bound && (!frame_content ||
        std::memcmp(header + header_size, frame_content, 32)))) fail();
    if (pcfx && (!pcfx_graph || std::memcmp(header + header_size + 48, pcfx_graph->data(), 32) ||
                 header[header_size + 80] != pcfx_accurate)) fail();
    if (pcfx) std::copy_n(header + header_size + 81, 32, result.source_launch.begin());
    if (phase_bound) {
      result.origin.tick = word(header + header_size + 32, 8);
      result.origin.frame = word(header + header_size + 40, 8);
    }
    std::size_t cursor = data_offset;
    for (unsigned i = 0; i < lengths.size(); ++i) {
      const auto length = word(header + 40 + i * 8, 8);
      check_size(i, length);
      if (length > size - 32 - cursor) fail();
      lengths[i] = length;
      cursor += length;
    }
    if (cursor != size - 32) fail();
    cursor = data_offset;
    for (unsigned i = 0; i < lengths.size(); ++i) {
      result.blocks[i].assign(bytes + cursor, bytes + cursor + lengths[i]);
      cursor += lengths[i];
    }
    result.history = true;
    return result;
  }

 private:
  static constexpr std::size_t header_size = 72;
  static std::uint64_t word(const std::uint8_t* p, unsigned size) noexcept {
    std::uint64_t value = 0;
    for (unsigned i = 0; i < size; ++i) value |= std::uint64_t(p[i]) << (i * 8);
    return value;
  }
  static void check_size(unsigned index, std::uint64_t size) {
    const std::uint64_t limits[] = {256ULL * 1024 * 1024 + 128,
        128ULL * 1024 * 1024 + 40, 128ULL * 1024 * 1024 + 48, 4ULL * 1024 * 1024 + 84};
    if (size > limits[index] || (index != 3 && !size)) fail();
  }
  [[noreturn]] static void fail() { throw std::runtime_error("invalid snapshot history record"); }
};
#endif
