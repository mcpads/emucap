// Compile as C++11, the Mednafen core language level.
#include "../../adapters/mednafen/emucap_saturn_sound_writer.h"
#include <cassert>
using MDFN_IEN_SS::SoundRamWriters;
int main()
{
 SoundRamWriters ram;
 const unsigned high = 0x05a7fffe;
 ram.store(1, high, 2, 0x1234, 10);
 auto full = ram.fetch(0x7fffe, 0x1234);
 assert(full.byte[0].kind == 1 && full.byte[1].order == full.byte[0].order);
 // A malformed word ending past RAM cannot index the adjacent page.
 ram.store(2, high + 1, 2, 0x3456, 12);
 auto partial = ram.fetch(0x7fffe, 0x1234);
 assert(partial.byte[0].order == full.byte[0].order && !partial.byte[1].kind);
 ram.store(3, high + 1, 1, 0x34, 14);
 auto split = ram.fetch(0x7fffe, 0x1234);
 assert(split.byte[1].kind == 3 && split.byte[0].order < split.byte[1].order);
 assert(split.byte[1].order < split.order);
 // An unclassified identical write, including a commit with invalid clock,
 // only reaches the common RAM invalidator. Fetch must lose that owner.
 ram.invalidate(0x7fffe, 1);
 assert(!ram.fetch(0x7fffe, 0x1234).byte[0].kind);
 // No wrap at the end of the real 512 KiB; no alias by masking a different bus.
 assert(!ram.fetch(0xffffe, 0x1234).order);
 ram.store(1, 0x07a7fffe, 2, 0x1234, 15);
 assert(!ram.fetch(0x7fffe, 0x1234).byte[1].kind);
 ram.store(5, high, 2, 0x1234, 16);
 assert(!ram.fetch(0x7fffe, 0x1235).byte[1].kind);
 ram.clear();
 assert(!ram.fetch(0x7fffe, 0x1234).byte[0].kind);
}
