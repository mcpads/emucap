-- Native case driver changes the actual devices between frames. Gate the guest's NMI strobes
-- through zero page so the abandoned replay remains unconsumed across a real rebuild.
package.path = assert(os.getenv("EMUCAP_TEST_ADAPTER")).."/?.lua;"..package.path
local ctrl = require("emucap_controller_polls").new(emu,"nes","topology-test",function(v) return v end)
local source = require("emucap_snes_poll_recording").new(emu,ctrl,"nes")
local recording = require("emucap_recording")
recording.poll = source
local cases = {
  {"NesController","None","None",true}, {"FamicomController","None","None",true}, {"FourScore","None","None",false},
  {"FamicomController","FamicomControllerP2","None",true},
  {"NesController","None","TwoPlayerAdapter",false}, {"NesController","NesController","None",true},
  {"NesController","None","FourPlayerAdapter",false}, {"NesController","None","None",true},
}
local case, generation, before, prior = 1, 0, nil, nil
emu.addEventCallback(function()
  if not cases[case] then return end
  local n = emu.getControllerPolls(0,0)
  local expected = cases[case]
  if n.nes_port_zero ~= expected[1] or n.nes_port_one ~= expected[2] or n.nes_expansion ~= expected[3] then return end
  local allowed = expected[4]
  if not before then
    assert(n.nes_topology_generation > generation and n.nes_direct_port_zero == allowed)
    assert(n.replay_remaining == 0 and ctrl.supported() == allowed)
    if prior then
      assert(n.clock_epoch == prior.epoch and n.last_sequence == prior.count)
      assert(not pcall(emu.queueControllerPolls,n.last_sequence,n.clock_epoch,{},generation))
    end
    local cap = recording.capability(function(v) return v end,false,false,false,false,nil,false,true,"nes",true,true,true)
    local advertised = false
    for _,c in ipairs(cap.event_classes) do if c.id == source.joint then advertised = true end end
    assert(advertised == allowed and pcall(source.open) == allowed)
    assert(pcall(emu.queueControllerPolls,n.last_sequence,n.clock_epoch,{0x40160001,0x40160002},n.nes_topology_generation) == allowed)
    before = n.last_sequence
    generation = n.nes_topology_generation
    emu.write(0x20,1,emu.memType.nesMemory)
  else
    local count = n.last_sequence-before
    assert(count == (allowed and 2 or 0), tostring(count))
    if allowed then
      local rows = emu.getControllerPolls(before,2).entries
      assert(rows[1].replayed and rows[2].replayed and rows[1].controller_word == 1 and rows[2].controller_word == 2)
      assert(emu.read(0x10,emu.memType.nesMemory)==1 and emu.read(0x11,emu.memType.nesMemory)==2)
    end
    emu.write(0x20,0,emu.memType.nesMemory)
    if allowed then assert(emu.queueControllerPolls(n.last_sequence,n.clock_epoch,{0x40160008},generation)==1) end
    prior={epoch=n.clock_epoch,count=n.last_sequence}
    emu.log(string.format("passed case %d generation=%d port0=%s port1=%s expansion=%s admitted=%s latches=%d",
      case,generation,n.nes_port_zero,n.nes_port_one,n.nes_expansion,tostring(allowed),count))
    case, before = case+1,nil
  end
end,emu.eventType.endFrame)
