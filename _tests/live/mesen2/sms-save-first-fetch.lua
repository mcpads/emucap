-- Capture the Z80 before its first M1 cycle and observe the serviced byte after restore.
local cpu, bus = emu.cpuType.sms, emu.memType.smsMemory
local dir = assert(os.getenv("EMUCAP_SMS_SAVE_DIR"))
local phase = assert(os.getenv("EMUCAP_SMS_SAVE_PHASE"))
local log = assert(io.open(dir .. "/" .. phase .. ".tsv", "w"))
local keys = "pc a flags b c d e h l altA altFlags altB altC altD altE altH altL ixh ixl iyh iyl i r im activeIrqs flagsChanged sp wz iff1 iff2 halted nmiLevel nmiPending"
local selector = assert(tonumber(os.getenv("EMUCAP_SMS_PORT")))
local cursor
local native
local phases_path = dir .. "/" .. phase .. "-m1.tsv"
local function write(fields)
  for i, v in ipairs(fields) do fields[i] = tostring(v) end
  log:write(table.concat(fields, "\t"), "\n")
  log:flush()
end
local function row(label, addr, value)
  local r = emu.getCpuState(cpu)
  local control = emu.getControlState(cpu)
  if control.smsPrimaryOpcodeReads then
    native = native or assert(io.open(phases_path, "w"))
    native:write(label, "\t", control.smsBeforeOpcode and 1 or 0, "\t", control.smsPrimaryOpcodeReads, "\n")
    native:flush()
  end
  local map = emu.convertAddress(addr, bus, cpu)
  assert(map.memType == emu.memType.smsPrgRom)
  local fields = {label, addr, value, map.address, emu.getCpuCycleCount(cpu), emu.getProcessorClockEpoch(),
    emu.getControlState(cpu).instructionBoundaries, emu.getState().frameCount}
  for name in keys:gmatch("%S+") do
    local v = r[name]
    assert(v ~= nil, name)
    fields[#fields+1] = type(v) == "boolean" and (v and 1 or 0) or v
  end
  write(fields)
end
local function arm()
  cursor = emu.getControllerPolls(0, 0)
  local value = tonumber(os.getenv("EMUCAP_SMS_WORD"))
  if value then
    emu.queueControllerPolls(cursor.last_sequence, cursor.clock_epoch, {(selector << 16) | value})
  end
end
emu.addMemoryCallback(function(addr, value)
  if phase == "capture" and addr == 0x8000 and value == 0xdb then
    row("before", addr, value)
    local save = assert(emu.createSavestate())
    local f = assert(io.open(dir .. "/entry.mss", "wb"))
    assert(f:write(save)); f:close()
    row("saved", addr, value)
    arm()
    phase = "fetch"
  elseif phase == "restore" and addr == 0x8000 and value == 0xaf then
    row("park", addr, value)
    phase = "halt"
    emu.breakExecution()
  elseif phase == "resumed" then
    row("dispatch", addr, value)
    phase = "fetch"
  elseif phase == "successor" then
    row("successor", addr, value)
    local page = emu.getControllerPolls(cursor.last_sequence, 1)
    assert(#page.entries == 1)
    local p = page.entries[1]
    write({"poll", p.selector, p.clock, p.main_cpu_boundary_count, p.replay_mask, p.native_word, p.controller_word, p.replayed and 1 or 0})
    phase = "stored"
  elseif phase == "stored" then
    write({"ram", emu.read(0xc010, bus)})
    phase = "done"
    emu.stop(0)
  end
end, emu.callbackType.exec, 0, 0xffff, cpu, bus)
emu.addMemoryCallback(function(addr, value)
  if phase == "fetch" then
    row("fetch", addr, value)
    phase = "successor"
  end
end, emu.callbackType.opcodeFetch, 0, 0xffff, cpu, bus)
emu.addEventCallback(function()
  if phase ~= "halt" then return end
  local f = assert(io.open(dir .. "/entry.mss", "rb"))
  local bytes = assert(f:read("*a")); f:close()
  assert(emu.loadSavestate(bytes))
  row("loaded", 0x8000, emu.read(0x8000, bus))
  arm()
  phase = "resumed"
  emu.resume()
end, emu.eventType.codeBreakIdleSavestate)
