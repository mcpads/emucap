-- Exercise the real recording state machine and native interval cleanup.
package.path = (os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2") .. "/?.lua;" .. package.path
local recording = require("emucap_recording")
local json = require("emucap_json")
local wram = require("emucap_snes_wram")
local profile = wram.lineage
require("emucap_snes_joint").interval = true
wram.interval = true
local repeatable=io.open((os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2").."/emucap-core.lua")
local conditions=assert(repeatable:read("a"):match('local KNOWN_REPEATABLE_CONDITIONS_SHA256 =%s*"(%x+)"'))
repeatable:close()
local function capability(profile_hash)
  return recording.capability(function(v) return v end,true,true,true,true,profile_hash,false,true,"snes",true,true,true)
end
local old = capability()
for _,entry in ipairs(old.event_classes) do
  assert(entry.id ~= profile.block and entry.id ~= profile.fence)
end
local failure, active, cleared, opening
local version = 2
local function native(action, limit)
  if action==3 then return version end
  if action==2 then active=false; cleared=true; return end
  assert(limit==100000 and action==(active and 1 or opening))
  active = action==opening
  local n = active and 0 or 257
  local state={ordinal=n,cpu=10,writes=0,commits=0,samples=0,master=n,epoch=(failure=="epoch" and n>0) and 2 or 1,
    rows=string.rep("x",(failure=="overflow" and n>0) and 32 or n*32)}
  if opening>=8 then
    state.sram_reads,state.sram_writes,state.sram_size=0,0,8192
    state.sram_header,state.sram_pages_sha256=0x7fb0,string.rep("b",64)
  end
  if opening>=9 then state.alu_begins,state.alu_ends,state.alu_reads=0,0,0 end
  if opening>=11 then
    -- A 256 KiB save chip takes both end positions past 17 bits.
    state.sram_size=0x40000
    state.power_seed,state.power_draw_start=1162696003,114720
    state.power_draw_vram_end,state.power_draw_cgram_end=131104,131232
    state.power_commits,state.power_resets,state.power_host_writes=0,1,0
    state.power_vram_sha256,state.power_cgram_raw_sha256,state.power_cgram_sha256=string.rep("a",64),string.rep("b",64),string.rep("c",64)
  end
  if opening>=12 then
    state.pixels=active and "" or string.rep("p",8193)
    state.pixel_bytes=#state.pixels + (failure=="short" and not active and 1 or 0)
    state.pixels_sha256,state.output_sha256=string.rep("f",64),string.rep("d",64)
    state.output_frame,state.output_width,state.output_overscan=active and 1 or 2,active and 0 or 256,0
  end
  if opening>=13 then
    state.display_bytes=active and 0 or 2
    state.display_rows,state.display_links,state.display_startup_rows=0,0,0
    state.display_writes,state.oam_commits,state.power_draw_oam_end=0,0,131368
    state.oam_sha256,state.display_sha256=string.rep("e",64),string.rep("9",64)
    if not active and failure~="truncated" then state.pixels=state.pixels.."ab" end
  end
  if opening==14 then
    state.field_odd,state.field_copy,state.field_start=active and 0 or 1,0,0
    state.field_latch_rows,state.field_base_sha256=0,string.rep("7",64)
  end
  return state
end
local blocks = {profile,profile.accumulator,profile.stack,profile.index,profile.immediate,profile.sram,profile.alu,profile.indexed_alu,profile.power,profile.pixel,profile.display,profile.field}
local cap
local seeded_base=capability(conditions).revision
for _,v in ipairs({0,1,14,2,3,4,5,6,7,8,9,10,11,12,13}) do
  version=v
  profile.bind(native)
  if v>=10 and v<=13 then
    assert(capability().revision==profile.indexed_alu.revisions[old.revision])
    assert(not profile.selected({[profile.power.block]=true}))
  end
  cap=capability((v>=10 and v<=13) and conditions or nil)
  local top=blocks[v-1]
  assert(cap.revision==(top and top.revisions[v>=10 and seeded_base or old.revision] or old.revision))
  local seen={}
  for _,entry in ipairs(cap.event_classes) do seen[entry.id]=true end
  for i,p in ipairs(blocks) do
    local available=top~=nil and i<v
    assert((seen[p.block] or false)==available)
    assert((profile.selected({[p.block]=true})==p)==available)
  end
  assert((seen[profile.sram.fence] or false)==(v>=7 and top~=nil))
  assert((seen[profile.alu.fence] or false)==(v>=8 and top~=nil))
  assert((seen[profile.power.fence] or false)==(v>=10 and v<=13))
  assert((seen[profile.pixel.fence] or false)==(v>=11 and top~=nil))
  assert((seen[profile.pixel.output] or false)==(v>=11 and top~=nil))
  assert((seen[profile.display.fence] or false)==(v>=12 and top~=nil))
  assert((seen[profile.display.output] or false)==(v>=12 and top~=nil))
  assert((seen[profile.field.fence] or false)==(v==13))
  assert((seen[profile.field.output] or false)==(v==13))
  assert((seen[profile.fence] or false)==(top~=nil))
end
assert(not profile.selected({[profile.index.block]=true,[profile.stack.block]=true}))
local classes = {}
for _,entry in ipairs(cap.event_classes) do
  classes[entry.id]={id=entry.id,contract_sha256=entry.contract_sha256}
end
local function request()
  return {capture_id="capture-test", launch_id="launch-test", request_digest_sha256=string.rep("a",64),
    capability_revision=cap.revision, origin="next_frame_boundary",frames=1,warmup_frames=0,
    event_classes={classes.frame_boundary,classes[profile.block],classes[profile.fence],classes.frame_completed},
    limits={max_frames=1,max_events=100000,max_bytes=64*1024*1024,
      max_line_bytes=65536,max_host_ms=5000,progress_interval_ms=250}}
end
for _,mutate in ipairs({
  function(p) p.warmup_frames=1; p.limits.max_frames=2 end,
  function(p) p.event_classes[3]=classes[wram.fence] end,
  function(p) p.event_classes[4]=nil end,
  function(p) p.event_classes[5]=classes[wram.block] end,
  function(p) p.event_classes[5]=classes[profile.accumulator.block] end,
  function(p) p.event_classes[5]=classes[profile.stack.block] end,
  function(p) p.event_classes[5]=classes[profile.index.block] end,
  function(p) p.event_classes[3]=classes[profile.index.block] end,
  function(p) p.event_classes[5]=classes[profile.immediate.block] end,
  function(p) p.event_classes[3]=classes[profile.immediate.block] end,
  function(p) p.event_classes[2]=classes[profile.sram.block] end,
  function(p) p.event_classes[3]=classes[profile.sram.fence] end,
  function(p) p.event_classes[2]=classes[profile.immediate.block]; p.event_classes[3]=classes[profile.sram.fence] end,
  function(p) p.event_classes[2]=classes[profile.alu.block]; p.event_classes[3]=classes[profile.sram.fence] end,
  function(p) p.event_classes[2]=classes[profile.sram.block]; p.event_classes[3]=classes[profile.alu.fence] end,
  function(p) p.event_classes[5]=classes[profile.alu.block] end,
  function(p) p.event_classes[2]=classes[profile.indexed_alu.block] end,
  function(p) p.event_classes[2]=classes[profile.alu.block]; p.event_classes[5]=classes[profile.indexed_alu.block] end,
  function(p) p.event_classes[2]=classes[profile.power.block]; p.event_classes[3]=classes[profile.alu.fence] end,
  function(p) p.event_classes[2]=classes[profile.indexed_alu.block]; p.event_classes[3]=classes[profile.power.fence] end,
  function(p) p.event_classes[2]=classes[profile.pixel.block]; p.event_classes[3]=classes[profile.pixel.fence] end,
  function(p) p.event_classes[2]=classes[profile.pixel.block]; p.event_classes[3]=classes[profile.pixel.fence]; p.event_classes[5]=classes[wram.block] end,
  function(p) p.event_classes[5]=classes[profile.pixel.output] end,
  function(p) p.event_classes[2]=classes[profile.pixel.output]; p.event_classes[3]=classes[profile.power.fence] end,
  function(p) p.event_classes[2]=classes[profile.display.block]; p.event_classes[3]=classes[profile.display.fence] end,
  function(p) p.event_classes[2]=classes[profile.display.block]; p.event_classes[3]=classes[profile.display.fence]; p.event_classes[5]=classes[profile.pixel.output] end,
  function(p) p.event_classes[2]=classes[profile.pixel.block]; p.event_classes[3]=classes[profile.pixel.fence]; p.event_classes[5]=classes[profile.display.output] end,
  function(p) p.event_classes[2]=classes[profile.field.block]; p.event_classes[3]=classes[profile.field.fence] end,
  function(p) p.event_classes[2]=classes[profile.field.block]; p.event_classes[3]=classes[profile.display.fence]; p.event_classes[5]=classes[profile.field.output] end,
  function(p) p.event_classes[2]=classes[profile.field.block]; p.event_classes[3]=classes[profile.field.fence]; p.event_classes[5]=classes[profile.display.output] end,
  function(p) p.event_classes[2]=classes[profile.display.block]; p.event_classes[3]=classes[profile.display.fence]; p.event_classes[5]=classes[profile.field.output] end,
  function(p) p.limits.max_bytes=64*1024*1024+1 end,
  function(p) p.stop_on={event_class=profile.block,occurrence=1} end,
}) do
  local p=request()
  mutate(p)
  assert(not recording.validate(p,p.launch_id,1,0))
end
local function trial(selected,action,fault)
  local block=selected.block
  opening=action
  failure,cleared=fault,false
  local p=request()
  p.event_classes[2]=assert(classes[block])
  p.event_classes[3]=assert(classes[selected.fence])
  if selected.output then p.event_classes[5]=assert(classes[selected.output]) end
  local sink={lines={}}
  function sink.write(line) sink.lines[#sink.lines+1]=json.decode(line); return #line end
  function sink.close() return true end
  local state=assert(recording.start(p,1,p.launch_id,1,0,sink,nil,nil,nil,nil,function() return true end))
  assert(recording.attach_hooks(state) and active)
  if fault=="cancel" then recording.cancel(state,1) else recording.tick(state,2,1) end
  local result=recording.result(state,10)
  assert(cleared and not active)
  if fault=="ok" then
    local last=selected.output and 7 or 5
    assert(result.integrity=="complete" and result.events==last+1)
    local lines=sink.lines
    if selected.output then
      for i=5,6 do
        local part=lines[i]
        assert(part.class==selected.output and part.clock.tick==257 and part.payload.offset==(i-5)*8192)
        local suffix=i==6 and action>=13 and "6162" or ""
        assert(part.payload.data==string.rep("70",i==5 and 8192 or 1)..suffix)
      end
      assert(lines[2].payload.pixel_bytes==0 and lines[last].payload.pixel_bytes==8193)
      if action>=13 then
        assert(lines[2].payload.display_bytes==0 and lines[last].payload.display_bytes==2)
        assert(lines[last].payload.power_draw_oam_end==131368 and lines[last].payload.oam_sha256==string.rep("e",64))
      end
      if action==14 then
        assert(lines[2].payload.field_odd==0 and lines[last].payload.field_odd==1)
        assert(lines[last].payload.field_base_sha256==string.rep("7",64))
      else
        assert(lines[last].payload.field_odd==nil)
      end
      assert(lines[last].payload.pixels==nil and lines[last].payload.output_width==256)
    end
    for _,i in ipairs({2,last}) do
      assert(lines[i].class==selected.fence)
      local payload=lines[i].payload
      for _,field in ipairs({"alu_begins","alu_ends","alu_reads"}) do
        assert(payload[field]==(action>=9 and 0 or nil))
      end
      assert(payload.power_draw_start==(action>=11 and 114720 or nil))
      assert(payload.power_cgram_sha256==(action>=11 and string.rep("c",64) or nil))
      if action>=8 then
        assert(payload.sram_size==(action>=11 and 0x40000 or 8192) and payload.sram_header==0x7fb0 and payload.sram_pages_sha256==string.rep("b",64))
        assert(payload.sram_reads==0 and payload.sram_writes==0)
      else
        assert(payload.sram_size==nil and payload.sram_reads==nil and payload.sram_writes==nil)
      end
    end
    assert(lines[3].class==block and lines[4].class==block)
    local writes=action>=11 and 0 or 1
    assert(lines[2].payload.host_write_generation==writes and lines[last].payload.host_write_generation==writes)
    assert(lines[3].payload.rows==256 and lines[4].payload.rows==1 and lines[4].payload.ordinal==256)
    assert(lines[last].clock.tick==257 and lines[last].payload.closing)
  else
    assert(result.integrity==((fault=="overflow" or fault=="short" or fault=="truncated") and "lossy" or "unverifiable"))
  end
end
for _,fault in ipairs({"ok","overflow","epoch","cancel"}) do trial(profile.power,11,fault) end
for _,fault in ipairs({"ok","overflow","epoch","cancel","short"}) do trial(profile.pixel,12,fault) end
for _,fault in ipairs({"ok","overflow","epoch","cancel","short","truncated"}) do
  trial(profile.display,13,fault)
  trial(profile.field,14,fault)
end
wram.before_host_write()
local edited=request()
edited.event_classes[2],edited.event_classes[3]=classes[profile.power.block],classes[profile.power.fence]
assert(not recording.validate(edited,edited.launch_id,1,0))
edited.event_classes[2],edited.event_classes[3],edited.event_classes[5]=classes[profile.pixel.block],classes[profile.pixel.fence],classes[profile.pixel.output]
assert(not recording.validate(edited,edited.launch_id,1,0))
edited.event_classes[2],edited.event_classes[3],edited.event_classes[5]=classes[profile.display.block],classes[profile.display.fence],classes[profile.display.output]
assert(not recording.validate(edited,edited.launch_id,1,0))
edited.event_classes[2],edited.event_classes[3],edited.event_classes[5]=classes[profile.field.block],classes[profile.field.fence],classes[profile.field.output]
assert(not recording.validate(edited,edited.launch_id,1,0))
local actions = {0,4,5,6,7,8,9,10}
for i,action in ipairs(actions) do
  for _,fault in ipairs({"ok","overflow","epoch","cancel"}) do trial(blocks[i],action,fault) end
end
print("ppu_lineage_test: ok")
