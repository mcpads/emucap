#pragma once
#include <cstdint>
#include <array>

// Position sampled at native opcode dispatch or at a frame scheduler fence.
struct EmucapTracePosition {
  std::uint64_t ordinal;
  std::uint64_t tick;
  bool valid;
};

struct EmucapCartridgeFetchFence {
  std::uint64_t rows;
  std::array<std::uint8_t,32> digest;
  std::uint64_t image_bytes;
  std::array<std::uint8_t,32> image_digest;
  std::uint64_t stream_reads;
};
