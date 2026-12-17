// A device-backed first-byte read may reach the VDP fence before returning the opcode.
#include "EmucapZ80Trace.hh"

#include <cassert>
#include <string_view>

using namespace openmsx;

int main()
{
	CPURegs regs(false);
	regs.setPC(0x4567);
	regs.setAF(0x1234);
	regs.setBC(0); regs.setDE(0); regs.setHL(0);
	regs.setAF2(0); regs.setBC2(0); regs.setDE2(0); regs.setHL2(0);
	regs.setIX(0); regs.setIY(0); regs.setSP(0);
	regs.setI(0); regs.setR(0x80); regs.setIM(0);
	regs.setIFF1(false); regs.setIFF2(false);
	EmucapZ80Trace trace;
	auto slots = [](unsigned page) {
		assert(page == 1);
		return std::pair{uint8_t(3), uint8_t(2)};
	};
	trace.newEpoch();
	trace.begin(regs, 10, slots); // Guest dispatch before recording.
	trace.fetched(0x00);
	trace.fence(1, 20);
	const auto first = trace.position(20);
	trace.start(1, 1, 20);
	trace.begin(regs, 21, slots);
	trace.fence(2, 22);
	try {
		trace.finish();
		assert(false);
	} catch (const CommandException&) {}
	trace.fetched(0xdd);
	assert(trace.position(24).ordinal == first.ordinal + 1);
	assert(trace.position(24).tick == 22);
	try {
		trace.position(21);
		assert(false);
	} catch (const CommandException&) {}
	const auto row = trace.part(0, 1);
	assert(row.size() == 92);
	assert(trace.part(0, 1, true) == row + "0302");
	assert(row.starts_with("010000000000000015000000000000006745dd3412"));
	assert(row.substr(42 * 2, 2) == "80");
	trace.clear();
	trace.start(2, 1, 22);
	trace.begin(regs, 23, slots);
	try {
		trace.position(23);
		assert(false);
	} catch (const CommandException&) {}
	trace.fetched(0x01);
	trace.begin(regs, 24, slots);
	trace.fetched(0x02);
	trace.fence(3, 25);
	try {
		trace.finish();
		assert(false);
	} catch (const CommandException&) {}
	trace.newEpoch();
	trace.fence(1, 10);
	assert(trace.position(10).epoch > first.epoch && trace.position(10).ordinal == 0);

	// The same opcode can be served by either raw bank, padding, another cache or a device.
	const std::array<uint8_t, 4> image{0xc9, 0xc9, 0xc9, 0xc9};
	const std::array<uint8_t, 1> other{0xc9};
	trace.start(1, 5, 10);
	trace.bindRom(image.data(), 2, image.size(), 4);
	for (const uint8_t* source : std::array<const uint8_t*, 5>{
	         &image[0], &image[1], &image[3], &other[0], nullptr}) {
		trace.begin(regs, 11, slots);
		trace.fetched(0xc9, source);
	}
	trace.fence(2, 12);
	for (auto [i, suffix] : std::array<std::pair<int, std::string_view>, 5>{
	         {{0, "010000000004"}, {1, "010100000004"}, {2, "020000000004"},
	          {3, "000000000004"}, {4, "030000000004"}}}) {
		assert(trace.part(i, 1, true, true) == trace.part(i, 1, true) + std::string(suffix));
	}
}
