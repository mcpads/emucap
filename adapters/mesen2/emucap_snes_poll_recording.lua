-- Record native SNES port-zero latches or Game Boy P1 reads between exact CPU fences.
local portable = require("emucap_portable_input")
local M = {sample="snes_controller_poll", fence="snes_controller_poll_fence"}

function M.selected(p)
  if type(p.event_classes) ~= "table" then return false end
  for _, entry in ipairs(p.event_classes) do
    if type(entry) == "table" and (entry.id == M.fence or portable.classes[entry.id] ~= nil) then return true end
  end
  return false
end

function M.new(api, controller, system)
  if not controller or not api.getControllerPolls or not api.breakAtFrameBoundary then return end
  local source = {sample=M.sample, fence=M.fence, selected=M.selected, supported=controller.supported}
  local profile = portable.for_console(system, api)
  if system and system ~= "snes" and not profile then return end
  local nes = system == "nes"
  source.context = not nes and controller.capability and controller.capability.native_poll_context == true
  local pad_types = {None=0, NesController=1, FamicomController=2, FamicomControllerP2=3}
  source.profile = profile
  source.joint = profile and profile.joint or "snes_controller_poll_with_cpu"
  source.fence = profile and profile.fence or M.fence
  source.classes = profile and {source.joint, source.fence} or {M.sample,M.fence,source.joint}
  source.revisions = {
    ["206b5e5cf4eef8312d693c00a0fb5b03ebc53009b9e679aab07204706d249695"] =
      "d0809e2fc0c83f8ead18f476db0dc3601e710b7d6b64ed4f04045dacaeb67e79",
    ["c65d0db00a66037c59208f460b510ffda0444ed14b409c9b600cc1d26667c128"] =
      "2d81287d4fdb5aa5689770bc0fc7b30154193837f0af540a155bd32ce72b5288",
  }
  if profile then
    local dispatch = require("emucap_dispatch").register_profiles[system]
    source.revisions = {[dispatch.revision]=profile.revision}
  end
  function source.open(declared, prior_epoch, prior_sequence)
    local native = api.getControllerPolls(0, 0)
    local topology = native.nes_topology_generation or native.snes_topology_generation
    if nes and not controller.supported() then error("unverified physical NES port zero", 0) end
    local debugger_generation
    if native.native_poll_context then
      debugger_generation = api.getControlState().generation
      assert(math.type(debugger_generation) == "integer" and debugger_generation > 0, "missing poll debugger generation")
    end
    if not profile and (native.snes_single_standard_pad ~= true or math.type(native.snes_topology_generation) ~= "integer"
        or native.snes_topology_generation <= 0) then error("unverified SNES controller topology", 0) end
    if declared then
      if math.type(prior_epoch) ~= "integer" or native.clock_epoch ~= prior_epoch + 1 or native.replay_remaining ~= 0 then
        error("origin did not establish a new unclaimed native latch epoch", 0)
      end
      if (nes or declared.format == "sms_z80_port_read_replay_v1" or declared.format == "gba_keyinput_poll_replay_v1" or declared.format == "gb_p1_poll_replay_v1") and native.last_sequence ~= prior_sequence then
        error("input was sampled between the restore request and the first dispatch", 0)
      end
      local tick = api.getMasterClock()
      local packed = {}
      for i, row in ipairs(declared.entries) do packed[i] = (row.selector << 16) | row.controller_word end
      local queued = api.queueControllerPolls(native.last_sequence, native.clock_epoch, packed, nes and topology or nil)
      if queued ~= #packed then
        controller.cancel()
        error("native origin replay arming failed", 0)
      end
      return {epoch=native.clock_epoch, topology=topology, cursor=native.last_sequence,
        debugger_generation=debugger_generation, port0=pad_types[native.nes_port_zero], port1=pad_types[native.nes_port_one],
        opening=native.last_sequence, plan=declared.entries, tick=tick}
    end
    local plan = controller.recording_plan()
    if native.replay_remaining > 0 and (not plan or plan.after_sequence ~= native.last_sequence
        or plan.topology ~= topology or plan.epoch ~= native.clock_epoch or #plan.entries ~= native.replay_remaining) then
      error("queued replay must start at this native latch boundary", 0)
    end
    return {epoch=native.clock_epoch, topology=topology, cursor=native.last_sequence, opening=native.last_sequence,
      debugger_generation=debugger_generation, port0=pad_types[native.nes_port_zero], port1=pad_types[native.nes_port_one],
      plan=native.replay_remaining > 0 and plan.entries or nil, tick=api.getMasterClock()}
  end
  function source.fence_payload(c, closing)
    return {topology_generation=nes and c.topology or nil, debugger_generation=nes and c.debugger_generation or nil,
      port0_type=nes and c.port0 or nil, port1_type=nes and c.port1 or nil, epoch=c.epoch, native_count=c.cursor, closing=closing, replay_count=c.plan and #c.plan or 0,
      cpu_tick=profile and api.getCpuCycleCount(api.cpuType[profile.cpu_type]) or nil}
  end
  function source.drain(c, final, emit)
    local native = api.getControllerPolls(c.cursor, 1024)
    if nes and (not native.nes_direct_port_zero or native.nes_topology_generation ~= c.topology) then
      error("NES controller topology changed during recording", 0)
    end
    if not profile and (native.snes_single_standard_pad ~= true or native.snes_topology_generation ~= c.topology) then
      error("SNES controller topology changed during recording", 0)
    end
    if native.first_available > c.cursor + 1 then error("native controller latch history overflow", 0) end
    if native.clock_epoch ~= c.epoch or native.last_sequence ~= c.cursor + #native.entries then
      error("controller latch epoch or counter changed", 0)
    end
    if native.failed_sequence > c.opening then error("native controller replay failed", 0) end
    for _, row in ipairs(native.entries) do
      local next_sequence = c.cursor + 1
      local expected = c.plan and c.plan[next_sequence - c.opening]
      if row.sequence ~= next_sequence or row.clock_epoch ~= c.epoch or row.clock < c.tick
          or (profile and not profile.valid(row.selector, row.controller_word)) or (not profile and row.selector ~= 0x4016)
          or (nes and row.replay_mask ~= 0xff) or row.controller_word > (profile and 0xff or 0x0fff)
          or row.replayed ~= (c.plan ~= nil)
          or (c.plan and (not expected or expected.selector ~= row.selector or expected.controller_word ~= row.controller_word)) then
        error("controller latch differs from declared replay or native cursor", 0)
      end
      if c.debugger_generation then
        if row.debugger_generation ~= c.debugger_generation or math.type(row.main_cpu_boundary_count) ~= "integer"
            or ((row.native_word ~ row.controller_word) & ~row.replay_mask) ~= 0
            or (not row.replayed and row.native_word ~= row.controller_word) then
          error("invalid native poll context", 0)
        end
      end
      c.cursor, c.tick = next_sequence, row.clock
      local effect = emit(row.clock, {epoch=c.epoch, ordinal=c.cursor, native_frame=row.frame,
        native_word=nes and row.native_word or nil, replay_mask=nes and row.replay_mask or nil,
        topology_generation=nes and c.topology or nil, debugger_generation=nes and row.debugger_generation or nil,
        main_cpu_boundary_count=nes and row.main_cpu_boundary_count or nil,
        port=0, selector=row.selector, supplied_word=expected and expected.controller_word or row.controller_word,
        applied_word=row.controller_word, replayed=row.replayed}, row)
      if effect then return effect end
    end
    local remaining = c.plan and #c.plan - (c.cursor - c.opening) or 0
    local tick = api.getMasterClock()
    if native.replay_remaining ~= remaining or (final and remaining ~= 0) or tick < c.tick then
      error("native replay remainder or closing latch clock differs", 0)
    end
    c.tick = tick
  end
  -- Limit zero reads the native cursor without walking retained latch history.
  function source.pending(c)
    return api.getControllerPolls(c.cursor, 0).last_sequence ~= c.cursor
  end
  source.release = controller.cancel
  return source
end
return M
