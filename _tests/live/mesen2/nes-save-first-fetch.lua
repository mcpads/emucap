-- Save at a switchable PRG address and restore in a fresh launch parked in another bank.
local cpu, bus = emu.cpuType.nes, emu.memType.nesMemory
local dir = assert(os.getenv("EMUCAP_NES_SAVE_TEST"))
local anchor = assert(tonumber(os.getenv("EMUCAP_NES_SAVE_PC")))
local min_frame = tonumber(os.getenv("EMUCAP_NES_SAVE_FRAME")) or 0
local direct_pad = os.getenv("EMUCAP_NES_SAVE_PAD") == "1"
local pad_cursor
local capture_ready = min_frame == 0
if not capture_ready then
  emu.addEventCallback(function() capture_ready = emu.getState().frameCount >= min_frame end, emu.eventType.startFrame)
end
local phase = assert(os.getenv("EMUCAP_NES_SAVE_PHASE"))
local log = assert(io.open(dir.."/"..phase..".tsv", "w"))
local function row(kind, addr, value)
  local s = emu.getCpuState(cpu)
  local n = emu.nesIrqInterval(0, 1)
  emu.nesIrqInterval(1)
  local mapped = emu.convertAddress(addr, bus, cpu)
  assert(mapped.memType == emu.memType.nesPrgRom)
  local fields = {kind, addr, value, mapped.address, s.pc, s.a, s.x, s.y, s.ps, s.sp,
    n.tick, n.master, n.fetches, n.epoch, emu.getControlState(cpu).instructionBoundaries,
    emu.getState().frameCount}
  log:write(table.concat(fields, "\t"), "\n")
  log:flush()
end
emu.addMemoryCallback(function(addr, value)
  if phase == "capture" and capture_ready and addr == anchor then
    if direct_pad then
      pad_cursor = emu.getControllerPolls(0, 0)
      assert(pad_cursor.nes_direct_port_zero and pad_cursor.nes_port_zero == "NesController")
      assert(emu.getState()["controlManager.writePending"] > 0)
    end
    row("before", addr, value)
    local save = assert(emu.createSavestate())
    local f = assert(io.open(dir.."/entry.mss", "wb"))
    assert(f:write(save))
    f:close()
    row("saved", addr, value)
    phase = "fetch"
  elseif phase == "restore" and addr == anchor and value == 0xa2 then
    row("park", addr, value)
    phase = "halt"
    emu.breakExecution()
  elseif phase == "dispatch" then
    row("dispatch", addr, value)
    phase = "fetch"
  elseif phase == "next" then
    if direct_pad then
      local page = emu.getControllerPolls(pad_cursor.last_sequence, 2)
      assert(#page.entries == 1 and page.entries[1].selector == 0x4016)
      local entry = page.entries[1]
      assert(entry.clock_epoch == pad_cursor.clock_epoch and not entry.replayed)
      local f = assert(io.open(dir.."/latch.tsv", "w"))
      f:write(entry.clock, "\t", entry.main_cpu_boundary_count, "\n")
      f:close()
    end
    row("next", addr, value)
    phase = "done"
    emu.stop(0)
  end
end, emu.callbackType.exec, 0, 0xffff, cpu, bus)
emu.addEventCallback(function()
  if phase ~= "halt" then return end
  local f = assert(io.open(dir.."/entry.mss", "rb"))
  local save = assert(f:read("*a"))
  f:close()
  assert(emu.loadSavestate(save))
  row("loaded", anchor, emu.read(anchor, bus))
  phase = "dispatch"
  emu.resume()
end, emu.eventType.codeBreakIdleSavestate)
emu.addMemoryCallback(function(addr, value)
  if phase ~= "fetch" then return end
  row("fetch", addr, value)
  phase = "next"
end, emu.callbackType.opcodeFetch, 0, 0xffff, cpu, bus)
