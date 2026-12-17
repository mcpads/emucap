package.path = (os.getenv('EMUCAP_ADAPTER_DIR') or '.') .. '/?.lua;' .. package.path
local Advance = require('emucap_control_advance')
local function fixture(unit, count)
  local s = {generation = 1, monotonicMs = 100, halted = true,
    instructionBoundaries = 0, haltedCpuSteps = 0, ppuCycles = 0}
  local calls = {steps = 0, breaks = 0, wakes = 0}
  local host = {stepType = {ppuFrame = 1, step = 2}}
  function host.getControlState(...) assert(select('#',...)==0); local r = {}; for k,v in pairs(s) do r[k]=v end; return r end
  function host.step(n, kind)
    assert(s.halted); calls.steps = calls.steps + 1; s.halted = false
    s.ppuRemaining = kind == 1 and n * 100 or -1
    s.instructionRemaining = kind == 2 and n or -1
  end
  function host.breakExecution()
    calls.breaks = calls.breaks + 1
    -- This replaces counters without proving stop, just like the native request.
    s.ppuRemaining, s.instructionRemaining = -1, 1
  end
  function host.endPacingWait() calls.wakes = calls.wakes + 1 end
  return Advance.new(host, unit or 'frames', count or 60), s, calls, host
end

-- Scheduled work is not completed work. A fractional frame is not rounded up,
-- and cancel acknowledgement cannot substitute for the eventual native halt.
do
  local d,s,c = fixture(); assert(d:poll() == nil)
  s.ppuCycles = 1250; assert(d:cancel()); assert(c.breaks == 1 and c.wakes == 1)
  assert(d:poll() == nil); s.halted = true
  local r = assert(d:poll()); assert(r.status == 'interrupted' and r.count == 12)
  assert(c.steps == 1 and r.stop_deadline_ms == 5100)
  r.count = 999; assert(d:poll().count == 12)
end
-- An undispatched cancellation does not advance the guest.
do
  local d,s,c = fixture(); assert(d:cancel()); local r = assert(d:poll())
  assert(r.count == 0 and r.status == 'interrupted' and c.steps == 0 and c.breaks == 0)
end
-- Exact completion wins a late cancellation only once a stop is observed.
do
  local d,s,c = fixture('frames', 2); d:poll(); s.ppuCycles = 200
  d:cancel(); assert(d:poll() == nil); s.halted = true
  assert(d:poll().status == 'completed' and c.steps == 1)
end
-- Intermediate chunks continue, while an independent breakpoint halts early.
do
  local d,s,c = fixture(); d:poll(); s.ppuCycles = 3000; s.halted = true
  assert(d:poll() == nil and c.steps == 2)
  s.ppuCycles = 3700; s.halted = true
  local r = assert(d:poll()); assert(r.count == 37 and r.reason == 'native_interruption')
end
-- Native instruction units include HALT iterations; they are not opcode counts.
do
  local d,s = fixture('instructions', 10); d:poll()
  s.instructionBoundaries, s.haltedCpuSteps, s.halted = 2, 8, true
  assert(d:poll().status == 'completed')
end
-- Repeated cancellation and late stopped callbacks cannot renew a failed budget.
do
  local d,s,c = fixture(); d:poll(); d:cancel()
  s.monotonicMs = 5000; d:cancel(); assert(c.breaks == 1)
  s.monotonicMs, s.halted = 5101, true
  local r,e = d:poll(); assert(r == nil and e == 'stop_deadline_exceeded')
  assert(d:is_retired()); s.monotonicMs = 5102; assert(d:poll() == nil)
end
-- A host timeout requests stop first and publishes only after actual halt.
do
  local d,s,c = fixture(); d:poll(); s.monotonicMs = 245100
  assert(d:poll() == nil and c.breaks == 1)
  s.halted = true; assert(d:poll().reason == 'host_timeout')
