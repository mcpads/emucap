// SPDX-License-Identifier: GPL-2.0-or-later
#pragma once

#include <algorithm>
#include <cstdint>
#include <vector>

#include "Core/EmuCapInstructionBlock.h"
#include "Core/EmuCapPPCDispatch.h"

namespace EmuCap::PowerPCDispatch
{
struct Block
{
  u64 ordinal;
  u64 tick;
  u32 rows;
  std::vector<u8> data;
};

// One CPU-owned VI interval. The controller can read the blocks only on
// the other side of the native stepping/park lock.
class Field
{
public:
  static constexpr u64 MaxRows = 32'000'000;
  static constexpr size_t MaxEncodedBytes = 512 * 1024 * 1024;

  void Begin(u64 first, size_t byte_limit)
  {
    m_first = first;
    m_count = 0;
    m_sealed_bytes = 0;
    m_byte_limit = std::min(byte_limit, MaxEncodedBytes);
    m_error = nullptr;
    m_blocks.clear();
    m_encoder.clear();
  }

  void Append(u64 ordinal, u64 tick, const Cells& cells)
  {
    if (m_error)
      return;
    if (ordinal < m_first || ordinal - m_first != m_count || m_count >= MaxRows ||
        (m_count && tick < m_last_tick))
    {
      Fail("native dispatch order, tick or row bound violated");
      return;
    }
    if (!m_encoder.append(ordinal, tick, cells.data()))
    {
      Seal();
      if (m_error)
        return;
      if (!m_encoder.append(ordinal, tick, cells.data()))
      {
        Fail("native dispatch block encoder refused a first row");
        return;
      }
    }
    if (m_encoder.rows() == 1)
    {
      m_block_first = ordinal;
      m_block_tick = tick;
    }
    m_last_tick = tick;
    ++m_count;
  }

  void Seal()
  {
    if (m_error || !m_encoder.rows())
      return;
    const auto& data = m_encoder.bytes();
    if (data.size() > m_byte_limit - m_sealed_bytes)
    {
      Fail("encoded PowerPC field exceeded its byte bound");
      return;
    }
    m_blocks.push_back({m_block_first, m_block_tick, m_encoder.rows(), data});
    m_sealed_bytes += data.size();
    m_encoder.clear();
  }

  void Fail(const char* why)
  {
    if (!m_error)
      m_error = why;
  }

  const char* Error() const { return m_error; }
  const std::vector<Block>& Blocks() const { return m_blocks; }
  u64 Rows() const { return m_count; }

private:
  emucap::instruction_block::Encoder<Count> m_encoder;
  std::vector<Block> m_blocks;
  u64 m_first = 0, m_count = 0, m_last_tick = 0, m_block_first = 0, m_block_tick = 0;
  size_t m_sealed_bytes = 0, m_byte_limit = 0;
  const char* m_error = nullptr;
};
}  // namespace EmuCap::PowerPCDispatch
