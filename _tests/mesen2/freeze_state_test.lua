-- A recording terminal and a later explicit step are different halt causes. Frame-boundary
-- eligibility survives a frame step, while instruction and interrupt halts remain ineligible.

local dir = os.getenv("EMUCAP_ADAPTER_DIR") or "."
package.path = dir .. "/?.lua;" .. package.path
local FreezeState = require("emucap_freeze_state")

local function equal(actual, expected, label)
  if actual ~= expected then
    error(string.format("%s: expected %s, got %s", label, tostring(expected), tostring(actual)), 2)
  end
end

do
  local state = FreezeState.halt("record_window", true)
  equal(state.reason, "record_window", "recording halt reason")
  equal(FreezeState.can_start_recording(state), true, "recording boundary is reusable")

  state = FreezeState.after_step("frames")
  equal(state.reason, "step", "frame step replaces the prior halt reason")
  equal(FreezeState.can_start_recording(state), true, "frame step ends at a reusable boundary")
end

do
  local state = FreezeState.after_step("instructions")
  equal(state.reason, "step", "instruction step halt reason")
  equal(FreezeState.can_start_recording(state), false,
    "instruction step does not claim a frame boundary")

  state = FreezeState.halt("breakpoint", false)
  equal(FreezeState.can_start_recording(state), false,
    "breakpoint halt does not inherit earlier recording eligibility")
  equal(FreezeState.can_start_recording(state, "reset_release"), true,
    "reset release establishes a new boundary instead of inheriting the breakpoint halt")
  equal(FreezeState.can_start_recording(state, "state_load"), true,
    "state load establishes its own next real frame boundary")
end

do
  local dispatch = require("emucap_dispatch")
  local counts = {generation=1, instructionBoundaries=1}
  local epoch = 1
  local api = {getControlState=function() return counts end, getProcessorClockEpoch=function() return epoch end}
  local function eligible(mutations)
    return dispatch.first_launch_halt(api, {native=1}, true, true, "launch", mutations)
  end
  equal(eligible(0), true, "pristine first dispatch")
  equal(eligible(1), false, "mutated first instruction")
  counts.instructionBoundaries = 2
  equal(eligible(0), false, "progressed launch")
  counts.instructionBoundaries, epoch = 1, 2
  equal(eligible(0), false, "replaced clock epoch")
  counts.generation, epoch = 2, 1
  equal(eligible(0), false, "replaced debugger")
end

print("ALL EMUCAP FREEZE STATE TESTS PASSED")
