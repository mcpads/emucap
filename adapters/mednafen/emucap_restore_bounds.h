#pragma once
#include <cstdint>

// Frame-local hardware counters, in each device's own clock domain.
// Legacy frame-boundary saves omit the new clocks and load them as zero.
namespace EmucapRestore
{
constexpr bool within(std::int64_t tick, std::int64_t end)
{
 return tick >= 0 && tick <= end;
}

// PAL has the longest frame. Allow the instruction crossing the last line.
constexpr std::int32_t md_limit = (313 + 1) * 3420;
constexpr bool md_clocks(std::int32_t master, std::int32_t z80, std::int32_t m68k)
{
 return within(m68k, md_limit / 7) && within(master, 7LL * m68k) && within(z80, master);
}

constexpr bool md_sound(std::int32_t master, std::int32_t fm, std::int32_t psg, std::int32_t divider)
{
 return within(fm, master) && within(psg, master / 15) && divider >= 1 && divider <= 72 * 7 * 2;
}

// Both LCD controllers have an 8-bit vertical total. Include one line of slack.
constexpr std::int32_t ngp_limit = (256 + 1) * 515;
constexpr std::int32_t wswan_limit = (256 + 1) * 256;

constexpr bool audio_sample(std::uint64_t index, std::int32_t size)
{
 return size > 0 && index < static_cast<std::uint64_t>(size);
}

// VDP2 writes variable-width scanlines using the overscan offset, even when
// DisplayRect.w is zero. Check the full backing surface as well as the crop.
constexpr bool saturn_frame(std::int32_t x, std::int32_t y, std::int32_t w, std::int32_t h,
                            bool interlace, int field, unsigned next_line, unsigned lines,
                            std::int32_t width, std::int32_t height)
{
 return (lines == 240 || lines == 288) && next_line <= lines &&
        width >= 704 && height >= static_cast<std::int32_t>(lines * 2) &&
        (x == 0 || x == 10) && within(w, 704 - x) &&
        within(field, 1) && (!interlace || (h > 0 && !(y & 1) && !(h & 1))) &&
        within(y, lines << interlace) && within(h, static_cast<int>(lines << interlace) - y);
}

constexpr bool saturn_divisor(std::int32_t divisor)
{
 return divisor == 61 || divisor == 65;
}
}
