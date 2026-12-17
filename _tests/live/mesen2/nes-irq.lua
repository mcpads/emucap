-- Capture a complete guest loop twice from one native execution boundary.
local root = assert(os.getenv("EMUCAP_NES_IRQ_OUT"))
local phase, trial, save = "first", 0, nil
local function dump(name, data)
  local f=assert(io.open(root.."/"..name,"wb"))
  f:write(data)
  f:close()
end
local function visit()
  if phase == "restore" then
    assert(emu.loadSavestate(save))
    trial=1
    phase="first"
  end
  if phase=="first" then
    if not save then save=assert(emu.createSavestate()) end
    local n=emu.nesIrqInterval(0,1024)
    dump("open-"..trial,table.concat({n.count,n.tick,n.fetches,n.epoch,n.master}," "))
    phase="closing"
  elseif phase=="closing" then
    local n=emu.nesIrqInterval(1)
    dump("close-"..trial,table.concat({n.count,n.tick,n.fetches,n.epoch,n.master}," "))
    dump("rows-"..trial,n.rows)
    if trial==1 then
      local m=emu.nesIrqInterval(0,1)
      dump("limit-open",m.count)
      phase="limit"
    else phase="restore" end
  elseif phase=="limit" then
    local n=emu.nesIrqInterval(1)
    dump("limit-close",n.count.." "..#n.rows)
    emu.stop(0)
  end
end
emu.addMemoryCallback(visit,emu.callbackType.exec,0xc200,0xc200,emu.cpuType.nes,emu.memType.nesMemory)
