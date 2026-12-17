-- Exercise the real Mesen recorder, including failures before and during an OBJ flush.
local adapter_dir = os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2"
package.path = adapter_dir .. "/?.lua;" .. package.path
local recording = require("emucap_recording")
local json = require("emucap_json")
local obj = require("emucap_snes_obj")
require("emucap_snes_joint").interval = true
require("emucap_snes_wram").interval = true
local cap = recording.capability(function(v) return v end, true, true, true, true,
  nil, false, true, "snes", true, true, true)
assert(cap.limits.max_events == 1000000 and cap.limits.max_bytes == 320 * 1024 * 1024)
local classes = {}
for _, entry in ipairs(cap.event_classes) do
  classes[entry.id] = {id=entry.id, contract_sha256=entry.contract_sha256}
end
local function request()
  return {
    capture_id="capture-obj", launch_id="launch-obj", request_digest_sha256=string.rep("a",64),
    capability_revision=cap.revision, origin="next_frame_boundary", frames=2, warmup_frames=0,
    sink={obj_runs="snes-obj-v1"},
    event_classes={classes.frame_boundary, classes.frame_completed, classes[obj.class]},
    limits={max_frames=2,max_events=1000000,max_bytes=320*1024*1024,
      max_line_bytes=2048,max_host_ms=5000,progress_interval_ms=250},
  }
end
local function accepted(p)
  return recording.validate(p, p.launch_id, 1, 0)
end
do
  local p = request()
  assert(accepted(p))
  p.limits.max_events = 1000001
  assert(not accepted(p))
  p.limits.max_events = 100000
  p.limits.max_bytes = 320*1024*1024 + 1
  assert(not accepted(p))
  p.limits.max_bytes = 64*1024*1024
  p.sink.obj_runs = "unknown"
  assert(not accepted(p))
  p.sink.obj_runs = false
  assert(not accepted(p))
  p.sink.obj_runs = obj.format
  p.limits.max_line_bytes = 2047
  assert(not accepted(p))
  p.limits.max_line_bytes = 2048
  p.event_classes[3] = nil
  assert(not accepted(p))
  p.sink = nil
  assert(accepted(p))
  p.limits.max_events = 100001
  assert(not accepted(p))
  p.event_classes[2] = classes[obj.class]
  assert(not accepted(p))
end

