-- Native controller latches and guest MMIO reads have different encodings.
local Json = require("emucap_json")
local M = {}
local domains = {
  snes = {"snes_port0_serial_latch", "snes_b_y_select_start_up_down_left_right_a_x_l_r_lsb"},
  nes = {"nes_port0_serial_latch", "nes_a_b_select_start_up_down_left_right_lsb"},
  gb = {"gb_p1_cpu_bus_read", "p1_active_low_byte_selector_includes_select_bits"},
  gbc = {"gb_p1_cpu_bus_read", "p1_active_low_byte_selector_includes_select_bits"},
  gba = {"gba_keyinput_byte_read", "keyinput_active_low_byte_selector_0130_or_0131"},
  gamegear = {"sms_gg_port0_read", "dc_port0_low_six_or_gg_start_bit_seven"},
}
local function integer(n, max)
  return math.type(n) == "integer" and n >= 0 and n <= max
end

function M.new(api, system, generation, array)
  local domain = domains[system]
  if not generation or not domain or not api.getControllerPolls or not api.queueControllerPolls then return end
  local native = api.getControllerPolls(0, 0)
  local self = { capability = {
    port=0, domain=domain[1], encoding=domain[2], trace_capacity=1024, max_replay=1024,
    trace_method="read_input_polls", replay_method="queue_input_poll_replay",
    counter="generation_monotonic", clock_domain="mesen_master_clock",
    boundary=domain[1], frame_domain="native_frame",
  } }
  if system == "nes" and native.nes_topology_generation then
    self.capability.replay_topology = "nes_physical_port_zero_v1"
  end
  if native.native_poll_context then self.capability.native_poll_context = true end
  local function supported(native)
    if system == "nes" then
      return native.native_poll_context and native.nes_direct_port_zero == true
        and math.type(native.nes_topology_generation) == "integer" and native.nes_topology_generation > 0
    end
    return system ~= "snes" or (native.snes_single_standard_pad == true
      and math.type(native.snes_topology_generation) == "integer" and native.snes_topology_generation > 0)
  end
  function self.supported()
    return (system ~= "snes" and system ~= "nes") or supported(api.getControllerPolls(0, 0))
  end
  function self.topology(native)
    return system == "nes" and native.nes_topology_generation or native.snes_topology_generation
  end
  function self.read(p)
    local after, limit = p.after_sequence or 0, p.limit or 128
    if not integer(after, 0x1fffffffffffff) or not integer(limit,1024) or limit == 0 then
      return false, "bad_params", "invalid poll cursor or page size"
    end
    local ok, result = pcall(api.getControllerPolls, after, limit)
    if not ok then return false, "bad_params", tostring(result) end
    if not supported(result) then return false, "bad_state", "controller port topology is unsupported" end
    result.entries = array(result.entries)
    result.next_sequence = #result.entries == 0 and after or result.entries[#result.entries].sequence
    result.dropped_before_cursor = math.max(0, result.first_available - after - 1)
    result.generation, result.domain, result.encoding = generation, domain[1], domain[2]
    result.port = 0
    return true, result
  end
  local plan
  function self.recording_plan() return plan end
  function self.queue(p)
    if p.generation ~= generation or not integer(p.clock_epoch,0x1fffffffffffff)
      or not integer(p.after_sequence,0x1fffffffffffff) or not Json.is_array(p.entries) or #p.entries > 1024 then
      return false, "bad_params", "replay requires this launch generation, epoch, cursor and at most 1024 samples"
    end
    local native = api.getControllerPolls(0, 0)
    if #p.entries > 0 and not supported(native) then
      return false, "bad_state", "controller port topology is unsupported"
    end
    if system == "nes" and (not integer(p.topology_generation, 0x1fffffffffffff) or p.topology_generation ~= native.nes_topology_generation) then
      return false, "bad_state", "NES replay requires the observed topology_generation"
    end
    local packed = {}
    for i, sample in ipairs(p.entries) do
      if not Json.is_object(sample) or not integer(sample.selector,65535) or not integer(sample.controller_word,65535) then
        return false, "bad_params", "invalid selector or controller word"
      end
      packed[i] = (sample.selector << 16) | sample.controller_word
    end
    local ok, count = pcall(api.queueControllerPolls, p.after_sequence, p.clock_epoch, packed, p.topology_generation)
    if not ok then return false, "bad_state", tostring(count) end
    plan = #p.entries > 0 and {after_sequence=p.after_sequence,epoch=p.clock_epoch,topology=self.topology(native),entries=p.entries} or nil
    return true, {queued=count, after_sequence=p.after_sequence, clock_epoch=p.clock_epoch, generation=generation}
  end
  local conflicts = {set_input=true, press_buttons=true, reset=true, power_cycle=true,
    load_state=true, probe=true, record_window=true, save_state=true}
  function self.conflicts(method)
    return conflicts[method] and api.getControllerPolls(0,0).replay_remaining > 0
  end
  function self.cancel()
    plan = nil
    local cursor = api.getControllerPolls(0,0)
    if cursor.replay_remaining > 0 then
      api.queueControllerPolls(cursor.last_sequence, cursor.clock_epoch, {}, self.topology(cursor))
    end
  end
  return self
end
return M
