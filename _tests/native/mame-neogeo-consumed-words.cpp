// Build against the patched MAME src/emu directory.
#include "emucap_m68k_trace.h"
#include <cassert>

int main()
{
    emucap_m68k_trace trace;
    uint32_t regs[17] = {};
    trace.new_epoch();
    trace.command("fence", 7, 0, 100);
    assert(trace.word_command("wordstart", 7, 2, 100) == "7 0 100 1");
    trace.dispatch(100, 0x1000, 0x6000, 0x2000, regs, 16);
    assert(trace.consume_bcc_displacement(0xffff) == 0xffff);
    assert(trace.word_command("wordstart", 7, 2, 100) == "BAD_TRACE_REQUEST");
    assert(trace.word_command("wordpart", 0, 1, 100) == "TRACE_LOST");
    trace.dispatch(108, 0x1002, 0x6100, 0x2000, regs, 16);
    trace.command("fence", 8, 0, 112);
    assert(trace.command("finish", 0, 0, 112) == "8 2 112 1 2");
    assert(trace.word_command("wordpart", 0, 2, 112) == "0ffff10000");
    assert(trace.word_command("wordpart", 1, 2, 112) == "TRACE_LOST");
    trace.clear_words();
    trace.command("clear", 0, 0, 112);
    assert(trace.word_command("wordstart", 8, 2, 112) == "8 2 112 1");
    trace.dispatch(112, 0x1000, 0x6700, 0x2000, regs, 16);
    trace.consume_bcc_displacement(0);
    trace.consume_bcc_displacement(0);
    trace.command("fence", 9, 0, 120);
    assert(trace.command("finish", 0, 0, 120) == "TRACE_LOST");
    assert(trace.word_command("wordpart", 0, 1, 120) == "TRACE_LOST");
    trace.new_epoch();
    assert(trace.word_command("wordpart", 0, 1, 120) == "TRACE_LOST");
}
