local cpu,bus = emu.cpuType.nes,emu.memType.nesMemory
local dir,phase = os.getenv("NES_WRAM_OUT"),os.getenv("NES_WRAM_PHASE")
local out = assert(io.open(dir.."/"..phase..".tsv","w"))
local active = phase == "capture"
local trace = emu.nesWramInterval
if phase=="excluded" then
  assert(trace and not trace(3))
  emu.addMemoryCallback(function()
    assert(not pcall(trace,0,0x200,16))
    out:write("unavailable\n")
    out:close()
    emu.stop(0)
  end,emu.callbackType.exec,0x8000,0x8000,cpu,bus)
  return
end
local open,ledger
if trace then
  assert(trace(3))
  ledger=dofile(assert(os.getenv("NES_WRAM_LEDGER")))
  emu.addMemoryCallback(function()
    if phase=="capture" then open=trace(0,0x200,16) end
  end,emu.callbackType.exec,0x8000,0x8000,cpu,bus)
end
emu.addMemoryCallback(function(addr, value)
  if active and (addr & 0x7ff) == 0x200 then
    out:write(table.concat({addr,value,emu.getCpuState(cpu).x},"\t"),"\n")
    out:flush()
  end
end,emu.callbackType.opcodeFetch,0,0x1fff,cpu,bus)
emu.addMemoryCallback(function()
  if phase=="capture" then
    local f=assert(io.open(dir.."/park.mss","wb"))
    f:write(assert(emu.createSavestate()))
    f:close()
  elseif not active then
    emu.breakExecution()
  end
end,emu.callbackType.exec,0x8100,0x8100,cpu,bus)
emu.addEventCallback(function()
  if phase=="restore" and not active then
    local f=assert(io.open(dir.."/park.mss","rb"))
    assert(emu.loadSavestate(f:read("*a")))
    f:close()
    if trace then open=trace(0,0x200,16) end
    active=true
    emu.resume()
  end
end,emu.eventType.codeBreakIdleSavestate)
emu.addMemoryCallback(function()
  assert(emu.getCpuState(cpu).x==2)
  assert(emu.read(0x200,bus)==0xca)
  if trace then
    local result=ledger.resolve(open,trace(1),function(t) return t end)
    local matches=result.matches
    if phase=="capture" then
      assert(result.observed==7 and result.writes==3 and result.known==4)
      assert(matches[1].last_write.dispatch.pc==0x8009)
      assert(matches[2].last_write.dispatch.pc==0x8016)
      assert(matches[2].last_write.index==matches[3].last_write.index)
    else
      assert(result.observed==3 and result.unknown==1 and result.known==1)
      assert(not matches[1].last_write)
    end
    assert(matches[#matches].last_write.dispatch.pc==0x8105)
    assert(matches[#matches].last_write.address==0x1200)
  end
  out:close()
  emu.stop(0)
end,emu.callbackType.exec,0x8200,0x8200,cpu,bus)
