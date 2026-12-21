// SPDX-License-Identifier: GPL-2.0-or-later
#pragma once

#include <algorithm>
#include <array>

#include "Core/PowerPC/MMU.h"
#include "Core/PowerPC/PowerPC.h"

namespace EmuCap::PowerPCDispatch
{
// Layout of dolphin_ppc_instruction_block/v1. Each 64-bit FPR lane is
// represented by low and high 32-bit words regardless of host endianness.
enum Cell : size_t
{
  PC, Opcode, PhysicalPC, Translation, MSR, CR, XER, LR, CTR, FPSCR, SRR0, SRR1,
  GPR, Paired = GPR + 32, GQR = Paired + 128, Segment = GQR + 8,
  HID0 = Segment + 16, HID2, HID4, DAR, DSISR, SDR1, HasReservation, ReservationAddress, PVR,
  IBAT, DBAT = IBAT + 16, Count = DBAT + 16
};
static_assert(Count == 237);
using Cells = std::array<u32, Count>;

inline void Capture(const ::PowerPC::PowerPCState& p, const ::PowerPC::TryReadInstResult& fetch,
                    Cells& cells)
{
  cells[PC] = p.pc;
  cells[Opcode] = fetch.hex;
  cells[PhysicalPC] = fetch.physical_address;
  cells[Translation] = !p.msr.IR ? 0 : fetch.from_bat ? 1 : 2;
  cells[MSR] = p.msr.Hex;
  cells[CR] = p.cr.Get();
  cells[XER] = p.GetXER().Hex;
  cells[LR] = p.spr[SPR_LR];
  cells[CTR] = p.spr[SPR_CTR];
  cells[FPSCR] = p.fpscr.Hex;
  cells[SRR0] = p.spr[SPR_SRR0];
  cells[SRR1] = p.spr[SPR_SRR1];
  std::copy_n(p.gpr, 32, cells.begin() + GPR);
  for (size_t i = 0; i < 32; ++i)
  {
    const u64 low = p.ps[i].PS0AsU64();
    const u64 high = p.ps[i].PS1AsU64();
    cells[Paired + i * 4] = static_cast<u32>(low);
    cells[Paired + i * 4 + 1] = static_cast<u32>(low >> 32);
    cells[Paired + i * 4 + 2] = static_cast<u32>(high);
    cells[Paired + i * 4 + 3] = static_cast<u32>(high >> 32);
  }
  std::copy_n(p.spr + SPR_GQR0, 8, cells.begin() + GQR);
  std::copy(p.sr.begin(), p.sr.end(), cells.begin() + Segment);
  cells[HID0] = p.spr[SPR_HID0];
  cells[HID2] = p.spr[SPR_HID2];
  cells[HID4] = p.spr[SPR_HID4];
  cells[DAR] = p.spr[SPR_DAR];
  cells[DSISR] = p.spr[SPR_DSISR];
  cells[SDR1] = p.spr[SPR_SDR];
  cells[HasReservation] = p.reserve;
  cells[ReservationAddress] = p.reserve ? p.reserve_address : 0;
  cells[PVR] = p.spr[SPR_PVR];
  std::copy_n(p.spr + SPR_IBAT0U, 8, cells.begin() + IBAT);
  std::copy_n(p.spr + SPR_IBAT4U, 8, cells.begin() + IBAT + 8);
  std::copy_n(p.spr + SPR_DBAT0U, 8, cells.begin() + DBAT);
  std::copy_n(p.spr + SPR_DBAT4U, 8, cells.begin() + DBAT + 8);
}
}  // namespace EmuCap::PowerPCDispatch
