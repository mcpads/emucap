-- Capture a complete guest loop twice from one native execution boundary.
local root = assert(os.getenv("EMUCAP_GB_IRQ_OUT"))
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
    local n=emu.gbIrqSourceInterval(0,32768)
    emu.gbIrqInterval(0,1024)
    dump("open-"..trial,table.concat({n.count,n.tick,n.fetches,n.epoch,n.iflags}," "))
    phase="closing"
  elseif phase=="closing" then
    local n=emu.gbIrqSourceInterval(1)
    dump("cpu-"..trial, emu.gbIrqInterval(1).rows)
    dump("close-"..trial,table.concat({n.count,n.tick,n.fetches,n.epoch,n.iflags}," "))
    dump("rows-"..trial,n.rows)
    if trial==1 then
      local m=emu.gbIrqSourceInterval(0,1)
      dump("limit-open",m.count)
      phase="limit"
    else phase="restore" end
  elseif phase=="limit" then
    local n=emu.gbIrqSourceInterval(1)
    dump("limit-close",n.count.." "..#n.rows)
    emu.stop(0)
  end
end
emu.addMemoryCallback(visit,emu.callbackType.exec,0x150,0x150,emu.cpuType.gameboy,emu.memType.gameboyMemory)
