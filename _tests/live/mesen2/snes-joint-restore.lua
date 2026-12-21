-- Save and restore inside main CPU execution callbacks. Capture only subsequent whole frames.
local phase, save, trial = "save", nil, 0
local function target()
  return assert(io.open(os.getenv("EMUCAP_JOINT_RESTORE").."/rows-"..trial, "wb"))
end
emu.addMemoryCallback(function()
  if phase == "save" then
    save = assert(emu.createSavestate())
    phase = "open"
  elseif phase == "restore" then
    assert(emu.loadSavestate(save))
    phase = "open"
  end
end, emu.callbackType.exec, 0, 0xffffff, emu.cpuType.snes, emu.memType.snesMemory)
emu.addEventCallback(function()
  if phase=="open" then
    local n=emu.snesJointInterval(0,100000)
    local f=assert(io.open(os.getenv("EMUCAP_JOINT_RESTORE").."/epoch-"..trial,"w"))
    f:write(n.epoch);f:close()
    phase="close"
  elseif phase=="close" then
    local n=emu.snesJointInterval(1)
    local f=target()
    f:write(n.rows)
    f:close()
    if trial==1 then emu.stop(0) else trial=1;phase="restore" end
  end
end,emu.eventType.startFrame)
