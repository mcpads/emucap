-- Main-CPU dispatch coverage on Mesen's non-SNES consoles. CPU dispatch and
-- native memory fetch are distinct events (especially on the GBA pipeline).
local M = {
  revisions = { launch = "d48bbc1e77f03e47d9d9b1a304b68abe81e8dce8bdc530b47afdbc59032d8f06",
    nes = "5aa1d602be8f4d42665ea5253ebede31ffa8873cf9a4e877948c53c3601f6055" },
  counter_revisions = { launch = "32bb1524021f91891faa5230fc78fbbdcf0133bf17d407f9871dd90bf82637bc",
    nes = "0e2b5d09574623fc71511fd1421ea0a2c719aed803294d77d95daeacb447f4e5" },
  class = "mesen_cpu_dispatch", fence = "mesen_instruction_fence",
  clock = "mesen_main_cycle",
  dispatch_digest = "f5033106b3343321a08020f4c10819eff1ca1972db05e29c5a2cf34514701881",
  fence_digest = "f7418d7a75e78fbd9d886c9d26dc36f89ba31b4c3b500d9e1977004fb9b98df1",
}

-- Names are the native CPU-only serializer keys at the debugger callback.
M.register_profiles = {
  nes = {
    class = "nes_rp2a03_dispatch", digest = "4a4edc93368d9a29cd9418d3d30e7189ab2ca627b51fd58d9c206dc544a5dcf3",
    revision = "154f03add300124c352aa5d17ad050a5c2acb8e52064683489c363b584c8d070",
    u8 = "a x y sp ps",
  },
  gb = {
    class = "gb_sm83_dispatch", digest = "d2366a88de3aba39e8aa3fc35605634a062291005842becf12964b4109a00b12",
    revision = "ddf54ac4401b244ed0dd3bbb30a8e68bd2aac6727165322f40bbb3f8fa299521",
    u8 = "a flags b c d e h l",
    u16 = "sp haltCounter",
    bool = "ime eiPending haltBug stopped",
  },
  gba = {
    class = "gba_arm7tdmi_dispatch", digest = "fbebb95bb5da9b7239de9fae37202ab0ce84557eb00274a13f10133619fde42e",
    revision = "4340ed2916f8474a60e5037de7c8acf82083d83cece2077423ee187f4798f87b",
    u8 = "width",
    u32 = "opcode r0 r1 r2 r3 r4 r5 r6 r7 r8 r9 r10 r11 r12 r13 r14 r15 cpsr spsr r8_usr r9_usr r10_usr r11_usr r12_usr r13_usr r14_usr r8_fiq r9_fiq r10_fiq r11_fiq r12_fiq r13_fiq r14_fiq r13_svc r14_svc r13_irq r14_irq r13_abt r14_abt r13_und r14_und spsr_fiq spsr_svc spsr_irq spsr_abt spsr_und",
    bool = "spsr_valid",
  },
  gamegear = {
    class = "sms_z80_dispatch", digest = "510069fdbe6e248a0b635b43f90ece2b15f3f7884aac11b1eb82de6cec3678e0",
    revision = "83fa002955fea35e1c6c6ef52145cd10614068c2d72995e57b32cc754fdd2543",
    u8 = "a flags b c d e h l altA altFlags altB altC altD altE altH altL ixh ixl iyh iyl i r im activeIrqs flagsChanged",
    u16 = "sp wz",
    bool = "iff1 iff2 halted nmiLevel nmiPending",
  },
}

local function payload_key(native_key)
  return (native_key:gsub("%u", function(c) return "_" .. c:lower() end))
end

function M.register_contract(profile)
  local fields = {
    {path="pc", kind="integer", min=0, max=profile.u32 and 0xffffffff or 0xffff},
    {path="opcode_prefix", kind="integer", min=0, max=0xff},
    {path="epoch", kind="integer", min=0, max=0x1fffffffffffff},
    {path="ordinal", kind="integer", min=0, max=0x1fffffffffffff},
  }
  for _, kind in ipairs({"u8", "u16", "u32", "bool"}) do
    for key in (profile[kind] or ""):gmatch("%S+") do
      local field = {path=payload_key(key), kind=kind=="bool" and "boolean" or "integer"}
      if kind ~= "bool" then field.min, field.max = 0, ({u8=255, u16=65535, u32=0xffffffff})[kind] end
      fields[#fields+1] = field
    end
  end
  return {clock=M.clock, digest=profile.digest, payload_fields=fields}
end

function M.first_launch_halt(api, target, requested, safe, reason, mutations)
  if not requested or not safe or reason ~= "launch" or mutations ~= 0 then return false end
  local state = api.getControlState(target.native)
  return state.generation == 1 and state.instructionBoundaries == 1
    and api.getProcessorClockEpoch() == 1
end

function M.install(api, sys, state, emit)
  local target = sys.cpu_target
  local lo, hi = 0, sys.exec_range_max or sys.address_space_size - 1
  local kind, view = api.callbackType.exec, api.memType[target.memory_type]
  local profile = M.register_profiles[sys.system]
  local registers
  if profile and state.dispatch_class == profile.class then
    registers = {}
    for _, kind in ipairs({"u8", "u16", "u32", "bool"}) do
      for key in (profile[kind] or ""):gmatch("%S+") do registers[payload_key(key)] = key end
    end
  end
  local ref = api.addMemoryCallback(function(pc, prefix)
    if not state.active then return end
    local tick = api.getCpuCycleCount(target.native)
    local count = api.getControlState(target.native).instructionBoundaries
    local payload = {pc=pc, opcode_prefix=prefix, epoch=api.getProcessorClockEpoch(),
      ordinal=count-state.dispatch_base-1}
    if registers then
      local cpu
      if sys.system == "gba" then
        cpu = api.getGbaRegisters()
      else
        cpu = api.getCpuState(target.native)
      end
      -- A missing or mismatched snapshot fails the recording payload contract.
      if cpu and cpu.pc == pc then
        for key, native in pairs(registers) do payload[key] = cpu[native] end
      end
    end
    emit(state.dispatch_class, tick, payload)
  end, kind, lo, hi, target.native, view)
  assert(ref ~= nil, "native dispatch callback unavailable")
  return function() api.removeMemoryCallback(ref, kind, lo, hi, target.native, view) end
end

return M
