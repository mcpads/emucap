local opening
emu.addMemoryCallback(function()
  if not opening then
    opening=emu.nesDmcIrqInterval(0,64)
    return
  end
  local c=emu.nesDmcIrqInterval(1)
  assert(c.tick-opening.tick>512 and emu.read(0x15,emu.memType.nesMemory|0x100)==0x5a)
  assert(#c.rows==51*(c.count-opening.count))
  for i=1,#c.rows,51 do assert(c.rows:byte(i+38)<15) end
  local f=assert(io.open(assert(os.getenv("EMUCAP_NES_IRQ_OUT")).."/oam-result","w"))
  f:write(c.tick-opening.tick," ",c.count-opening.count); f:close()
  emu.stop(0)
end,emu.callbackType.exec,0xc200,0xc200,emu.cpuType.nes,emu.memType.nesMemory)
