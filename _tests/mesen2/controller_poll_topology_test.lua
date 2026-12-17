local dir = os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2"
package.path = dir .. "/?.lua;" .. package.path
local cursor = {clock_epoch=1, last_sequence=4, first_available=1, replay_remaining=0, entries={}}
local api = {
  getControllerPolls=function() return cursor end, queueControllerPolls=function() return 0 end,
  getMasterClock=function() return 100 end, breakAtFrameBoundary=function() end,
}
local controller = require("emucap_controller_polls").new(api, "snes", "launch", function(v) return v end)
local source = require("emucap_snes_poll_recording").new(api, controller)

assert(not source.supported() and not pcall(source.open), "missing native topology")
cursor.snes_topology_generation = 1
cursor.snes_single_standard_pad = false
assert(not source.supported() and not pcall(source.open), "unsupported native topology")
cursor.snes_single_standard_pad = true
assert(source.supported())
local captured = source.open()
cursor.snes_topology_generation = 2
local ok, message = pcall(source.drain, captured, true, function() error("unexpected row") end)
assert(not ok and message:find("topology changed", 1, true))
local plan = require("emucap_json").decode('{"generation":"launch","clock_epoch":1,"after_sequence":4,"entries":[{"selector":16406,"controller_word":1}]}')
assert(controller.queue(plan))
cursor.replay_remaining = 1
assert(pcall(source.open))
cursor.snes_topology_generation = 3
assert(not pcall(source.open), "replay queued under earlier topology")
print("controller_poll_topology_test: ok")

local portable = require("emucap_portable_input")
local function model(name)
  return portable.for_console("gamegear", {getRomInfo=function() return {name=name} end})
end
assert(model("boot.GG") == portable.profiles.gg and model("boot.SmS") == portable.profiles.sms)
assert(not model("boot.sg") and not model("boot.col") and not model("boot.gg.zip"))
for port=0,255 do
  assert(model("test.gg").valid(port) == (port == 0 or port == 0xc0 or port == 0xdc))
  assert(model("test.sms").valid(port) == ((port & 0xc1) == 0xc0))
end
assert(portable.profiles.gba.valid(0x130) and portable.profiles.gba.valid(0x131))
assert(not portable.profiles.gba.valid(0x132))
