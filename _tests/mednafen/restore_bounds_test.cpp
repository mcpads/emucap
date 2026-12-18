// Use the Mednafen core language level, including in builds with NDEBUG.
#include "../../adapters/mednafen/emucap_restore_bounds.h"
#include <climits>

using namespace EmucapRestore;

static_assert(md_clocks(0, 0, 0), "legacy frame boundary");
static_assert(md_clocks(7000, 6950, 1001), "partially dispatched CPUs");
static_assert(md_clocks(313 * 3420, 0, (313 * 3420 + 6) / 7), "PAL");
static_assert(!md_clocks(-1, 0, 0) && !md_clocks(0, -1, 0), "negative ticks");
static_assert(!md_clocks(8, 7, 1) && !md_clocks(7, 8, 1), "ordering");
static_assert(!md_clocks(0, 0, INT_MAX), "check before scaling");
static_assert(md_sound(30, 30, 2, 1008) && md_sound(0, 0, 0, 1), "FM phase");
static_assert(!md_sound(30, 31, 2, 1) && !md_sound(30, 30, 3, 1), "audio ahead");
static_assert(!md_sound(30, 30, 2, 0) && !md_sound(30, 30, 2, 1009), "divider");
static_assert(within(515 * 198, ngp_limit) && !within(-1, ngp_limit), "NGP frame");
static_assert(within(256 * 256, wswan_limit) && !within(UINT_MAX, wswan_limit), "WS frame");
static_assert(audio_sample(99, 100) && !audio_sample(100, 100), "last sample");
static_assert(!audio_sample(0, -1) && !audio_sample(0, 0), "no buffer");
static_assert(!audio_sample(UINT64_C(1) << 32, 100), "preserve high bits");

static_assert(saturn_frame(0, 0, 0, 0, false, 0, 0, 240, 704, 480), "cold frame");
static_assert(saturn_frame(10, 8, 0, 224, false, 1, 240, 240, 704, 480), "NTSC crop");
static_assert(saturn_frame(0, 0, 0, 576, true, 1, 288, 288, 704, 576), "PAL interlace");
static_assert(!saturn_frame(-1, 0, 0, 240, false, 0, 0, 240, 704, 480), "origin");
static_assert(!saturn_frame(10, 0, 695, 240, false, 0, 0, 240, 704, 480), "width");
static_assert(!saturn_frame(10, 1, 0, INT_MAX, false, 0, 0, 240, 704, 480), "height");
static_assert(!saturn_frame(0, 0, 0, 480, true, 1, 241, 240, 704, 480), "next line");
static_assert(!saturn_frame(0, 0, 0, 480, true, 2, 0, 240, 704, 480), "field");
static_assert(!saturn_frame(0, 0, 0, 480, true, 0, 0, 240, 704, 479), "surface");
static_assert(saturn_divisor(61) && saturn_divisor(65) && !saturn_divisor(0), "SH-2");

int main() {}
