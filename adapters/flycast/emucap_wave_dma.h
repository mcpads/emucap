#pragma once
#include "hw/holly/sb.h"
#include <cstdint>

struct EmucapWaveDma {
    static constexpr char EVENT[]="dreamcast_aica_wave_dma";
    static constexpr char FENCE[]="dreamcast_aica_wave_dma_fence";
    inline static uint64_t count=0,rows=0;
    inline static uint32_t src=0,dst=0,length=0;
    inline static bool active=false;
    static bool hardware_pending() {return (SB_ADST&1)!=0;}
    static void reset() {active=false;count=rows=0;}
};