local function start(p, fault)
  local sink = {lines={}, closes=0}
  function sink.write(line)
    sink.lines[#sink.lines+1] = line
    if fault and #sink.lines == 2 then return nil, "injected partial", 4 end
    return #line
  end
  function sink.close() sink.closes = sink.closes + 1; return true end
  local state = assert(recording.start(p, 1, p.launch_id, 1, 0, sink, nil,nil,nil,nil,function() return true end))
  assert(recording.attach_hooks(state))
  return state, sink
end
local function read(s, addr, kind, value, tick, scanline, frame)
  return recording.semantic_event(s, obj.class, frame or 1, tick or 1364, {
    memory_kind=kind or 0,address=addr,value=value or 214,scanline=scanline or 0,dot=340,hclock=1364,
  })
end

-- Reject malformed reads even when filtered out. Flush only the valid prefix.
for _,mutate in ipairs({
  function(p) p.value=256 end,
  function(p) p.memory_kind=2 end,
  function(p) p.scanline=-1 end,
  function(p) p.address=0.5 end,
  function(p) p.dot=nil end,
  function(p) p.extra={} end,
  function(p) p.hclock=nil; p.other=1364 end,
}) do
  local p = request()
  p.event_filters={{event_class=obj.class,terms={{kind="u64_range",path="memory_kind",start=0,length=1}}}}
  local s,sink=start(p)
  read(s,512)
  local bad={memory_kind=1,address=0,value=214,scanline=0,dot=340,hclock=1364}
  mutate(bad)
  recording.semantic_event(s,obj.class,1,1364,bad)
  local r=recording.result(s,10)
  assert(r.integrity=="unverifiable" and r.reason=="event_payload_contract_failed")
  assert(r.events==2 and #sink.lines==2 and json.decode(sink.lines[2])[8]==1)
end

-- Same two reads as the Rust authenticated sink test. A pending run cannot
-- overtake another class, cross a coordinate, or be counted as persisted yet.
do
  local raw = request()
  raw.sink = nil
  local r, plain = start(raw)
  local s, packed = start(request())
  for _, state in ipairs({r,s}) do
    read(state,512)
    read(state,0,1,0)
    read(state,1,0,123,1364,1)
    read(state,1,0,123,1365,1)
    recording.tick(state,2,10)
    read(state,65535,1,255,1365,1,2)
    recording.tick(state,3,20)
  end
  local before, after = recording.result(r,30), recording.result(s,30)
  assert(after.integrity=="complete" and after.events==9 and after.events==before.events)
  assert(after.bytes==before.bytes and after.physical_bytes==before.physical_bytes)
  assert(after.event_classes[3].observed==5 and packed.closes==1)
  local run = json.decode(packed.lines[2])
  assert(run[1]=="snes-obj-v1" and run[2]==1 and run[3]==1 and run[4]==1364)
  assert(run[5]==0 and run[6]==340 and run[7]==1364 and run[8]==2)
  assert(run[9]==#plain.lines[2]+#plain.lines[3] and run[10]=="00200d61000000")
  assert(json.decode(packed.lines[3])[5]==1 and json.decode(packed.lines[4])[4]==1365)
  assert(packed.lines[5]==plain.lines[6] and packed.lines[6]==plain.lines[7])
  assert(json.decode(packed.lines[7])[10]=="1ffffff" and packed.lines[8]==plain.lines[9])
end
do
  local p = request()
  p.stop_on = {event_class=obj.class,occurrence=1}
  p.event_filters={{event_class=obj.class,terms={{kind="u64_range",path="memory_kind",start=1,length=1}}}}
  local s, sink = start(p)
  read(s,512)
  recording.tick(s,2,10)
  assert(s.active, "frame_completed must not satisfy a filtered OBJ stop")
  read(s,0,1,0,2000,0,2)
  local result = recording.result(s,11)
  assert(result.integrity=="complete" and result.stop_event.sequence==3)
  assert(result.stop_event.event_class==obj.class and result.stop_event.frame==2)
  assert(#sink.lines==4 and json.decode(sink.lines[4])[8]==1)
end
do
  local p = request()
  p.stop_on = {event_class=obj.class,occurrence=257}
  local state, sink = start(p)
  for i=1,256 do read(state,i) end
  assert(#sink.lines==1 and recording.progress(state).events==1)
  read(state,257)
  local result = recording.result(state,10)
  assert(result.integrity=="complete" and result.events==258 and result.stop_event.sequence==257)
  assert(json.decode(sink.lines[2])[8]==256 and json.decode(sink.lines[3])[8]==1)
end
for _,limit in ipairs({"max_events","max_bytes"}) do
  local p = request()
  p.limits[limit] = limit=="max_events" and 6 or 2048
  local state,sink = start(p)
  for i=1,20 do read(state,i) end
  local r=recording.result(state,10)
  assert(r.integrity=="lossy" and r.dropped==1 and r.event_classes[3].dropped==1)
  assert(r.bytes<=p.limits.max_bytes and r.events<=p.limits.max_events)
  assert(#sink.lines==2 and json.decode(sink.lines[2])[8]==r.events-1)
  if limit=="max_events" then assert(r.events==6 and r.reason=="event_limit_exceeded")
  else assert(r.reason=="byte_limit_exceeded" and r.bytes+300>2048) end
end
do
  local p=request()
  p.stop_on={event_class=obj.class,occurrence=2}
  local s,sink=start(p,true)
  read(s,512)
  read(s,513)
  local result=recording.result(s,10)
  assert(result.integrity=="unverifiable" and result.truncated and result.events==1)
  assert(result.stop_event==nil and result.dropped==2 and result.event_classes[3].observed==0)
  assert(sink.closes==1 and #sink.lines==2 and result.reason:find("injected partial",1,true))
end
do
  local s,sink=start(request())
  read(s,512)
  recording.cancel(s,1,"cancelled")
  local r=recording.result(s,10)
  assert(r.integrity=="unverifiable" and r.events==2 and sink.closes==1 and #sink.lines==2)
end
print("obj_runs_test: ok")
