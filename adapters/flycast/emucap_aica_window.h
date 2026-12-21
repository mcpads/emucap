#pragma once

#include "emucap_aica_trace.h"
#include <array>
#include <stdexcept>
#include <vector>

// Sampled at the interpreter's single opcode fetch, before its condition handler.
struct EmucapAicaRow {
    uint64_t ordinal, tick, reset;
    uint32_t pc, opcode, cpsr, spsr;
    bool condition;
    std::array<uint32_t,16> r;
};
struct EmucapAicaWindow {
    uint64_t epoch = 0, ordinal = 0, resets = 0, begin = 0, begin_tick = 0;
    size_t limit = 0;
    bool active = false, sealed = false;
    std::vector<EmucapAicaRow> rows;

    void new_epoch() {
        ++epoch;
        ordinal = resets = emucap_aica_work_cycles = 0;
        active = sealed = false;
        rows.clear();
    }
    void start(size_t capacity) {
        if (active || !capacity || capacity > 131072)
            throw std::invalid_argument("busy or invalid ARM7 row limit (1..131072)");
        rows.clear();
        rows.reserve(capacity);
        begin = ordinal;
        begin_tick = emucap_aica_work_cycles;
        limit = capacity;
        active = true;
        sealed = false;
    }
    void dispatch(uint64_t tick, uint32_t pc, uint32_t op, bool condition, uint32_t cpsr,
                  const aica::arm::reg_pair* regs) {
        const uint64_t sequence = ordinal++;
        if (!active || rows.size() == limit)
            return;
        EmucapAicaRow row{sequence,tick,resets,pc,op,cpsr,
                          regs[aica::arm::RN_SPSR].I,condition,{}};
        for (unsigned i=0; i<row.r.size(); ++i) row.r[i]=regs[i].I;
        rows.push_back(row);
    }
};
