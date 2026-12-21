-- Capture native MSS bytes and the corresponding pre-dispatch ARM7 pipeline.
local output = assert(os.getenv("EMUCAP_GBA_ANCHOR_DIR"))
local pc = assert(tonumber(os.getenv("EMUCAP_GBA_ANCHOR_PC")))
local saved = false
emu.addMemoryCallback(function(address, byte)
  if saved or address ~= pc then return end
  saved = true
  local regs = emu.getGbaRegisters()
  assert(regs.pc == address)
  local n = emu.gbaIrqInterval(0, 1)
  emu.gbaIrqInterval(1)
  local raw = assert(emu.createSavestate())
  local file = assert(io.open(output .. "/initial.mss", "wb"))
  assert(file:write(raw))
  file:close()
  file = assert(io.open(output .. "/anchor.tsv", "w"))
  for key, value in pairs(regs) do
    file:write(key, "\t", tostring(value), "\n")
  end
  file:write("clock_tick\t",n.tick,"\nnative_frame\t",emu.getState().frameCount,
    "\nsource_count\t",n.fetches,"\ncallback_byte\t",byte,"\n")
  file:close()
  emu.stop(0)
end, emu.callbackType.exec, 0, 0xfffffff, emu.cpuType.gba, emu.memType.gbaMemory)