end
-- Changed debugger generation or regressing native counters invalidate proof.
for _, field in ipairs({'generation', 'monotonicMs', 'ppuCycles', 'instructionBoundaries', 'haltedCpuSteps'}) do
  local d,s,c = fixture(); d:poll()
  if field == 'generation' then s[field] = 2
  elseif field == 'monotonicMs' then s[field] = 99
  else s[field] = -1 end
  assert(d:poll() == nil and d:is_retired())
  if field == 'generation' then assert(c.breaks == 0 and c.wakes == 0) end
end
do
  local d,s = fixture(); d:poll(); s.ppuCycles = 10; d:poll(); s.ppuCycles = 9
  local r,e = d:poll(); assert(r == nil and e == 'native_counter_regressed')
end
-- A native dispatch failure may already have resumed; retire and request stop.
do
  local d,s,c,h = fixture()
  h.step = function() s.halted = false; error('failed after resume') end
  local r,e = d:poll()
  assert(r == nil and e == 'native_step_failed' and d:is_retired())
  assert(c.breaks == 1 and c.wakes == 1)
end
print('mesen owned native advance tests passed')

-- Selected CPU clocks are bound to every native observation and admission.
do
  local s={generation=1,monotonicMs=1,halted=true,instructionBoundaries=10,
    haltedCpuSteps=0,ppuCycles=0,cpuType=1}
  local host={stepType={step=2,ppuFrame=1}}
  host.getControlState=function(cpu)
    assert(cpu==1); local copy={}; for k,v in pairs(s) do copy[k]=v end; return copy
  end
  host.step=function(count,kind,cpu)
    assert(count==3 and kind==2 and cpu==1)
    s.halted=false; s.instructionRemaining=3
  end
  local d=Advance.new(host,'instructions',3,1)
  assert(d:poll()==nil)
  s.instructionBoundaries=13; s.halted=true
  assert(d:poll().count==3)
  s.cpuType=0
  local wrong=Advance.new(host,'instructions',1,1)
  local _,err=wrong:poll(); assert(err=='native_cpu_selection_mismatch')
end

-- Cancellation replaces the selected CPU step without confusing its clock with main.
do
  local s={generation=1,monotonicMs=10,halted=true,instructionBoundaries=0,
    haltedCpuSteps=0,ppuCycles=0,cpuType=1}
  local calls=0
  local host={stepType={step=2,ppuFrame=1},endPacingWait=function() end}
  host.getControlState=function(cpu)
    assert(cpu==1); local copy={}; for k,v in pairs(s) do copy[k]=v end; return copy
  end
  host.step=function(n,kind,cpu)
    assert(cpu==1 and kind==2); calls=calls+1
    assert(n==(calls==1 and 100 or 1))
    s.halted=false; s.instructionRemaining=n
  end
  local d=Advance.new(host,'instructions',100,1)
  d:poll(); s.instructionBoundaries=4
  assert(d:cancel() and calls==2)
  s.instructionBoundaries=5; s.halted=true
  local result=assert(d:poll())
  assert(result.status=='interrupted' and result.count==5 and result.reason=='cancelled')
end

-- Large native counters remain exact across the former signed/unsigned 32-bit edges.
for _,edge in ipairs({0x80000000,0x100000000,0x20000000000000}) do
  for _,unit in ipairs({'frames','instructions'}) do
    local d,s=fixture(unit,2)
    s.generation=edge+7
    s.monotonicMs=edge-1
    s.ppuCycles=edge-1
    s.instructionBoundaries=edge-1
    s.haltedCpuSteps=edge-1
    assert(d:poll()==nil)
    s.monotonicMs=edge+1
    s.ppuCycles=s.ppuCycles+200
    s.instructionBoundaries=s.instructionBoundaries+1
    s.haltedCpuSteps=s.haltedCpuSteps+1
    s.halted=true
    local result,err=d:poll()
    assert(result and not err and result.status=='completed' and result.count==2)
    assert(result.generation==edge+7 and result.stopped_at_ms==edge+1)
  end
end
print('Large native counter deltas remain exact')
