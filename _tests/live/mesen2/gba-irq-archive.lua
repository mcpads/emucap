-- Independent small-capacity, restore and cancellation checks on the guest's HALT loop.
local out=assert(os.getenv("EMUCAP_GBA_IRQ_PROOF"))
local pc=0x080000c0 + 4 * 13
local n, saved, epochs, rows=0,nil,{},{}
local function sample()
  n=n+1
  if n==1 then
    saved=assert(emu.createSavestate())
    local p=emu.gbaIrqInterval(0,1)
    epochs[1]=p.epoch
    assert(not pcall(emu.gbaIrqInterval,0,1))
    rows.open=p.count
  elseif n==2 then
    local p=emu.gbaIrqInterval(1)
    -- One VBlank accepts and returns before this guest loops.
    assert(p.count-rows.open==2 and #p.rows==65 and p.epoch==epochs[1])
    emu.gbaIrqInterval(0,1)
    emu.gbaIrqInterval(2)
    assert(not pcall(emu.gbaIrqInterval,1))
    emu.gbaIrqInterval(0,16)
    assert(emu.loadSavestate(saved))
  elseif n==3 or n==5 then
    assert(not pcall(emu.gbaIrqInterval,1))
    local p=emu.gbaIrqInterval(0,16)
    epochs[n==3 and 2 or 3]=p.epoch
    rows.open=p.count
    assert(p.epoch>epochs[n==3 and 1 or 2])
  elseif n==4 or n==6 then
    local p=emu.gbaIrqInterval(1)
    assert(p.count-rows.open==2 and #p.rows==130 and p.epoch==epochs[n==4 and 2 or 3])
    if n==4 then
      rows.full=p.rows
      emu.gbaIrqInterval(0,16)
      assert(emu.loadSavestate(saved))
      return
    end
    assert(rows.full==p.rows)
    local f=assert(io.open(out,"w"))
    f:write(epochs[1]," ",epochs[2]," ",epochs[3]," 2 65 130\n"); f:close()
    emu.stop(0)
  end
end
emu.addMemoryCallback(sample,emu.callbackType.exec,pc,pc,emu.cpuType.gba,emu.memType.gbaMemory)
