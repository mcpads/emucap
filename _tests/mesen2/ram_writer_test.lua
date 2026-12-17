-- Exercise admission, row chunking and cleanup without a running emulator.
package.path = (os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2") .. "/?.lua;" .. package.path
local recording = require("emucap_recording")
local json = require("emucap_json")
local ram = require("emucap_ram_writer")
local function yes() return true end

for _,system in ipairs({"nes", "gba"}) do
  local gba = system == "gba"
  local writer, other = ram[system], gba and ram.nes or ram.gba
  local irq = require("emucap_"..system.."_irq")
  irq.interval = yes
  if not gba then
    irq.apu.interval, irq.dmc.interval = yes, yes
    local cartridge = require("emucap_nes_cartridge")
    cartridge.interval, cartridge.program.interval = yes, yes
    recording.nes_save = true
  end
  recording.gba_save = gba
  recording.poll = require("emucap_snes_poll_recording").new(
    {getControllerPolls=yes, breakAtFrameBoundary=yes},
    {supported=yes, capability={native_poll_context=true}}, system)
  local function capability()
    return recording.capability(function(v) return v end, false, false, false, false,
      nil, false, true, system, true, false, true)
  end
  local old = capability()
  local active, supported, fault = false, false
  local size = gba and 48 or 32
  function writer.native(action, limit)
    if action == 3 then return supported end
    if action == 2 then active = false; return end
    assert(action == (active and 1 or 0) and limit == (gba and 400000 or 100000))
    active = action == 0
    local n = active and 0 or 257
    local bytes = string.rep("x", size*(fault == "overflow" and n > 0 and 256 or n))
    local p = {cpu=10+n, writes=7, master=10+n, epoch=1, host_write_generation=3,
      rows=bytes, native_sha256=string.rep("a", 64)}
    if gba then p.services = 4 end
    if fault == "digest" then p.native_sha256 = nil end
    if fault == "epoch" and not active then p.epoch = 2 end
    return p
  end
  assert(capability().revision == old.revision)
  supported = true
  local cap, classes = capability(), {}
  assert(cap.revision == writer.revisions[old.revision])
  for _,c in ipairs(cap.event_classes) do
    classes[c.id] = {id=c.id, contract_sha256=c.contract_sha256}
  end
  assert(not classes[other.block] and not classes[other.fence])
  local function request()
    return {capture_id="capture-test",launch_id="launch-test",request_digest_sha256=string.rep("a",64),
      capability_revision=cap.revision,origin="next_frame_boundary",frames=1,
      event_classes={classes.frame_boundary, classes[writer.block], classes[writer.fence], classes.frame_completed},
      limits={max_frames=1,max_events=100000,max_bytes=64*1024*1024,
        max_line_bytes=65536,max_host_ms=5000,progress_interval_ms=250}}
  end
  for _,change in ipairs({
    function(p) p.event_classes[3] = nil end,
    function(p) p.event_classes[4] = nil end,
    function(p) p.event_classes[2] = {id=other.block,contract_sha256=ram.contracts[other.block].digest} end,
    function(p) p.warmup_frames = 1 end,
    function(p) p.input_movie = {} end,
    function(p) p.poll_replay = {} end,
    function(p) p.origin = "reset_release" end,
    function(p) p.start_on = {} end,
    function(p) p.stop_on = {} end,
    function(p) p.event_filters = {{}} end,
  }) do
    local p = request()
    change(p)
    assert(not recording.validate(p, p.launch_id, 0, 0))
  end
  local cold = request()
  cold.origin = "launch_first_instruction"
  assert(recording.validate(cold, cold.launch_id, 0, 0))
  for _,mode in ipairs({"cancel", "overflow", "epoch", "digest", "complete"}) do
    fault = mode
    local p, lines = request(), {}
    local sink = {close=yes,write=function(line) lines[#lines+1]=json.decode(line); return #line end}
    local state = assert(recording.start(p, 1, p.launch_id, 1, 0, sink, nil, nil, nil, nil, yes))
    if state.active then
      if mode == "cancel" then recording.cancel(state, 1) else recording.tick(state, 2, 1) end
    end
    local outcome = recording.result(state, 10)
    assert(not active and not state.active)
    if mode == "complete" then
      assert(outcome.operation_outcome == "completed" and outcome.integrity == "complete")
      assert(#lines == 6 and lines[2].class == writer.fence and lines[5].payload.closing)
      assert(lines[3].payload.rows == 256 and lines[4].payload.rows == 1)
      assert(#lines[3].payload.data == 256*size*2)
      assert(lines[3].payload.ordinal == (gba and 21 or 17))
      assert(lines[4].payload.ordinal == lines[3].payload.ordinal+256)
    else
      assert(outcome.operation_outcome ~= "completed")
    end
  end
  supported = false
  local p = request()
  p.capability_revision = capability().revision
  assert(not recording.validate(p, p.launch_id, 0, 0))
end
print("RAM writer recording checks passed")
