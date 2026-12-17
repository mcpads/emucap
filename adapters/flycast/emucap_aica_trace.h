#pragma once
#include "hw/arm7/arm7.h"
#include <cstdint>

bool emucap_aica_interpreter_selected();
void emucap_aica_reset();
void emucap_aica_dispatch(uint64_t tick, uint32_t pc, uint32_t opcode, bool condition,
                          uint32_t cpsr, const aica::arm::reg_pair* regs);
extern uint64_t emucap_aica_work_cycles;

// Keep architecturally charged work separate from slice allocation and the
// SH4 interrupt race workaround, which may rewrite the scheduler debt mid-op.
struct EmucapAicaCharge {
    int& debt;
    explicit EmucapAicaCharge(int& budget) : debt(budget) {}
    void operator+=(int cost) { debt += cost; emucap_aica_work_cycles += cost; }
    void operator++(int) { *this += 1; }
};
