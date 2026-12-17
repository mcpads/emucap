-- Keep the CPU PC unchanged at the checkpoint while checking debugger reads.
local root=assert(os.getenv("EMUCAP_NES_IRQ_OUT"))
local mode,trial,save="open",0,nil
local function write(name,data)
  local f=assert(io.open(root.."/"..name,"wb"))
  f:write(data)
  f:close()
end
local function at_loop()
  if mode=="restore" then
    assert(emu.loadSavestate(save))
    trial,mode=1,"open"
  end
  if mode=="open" then
    if not save then save=assert(emu.createSavestate()) end
    local p=emu.nesDmcIrqInterval(0,1)
    emu.read(0x4015,emu.memType.nesMemory | 0x100)
    local q=emu.nesDmcIrqInterval(1)
    assert(p.count==q.count and #q.rows==0 and p.tick==q.tick)
    local a=emu.nesDmcIrqInterval(0,4096)
    assert(not pcall(emu.nesApuIrqInterval,0,4096))
    assert(not pcall(emu.nesIrqInterval,2))
    write("open-"..trial,table.concat({a.count,a.tick,a.fetches,a.epoch,a.master}," "))
    mode="close"
  elseif mode=="close" then
    local b=emu.nesDmcIrqInterval(1)
    write("close-"..trial,table.concat({b.count,b.tick,b.fetches,b.epoch,b.master}," "))
    write("rows-"..trial,b.rows)
    if trial==0 then mode="restore"
    else
      local a=emu.nesDmcIrqInterval(0,1)
      write("limit-open",a.count)
      mode="overflow"
    end
  else
    local b=emu.nesDmcIrqInterval(1)
    write("limit-close",b.count.." "..#b.rows)
    emu.stop(0)
  end
end
emu.addMemoryCallback(at_loop,emu.callbackType.exec,0xc200,0xc200,emu.cpuType.nes,emu.memType.nesMemory)
