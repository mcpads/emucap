// EIB1. All fixed fields are little endian. The caller owns epoch, frame and fence checks.
#pragma once

#include <algorithm>
#include <array>
#include <cstdint>
#include <cstring>
#include <limits>
#include <vector>

namespace emucap::instruction_block {
constexpr unsigned max_bytes = 24576;
constexpr unsigned max_rows = 4096;
constexpr unsigned header_bytes = 24;

template <unsigned Cells>
class Encoder {
    static_assert(Cells > 0 && Cells <= 512);
    std::array<uint32_t, Cells> last_{};
    std::vector<uint8_t> bytes_;
    uint64_t next_ = 0, tick_ = 0;
    uint32_t rows_ = 0;

    static uint8_t *varint(uint8_t *out, uint64_t value) {
        while (value >= 128) {
            *out++ = uint8_t(value) | 128;
            value >>= 7;
        }
        *out++ = uint8_t(value);
        return out;
    }

    void fixed(uint64_t value, unsigned width) {
        for (unsigned i = 0; i < width; ++i, value >>= 8)
            bytes_.push_back(uint8_t(value));
    }

public:
    explicit Encoder() { bytes_.reserve(max_bytes); }
    const std::vector<uint8_t>& bytes() const { return bytes_; }
    uint32_t rows() const { return rows_; }
    void clear() { bytes_.clear(); rows_ = 0; }

    bool append(uint64_t ordinal, uint64_t tick, const uint32_t *cells) {
        if (cells == nullptr || ordinal == std::numeric_limits<uint64_t>::max()) return false;
        if (rows_ == 0) {
            bytes_.insert(bytes_.end(), {'E','I','B','1'});
            fixed(Cells, 2);
            fixed(1, 2);
            fixed(ordinal, 8);
            fixed(tick, 8);
            for (unsigned i = 0; i < Cells; ++i) fixed(cells[i], 4);
        } else {
            if (rows_ == max_rows || next_ != ordinal || tick < tick_) return false;
            // A 2-byte index gap and 5-byte XOR are sufficient for each 32-bit cell.
            uint8_t changes[7 * Cells];
            uint8_t *cursor = changes;
            unsigned changed = 0, next_index = 0;
            for (unsigned base = 0; base < Cells; base += 8) {
                const unsigned end = std::min(base + 8, Cells);
                if (!std::memcmp(cells + base, last_.data() + base, (end-base)*sizeof(uint32_t))) continue;
                for (unsigned i = base; i < end; ++i) {
                    const uint32_t delta = last_[i] ^ cells[i];
                    if (!delta) continue;
                    cursor = varint(cursor, i-next_index);
                    cursor = varint(cursor, delta);
                    next_index = i+1;
                    ++changed;
                }
            }
            uint8_t prefix[12];
            uint8_t *end = varint(varint(prefix, tick-tick_), changed);
            if (bytes_.size() + (end-prefix) + (cursor-changes) > max_bytes) return false;
            bytes_.insert(bytes_.end(), prefix, end);
            bytes_.insert(bytes_.end(), changes, cursor);
            bytes_[6] = uint8_t(rows_ + 1);
            bytes_[7] = uint8_t((rows_ + 1) >> 8);
        }
        std::memcpy(last_.data(), cells, sizeof(uint32_t)*Cells);
        ++rows_;
        next_ = ordinal + 1;
        tick_ = tick;
        return true;
    }
};
} // namespace emucap::instruction_block
