#!/usr/bin/env python3
"""Exercise the patched native clock's rebase, epoch and invalid-arithmetic behavior."""
import argparse
from pathlib import Path
import subprocess
import tempfile
root=Path(__file__).resolve().parents[2]
ad=root/'adapters/mednafen'
args = argparse.ArgumentParser(description=__doc__)
args.add_argument('--source', type=Path, default=ad/'work/mednafen')
s = (args.parse_args().source/'src/md/system.cpp').read_text()
# Extract the main CPU clock independently of the full auxiliary CPU implementation.
state = s[s.index('static EmucapMdClock clock_observation;'):s.index('static EmucapMdZ80Observer')]
state += s[s.index('static void clock_add(uint64& value, uint64 delta)\n{'):s.index('void MD_Suspend68K')]
functions = s[s.index('void emucap_md_set_instruction_observer('):s.index('EmucapMdSchedulerPosition emucap_md_scheduler_position(')]
functions += s[s.index('void emucap_md_opcode_dispatch('):]
code='''#include <cassert>
#include <limits>
#include "emucap_md_clock.h"
using uint64=std::uint64_t;
bool emucap_md_fetch_enabled = false;
EmucapMdFetch emucap_md_last_fetch{};
static uint64 md_fetch_rows = 0;
struct { template<typename T> void process_scalar(T) { assert(false); } } md_fetch_hash;
void emucap_md_pad_new_epoch() {}
void emucap_md_pad_dispatch(const void*, EmucapMdTracePosition, std::uint32_t, std::uint16_t) {}
void emucap_md_pad_leave(const void*) {}

namespace MDFN_IEN_MD {
struct M68K { enum { GSREG_SR=0, GSREG_USP=1, GSREG_SSP=2, GSREG_D0=8, GSREG_A0=16 }; };
struct CPU { int timestamp=0; unsigned GetRegister(unsigned i) { return i; } } Main68K;
'''+state+'}\n'+functions+'''
static unsigned observations;
static void observe(const EmucapMdInstruction& op) {
 ++observations;
 assert(op.position.valid && op.position.ordinal==1 && op.position.tick==9);
 assert(op.pc==0x200 && op.opcode==0x4e71 && op.d[0]==8 && op.a[7]==23);
}
int main() {
 using namespace MDFN_IEN_MD;
 CPU speculative;
 emucap_md_opcode_dispatch(&Main68K, 0, 0, 0);
 assert(emucap_md_trace_position().ordinal == 1);
 emucap_md_set_instruction_observer(observe);
 emucap_md_opcode_dispatch(&speculative, 9, 0x200, 0x4e71);
 assert(observations == 0 && emucap_md_trace_position().ordinal == 1);
 emucap_md_opcode_dispatch(&Main68K, 9, 0x200, 0x4e71);
 assert(observations == 1 && emucap_md_trace_position().ordinal == 2);
 emucap_md_set_instruction_observer(nullptr);
 emucap_md_clock_new_epoch();
 assert(emucap_md_trace_position().ordinal == 0);
 Main68K.timestamp=23; assert(emucap_md_clock().value==23);
 clock_add(clock_base,Main68K.timestamp); Main68K.timestamp=0;
 assert(emucap_md_clock().value==23);
 Main68K.timestamp=17; assert(emucap_md_clock().value==40);
 clock_base=uint64(1)<<32; assert(emucap_md_clock().value==(uint64(1)<<32)+17);
 CPU clone; emucap_md_exception(&clone,false); emucap_md_exception(&clone,true);
 assert(emucap_md_clock().exceptions==0 && emucap_md_clock().interrupts==0);
 emucap_md_exception(&Main68K,false); emucap_md_exception(&Main68K,true);
 assert(emucap_md_clock().exceptions==1 && emucap_md_clock().interrupts==1);
 emucap_md_clock_new_epoch();
 assert(emucap_md_clock().value==17 && emucap_md_clock().exceptions==0);
 Main68K.timestamp=-1; assert(!emucap_md_clock().valid);
 Main68K.timestamp=1; clock_base=std::numeric_limits<uint64>::max();
 assert(!emucap_md_clock().valid);
 clock_add(clock_base,1); Main68K.timestamp=0;
 assert(!emucap_md_clock().valid);
 emucap_md_clock_new_epoch(); assert(emucap_md_clock().valid);
}
'''
with tempfile.TemporaryDirectory(prefix='md-processor-clock-') as d:
 p=Path(d);(p/'test.cpp').write_text(code)
 subprocess.run(['clang++','-std=c++11','-O1','-fsanitize=address,undefined','-I',str(ad),str(p/'test.cpp'),'-o',str(p/'test')],check=True)
 subprocess.run([str(p/'test')],check=True)
print('PASS native clock rebasing, epoch reset, opcode ordinals, clone exclusion, negative timestamps and overflow')
