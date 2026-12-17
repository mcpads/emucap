#pragma once
#include <cstdint>
#include <vector>
#include <utility>

// Origin of a reply in the native pending DMA queue. The legacy state format
// serializes the destination and words only. A deserialized reply is unclassified.
struct EmucapMapleReply {
    uint32_t first;
    std::vector<uint32_t> second;
    bool identified = false;
    bool pad = false;
    bool swapped = false;
    uint32_t descriptor = 0, request = 0;
    uint64_t sample_tick = 0;
    EmucapMapleReply(uint32_t destination, std::vector<uint32_t> words)
        : first(destination), second(std::move(words)) {}
};
extern std::vector<EmucapMapleReply> mapleDmaOut;
extern uint64_t emucap_maple_save_offset, emucap_maple_load_offset;
extern uint64_t emucap_maple_count;
uint64_t emucap_maple_clock();
bool emucap_maple_identified_queue();
bool emucap_maple_standard_pad();
void emucap_maple_commit(const EmucapMapleReply&, uint32_t* ram);
