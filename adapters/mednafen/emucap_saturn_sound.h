#pragma once
#include <cstdint>

namespace MDFN_IEN_SS {
struct SaturnSoundInstruction {
 std::uint64_t tick;
 std::uint32_t pc, opcode, sr, usp, ssp, d[8], a[8];
};
struct SaturnSoundHistory {
 static constexpr unsigned capacity = 256;
 SaturnSoundInstruction rows[capacity]{};
 std::uint64_t next = 0, resets = 0, enables = 0, disables = 0;
 bool valid = true;
};
using SaturnSoundObserver = void (*)(std::uint64_t, const SaturnSoundInstruction&);
void emucap_ss_sound_observe(SaturnSoundObserver observer);
bool emucap_ss_sound_reset_pending();
const SaturnSoundHistory& emucap_ss_sound_history();
std::uint64_t emucap_ss_sound_tick();
bool emucap_ss_sound_enabled();
bool emucap_ss_sound_stopped();
void emucap_ss_sound_new_epoch();
}
