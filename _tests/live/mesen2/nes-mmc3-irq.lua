local root=assert(os.getenv("EMUCAP_MMC3_OUT"))
local markers={}
for line in io.lines(root.."/markers") do
  local name,pc=line:match("^([%w_]+) (%d+)$")
  markers[assert(tonumber(pc))]=name
end
local keys={"masterClock","mapper.a12LowClock","mapper.irqReloadValue","mapper.irqCounter",
  "mapper.irqReload","mapper.irqEnabled","cpu.ps","ppu.scanline","ppu.cycle","ppu.ppuBusAddress"}
local trial,save,restore,out,previous=0,nil,false,nil,nil
local reads=nil
local done=false
local function observe(pc)
  if done then return end
  local name=markers[pc]
  if name=="start" then
    if restore then
      assert(emu.loadSavestate(save))
      restore=false
      trial=1
    else
      save=assert(emu.createSavestate())
    end
    out=assert(io.open(root.."/observations-"..trial,"w"))
    local o=emu.nesIrqInterval(0,4096)
    out:write("open ",o.count," ",o.tick," ",o.master," ",o.epoch," ",o.fetches,"\n")
    previous=nil
  end
  if not out then return end
  local s=emu.getState()
  if name=="render_poll" and previous==s["mapper.irqCounter"] then return end
  previous=s["mapper.irqCounter"]
  out:write(name)
  for _,key in ipairs(keys) do
    assert(s[key]~=nil,key);out:write(" ",tostring(s[key]))
  end
  out:write("\n")
  if name=="render" then
    reads=assert(io.open(root.."/render-reads-"..trial,"w"))
  end
  if name=="end" then
    reads:close()
    reads=nil
    local c=emu.nesIrqInterval(1)
    out:write("close ",c.count," ",c.tick," ",c.master," ",c.epoch," ",c.fetches,"\n")
    out:close();out=nil
    local f=assert(io.open(root.."/rows-"..trial,"wb"));f:write(c.rows);f:close()
    if trial==0 then restore=true else done=true;emu.stop(0) end
  end
end
for pc in pairs(markers) do
  emu.addMemoryCallback(function() observe(pc) end,emu.callbackType.exec,pc,pc,emu.cpuType.nes,emu.memType.nesMemory)
end

-- NesPpu::ReadVram sets the mapper bus address before BaseMapper::ReadVram
-- delivers this read callback. A12 transitions are inferred only between
-- adjacent observed real PPU reads with a consistent mapper low-clock latch.
emu.addMemoryCallback(function(address)
  if not reads then return end
  local s=emu.getState()
  reads:write(address," ",s["ppu.ppuBusAddress"]," ",s["ppu.scanline"]," ",s["ppu.cycle"],
    " ",s.masterClock," ",s["mapper.a12LowClock"]," ",s["mapper.irqCounter"],
    " ",s["mapper.irqReloadValue"]," ",s["mapper.irqReload"] and 1 or 0,
    " ",s["mapper.irqEnabled"] and 1 or 0,"\n")
end,emu.callbackType.read,0,0x3fff,emu.cpuType.nes,emu.memType.nesPpuMemory)
