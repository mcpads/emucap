// Link the actual SIF observation inline implementation against a controlled
// FIFO fixture. Pass the patched upstream pcsx2 and common include directories.
#include <algorithm>
#include <cassert>
#include <array>
#include "EmuCapSif1.h"
struct MockFifo {
    u32 data[128]{};
    u32 size = 0, readPos = 0, writePos = 0;
};
struct { MockFifo fifo; } sif0, sif1;
bool EmuCapIOPPosition(u64 frame, u64*) { return frame == 10 || frame == 11; }
#include "EmuCapSif1.inl"

int main()
{
    setenv("EMUCAP_PCSX2_SIF1_OBSERVE", "1", 1);
    EmuCapSif1Reset();
    u64 f[EmuCapSifCursorWords];
    assert(EmuCapSifCursor(10, f));
    const u64 epoch = f[1];
    assert(!EmuCapSifArm(10, epoch + 1, 0, 512, f));
    assert(!EmuCapSifArm(10, epoch, 1, 512, f));
    assert(EmuCapSifArm(10, epoch, 0, 512, f));
    std::array<u32,128> batch{};
    for (unsigned repeat = 0; repeat < 2; repeat++) {
        for (u32 i = 0; i < 128; i++) sif0.fifo.data[i] = batch[i] = repeat*128 + i;
        EmuCapSif0Words(1, 0, 0, nullptr, 128);
        EmuCapSif0Words(3, 0, 0, batch.data(), 128);
    }
    EmuCapSifVSync(11);
    assert(EmuCapSifFinish(11, f) && f[2] == 512 && f[3] == 256 && f[4] == 256);
    u64 page[15];
    assert(EmuCapSifPage(epoch, 0, 1, page) && page[5] == 0);
    assert(EmuCapSifPage(epoch, 511, 1, page) && page[5] == 255 && page[6] == 384);
    assert(!EmuCapSifPage(epoch, 512, 1, page) && !EmuCapSifPage(epoch + 1, 0, 1, page));
    EmuCapSifClear();
    assert(EmuCapSifArm(10, epoch, 512, 2, f));
    EmuCapSif0Words(1, 0, 0, nullptr, 3);
    EmuCapSifVSync(11);
    assert(!EmuCapSifFinish(11, f) && !EmuCapSifPage(epoch, 512, 1, page));
    EmuCapSifClear();
    assert(EmuCapSifArm(10, epoch, 515, 2, f));
    EmuCapSifDisconnect();
    EmuCapSifVSync(11);
    assert(!EmuCapSifFinish(11, f) && !EmuCapSifPage(epoch, 515, 1, page));
}
