-- Observe both the pending debugger callback and the CPU's serviced opcode read.
local log = assert(io.open(os.getenv("EMUCAP_GB_SAVE_RESULT"), "w"))
local cpu, memory = emu.cpuType.gameboy, emu.memType.gameboyMemory
local anchor = tonumber(os.getenv("EMUCAP_GB_SAVE_PC")) or 0x150
local phase, save = "capture", nil
local function write(...)
  local fields = {...}
  for i, value in ipairs(fields) do fields[i] = tostring(value) end
  log:write(table.concat(fields, "\t"), "\n")
  log:flush()
end
local function position(stage, address, byte)
  local state = emu.getCpuState(cpu)
  local counts = emu.gbIrqInterval(0, 1)
  emu.gbIrqInterval(1)
  write(stage, address, byte, state.pc, counts.tick, counts.fetches, counts.epoch,
    emu.getControlState(cpu).instructionBoundaries, emu.getState().frameCount,
    emu.read(0xff4d, memory), state.a, state.flags, state.b, state.c, state.d,
    state.e, state.h, state.l, state.sp, state.haltCounter, state.ime,
    state.eiPending, state.haltBug, state.stopped)
end
emu.addMemoryCallback(function(address, byte)
  if phase == "capture" and address == anchor then
    position("before", address, byte)
    save = assert(emu.createSavestate())
    if os.getenv("EMUCAP_GB_SAVE_MEMBER") then
      local file=assert(io.open(os.getenv("EMUCAP_GB_SAVE_MEMBER"),"wb"))
      assert(file:write(save));file:close()
      file=assert(io.open(os.getenv("EMUCAP_GB_SAVE_MEMBER")..".boot","wb"))
      local mem=emu.memType.gbBootRom
      for i=0,emu.getMemorySize(mem)-1 do file:write(string.char(emu.read(i,mem))) end
      file:close()
    end
    position("saved", address, byte)
    if anchor ~= 0x150 then
      phase="done"
      emu.stop(0)
      return
    end
    phase = "park"
  elseif phase == "park" and address == 0x151 then
    phase = "halt"
    emu.breakExecution()
  elseif phase == "resumed" then
    position("dispatch", address, byte)
    phase = "fetch"
  elseif phase == "next" then
    position("successor", address, byte)
    phase = "done"
    emu.stop(0)
  end
end, emu.callbackType.exec, 0, 0xffff, cpu, memory)
emu.addMemoryCallback(function(address, byte)
  if phase == "fetch" then
    write("opcode", address, byte, emu.getCpuCycleCount(cpu))
    phase = "next"
  end
end, emu.callbackType.opcodeFetch, 0, 0xffff, cpu, memory)
emu.addEventCallback(function()
  if phase ~= "halt" then return end
  position("parked", 0, 0)
  assert(emu.loadSavestate(save))
  position("loaded", 0, 0)
  phase = "resumed"
  emu.resume()
end, emu.eventType.codeBreakIdleSavestate)
