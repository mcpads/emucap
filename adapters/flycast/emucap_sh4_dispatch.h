#pragma once

#include "hw/sh4/sh4_if.h"

#include <algorithm>
#include <cstdint>
#include <cstring>
#include <string>

// Architecturally visible register bits at opcode dispatch. Flycast swaps the
// active and alternate register banks in the context as its mode changes.
struct EmucapSh4Dispatch {
	uint64_t ordinal, epoch, frame, tick;
	uint32_t pc, opcode, slot_kind, fetch_sr;
	uint32_t sr, fpscr, pr, gbr, vbr, ssr, spc, sgr, dbr, fpul, mach, macl;
	uint32_t r[16], r_bank[8], fr[16], xf[16];

	void capture(Sh4Context& ctx, uint16_t op, uint8_t slot, uint32_t instruction_fetch_sr,
	             uint64_t sequence, uint64_t clock_epoch, uint64_t frame_number, uint64_t clock) {
		ordinal = sequence;
		epoch = clock_epoch;
		frame = frame_number;
		tick = clock;
		pc = ctx.pc - 2;
		opcode = op;
		slot_kind = slot;
		fetch_sr = instruction_fetch_sr;
		sr = ctx.sr.getFull();
		fpscr = ctx.fpscr.full;
		pr = ctx.pr;
		gbr = ctx.gbr;
		vbr = ctx.vbr;
		ssr = ctx.ssr;
		spc = ctx.spc;
		sgr = ctx.sgr;
		dbr = ctx.dbr;
		fpul = ctx.fpul;
		mach = ctx.mac.h;
		macl = ctx.mac.l;
		std::copy_n(ctx.r, 16, r);
		std::copy_n(ctx.r_bank, 8, r_bank);
		static_assert(sizeof(fr) == sizeof(ctx.fr) && sizeof(xf) == sizeof(ctx.xf),
		              "SH4 floating-point bank width changed");
		std::memcpy(fr, ctx.fr, sizeof(fr));
		std::memcpy(xf, ctx.xf, sizeof(xf));
	}

	std::string cells_le() const {
		const uint32_t summary[]{pc, opcode, slot_kind, fetch_sr, sr, fpscr, pr, gbr,
			vbr, ssr, spc, sgr, dbr, fpul, mach, macl};
		std::string hex;
		hex.reserve(72 * 8);
		const auto add = [&](const auto& bank) {
			constexpr char digits[] = "0123456789abcdef";
			for (uint32_t value : bank)
				for (unsigned i = 0; i < 4; ++i, value >>= 8) {
					hex += digits[(value >> 4) & 15];
					hex += digits[value & 15];
				}
		};
		add(summary); add(r); add(r_bank); add(fr); add(xf);
		return hex;
	}

	std::string registers_json() const {
		std::string out = "{\"sr\":" + std::to_string(sr) + ",\"fpscr\":" + std::to_string(fpscr)
			+ ",\"pr\":" + std::to_string(pr) + ",\"gbr\":" + std::to_string(gbr)
			+ ",\"vbr\":" + std::to_string(vbr) + ",\"ssr\":" + std::to_string(ssr)
			+ ",\"spc\":" + std::to_string(spc) + ",\"sgr\":" + std::to_string(sgr)
			+ ",\"dbr\":" + std::to_string(dbr) + ",\"fpul\":" + std::to_string(fpul)
			+ ",\"mach\":" + std::to_string(mach) + ",\"macl\":" + std::to_string(macl);
		append_bank(out, "r", r);
		append_bank(out, "r_bank", r_bank);
		append_bank(out, "fr", fr);
		append_bank(out, "xf", xf);
		return out + "}";
	}

private:
	template<size_t N>
	static void append_bank(std::string& out, const char* name, const uint32_t (&bank)[N]) {
		out += ",\"";
		out += name;
		out += "\":[";
		for (size_t i = 0; i < N; ++i) {
			if (i) out += ',';
			out += std::to_string(bank[i]);
		}
		out += ']';
	}
};
