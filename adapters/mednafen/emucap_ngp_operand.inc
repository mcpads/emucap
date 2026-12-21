// Included only inside the TLCS900H interpreter implementation. Instruction
// bytes call the core's qualified load functions, as do external bus masters.
extern "C" std::uint8_t emucap_ngp_pad_read(std::uint64_t ordinal, std::uint64_t tick,
    std::uint32_t pc, std::uint8_t opcode, std::uint32_t address, std::uint8_t width, std::uint8_t native);
std::uint32_t emucap_ngp_pad_operand(std::uint32_t address, std::uint8_t width, std::uint32_t value);

static inline uint8 loadB(uint32 address)
{
 const uint8 value = MDFN_IEN_NGP::loadB(address);
 if((address & 0xffffff) == 0x6f82) emucap_ngp_input_read(address, 1, value);
 if((address & 0xffffff) == 0xb0) return emucap_ngp_pad_operand(address, 1, value);
 return value;
}
static inline uint16 loadW(uint32 address)
{
 const uint16 value = MDFN_IEN_NGP::loadW(address);
 if(((0x6f82U - address) & 0xffffff) < 2) emucap_ngp_input_read(address, 2, value);
 if(((0xb0U - address) & 0xffffff) < 2) return emucap_ngp_pad_operand(address, 2, value);
 return value;
}
static inline uint32 loadL(uint32 address)
{
 const uint32 value = MDFN_IEN_NGP::loadL(address);
 if(((0x6f82U - address) & 0xffffff) < 4) emucap_ngp_input_read(address, 4, value);
 if(((0xb0U - address) & 0xffffff) < 4) return emucap_ngp_pad_operand(address, 4, value);
 return value;
}
