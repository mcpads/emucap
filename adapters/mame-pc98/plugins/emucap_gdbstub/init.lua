-- license:BSD-3-Clause
-- Derived from MAME's bundled gdbstub plugin.

local exports = {
  name = "emucap_gdbstub",
  version = "0.1.0",
  description = "emucap MAME GDB bridge helper",
  license = "BSD-3-Clause",
  author = { name = "emucap" }
}

local emucap_gdbstub = exports

-- MAME console point identifiers and debugger command expressions are hexadecimal.
-- Wire replies remain decimal numeric identifiers for the Rust bridge.
function exports.debugger_point_index(message, prefix)
  local digits = tostring(message):match(prefix .. " ([%x]+)%f[^%w]")
  return digits and tonumber(digits, 16) or nil
end

function exports.debugger_point_clear_command(kind, index)
  return string.format("%sclear %X", kind, index)
end

local regmaps = {
  i386 = {
    togdb = {
      EAX = 1, ECX = 2, EDX = 3, EBX = 4, ESP = 5, EBP = 6, ESI = 7, EDI = 8, EIP = 9, EFLAGS = 10,
      CS = 11, SS = 12, DS = 13, ES = 14, FS = 15, GS = 16
    },
    fromgdb = {
      "EAX", "ECX", "EDX", "EBX", "ESP", "EBP", "ESI", "EDI", "EIP", "EFLAGS", "CS", "SS", "DS", "ES", "FS", "GS"
    },
    regsize = 4,
    addrsize = 4,
    pcreg = "EIP"
  }
}

regmaps.m68000 = {
  togdb = {
    D0 = 1, D1 = 2, D2 = 3, D3 = 4, D4 = 5, D5 = 6, D6 = 7, D7 = 8,
    A0 = 9, A1 = 10, A2 = 11, A3 = 12, A4 = 13, A5 = 14, A6 = 15, SP = 16,
    SR = 17, CURPC = 18
  },
  fromgdb = {
    "D0", "D1", "D2", "D3", "D4", "D5", "D6", "D7",
    "A0", "A1", "A2", "A3", "A4", "A5", "A6", "SP", "SR", "PC"
  },
  regsize = 4,
  addrsize = 4,
  pcreg = "CURPC"
}

regmaps.i386sx = regmaps.i386
regmaps.i486 = regmaps.i386
regmaps.pentium = regmaps.i386

local reset_subscription, stop_subscription, frame_subscription
local pre_save_subscription, post_load_subscription
local mame_profile = os.getenv("EMUCAP_MAME_PROFILE") or "pc98"
local is_neogeo_profile =
  mame_profile == "neogeo"
  or mame_profile == "neogeo_mvs"
  or mame_profile == "neogeo_aes"
  or mame_profile == "neogeo_cd"
local input_aliases = {
  escape = "esc",
  return_key = "enter",
  ["return"] = "enter",
  start = "enter",
  select = "space",
  delete = "del",
  insert = "ins",
  pageup = "pgup",
  pagedown = "pgdn",
  back_space = "backspace",
  bksp = "backspace",
  bs = "backspace"
}
local pc98_pointer_buttons = {
  ["mouse left button"] = "mouse_left",
  ["mouse right button"] = "mouse_right",
  ["mouse middle button"] = "mouse_middle",
}

local function makele(val, len)
  local str = ""
  for count = 0, len - 1 do
    str = str .. string.format("%.2x", (val >> (count * 8)) & 0xff)
  end
  return str
end

local function fromle(str)
  local val = 0
  for count = 0, (#str // 2) - 1 do
    local byte = tonumber(str:sub(count * 2 + 1, count * 2 + 2), 16) or 0
    val = val | (byte << (count * 8))
  end
  return val
end

local function hex_to_string(hex)
  local out = {}
  for i = 1, #hex, 2 do
    local b = tonumber(hex:sub(i, i + 1), 16)
    if not b then return nil end
    out[#out + 1] = string.char(b)
  end
  return table.concat(out)
end

local function string_to_hex(value)
  return (tostring(value or ""):gsub(".", function(ch)
    return string.format("%02x", string.byte(ch))
  end))
end

local function media_device_id(tag, image)
  local brief = tostring(image.brief_instance_name or "")
  if brief ~= "" then return brief end
  local instance = tostring(image.instance_name or "")
  if instance ~= "" then return instance end
  return tostring(tag or ""):gsub("^:", "")
end

local function media_descriptor(tag, image)
  local mounted = image.exists and true or false
  return table.concat({
    string_to_hex(media_device_id(tag, image)),
    string_to_hex(image.image_type_name or ""),
    image.is_reset_on_load and "1" or "0",
    image.must_be_loaded and "1" or "0",
    mounted and "1" or "0",
    (mounted and image.readonly) and "1" or "0",
    string_to_hex(mounted and image.filename or "")
  }, "|")
end

local function find_media_device(requested)
  for tag, image in pairs(manager.machine.images) do
    local tag_name = tostring(tag or "")
    if requested == media_device_id(tag, image)
        or requested == tag_name
        or requested == tag_name:gsub("^:", "")
        or requested == tostring(image.instance_name or "") then
      return tag, image
    end
  end
  return nil, nil
end

local function media_status_payload()
  local entries = {}
  for tag, image in pairs(manager.machine.images) do
    entries[#entries + 1] = media_descriptor(tag, image)
  end
  table.sort(entries)
  return "MEDIA:" .. table.concat(entries, ";")
end

local function trim(str)
  return tostring(str):gsub("^%s+", ""):gsub("%s+$", "")
end

local function norm_key(str)
  local s = trim(str):lower()
  s = s:gsub("%s+", " ")
  if is_neogeo_profile and (s == "start" or s == "select") then
    return s
  end
  if not is_neogeo_profile then
    local digit = s:match("^([0-9]) %(pad%)$")
      or s:match("^numpad([0-9])$")
      or s:match("^kp_?([0-9])$")
    if digit then
      return "kp" .. digit
    end
  end
  return input_aliases[s] or s
end

-- Kept as a pure adapter boundary so the public PC-98 input namespace can be checked without
-- starting MAME. Runtime field discovery below uses the same function.
exports.canonical_input_name = norm_key

local function neogeo_input_name(field)
  if field.player ~= 0 then
    return nil
  end
  local name = trim(field.name):lower()
  local button = name:match("^p1 ([abcd])$")
  if button then return button end
  local direction = name:match("^p1 (%a+)$")
  if direction == "up" or direction == "down" or direction == "left" or direction == "right" then
    return direction
  end
  if name == "1 player start" or name == "p1 start" then return "start" end
  if name == "p1 select" then return "select" end
  if name == "coin 1" then return "coin" end
  if name == "service 1" then return "service" end
  return nil
end

local function split_csv(str)
  local out = {}
  for raw in tostring(str):gmatch("([^,]+)") do
    local key = norm_key(raw)
    if key ~= "" then
      out[#out + 1] = key
    end
  end
  return out
end

local packet_sequence = 0

local function packet(socket, payload)
  if socket:send(payload, false) then
    packet_sequence = packet_sequence + 1
    return socket:flush()
  end
  return false
end

local function ack_packet(socket, payload)
  if socket:send(payload, true) then
    packet_sequence = packet_sequence + 1
    return socket:flush()
  end
  return false
end

function emucap_gdbstub.startplugin()
  if not emu.emucap_control_socket or not emu.emucap_host_time_ms or not emu.emucap_host_wait
      or not emu.emucap_read_framebuffer then
    error("emucap requires bounded native control I/O; rebuild the maintained MAME adapter")
  end
  local debugger
  local cpu
  local breaks
  local watches
  local regpoints
  local consolelog
  local consolelast = 0
  local running = false
  -- freeze 홀드 의도 플래그: note_stop이 execution_state="stop"을 봐도 *명시적 freeze 의도가 있을 때만* 홀드하고,
  -- 없으면(부팅 temp BP 등 MAME 내부/자동 스톱) go()로 넘긴다. 의도를 execution_state에서 추론하지 않는다 —
  -- emu.pause()가 execution_state를 stop→run으로 뒤집어 추론이 신뢰불가라 부팅 temp BP를 홀드해 racy하게 정지한다.
  -- explicit pause(\x03)·step 관측·frame-target-with-pause·user BP(pause_on_hit)만 이 의도를 세팅한다.
  local hold_requested = false
  local input_fields = {}
  local pointer_fields = {}
  local pointer_relative_available = false
  local active_input_fields = {}
  local active_input_keys = {}
  local release_input_frame
  local frame_wait_target
  local frame_wait_stop
  local frame_wait_screen_start
  local frame_wait_probe
  local frame_wait_release_input = false
  -- Host deadline (osd ticks) for the current frame wait and its requested count. A paced advance
  -- that cannot reach its target in time stops at the reached frame and reports DEADLINE.
  local frame_wait_deadline
  local frame_wait_requested
  local frame_owner
  local current_frame
  local cold = {
    selected = is_neogeo_profile and os.getenv("EMUCAP_NEO_COLD") == "1",
    initialized = false, pristine = false, field = 0,
  }
  function cold:release_pause()
    if self.owns_pause and manager.machine.paused then
      self.owns_pause = false
      emu.unpause()
    end
  end
  function cold:abort_batch()
    local batch = self.batch
    if batch and batch.file then batch.file:close() end
    if batch and batch.ready then batch.ready:close() end
    self.batch = nil
  end

  function cold:seal_field(debugger, field)
    local b = self.batch
    if not b or not b.file or b.error or field == b.frame then return end
    local ok, message = pcall(function()
      assert(field == b.frame + 1, "non-contiguous native screen field")
      local close = debugger:emucap_m68k_trace("finish",0,0)
      local count = tonumber(close:match(" (%d+)$"))
      assert(count and count <= 131072, "native dispatch trace lost")
      assert(b.file:write(b.open,"\n",close,"\n"))
      for offset=0,count-1,256 do
        local n=math.min(256,count-offset)
        local page=debugger:emucap_m68k_trace("part",offset,n)
        assert(#page==192*n and b.file:write(page), "incomplete native dispatch page")
      end
      assert(debugger:emucap_m68k_trace("clear",0,0) == "OK")
      b.frame = field
      b.remaining = b.remaining - 1
      if b.remaining == 0 then
        assert(b.file:close()); b.file = nil
        b.last = close
      else
        b.open = debugger:emucap_m68k_trace("start",field,131072)
        assert(b.open:match("^%d+ "), "unavailable native opening fence")
      end
    end)
    if not ok then
      b.error = tostring(message)
      if b.file then b.file:close(); b.file=nil end
    end
  end
  local next_frame_wait_deadline_ms
  local DEFAULT_FRAME_WAIT_DEADLINE_MS = 240000
  local MAX_FRAME_WAIT_COUNT = 5000
  local MAX_REGPROBE_BYTES = 0x4000
  local throttle_wait_hook
  -- Bumped by every request that can change memory, registers or the stop at one emulated time.
  local boundary_seq = 0
  local pacing_revision = 0
  local pacing_last_key
  local clear_inputs
  local refresh_input_bindings
  local break_on_reset_enabled = false
  local pending_reset
  local pending_save
  local pending_load
  local pending_settled_stop
  local pending_interrupt_reply
  local settled_pause_owned = false
  local control_unverified = false
  local pending_reset_reply = false
  local breakpoint_hit_seq = 0
  local socket
  local regs_payload
  local run_debugger_command
  -- 진단 계측(env-gated): EMUCAP_GDBSTUB_TRACE=1일 때만 freeze 흐름을 MAME 로그로 찍는다.
  -- 끄면 no-op. freeze 흐름 진단용.
  local trace_enabled = os.getenv("EMUCAP_GDBSTUB_TRACE") == "1"
  local trace_last_state = nil
  local function trace(msg)
    if trace_enabled then print("emucap_gdbstub: TRACE " .. tostring(msg)) end
  end

  -- frame-target 명령은 응답 수명주기와 임시 입력 소유권을 함께 끝낸다. press가 완료되거나
  -- breakpoint/stop/reset으로 중단될 때 입력만 남아 네이티브 키보드를 덮지 않게 한 곳에서 해제한다.
  local function clear_frame_wait()
    local release_input = frame_wait_release_input
    if frame_owner and frame_wait_target then
      local done = current_frame() - frame_owner.start_frame
      if done < 0 or done > frame_owner.requested then
        control_unverified = true
      else
        frame_owner.completed = done
      end
    end
    frame_wait_target = nil
    frame_wait_stop = false
    frame_wait_screen_start = nil
    frame_wait_probe = nil
    frame_wait_release_input = false
    frame_wait_deadline = nil
    frame_wait_requested = nil
    if release_input and clear_inputs then
      clear_inputs()
    end
  end

  local function frame_reply(payload)
    if not frame_owner then
      ack_packet(socket, payload)
      return
    end
    if not frame_owner.result then
      frame_owner.result = payload == "OK" and "completed" or "interrupted"
      frame_owner.reason = payload == "OK" and "none"
        or payload:match("^DEADLINE:") and "host_deadline"
        or payload == "CANCELLED" and "cancelled" or "native_stop"
    end
    -- A packed native field callback can keep the single-threaded RSP server busy.
    -- This private wakeup only schedules an owned framepoll; it cannot certify a stop.
    if cold.batch and cold.batch.ready then
      cold.batch.ready:write("1")
      cold.batch.ready:close()
      cold.batch.ready=nil
    end
    -- Preserve native breakpoint attribution as an asynchronous stop, not a second reply.
    if payload:match("^[ST]%x%x") then packet(socket, payload) end
  end

  local function owned_frame_is_stopped()
    return frame_owner and frame_owner.result and not control_unverified
      and not pending_settled_stop and manager.machine.paused and not running and not frame_wait_target
  end

  local function owned_frame_payload()
    local owner = frame_owner
    local state = "running"
    if control_unverified then
      state = "unverified"
    elseif owner.result then
      state = owned_frame_is_stopped() and owner.result or "stopping"
    end
    local done = owner.completed
    if frame_wait_target then
      done = current_frame() - owner.start_frame
      if done < 0 or done > owner.requested then state = "unverified" end
    end
    return table.concat({"FRAME", owner.id, state, tostring(done),
      tostring(owner.requested), owner.reason or "none"}, "|")
  end

  local function native_state_io_available()
    local machine = manager.machine
    return machine.state_file_io ~= nil
      and machine.state_io_boundary ~= nil
  end

  local function request_settled_stop(reply)
    running = false
    hold_requested = false
    pending_settled_stop = reply
    if frame_owner and not reply.interrupt then
      reply.owned = true
      frame_reply(reply.payload)
    end
    if not manager.machine.paused then
      emu.pause()
      settled_pause_owned = true
    end
  end

  local function finish_pending_reset_reply(response)
    if not pending_reset_reply then
      return
    end
    local reset_seq = pending_reset_reply
    pending_reset_reply = false
    if socket then
      ack_packet(socket, response .. ":" .. tostring(reset_seq))
    end
  end

  local function listed_breakpoints()
    local before = #consolelog
    run_debugger_command("bplist :maincpu")
    local listed = {}
    for i = before + 1, #consolelog do
      local idx, addr = tostring(consolelog[i]):match("^.?%s*([0-9A-Fa-f]+)%s+@%s+([0-9A-Fa-f]+)")
      if idx and addr then
        listed[tonumber(idx, 16)] = tonumber(addr, 16)
      end
    end
    return listed
  end

  local function listed_watchpoints()
    local before = #consolelog
    run_debugger_command("wplist :maincpu")
    local listed = {}
    for i = before + 1, #consolelog do
      local idx, first, last, access = tostring(consolelog[i]):match(
        "^.?%s*([0-9A-Fa-f]+)%s+@%s+([0-9A-Fa-f]+)%-([0-9A-Fa-f]+)%s+(%S+)"
      )
      if idx and first and last and access then
        listed[tonumber(idx, 16)] = {
          first = tonumber(first, 16),
          last = tonumber(last, 16),
          access = access,
        }
      end
    end
    return listed
  end

  local function verify_tracked_points()
    if not consolelog or not run_debugger_command then
      return false, "debugger console is unavailable"
    end
    local native_breaks = listed_breakpoints()
    for idx, addr in pairs(breaks.byidx) do
      if native_breaks[idx] ~= addr then
        return false, "breakpoint " .. tostring(idx) .. " changed across reset"
      end
    end
    local native_watches = listed_watchpoints()
    local access_names = { r = "read", w = "write", rw = "r/w" }
    for idx, wp in pairs(watches.byidx) do
      local native = native_watches[idx]
      if not native
          or native.first ~= wp.addr
          or native.last ~= wp.addr + wp.len - 1
          or native.access ~= access_names[wp.kind] then
        return false, "watchpoint " .. tostring(idx) .. " changed across reset"
      end
    end
    return true
  end

  refresh_input_bindings = function(preserve_active)
    local discovered_inputs = {}
    local discovered_pointers = {}
    for tag, port in pairs(manager.machine.ioport.ports) do
      for _, field in pairs(port.fields) do
        if is_neogeo_profile then
          local key = neogeo_input_name(field)
          if key and not discovered_inputs[key] then
            discovered_inputs[key] = field
          end
        else
          local pointer_button = pc98_pointer_buttons[trim(field.name):lower()]
          if pointer_button then
            discovered_inputs[pointer_button] = field
          end
          local normalized_tag = tostring(tag or ""):gsub("^:", "")
          if normalized_tag == "MOUSE_X" then
            discovered_pointers.x = field
          elseif normalized_tag == "MOUSE_Y" then
            discovered_pointers.y = field
          end
          if field.type_class == "keyboard" then
            local names = { field.name, field.default_name }
            for _, name in ipairs(names) do
              local n = norm_key(name)
              if n ~= "" and not discovered_inputs[n] then
                discovered_inputs[n] = field
              end
              for part in tostring(name):gmatch("([^/]+)") do
                local p = norm_key(part)
                if p ~= "" and not discovered_inputs[p] then
                  discovered_inputs[p] = field
                end
              end
            end
          end
        end
      end
    end

    local relative_available = false
    if discovered_pointers.x and discovered_pointers.y then
      local x_ok, x_method = pcall(function() return discovered_pointers.x.add_relative_value end)
      local y_ok, y_method = pcall(function() return discovered_pointers.y.add_relative_value end)
      relative_available = x_ok and y_ok and x_method ~= nil and y_method ~= nil
    end

    input_fields = discovered_inputs
    pointer_fields = discovered_pointers
    pointer_relative_available = relative_available
    active_input_fields = {}

    local field_count = 0
    for _, _ in pairs(input_fields) do
      field_count = field_count + 1
    end
    if not preserve_active then
      active_input_keys = {}
      return true, field_count, 0
    end

    local hold_count = 0
    for key, _ in pairs(active_input_keys) do
      local field = input_fields[key]
      if not field then
        return false, "held input field disappeared after state load: " .. tostring(key)
      end
      local set_ok, set_error = pcall(function() field:set_value(1) end)
      if not set_ok then
        active_input_fields = {}
        return false, "held input field could not be rebound: " .. tostring(key) .. ": " .. tostring(set_error)
      end
      active_input_fields[field] = true
      hold_count = hold_count + 1
    end
    return true, field_count, hold_count
  end

  reset_subscription = emu.add_machine_reset_notifier(function()
    debugger = manager.machine.debugger
    if not debugger then
      print("emucap_gdbstub: debugger not enabled")
      finish_pending_reset_reply("E05")
      return
    end
    cpu = manager.machine.devices[":maincpu"]
    if not cpu then
      print("emucap_gdbstub: maincpu not found")
      finish_pending_reset_reply("E05")
      return
    end
    if not regmaps[cpu.shortname] then
      print("emucap_gdbstub: no register map for cpu " .. cpu.shortname)
      cpu = nil
      finish_pending_reset_reply("E05")
      return
    end
    if cpu.debug and cpu.debug.emucap_invalidate_clock then
      cpu.debug:emucap_invalidate_clock()
    end
    if is_neogeo_profile then
      local stack_ok, stack_error = pcall(function()
        cpu.debug:callstack_enable(true)
        cpu.debug:callstack_clear(true)
      end)
      if not stack_ok then
        print("emucap_gdbstub: native call stack unavailable " .. tostring(stack_error))
      end
    end
    if cold.selected then
      if not cold.initialized and cpu.debug and cpu.debug.emucap_m68k_trace then
        cold.initialized = true
        local screen = manager.machine.screens[":screen"]
        if screen and screen:frame_number() == 0 and cpu.debug:emucap_m68k_trace("fence",0,0) == "OK"
            and cpu.debug:emucap_m68k_trace("position",0,0) == "0 0 0 1" then
          cold.sp = cpu.spaces.program:read_u32(0)
          cold.pc = cpu.spaces.program:read_u32(4)
          cold.qualified = true
          cold.pristine = true
          cold.owns_pause = true
          emu.pause()
        end
      else
        cold.pristine = false
      end
    end
    consolelog = debugger.consolelog
    breaks = breaks or { byaddr = {}, byidx = {}, pause = {} }
    watches = watches or { byaddr = {}, byidx = {} }
    regpoints = regpoints or { byidx = {} }
    local call_ok, points_ok, points_error = pcall(verify_tracked_points)
    if not call_ok then
      points_error = points_ok
      points_ok = false
    end
    if not points_ok then
      print("emucap_gdbstub: reset point verification failed " .. tostring(points_error))
    end
    consolelast = #consolelog
    if pending_settled_stop then
      ack_packet(socket, "E17")
      pending_settled_stop = nil
    end
    running = false
    if socket then socket:discard_input() end
    -- A machine reset restarts the screen frame counter. Generic frame advances count frame
    -- notifier callbacks, so they remain valid across the reset. A transient input pulse cannot
    -- keep its old ioport field references, however: terminate that operation before clearing the
    -- fields so the caller receives a terminal error instead of waiting until transport timeout.
    local interrupted_input_wait = frame_wait_target and frame_wait_release_input
    if interrupted_input_wait then
      clear_frame_wait()
      if socket then
        ack_packet(socket, "T05reset")
      end
    elseif clear_inputs then
      clear_inputs()
    end
    release_input_frame = nil
    if break_on_reset_enabled and socket and debugger and cpu then
      local map = regmaps[cpu.shortname]
      if map then
        running = false
        debugger.execution_state = "stop"
        pending_reset = makele(cpu.state[map.pcreg].value, map.addrsize) .. "|" .. regs_payload(map)
      end
    end
    local input_call_ok, input_ok, input_error = pcall(refresh_input_bindings, false)
    if not input_call_ok or not input_ok then
      print("emucap_gdbstub: input discovery after reset failed "
        .. tostring(input_call_ok and input_error or input_ok))
    end
    local video = manager.machine.video
    if video.set_throttle_wait_hook and throttle_wait_hook then
      video:set_throttle_wait_hook(throttle_wait_hook)
    end
    -- A synchronous reset completes at this notifier, not when soft_reset merely
    -- accepts the request.
    finish_pending_reset_reply(points_ok and "OK" or "E0E")
    print("emucap_gdbstub: ready cpu=" .. cpu.shortname)
  end)

  local function m68k_trace_available()
    return is_neogeo_profile and cpu and cpu.shortname == "m68000" and cpu.debug
      and cpu.debug.emucap_m68k_trace and cpu.debug:emucap_m68k_trace("available", 0, 0) == "OK"
  end

  local function sound_z80_debug()
    local sound = is_neogeo_profile and manager.machine.devices and manager.machine.devices[":audiocpu"]
    if sound and sound.shortname == "z80" and sound.debug and sound.debug.emucap_neoz80_trace
        and sound.debug:emucap_neoz80_trace("available", 0, 0) == "OK" then return sound.debug end
  end

  local i386_retired_frame
  local function i386_trace_available()
    return mame_profile == "pc98" and cpu and cpu.shortname == "i386sx" and cpu.debug
      and cpu.debug.emucap_i386_trace and cpu.debug:emucap_i386_trace("available", 0, 0) == "OK"
  end

  stop_subscription = emu.add_machine_stop_notifier(function()
    if socket and (pending_save or pending_load or pending_settled_stop) then
      ack_packet(socket, "E17")
    end
    finish_pending_reset_reply("E17")
    pending_save = nil
    pending_load = nil
    pending_settled_stop = nil
    settled_pause_owned = false
    local video = manager.machine and manager.machine.video
    if video and video.set_throttle_wait_hook then
      video:set_throttle_wait_hook(nil)
    end
    if socket then socket:close("machine stopped") end
    consolelog = nil
    cpu = nil
    debugger = nil
  end)

  local function retire_transport(reason)
    running, hold_requested, control_unverified = false, true, true
    pcall(clear_frame_wait)
    if m68k_trace_available() then
      if cpu.debug.emucap_neopad_trace then cpu.debug:emucap_neopad_trace("clear", 0, 0, "") end
      cpu.debug:emucap_m68k_trace("clear", 0, 0)
    end
    local sound = sound_z80_debug()
    if sound then sound:emucap_neoz80_trace("clear", 0, 0) end
    if i386_trace_available() then cpu.debug:emucap_i386_trace("clear", 0, 0) end
    if clear_inputs then pcall(clear_inputs) end
    if frame_owner and not frame_owner.result then
      frame_owner.result, frame_owner.reason = "interrupted", "transport_lost"
    end
    pending_save, pending_load, pending_settled_stop, pending_interrupt_reply = nil, nil, nil, nil
    pending_reset_reply = false
    if debugger then pcall(function() debugger.execution_state = "stop" end) end
    if manager.machine and not manager.machine.paused then pcall(emu.pause) end
    print("emucap_gdbstub: control transport retired: " .. tostring(reason))
  end
  local port = tonumber(os.getenv("MAME_GDB_PORT") or "2159")
  if not port or port % 1 ~= 0 or port < 1 or port > 65535 then error("invalid MAME_GDB_PORT") end
  local native_debug_token = os.getenv("EMUCAP_NATIVE_DEBUG_TOKEN") or ""
  if #native_debug_token < 1 or #native_debug_token > 256 then
    error("EMUCAP_NATIVE_DEBUG_TOKEN is required and must fit the native authentication bound")
  end
  local Transport = require("emucap_gdbstub.transport")
  socket = Transport.new(
    emu.emucap_control_socket(port, native_debug_token), emu.emucap_host_time_ms, retire_transport)
  print("emucap_gdbstub: listening on 127.0.0.1:" .. port)

  local handle
  local handle_payload_safely
  local service_frozen_socket
  local in_frozen_socket_service = false
  -- Validation-only fault injection. It is neither advertised nor reachable unless the
  -- process owner explicitly enables it before launch.
  local injected_failure_request = trim(os.getenv("EMUCAP_GDBSTUB_TEST_FAIL_REQUEST_ONCE") or ""):lower()
  local injected_failure_consumed = false

  local function finish_state_operation(payload)
    pending_save = nil
    pending_load = nil
    running = false
    if debugger then
      debugger.execution_state = "stop"
      hold_requested = true
    end
    ack_packet(socket, payload)
  end

  local function file_size(path)
    local file = io.open(path, "rb")
    if not file then
      return nil
    end
    local size = file:seek("end")
    file:close()
    return size
  end

  pre_save_subscription = emu.add_machine_pre_save_notifier(function()
    if pending_save then
      pending_save.seen_pre_save = true
    end
  end)

  post_load_subscription = emu.add_machine_post_load_notifier(function()
    if cpu and cpu.debug and cpu.debug.emucap_invalidate_clock then
      cpu.debug:emucap_invalidate_clock()
    end
    if is_neogeo_profile and cpu then
      local stack_ok, stack_error = pcall(function() cpu.debug:callstack_clear(false) end)
      if not stack_ok then
        print("emucap_gdbstub: call stack clear after load failed " .. tostring(stack_error))
      end
    end
    if pending_load then
      finish_state_operation("OK")
    end
  end)

  local function tick_state_operation()
    if pending_save then
      if pending_save.seen_pre_save then
        local size = file_size(pending_save.path)
        if size and size > 0 then
          finish_state_operation("OK")
          return
        end
      end
      pending_save.remaining_frames = pending_save.remaining_frames - 1
      if pending_save.remaining_frames <= 0 then
        finish_state_operation("E03")
      end
    elseif pending_load then
      pending_load.remaining_frames = pending_load.remaining_frames - 1
      if pending_load.remaining_frames <= 0 then
        finish_state_operation("E04")
      end
    end
  end

  local function valid_program_range(addr, len)
    return type(addr) == "number" and type(len) == "number"
      and addr >= 0 and addr % 1 == 0 and len >= 1 and len <= 0x10000 and len % 1 == 0
      and addr <= 0x100000000 - len
  end

  local function parse_program_range(addr_hex, len_hex)
    -- Width admission precedes tonumber: long hex strings can wrap Lua's integer conversion.
    if not addr_hex or not len_hex or #addr_hex > 8 or #len_hex > 8 then return nil end
    local addr, len = tonumber(addr_hex, 16), tonumber(len_hex, 16)
    if not valid_program_range(addr, len) then return nil end
    return addr, len
  end

  -- Debugger view with device side effects disabled (GRCG/EGC latches, read-clear registers).
  -- Returns nil when any byte cannot be translated.
  local function read_program_bytes(addr, len)
    -- Enforce the same limit before either a native helper or the stock-MAME byte fallback.
    if not valid_program_range(addr, len) then return nil end
    local space = cpu.spaces["program"]
    if space.read_peek_block then
      return space:read_peek_block(addr, len)
    end
    local out = {}
    for count = 1, len do
      out[count] = string.char(space:readv_u8(addr + count - 1))
    end
    return table.concat(out)
  end

  local function read_program_hex(addr, len)
    local bytes = read_program_bytes(addr, len)
    if not bytes then
      return nil
    end
    return (bytes:gsub(".", function(c) return string.format("%.2x", string.byte(c)) end))
  end

  local function stop_debugger()
    if debugger then
      debugger.execution_state = "stop"
    end
    running = false
    clear_frame_wait()
  end

  local function apply_regs_hex(regs_hex)
    local map = regmaps[cpu.shortname]
    if type(regs_hex) ~= "string" or not map
        or #regs_hex ~= #map.fromgdb * map.regsize * 2
        or regs_hex:find("[^0-9a-fA-F]") then
      error("complete hexadecimal register packet required")
    end
    local ok, observed = pcall(function()
      local count = 0
      regs_hex:gsub(string.rep("%x", map.regsize * 2), function(s)
        count = count + 1
        cpu.state[map.fromgdb[count]].value = fromle(s)
      end)
      return regs_payload(map)
    end)
    stop_debugger()
    if not ok or observed:lower() ~= regs_hex:lower() then
      control_unverified = true
      error(not ok and observed or "restored register packet differs from target")
    end
    return observed
  end

  local function note_stop()
    -- detect stop independently of running flag (also catches frame-wait stops)
    if not debugger or debugger.execution_state ~= "stop" then
      return false
    end
    -- 이미 홀드 중(machine.paused)이면 재통지/재홀드 없음 — svcfrozen 스핀 내에서 명령을 처리한다.
    if manager.machine.paused then
      return running or frame_wait_target
    end
    -- go-vs-hold를 *통지 전에* 결정한다. 명시적 freeze 의도(hold_requested)가 없으면(부팅 temp BP 등 MAME 내부/자동
    -- 스톱) *통지 없이* go()로 넘긴다 — S05를 먼저 보내면 브리지가 "멈췄다"고 오해하나 실제론 계속 진행이라 통지를
    -- 안 한다. 명시적 의도 없이 모든 stop을 홀드하면 부팅 temp BP를 잡아 racy하게 정지한다(note_bp가 "temporary
    -- breakpoint"를 정규식 no-match→note_stop 홀드). 의도는 explicit pause(\x03)·step·frame-target·user BP만 세팅한다.
    if not hold_requested then
      cpu.debug:go()
      return true
    end
    hold_requested = false
    -- 홀드 확정: 새 stop(running/frame_wait서 전환)이면 S05(+pc/regs) 통지하고, emu.pause로 실제 halt한다.
    -- (pause는 \x03 핸들러가·frame-target은 frame notifier가 이미 통지했으므로 여기선 is_new_stop만 추가 통지 —
    -- 중복 없음. step은 running=true라 여기서 통지.)
    local is_new_stop = running or frame_wait_target
    if is_new_stop then
      local reply_to_frame_wait = frame_wait_target ~= nil
      clear_frame_wait()
      local map = cpu and regmaps[cpu.shortname]
      local stop_payload
      if map then
        stop_payload = "T05pc:" .. makele(cpu.state[map.pcreg].value, map.addrsize) .. ";regs:" .. regs_payload(map)
      else
        stop_payload = "S05"
      end
      if reply_to_frame_wait then
        frame_reply(stop_payload)
      else
        packet(socket, stop_payload)
      end
      running = false
    end
    service_frozen_socket()
    return true
  end

  regs_payload = function(map)
    local regs = {}
    for reg, idx in pairs(map.togdb) do
      regs[idx] = makele(cpu.state[reg].value, map.regsize)
    end
    return table.concat(regs)
  end

  local function note_breakpoint()
    -- detect stop by execution_state, not running flag; consolelast prevents duplicates
    if not debugger or debugger.execution_state ~= "stop" then
      return false
    end
    if not consolelog or not cpu then
      return false
    end
    local last = consolelast
    local msg = consolelog[#consolelog]
    consolelast = #consolelog
    if #consolelog <= last or not msg or not msg:find("Stopped at", 1, true) then
      return false
    end

    trace("note_bp detected msg=[" .. tostring(msg) .. "] execstate=" .. tostring(debugger.execution_state))
    local map = regmaps[cpu.shortname]
    local point = exports.debugger_point_index(msg, "Stopped at breakpoint")
    if point then
      running = false
      local reply_to_frame_wait = frame_wait_target ~= nil
      local pause_on_hit = breaks.pause and breaks.pause[point]
      if frame_owner and not pause_on_hit then
        reply_to_frame_wait = false
        running = true
      else
        clear_frame_wait()
      end
      local addr = breaks.byidx[point]
      local payload
      if addr then
        -- use bpclear (not bpdisable) so re-arm at same address succeeds
        run_debugger_command(exports.debugger_point_clear_command("bp", point))
        breaks.byaddr[addr] = nil
        breaks.byidx[point] = nil
        if breaks.pause then breaks.pause[point] = nil end
        breakpoint_hit_seq = breakpoint_hit_seq + 1
        payload = "T05hwbreak:" .. makele(addr, map.addrsize) .. ";idx:" .. tostring(point) .. ";seq:" .. tostring(breakpoint_hit_seq) .. ";regs:" .. regs_payload(map)
      else
        payload = "S05"
      end
      if reply_to_frame_wait then
        frame_reply(payload)
      else
        packet(socket, payload)
      end
      trace("note_bp done bp idx=" .. tostring(point) .. " execstate=" .. tostring(debugger.execution_state) .. " running=" .. tostring(running) .. " fwt=" .. tostring(frame_wait_target))
      -- freeze hold: pause_on_hit이면 다른 stop 경로처럼 stop 재확정 후 frozen 소켓 서비스로
      -- 잡아둔다(이 단계가 없으면 go() 상태 MAME가 재개).
      -- pause_on_hit=false면 이 hold를 건너뛰어 MAME가 그대로 진행한다(트레이스포인트; bridge continue 불요).
      if pause_on_hit then
        debugger.execution_state = "stop"
        trace("note_bp hold bp idx=" .. tostring(point))
        service_frozen_socket()
      else
        -- pause_on_hit=false(트레이스포인트/collect-mode)는 히트만 기록하고 계속 실행해야 하나,
        -- BP 히트로 debugger가 stop 상태라 다음 틱 note_stop이 emu.pause로 잡아버린다(회귀). 명시적으로 go()해 재개.
        cpu.debug:go()
      end
      return true
    end

    point = exports.debugger_point_index(msg, "Stopped at watchpoint")
    if point then
      running = false
      local reply_to_frame_wait = frame_wait_target ~= nil
      local wp = watches.byidx[point]
      local pause_on_hit = wp and wp.pause_on_hit
      if frame_owner and not pause_on_hit then
        reply_to_frame_wait = false
        running = true
      else
        clear_frame_wait()
      end
      local payload
      if wp then
        -- use wpclear (not wpdisable) so re-arm at same address succeeds
        run_debugger_command(exports.debugger_point_clear_command("wp", point))
        watches.byidx[point] = nil
        watches.byaddr[wp.key] = nil
        breakpoint_hit_seq = breakpoint_hit_seq + 1
        payload = "T05" .. wp.type .. ":" .. makele(wp.addr, map.addrsize) .. ";idx:" .. tostring(point) .. ";seq:" .. tostring(breakpoint_hit_seq) .. ";regs:" .. regs_payload(map)
      else
        payload = "S05"
      end
      if reply_to_frame_wait then
        frame_reply(payload)
      else
        packet(socket, payload)
      end
      trace("note_bp done wp idx=" .. tostring(point) .. " execstate=" .. tostring(debugger.execution_state) .. " running=" .. tostring(running) .. " fwt=" .. tostring(frame_wait_target))
      if pause_on_hit then
        debugger.execution_state = "stop"
        trace("note_bp hold wp idx=" .. tostring(point))
        service_frozen_socket()
      else
        cpu.debug:go()  -- pause_on_hit=false 워치포인트: 히트 기록 후 재개(note_stop이 잡지 않게)
      end
      return true
    end

    point = exports.debugger_point_index(msg, "Stopped at registerpoint")
    if point then
      running = false
      local reply_to_frame_wait = frame_wait_target ~= nil
      local rp = regpoints.byidx[point]
      local pause_on_hit = rp and rp.pause_on_hit
      if frame_owner and not pause_on_hit then
        reply_to_frame_wait = false
        running = true
      else
        clear_frame_wait()
      end
      local payload
      if rp then
        -- use rpclear (not rpdisable) so the registerpoint can be re-set
        run_debugger_command(exports.debugger_point_clear_command("rp", point))
        regpoints.byidx[point] = nil
        payload = "T05regwatch:" .. makele(cpu.state[map.pcreg].value, map.addrsize) .. ";idx:" .. tostring(point) .. ";regs:" .. regs_payload(map)
      else
        payload = "S05"
      end
      if reply_to_frame_wait then
        frame_reply(payload)
      else
        packet(socket, payload)
      end
      if pause_on_hit then
        debugger.execution_state = "stop"
        trace("note_bp hold rp idx=" .. tostring(point))
        service_frozen_socket()
      else
        cpu.debug:go()  -- pause_on_hit=false 레지스터포인트: 히트 기록 후 재개(note_stop이 잡지 않게)
      end
      return true
    end
    return false
  end

  local function read_socket()
    return socket:pump()
  end

  local function next_packet()
    return socket:take()
  end

  local function idle_briefly()
    emu.emucap_host_wait()
  end

  service_frozen_socket = function()
    if in_frozen_socket_service or not handle or socket.terminal then
      return
    end
    in_frozen_socket_service = true
    -- soft-pause: execution_state="stop"만으론 PC-98 CPU가 실제로 안 멈춘다
    -- (register_periodic를 이 스핀이 블록해도 emulation은 계속 — frozen 중 pc 드리프트·trace 증가·타이머 진행).
    -- emu.pause()로 머신을 실제 halt한다(검증: pc 완전 고정·크래시 없음; register_periodic은 paused여도 발화해
    -- 이 스핀의 소켓 서비스가 유지됨). 스핀 탈출(=step/continue/frame로 재개)에서 emu.unpause()한다. 우리가 pause한
    -- 경우만 unpause(외부/중첩 pause 상태 보존).
    local paused_here = settled_pause_owned
    settled_pause_owned = false
    if manager.machine and not manager.machine.paused then
      emu.pause()
      paused_here = true
    end
    if pending_interrupt_reply then
      if not manager.machine or not manager.machine.paused then
        control_unverified = true
        in_frozen_socket_service = false
        pending_interrupt_reply = nil
        error("native pause was not established for interrupt")
      end
      local reply = pending_interrupt_reply
      pending_interrupt_reply = nil
      local sent, send_error = pcall(packet, socket, reply)
      if not sent or not send_error then
        control_unverified = true
        in_frozen_socket_service = false
        error(send_error or "stop reply transport failed")
      end
    end
    trace("svcfrozen enter execstate=" .. tostring(debugger and debugger.execution_state) .. " running=" .. tostring(running) .. " fwt=" .. tostring(frame_wait_target) .. " paused_here=" .. tostring(paused_here))
    -- 홀드 가드는 machine.paused로 판단한다(execution_state가 아님) — emu.pause()가 debugger.execution_state를
    -- stop→run으로 뒤집어(디버그 트레이스), execution_state를 가드로 쓰면 첫 이터레이션에 즉시 탈출하는 자기모순이
    -- 된다. 재개(continue/step/run_frames)는 running/frame_wait_target로 신호되고 그때 아래서 emu.unpause한다.
    while cpu and debugger and manager.machine.paused and not running and not frame_wait_target and not socket.terminal do
      -- Retire failed transport and clear the service latch while preserving the guest halt.
      local handler_transport_failed = false
      local iter_ok, iter_error = pcall(function()
        if not read_socket() then handler_transport_failed = true; return end
        for _ = 1, 16 do
          local payload = next_packet()
          if not payload then
            break
          end
          if not handle_payload_safely(payload) then
            handler_transport_failed = true
            break
          end
          if running or frame_wait_target or not debugger or not manager.machine.paused then
            break
          end
        end
      end)
      if not iter_ok then
        print("emucap_gdbstub: frozen socket service failed " .. tostring(iter_error))
        socket:close("frozen socket service failed")
      end
      if not iter_ok or handler_transport_failed or running or frame_wait_target or not debugger or not manager.machine.paused then
        break
      end
      -- Yield host CPU without unwinding the frozen guest continuation.
      idle_briefly()
    end
    -- Release our pause only for an admitted resume/step/frame request. A transport
    -- failure also leaves this loop, but cannot authorize guest execution.
    if paused_here and (running or frame_wait_target) and not control_unverified
        and manager.machine and manager.machine.paused then
      emu.unpause()
    end
    trace("svcfrozen exit execstate=" .. tostring(debugger and debugger.execution_state) .. " running=" .. tostring(running) .. " fwt=" .. tostring(frame_wait_target) .. " paused_here=" .. tostring(paused_here))
    in_frozen_socket_service = false
  end

  run_debugger_command = function(command, parameters)
    local before = consolelog and #consolelog or 0
    if parameters then
      if not debugger.command_with_parameters then
        error("emucap requires structured debugger parameters; rebuild the maintained MAME adapter")
      end
      debugger:command_with_parameters(command, parameters)
    else
      debugger:command(command)
    end
    if consolelog then
      for i = before + 1, #consolelog do
        print("emucap_gdbstub: debugger: " .. tostring(consolelog[i]))
      end
    end
  end

  local function admit_debugger_point()
    local count = 0
    for _, points in ipairs({ breaks.byidx, watches.byidx, regpoints.byidx }) do
      for _ in pairs(points) do
        count = count + 1
        if count >= 128 then
          ack_packet(socket, "E0E")
          return false
        end
      end
    end
    return true
  end

  local function set_bp(addr, condition, reply_index, pause_on_hit)
    if breaks.byaddr[addr] then
      ack_packet(socket, "E00")
      return
    end
    if not admit_debugger_point() then return end
    local before = consolelog and #consolelog or 0
    local parameters = { string.format("%X", addr) }
    if condition and condition ~= "" then
      parameters[#parameters + 1] = condition
    end
    run_debugger_command("bpset", parameters)
    local idx
    if consolelog then
      for i = before + 1, #consolelog do
        idx = exports.debugger_point_index(consolelog[i], "Breakpoint")
        if idx then break end
      end
    end
    if not idx then
      ack_packet(socket, "E0A")
      return
    end
    breaks.byaddr[addr] = idx
    breaks.byidx[idx] = addr
    breaks.pause[idx] = pause_on_hit and true or false
    if reply_index then
      ack_packet(socket, "BP:" .. tostring(idx))
    else
      ack_packet(socket, "OK")
    end
  end

  local function first_screen()
    return manager.machine.screens and manager.machine.screens:at(1)
  end

  local function native_raster_state_available()
    local screen = first_screen()
    return screen and screen.raster_state_supported == true
  end

  current_frame = function()
    if cold.selected then return cold.field end
    local screen = first_screen()
    if screen then
      local frame = screen.frame_number
      if type(frame) == "function" then
        return frame(screen)
      end
      return frame
    end
    return 0
  end

  local function start_frame_wait(frames, stop_on_done, release_input_on_done)
    if frame_wait_target or frame_owner then
      return false
    end
    frames = math.max(tonumber(frames) or 1, 1)
    -- This is a remaining callback count, not an absolute screen frame. MAME can reset the screen
    -- frame number during boot; an absolute target would then become unreachable and strand the
    -- pending request until its socket timeout.
    cold:release_pause()
    frame_wait_target = frames
    frame_wait_requested = frames
    local deadline_ms = next_frame_wait_deadline_ms or DEFAULT_FRAME_WAIT_DEADLINE_MS
    frame_wait_deadline = emu.osd_ticks() + (emu.osd_ticks_per_second() * deadline_ms) // 1000
    next_frame_wait_deadline_ms = nil
    frame_wait_stop = stop_on_done and true or false
    frame_wait_screen_start = frame_wait_stop and current_frame() or nil
    frame_wait_release_input = release_input_on_done and true or false
    trace("framewait start frames=" .. tostring(frames) .. " stop_on_done=" .. tostring(stop_on_done) .. " execstate_was=" .. tostring(debugger and debugger.execution_state))
    hold_requested = false  -- 프레임 진행은 재개 상태 — 홀드 의도 없음(stop_on_done이면 target 도달 시 frame notifier가 세팅)
    if debugger and debugger.execution_state == "stop" then
      cpu.debug:go()
    end
    running = true
    trace("framewait go done execstate=" .. tostring(debugger and debugger.execution_state))
    return true
  end

  frame_subscription = emu.add_machine_frame_notifier(function()
    if cold.selected then
      if not cold.initialized or not cpu then return end
      local screen = manager.machine.screens[":screen"]
      -- Repeated paused redraws can still report screen zero before execution.
      if not manager.machine.paused and screen:frame_number() == cold.field
          and cpu.debug:emucap_m68k_trace("position",0,0) == "OFF_FENCE" then
        cold.field = cold.field + 1
        cold.pristine = false
      end
    end
    if m68k_trace_available() then
      cpu.debug:emucap_m68k_trace("fence", current_frame(), 0)
      cold:seal_field(cpu.debug, current_frame())
      if cpu.debug.emucap_neopad_trace then
        cpu.debug:emucap_neopad_trace("fence", current_frame(), 0, "")
      end
      local sound = sound_z80_debug()
      if sound then sound:emucap_neoz80_trace("fence", current_frame(), 0) end
      if sound and cpu.debug.emucap_neojoint_trace then
        cpu.debug:emucap_neojoint_trace("fence", false, current_frame(), 0)
        cpu.debug:emucap_neojoint_trace("fence", true, current_frame(), 0)
        if cpu.debug.emucap_neo_transfer_trace then cpu.debug:emucap_neo_transfer_trace("fence",current_frame(),0) end
      end
    end
    if i386_trace_available() then
      local frame = current_frame()
      cpu.debug:emucap_i386_trace("fence", frame, 0)
      if i386_retired_frame ~= frame then i386_retired_frame = nil end
    end
    tick_state_operation()
    if not frame_wait_target then
      return
    end
    local reached, done
    if frame_wait_stop and frame_wait_screen_start then
      local frame_now = current_frame()
      if frame_now < frame_wait_screen_start then
        clear_frame_wait()
        if native_state_io_available() then
          request_settled_stop({ payload = "E15" })
          return
        end
        running = false
        debugger.execution_state = "stop"
        hold_requested = true
        frame_reply("E15")
        return
      end
      done = frame_now - frame_wait_screen_start
      reached = done >= frame_wait_target
    else
      frame_wait_target = frame_wait_target - 1
      done = (frame_wait_requested or 0) - frame_wait_target
      reached = frame_wait_target <= 0
    end
    if not reached then
      if frame_wait_deadline and emu.osd_ticks() >= frame_wait_deadline then
        clear_frame_wait()
        if native_state_io_available() then
          request_settled_stop({ payload = "DEADLINE:" .. tostring(done) })
          return
        end
        if debugger then
          running = false
          debugger.execution_state = "stop"
          hold_requested = true
        end
        frame_reply("DEADLINE:" .. tostring(done))
      end
      return
    end

    local should_stop = frame_wait_stop
    local probe = frame_wait_probe
    clear_frame_wait()
    if should_stop and native_state_io_available() then
      request_settled_stop({ probe = probe, payload = "OK" })
      return
    end
    if should_stop and debugger then
      running = false
      debugger.execution_state = "stop"
      hold_requested = true  -- frame-target 도달 + stop 요청 → note_stop이 홀드(내부 스톱과 구분)
    end
    if probe then
      local map = regmaps[cpu.shortname]
      ack_packet(socket, "HEX:" .. (read_program_hex(probe.addr, probe.len) or "") .. "|FRAME:" .. tostring(current_frame()) .. "|REGS:" .. regs_payload(map))
    else
      frame_reply("OK")
    end
  end)

  clear_inputs = function()
    local first_error
    local remaining = {}
    for field, _ in pairs(active_input_fields) do
      local ok, err = pcall(function() field:clear_value() end)
      if not ok then
        remaining[field] = true
        first_error = first_error or err
      end
    end
    active_input_fields = remaining
    release_input_frame = nil
    if first_error then
      -- Preserve failed releases and prohibit another operation from claiming clean input.
      control_unverified = true
      return false, first_error
    end
    active_input_keys = {}
    return true
  end

  local function set_inputs(keys)
    local resolved = {}
    for _, key in ipairs(keys) do
      local normalized = norm_key(key)
      local field = input_fields[normalized]
      if not field then
        -- 미해결 키를 호출자에 돌려줘 브리지가 어느 버튼이 없는지 이름을 붙일 수 있게 한다.
        return false, normalized, nil
      end
      resolved[#resolved + 1] = { key = normalized, field = field }
    end
    local cleared, clear_error = clear_inputs()
    if not cleared then
      return false, nil, "previous input fields could not be released: " .. tostring(clear_error)
    end
    for _, binding in ipairs(resolved) do
      local field = binding.field
      -- A native setter can fail after applying the override. Track before dispatch.
      active_input_fields[field] = true
      active_input_keys[binding.key] = true
      local set_ok, set_error = pcall(function() field:set_value(1) end)
      if not set_ok then
        local released, release_error = clear_inputs()
        return false, nil, "input field could not be engaged: " .. tostring(binding.key)
          .. ": " .. tostring(set_error) .. (released and "" or "; release failed: " .. tostring(release_error))
      end
    end
    return true
  end

  local function check_input_release()
    if release_input_frame and current_frame() >= release_input_frame then
      clear_inputs()
    end
  end

  local function clear_bp(addr)
    if not breaks.byaddr[addr] then
      ack_packet(socket, "E00")
      return
    end
    local idx = breaks.byaddr[addr]
    run_debugger_command(exports.debugger_point_clear_command("bp", idx))
    breaks.byaddr[addr] = nil
    breaks.byidx[idx] = nil
    breaks.pause[idx] = nil
    ack_packet(socket, "OK")
  end

  local function wp_key(kind, addr, len)
    return tostring(kind) .. ":" .. tostring(addr) .. ":" .. tostring(len)
  end

  local function watch_type_for_rsp(btype)
    if btype == "2" then
      return "w", "watch"
    elseif btype == "3" then
      return "r", "rwatch"
    elseif btype == "4" then
      return "rw", "awatch"
    end
    return nil, nil
  end

  local function set_wp(btype, addr, len, condition, reply_index, pause_on_hit)
    local kind, stop_type = watch_type_for_rsp(btype)
    if not kind then
      ack_packet(socket, "E00")
      return
    end
    len = math.max(tonumber(len) or 1, 1)
    local key = wp_key(kind, addr, len)
    if watches.byaddr[key] then
      ack_packet(socket, "E00")
      return
    end
    if not admit_debugger_point() then return end
    local before = consolelog and #consolelog or 0
    local parameters = { string.format("%X", addr), string.format("%X", len), kind }
    if condition and condition ~= "" then
      parameters[#parameters + 1] = condition
    end
    run_debugger_command("wp", parameters)
    local idx
    if consolelog then
      for i = before + 1, #consolelog do
        idx = exports.debugger_point_index(consolelog[i], "Watchpoint")
        if idx then break end
      end
    end
    if not idx then
      ack_packet(socket, "E0B")
      return
    end
    watches.byaddr[key] = idx
    watches.byidx[idx] = { addr = addr, len = len, kind = kind, type = stop_type, key = key, condition = condition or "", pause_on_hit = pause_on_hit and true or false }
    if reply_index then
      ack_packet(socket, "WP:" .. tostring(idx))
    else
      ack_packet(socket, "OK")
    end
  end

  local function clear_wp(btype, addr, len)
    local kind = watch_type_for_rsp(btype)
    if not kind then
      ack_packet(socket, "E00")
      return
    end
    len = math.max(tonumber(len) or 1, 1)
    local key = wp_key(kind, addr, len)
    if not watches.byaddr[key] then
      ack_packet(socket, "E00")
      return
    end
    local idx = watches.byaddr[key]
    run_debugger_command(exports.debugger_point_clear_command("wp", idx))
    watches.byaddr[key] = nil
    watches.byidx[idx] = nil
    ack_packet(socket, "OK")
  end

  local function clear_bp_idx(idx)
    idx = tonumber(idx or "")
    if not idx or not breaks.byidx[idx] then
      ack_packet(socket, "E00")
      return
    end
    local addr = breaks.byidx[idx]
    run_debugger_command(exports.debugger_point_clear_command("bp", idx))
    breaks.byidx[idx] = nil
    breaks.byaddr[addr] = nil
    breaks.pause[idx] = nil
    ack_packet(socket, "OK")
  end

  local function clear_wp_idx(idx)
    idx = tonumber(idx or "")
    if not idx or not watches.byidx[idx] then
      ack_packet(socket, "E00")
      return
    end
    local wp = watches.byidx[idx]
    run_debugger_command(exports.debugger_point_clear_command("wp", idx))
    watches.byidx[idx] = nil
    watches.byaddr[wp.key] = nil
    ack_packet(socket, "OK")
  end

  local function set_rp(condition, pause_on_hit)
    if not condition or condition == "" then
      ack_packet(socket, "E00")
      return
    end
    if not admit_debugger_point() then return end
    local before = consolelog and #consolelog or 0
    run_debugger_command("rpset", { condition })
    local idx
    if consolelog then
      for i = before + 1, #consolelog do
        idx = exports.debugger_point_index(consolelog[i], "Registerpoint")
        if idx then break end
      end
    end
    if not idx then
      ack_packet(socket, "E0D")
      return
    end
    regpoints.byidx[idx] = { condition = condition, pause_on_hit = pause_on_hit and true or false }
    ack_packet(socket, "RP:" .. tostring(idx))
  end

  local function clear_rp_idx(idx)
    idx = tonumber(idx or "")
    if not idx or not regpoints.byidx[idx] then
      ack_packet(socket, "E00")
      return
    end
    run_debugger_command(exports.debugger_point_clear_command("rp", idx))
    regpoints.byidx[idx] = nil
    ack_packet(socket, "OK")
  end

  local function save_presented_framebuffer(path)
    local screen = manager.machine.screens:at(1)
    if not screen then
      return nil, "no screen"
    end
    local pixels, width, height = screen:presented_pixels()
    local expected = width * height * 4
    if not pixels or #pixels ~= expected then
      return nil, "presented framebuffer size mismatch"
    end
    local file, file_err = io.open(path, "wb")
    if not file then
      return nil, "framebuffer open failed: " .. tostring(file_err)
    end
    file:write(pixels)
    file:close()
    return width, height, expected
  end

  local function restore_presented_framebuffer(path)
    local screen = manager.machine.screens:at(1)
    if not screen then
      return nil, "no screen"
    end
    local width, height = screen.width, screen.height
    if type(width) ~= "number" or type(height) ~= "number"
        or width < 1 or height < 1 or width % 1 ~= 0 or height % 1 ~= 0
        or width > 4194304 or height > 4194304 // width then
      return nil, "framebuffer geometry outside bounds"
    end
    local expected = width * height * 4
    local ok, pixels = pcall(emu.emucap_read_framebuffer, path, width, height)
    if not ok then return nil, tostring(pixels) end
    if type(pixels) ~= "string" or #pixels ~= expected then
      return nil, "framebuffer size mismatch"
    end
    if not screen:restore_presented_pixels(pixels, width, height) then
      return nil, "screen rejected presented framebuffer"
    end
    return width, height, expected
  end

  local StateItems = require("emucap_gdbstub.state_items")

  local function time_string()
    local t = manager.machine.time
    return string.format("%d.%018d", t.seconds, t.attoseconds)
  end

  -- Opaque stop identity: request sequence, emulated time and screen frame.
  local function boundary_token()
    return tostring(boundary_seq) .. "@" .. time_string() .. "|" .. tostring(current_frame())
  end

  -- Effective native governor. The revision is the plugin's count of observed tuple changes on
  -- the emulation thread, so a UI toggle between two observations is seen as a new revision.
  local function native_pacing()
    local video = manager.machine.video
    local fastforward = false
    pcall(function() fastforward = video.fastforward and true or false end)
    local refresh_speed = false
    pcall(function() refresh_speed = manager.machine.options.entries["refreshspeed"]:value() and true or false end)
    return {
      throttled = video.throttled and true or false,
      speed = video.speed_factor,
      rate = video.throttle_rate,
      fastforward = fastforward,
      refresh_speed = refresh_speed,
    }
  end

  local function pacing_payload()
    local n = native_pacing()
    local key = string.format("%s|%d|%s|%s|%s", n.throttled and "1" or "0", n.speed,
      tostring(n.rate), n.fastforward and "1" or "0", n.refresh_speed and "1" or "0")
    if key ~= pacing_last_key then
      pacing_revision = pacing_revision + 1
      pacing_last_key = key
    end
    local period = 0
    local screen = first_screen()
    if screen then
      pcall(function() period = screen.frame_period end)
    end
    return tostring(pacing_revision) .. "|" .. key .. "|" .. string.format("%.9f", period)
  end

  local function valid_native_pacing(throttled, speed, rate)
    if type(throttled) ~= "boolean" or type(speed) ~= "number"
        or speed < 0 or speed > 2147483647 or speed % 1 ~= 0
        or type(rate) ~= "number" or not (rate > 0 and rate < math.huge) then
      return false
    end
    -- The native validator narrows to float and checks the actual host-clock conversion.
    local ok, valid = pcall(function() return manager.machine.video:is_valid_throttle_rate(rate) end)
    return ok and valid == true
  end

  local function apply_native_pacing(throttled, speed, rate)
    if not valid_native_pacing(throttled, speed, rate) then
      error("invalid native pacing tuple")
    end
    local video = manager.machine.video
    video.speed_factor = speed
    video.throttle_rate = rate
    video.throttled = throttled
  end

  local function handle_emucap(payload)
    local name, rest = payload:match("^qEmucap,([^,]*),?(.*)$")
    if not name then
      return false
    end

    if frame_owner then
      local observation = name == "frame" or name == "haltstate" or name == "pacing" or name == "features"
        or name == "inputstatus" or name == "inputfields" or name == "pointerstatus"
        or name == "mediastatus" or name == "framepoll" or name == "framecancel" or name == "framefinish"
      if not observation then
        ack_packet(socket, "E09")
        return true
      end
    end

    if name == "m68kcoldposition" then
      local ready = cold.pristine and manager.machine.paused and cold.field == 0
        and cpu.debug:emucap_m68k_trace("position",0,0) == "0 0 0 1"
      ack_packet(socket,ready and string.format("%d %d",cold.pc,cold.sp) or "OFF_FENCE")
      return true
    elseif name == "haltstate" then
      local frozen = manager.machine.paused and not running and not frame_wait_target
        and not frame_owner and not pending_settled_stop and not control_unverified
      ack_packet(socket, frozen and "frozen" or "running")
      return true
    elseif name == "framebegin" then
      local spec = hex_to_string(rest or "") or ""
      local id, count, budget = spec:match("^([%w_%-]+):(%d+):(%d+)$")
      count, budget = tonumber(count), tonumber(budget)
      if (is_neogeo_profile and not native_state_io_available()) or not id or #id > 128 or not count or count < 1 or count > 5000
          or not budget or budget < 100 or budget > 240000 then
        ack_packet(socket, "E00")
      elseif frame_owner or frame_wait_target or running or not manager.machine.paused then
        ack_packet(socket, "E09")
      else
        local start = current_frame()
        next_frame_wait_deadline_ms = budget
        if not start_frame_wait(count, true) then
          next_frame_wait_deadline_ms = nil
          ack_packet(socket, "E09")
        else
          frame_owner = { id = id, requested = count, completed = 0, start_frame = start }
          ack_packet(socket, owned_frame_payload())
        end
      end
      return true
    elseif name == "framepoll" or name == "framecancel" or name == "framefinish" then
      local id = hex_to_string(rest or "")
      if not frame_owner or id ~= frame_owner.id then
        ack_packet(socket, "E00")
        return true
      end
      if name == "framecancel" and not frame_owner.result then
        clear_frame_wait()
        if native_state_io_available() then
          -- Pause now, then let the current native scheduler stack unwind. Polling
          -- cannot report a terminal while the settled-stop callback is pending.
          request_settled_stop({ payload = "CANCELLED" })
          ack_packet(socket, owned_frame_payload())
        else
          frame_reply("CANCELLED")
          running = false
          hold_requested = true
          debugger.execution_state = "stop"
          ack_packet(socket, owned_frame_payload())
          service_frozen_socket()
        end
      elseif name == "framefinish" then
        local result = owned_frame_payload()
        if not owned_frame_is_stopped() then
          ack_packet(socket, "E09")
        else
          frame_owner = nil
          ack_packet(socket, result)
        end
      else
        ack_packet(socket, owned_frame_payload())
      end
      return true
    elseif name == "frame" then
      ack_packet(socket, tostring(current_frame()))
      return true
    elseif name == "clocknewtimeline" then
      if cpu and cpu.debug and cpu.debug.emucap_invalidate_clock and debugger.execution_state == "stop" then
        cpu.debug:emucap_invalidate_clock()
        ack_packet(socket, "CLOCK:invalidated")
      else
        ack_packet(socket, "E05")
      end
      return true
    elseif name == "m68kpreviewidle" then
      local idle = manager.machine.paused and not frame_wait_target and not frame_owner
        and not release_input_frame and not next(active_input_fields)
      ack_packet(socket, idle and "OK" or "BUSY")
      return true
    elseif name == "m68kburstarm" then
      local count = tonumber(rest)
      local path = os.getenv("EMUCAP_NEO_FRAME_TRANSFER")
      if not cold.qualified or cold.batch or not path or not manager.machine.paused or not count
          or math.type(count) ~= "integer" or count < 1 or count > 16 then
        ack_packet(socket,"OFF_FENCE")
      else
        local open = cpu.debug:emucap_m68k_trace("position",0,0)
        local file = open:match("^%d+ ") and io.open(path,"r+b")
        local ready = file and io.open(path .. ".ready","r+b")
        if ready then
          cold.batch={file=file,ready=ready,remaining=count,frame=current_frame(),open=open}
          ack_packet(socket,open)
        else
          if file then file:close() end
          ack_packet(socket,"OFF_FENCE")
        end
      end
      return true
    elseif name == "m68kburstfinish" then
      local batch = cold.batch
      local ended = batch and not batch.error and batch.remaining == 0 and batch.last
      ack_packet(socket,manager.machine.paused and ended or "TRACE_LOST")
      return true
    elseif name == "m68kburstrelease" then
      cold:abort_batch()
      ack_packet(socket,"OK")
      return true
    elseif name == "m68kpackedframe" then
      -- Only the managed generation supplies this private path. Callers cannot select a file.
      local path = os.getenv("EMUCAP_NEO_FRAME_TRANSFER")
      if not cold.qualified or not path or path == "" or not manager.machine.paused then
        ack_packet(socket,"OFF_FENCE")
        return true
      end
      local sealed = cpu.debug:emucap_m68k_trace("finish",0,0)
      local count = tonumber(sealed:match(" (%d+)$"))
      if not count or count > 131072 then
        ack_packet(socket,"TRACE_LOST")
        return true
      end
      local file = io.open(path,"wb")
      if not file then ack_packet(socket,"WRITE_FAILED");return true end
      local ok = true
      for offset=0,count-1,256 do
        local n=math.min(256,count-offset)
        local page=cpu.debug:emucap_m68k_trace("part",offset,n)
        if #page ~= 192*n or not file:write(page) then ok=false;break end
      end
      local closed = file:close()
      ack_packet(socket,ok and closed and sealed or "TRACE_LOST")
      return true
    elseif name == "m68kromidentity" then
      ack_packet(socket, m68k_trace_available() and cpu.debug:emucap_m68k_trace("romidentity",0,0) or "UNAVAILABLE")
      return true
    elseif name:match("^neopadtrace") then
      local command = name:match("^neopadtrace(%a+)$")
      local first, count, plan = 0, 0, ""
      if not (m68k_trace_available() and cpu.debug.emucap_neopad_trace) then
        ack_packet(socket, "UNAVAILABLE")
        return true
      end
      if command == "start" or command == "savedstart" then
        local a, b, p = rest:match("^(%d+),(%d+),([0-9a-f%-]*)$")
        first, count, plan = tonumber(a), tonumber(b), p
        if not first or math.type(first) ~= "integer" or not count or math.type(count) ~= "integer"
          or #plan > 5120 or (plan ~= "-" and (#plan % 5 ~= 0 or plan:find("[^0-9a-f]"))) then
          ack_packet(socket, "BAD_TRACE_REQUEST")
          return true
        end
      elseif command == "part" then
        local a, b = rest:match("^(%d+),(%d+)$")
        first, count = tonumber(a), tonumber(b)
        if not first or math.type(first) ~= "integer" or not count or math.type(count) ~= "integer" then
          ack_packet(socket, "BAD_TRACE_REQUEST")
          return true
        end
      elseif not ({position=true,savedposition=true,clear=true,finish=true})[command] or rest ~= "" then
        ack_packet(socket, "BAD_TRACE_REQUEST")
        return true
      end
      if command ~= "clear" and not manager.machine.paused then
        ack_packet(socket, "OFF_FENCE")
      else
        ack_packet(socket, cpu.debug:emucap_neopad_trace(command, first, count, plan))
      end
      return true
    elseif name:match("^m68ktrace") or name:match("^neoz80trace") or name:match("^neojointtrace") or name:match("^neolatchtrace") or name:match("^neotransfertrace") then
      local prefix, command = name:match("^(m68ktrace)(%a+)$")
      if not prefix then prefix, command = name:match("^(neoz80trace)(%a+)$") end
      if not prefix then prefix, command = name:match("^(neojointtrace)(%a+)$") end
      if not prefix then prefix, command = name:match("^(neolatchtrace)(%a+)$") end
      if not prefix then prefix, command = name:match("^(neotransfertrace)(%a+)$") end
      local transfer = prefix == "neotransfertrace"
      local joint = prefix == "neojointtrace" or prefix == "neolatchtrace"
      local sound = prefix == "neoz80trace" and sound_z80_debug()
      if not ({position=true, start=true, finish=true, part=true, clear=true, wordbranchstart=prefix == "m68ktrace", wordstart=prefix == "m68ktrace", wordpart=prefix == "m68ktrace", savedposition=prefix == "m68ktrace", savedstart=prefix == "m68ktrace", status=prefix == "neoz80trace"})[command] then
        ack_packet(socket, "BAD_TRACE_REQUEST")
        return true
      end
      if not m68k_trace_available() or (prefix == "neoz80trace" and not sound) or (joint and not cpu.debug.emucap_neojoint_trace) or (transfer and not cpu.debug.emucap_neo_transfer_trace) then
        ack_packet(socket, "UNAVAILABLE")
        return true
      end
      local first, count = 0, 0
      if command == "start" or command == "savedstart" or command == "part" or command == "wordbranchstart" or command == "wordstart" or command == "wordpart" then
        local a, b = rest:match("^(%d+),(%d+)$")
        first, count = tonumber(a), tonumber(b)
        if not first or not count or math.type(first) ~= "integer" or math.type(count) ~= "integer" then
          ack_packet(socket, "BAD_TRACE_REQUEST")
          return true
        end
      elseif rest ~= "" then
        ack_packet(socket, "BAD_TRACE_REQUEST")
        return true
      end
      if command ~= "clear" and not manager.machine.paused then
        ack_packet(socket, "OFF_FENCE")
      elseif transfer then
        ack_packet(socket,cpu.debug:emucap_neo_transfer_trace(command,first,count))
      elseif joint then
        ack_packet(socket, cpu.debug:emucap_neojoint_trace(command, prefix == "neolatchtrace", first, count))
      else
        ack_packet(socket, sound and sound:emucap_neoz80_trace(command, first, count)
          or cpu.debug:emucap_m68k_trace(command, first, count))
      end
      return true
    elseif name == "i386harddiskstatus" then
      ack_packet(socket, i386_trace_available() and cpu.debug:emucap_i386_trace("harddiskstatus",0,0) or "UNAVAILABLE")
      return true
    elseif name == "i386floppystatus" then
      ack_packet(socket, i386_trace_available() and cpu.debug:emucap_i386_trace("floppystatus",0,0) or "UNAVAILABLE")
      return true
    elseif name == "i386romidentity" then
      ack_packet(socket, i386_trace_available() and cpu.debug:emucap_i386_trace("romidentity",0,0) or "UNAVAILABLE")
      return true
    elseif name == "i386traceposition" or name == "i386tracestart" or name == "i386tracefinish"
      or name == "i386tracepart" or name == "i386traceclear" then
      if not i386_trace_available() then
        ack_packet(socket, "UNAVAILABLE")
        return true
      end
      local command = name:sub(10)
      local first, count = 0, 0
      if command == "start" or command == "part" then
        local a, b = rest:match("^(%d+),(%d+)$")
        first, count = tonumber(a), tonumber(b)
        if not first or not count or math.type(first) ~= "integer" or math.type(count) ~= "integer" then
          ack_packet(socket, "BAD_TRACE_REQUEST")
          return true
        end
      elseif rest ~= "" then
        ack_packet(socket, "BAD_TRACE_REQUEST")
        return true
      end
      if command ~= "clear" and (not manager.machine.paused or i386_retired_frame ~= nil) then
        ack_packet(socket, "OFF_FENCE")
      else
        ack_packet(socket, cpu.debug:emucap_i386_trace(command, first, count))
      end
      return true
    elseif name == "clockregs" then
      if not cpu or not cpu.debug or not cpu.debug.emucap_clock_sample then
        ack_packet(socket, "E05")
      elseif debugger.execution_state == "stop" then
        ack_packet(socket, cpu.shortname .. ";" .. cpu.debug:emucap_clock_sample() .. ";" .. regs_payload(regmaps[cpu.shortname]))
      elseif mame_profile == "pc98" and cpu.shortname == "i386sx"
          and manager.machine.paused and in_frozen_socket_service
          and not running and not frame_wait_target and not frame_owner
          and not pending_settled_stop and not pending_interrupt_reply and not pending_save and not pending_load
          and not control_unverified then
        -- PC-98 can settle at a paused frame before the next CPU debugger hook.
        ack_packet(socket, cpu.shortname .. ";NO_SAMPLE;" .. regs_payload(regmaps[cpu.shortname]))
      elseif is_neogeo_profile and manager.machine.paused then
        -- A settled screen park has stable live registers. Its last debugger hook can precede this park.
        ack_packet(socket, cpu.shortname .. ";NO_SAMPLE;" .. regs_payload(regmaps[cpu.shortname]))
      else
        ack_packet(socket, "E05")
      end
      return true
    elseif name == "features" then
      local space = cpu and cpu.spaces["program"]
      local video = manager.machine.video
      local features = {}
      if not is_neogeo_profile or native_state_io_available() then
        features[#features + 1] = "owned_frames_v1"
        features[#features + 1] = "halt_state_v1"
      end
      if m68k_trace_available() then
        features[#features + 1] = "neogeo_m68k_dispatch_v1"
        if cpu.debug:emucap_m68k_trace("wordbranchavailable", 0, 0) == "OK" then
          features[#features + 1] = "neogeo_m68k_branch_operands_v1"
        end
        if cpu.debug:emucap_m68k_trace("wordavailable", 0, 0) == "OK" then
          features[#features + 1] = "neogeo_m68k_consumed_bcc_v1"
        end
        if native_state_io_available() and native_raster_state_available()
          and cpu.debug:emucap_m68k_trace("savedavailable", 0, 0) == "OK" then
          features[#features + 1] = "neogeo_m68k_saved_v1"
          if cold.selected and cold.qualified then features[#features+1] = "neogeo_m68k_cold_v1"; features[#features+1] = "neogeo_m68k_burst_v1" end
          if cpu.debug.emucap_neopad_trace and cpu.debug:emucap_neopad_trace("available", 0, 0, "") == "OK" then
            features[#features + 1] = "neogeo_controller_read_v1"
          end
        end
        if sound_z80_debug() then features[#features + 1] = "neogeo_z80_dispatch_v1" end
        if sound_z80_debug() and cpu.debug.emucap_neojoint_trace
          and cpu.debug:emucap_neojoint_trace("available", false, 0, 0) == "OK" then
          features[#features + 1] = "neogeo_joint_dispatch_v1"
          if cpu.debug.emucap_neo_transfer_trace and cpu.debug:emucap_neo_transfer_trace("available",0,0) == "OK" then
            features[#features+1] = "neogeo_sound_transfer_v1"
          end
        end
      end
      if i386_trace_available() then
        features[#features + 1] = "pc98_i386_dispatch_v1"
      end
      if cpu and cpu.debug and cpu.debug.emucap_clock_sample then
        features[#features + 1] = "cpu_hook_clock_v1"
      end
      features[#features + 1] = "operation_deadline_v1"
      features[#features + 1] = "packed_state_items_v1"
      if native_state_io_available() then
        features[#features + 1] = "settled_state_io"
      end
      if native_raster_state_available() then
        features[#features + 1] = "native_raster_state"
      end
      if space and space.read_peek_block and space.validate_peek_block then
        features[#features + 1] = "peek_block"
      end
      if video.set_throttle_wait_hook then
        features[#features + 1] = "throttle_wait_hook"
      end
      if video.is_valid_throttle_rate then
        features[#features + 1] = "validated_pacing"
      end
      if pcall(function() return video.fastforward end) and video.fastforward ~= nil then
        features[#features + 1] = "fastforward_readback"
      end
      ack_packet(socket, table.concat(features, ","))
      return true
    elseif name == "pacing" then
      ack_packet(socket, pacing_payload())
      return true
    elseif name == "setpacing" then
      -- One emulation-thread call: observe, apply, read back. "limited|<per mille>" or "unlimited".
      local spec = hex_to_string(rest or "") or ""
      local mode, speed = spec:match("^(%a+)|?(%d*)$")
      speed = tonumber(speed)
      if not ((mode == "limited" and speed and speed >= 1 and speed <= 100000)
          or (mode == "unlimited" and not speed)) then
        ack_packet(socket, "E00")
        return true
      end
      local previous_native = native_pacing()
      if not valid_native_pacing(previous_native.throttled, previous_native.speed, previous_native.rate) then
        ack_packet(socket, "E00")
        return true
      end
      local before = boundary_token()
      local previous = pacing_payload()
      local ok, err = pcall(function()
        if mode == "limited" then
          apply_native_pacing(true, speed, 1.0)
        else
          apply_native_pacing(false, previous_native.speed, previous_native.rate)
        end
      end)
      if not ok then
        local restored = pcall(function()
          apply_native_pacing(previous_native.throttled, previous_native.speed, previous_native.rate)
          local actual = native_pacing()
          if actual.throttled ~= previous_native.throttled
              or actual.speed ~= previous_native.speed or actual.rate ~= previous_native.rate then
            error("previous pacing settings were not restored")
          end
        end)
        ack_packet(socket, "E1D:" .. (restored and "restored" or "unrestored") .. ":" .. string_to_hex(tostring(err)))
        return true
      end
      ack_packet(socket, previous .. ";" .. pacing_payload() .. ";" .. before .. ";" .. boundary_token())
      return true
    elseif name == "restorepacing" then
      -- Compare-and-set: restore only while the transaction's applied revision is still current.
      local spec = hex_to_string(rest or "") or ""
      local expected, throttled, speed, rate = spec:match("^(%d+)|([01])|(%d+)|([^|]+)$")
      speed, rate = tonumber(speed), tonumber(rate)
      if not expected or not valid_native_pacing(throttled == "1", speed, rate) then
        ack_packet(socket, "E00")
        return true
      end
      local current = pacing_payload()
      if tostring(pacing_revision) ~= expected then
        ack_packet(socket, "CONFLICT|" .. current)
        return true
      end
      local ok = pcall(apply_native_pacing, throttled == "1", speed, rate)
      ack_packet(socket, ok and pacing_payload() or "E1D:unrestored")
      return true
    elseif name == "opdeadline" then
      local ms = tonumber(hex_to_string(rest or "") or "")
      if not ms or ms < 1 then
        ack_packet(socket, "E00")
        return true
      end
      next_frame_wait_deadline_ms = ms
      ack_packet(socket, "OK")
      return true
    elseif name == "peekbatch" then
      -- Side-effect-free reads of every range at one frozen stop; all or nothing.
      local spec = hex_to_string(rest or "")
      if not spec or not cpu or not debugger then
        ack_packet(socket, "E00")
        return true
      end
      if running or frame_wait_target or not manager.machine.paused then
        ack_packet(socket, "E1E")
        return true
      end
      local space = cpu.spaces["program"]
      if not space.read_peek_block or not space.validate_peek_block then
        ack_packet(socket, "E1F")
        return true
      end
      local before = boundary_token()
      local ranges, total = {}, 0
      -- Parse the complete request before native translation or payload access.
      if spec == "" or spec:sub(-1) == "," then
        ack_packet(socket, "E1C")
        return true
      end
      for item in (spec .. ","):gmatch("(.-),") do
        local address, length = item:match("^(%x+):(%x+)$")
        if not address or #address > 8 or #length > 8 then
          ack_packet(socket, "E1C")
          return true
        end
        address, length = tonumber(address, 16), tonumber(length, 16)
        if not address or not length or address > 0xffffffff or length < 1
            or length > 0x10000 or address + length > 0x100000000
            or #ranges >= 64 or total + length > 0x10000 then
          ack_packet(socket, "E1C")
          return true
        end
        total = total + length
        ranges[#ranges + 1] = {address, length}
      end
      for _, range in ipairs(ranges) do
        if not space:validate_peek_block(range[1], range[2]) then
          ack_packet(socket, "E1C")
          return true
        end
      end
      local parts = {}
      for _, range in ipairs(ranges) do
        local bytes = space:read_peek_block(range[1], range[2])
        if not bytes or #bytes ~= range[2] then
          ack_packet(socket, "E1C")
          return true
        end
        parts[#parts + 1] = string_to_hex(bytes)
      end
      if boundary_token() ~= before then
        ack_packet(socket, "E20")
        return true
      end
      ack_packet(socket, "OK|" .. before .. "|" .. table.concat(parts, ","))
      return true
    elseif name == "mediastatus" then
      ack_packet(socket, media_status_payload())
      return true
    elseif name == "mediachange" then
      local spec = hex_to_string(rest or "")
      if not spec then
        ack_packet(socket, "MEDIAERR|" .. string_to_hex("invalid media change request") .. "|not_applicable|")
        return true
      end
      local device_hex, action, path_hex = spec:match("^([0-9a-fA-F]+)|([^|]+)|([0-9a-fA-F]*)$")
      local device = device_hex and hex_to_string(device_hex) or nil
      local path = path_hex and hex_to_string(path_hex) or nil
      if not device or device == "" or not path then
        ack_packet(socket, "MEDIAERR|" .. string_to_hex("invalid media change request") .. "|not_applicable|")
        return true
      end
      local tag, image = find_media_device(device)
      if not image then
        ack_packet(socket, "MEDIAERR|" .. string_to_hex("unknown media device: " .. device) .. "|not_applicable|")
        return true
      end
      if image.is_reset_on_load then
        ack_packet(socket, "MEDIAERR|" .. string_to_hex("media device requires reset on load") .. "|unchanged|" .. media_descriptor(tag, image))
        return true
      end
      if action == "eject" and image.must_be_loaded then
        ack_packet(socket, "MEDIAERR|" .. string_to_hex("media device must remain loaded") .. "|unchanged|" .. media_descriptor(tag, image))
        return true
      end

      local previous_exists = image.exists and true or false
      local previous_path = previous_exists and tostring(image.filename or "") or ""
      if action == "eject" then
        local ok, err = pcall(function() image:unload() end)
        if ok and not image.exists then
          ack_packet(socket, "MEDIAOK|" .. media_descriptor(tag, image))
        else
          local rollback = "failed"
          if previous_exists and image.exists and tostring(image.filename or "") == previous_path then
            rollback = "unchanged"
          elseif previous_exists and previous_path ~= "" then
            local restored_ok, restored_error = pcall(function() return image:load(previous_path) end)
            if restored_ok and restored_error == nil and image.exists
                and tostring(image.filename or "") == previous_path then rollback = "restored" end
          elseif not previous_exists and not image.exists then
            rollback = "unchanged"
          end
          ack_packet(socket, "MEDIAERR|" .. string_to_hex(ok and "media remained mounted after unload" or err) .. "|" .. rollback .. "|" .. media_descriptor(tag, image))
        end
        return true
      elseif action ~= "mount" or path == "" then
        ack_packet(socket, "MEDIAERR|" .. string_to_hex("invalid media action") .. "|unchanged|" .. media_descriptor(tag, image))
        return true
      end

      local ok, load_error = pcall(function() return image:load(path) end)
      if ok and load_error == nil and image.exists and tostring(image.filename or "") == path then
        ack_packet(socket, "MEDIAOK|" .. media_descriptor(tag, image))
        return true
      end

      local rollback = "failed"
      if previous_exists and previous_path ~= "" then
        local restored_ok, restored_error = pcall(function() return image:load(previous_path) end)
        if restored_ok and restored_error == nil and image.exists
            and tostring(image.filename or "") == previous_path then rollback = "restored" end
      else
        local unloaded_ok = pcall(function() image:unload() end)
        if unloaded_ok and not image.exists then rollback = "restored" end
      end
      local reason = ok and tostring(load_error or "media was not mounted after load") or tostring(load_error)
      ack_packet(socket, "MEDIAERR|" .. string_to_hex(reason) .. "|" .. rollback .. "|" .. media_descriptor(tag, image))
      return true
    elseif name == "snapshot" then
      local path = hex_to_string(rest or "")
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local screen = manager.machine.screens:at(1)
      if not screen then
        ack_packet(socket, "E01")
        return true
      end
      local ok, err = pcall(function() return screen:snapshot(path) end)
      if ok and err == nil then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: snapshot failed " .. tostring(err))
        ack_packet(socket, "E02")
      end
      return true
    elseif name == "save" then
      local path = hex_to_string(rest or "")
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, err = pcall(function() manager.machine:save(path) end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: save failed " .. tostring(err))
        ack_packet(socket, "E03")
      end
      return true
    elseif (name == "savesync" or name == "loadsync") and is_neogeo_profile then
      local path = hex_to_string(rest or "")
      if not native_state_io_available() or not native_raster_state_available() then
        ack_packet(socket, "STATE:unsupported")
      elseif not path or path == "" then
        ack_packet(socket, "STATE:invalid_path")
      else
        local ok, result = pcall(function()
          return manager.machine:state_file_io(name == "loadsync", path)
        end)
        if not ok then
          print("emucap_gdbstub: native state I/O failed " .. tostring(result))
          result = name == "loadsync" and "load_failed_unverified" or "save_failed"
        end
        if result == "load_failed_unverified" then
          control_unverified = true
        end
        ack_packet(socket, "STATE:" .. tostring(result))
      end
      return true
    elseif name == "savesync" then
      local path = hex_to_string(rest or "")
      if not path or path == "" or pending_save or pending_load then
        ack_packet(socket, "E00")
        return true
      end
      os.remove(path)
      pending_save = {
        path = path,
        remaining_frames = 120,
        seen_pre_save = false
      }
      local ok, err = pcall(function() manager.machine:save(path) end)
      if ok then
        hold_requested = false
        running = true
      else
        pending_save = nil
        print("emucap_gdbstub: synchronous save scheduling failed " .. tostring(err))
        ack_packet(socket, "E03")
      end
      return true
    elseif name == "statesave" then
      local slot = hex_to_string(rest or "")
      if not slot or slot == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, err = pcall(function() run_debugger_command("statesave " .. slot) end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: statesave failed " .. tostring(err))
        ack_packet(socket, "E06")
      end
      return true
    elseif name == "stateload" then
      local slot = hex_to_string(rest or "")
      if not slot or slot == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, err = pcall(function() run_debugger_command("stateload " .. slot) end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: stateload failed " .. tostring(err))
        ack_packet(socket, "E07")
      end
      return true
    elseif name == "load" then
      local path = hex_to_string(rest or "")
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, err = pcall(function() manager.machine:load(path) end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: load failed " .. tostring(err))
        ack_packet(socket, "E04")
      end
      return true
    elseif name == "loadsync" then
      local path = hex_to_string(rest or "")
      if not path or path == "" or pending_save or pending_load then
        ack_packet(socket, "E00")
        return true
      end
      local input = io.open(path, "rb")
      if not input then
        ack_packet(socket, "E04")
        return true
      end
      input:close()
      pending_load = {
        path = path,
        remaining_frames = 120
      }
      local ok, err = pcall(function() manager.machine:load(path) end)
      if ok then
        hold_requested = false
        running = true
      else
        pending_load = nil
        print("emucap_gdbstub: synchronous load scheduling failed " .. tostring(err))
        ack_packet(socket, "E04")
      end
      return true
    elseif name == "saveitems" then
      local packed_path = rest:match("^(%x+),packed_v1$")
      local path = hex_to_string(packed_path or rest)
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, saved_or_err, skipped_or_err = pcall(function() return StateItems.save(path, packed_path ~= nil) end)
      if ok and saved_or_err then
        ack_packet(socket, "OK|" .. tostring(saved_or_err) .. "|" .. tostring(skipped_or_err or 0))
      else
        print("emucap_gdbstub: saveitems failed " .. tostring(ok and skipped_or_err or saved_or_err))
        ack_packet(socket, "E15")
      end
      return true
    elseif name == "loaditems" then
      local packed_path = rest:match("^(%x+),packed_v1$")
      local path = hex_to_string(packed_path or rest)
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, restored_or_err, skipped_or_err = pcall(function() return StateItems.load(path, packed_path ~= nil) end)
      if ok and restored_or_err then
        ack_packet(socket, "OK|" .. tostring(restored_or_err) .. "|" .. tostring(skipped_or_err or 0))
      else
        print("emucap_gdbstub: loaditems failed " .. tostring(ok and skipped_or_err or restored_or_err))
        ack_packet(socket, "E16")
      end
      return true
    elseif name == "savepixels" then
      local path = hex_to_string(rest or "")
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, width_or_err, height_or_err, bytes_or_err = pcall(function() return save_presented_framebuffer(path) end)
      if ok and width_or_err then
        ack_packet(socket, "OK|" .. tostring(width_or_err) .. "|" .. tostring(height_or_err) .. "|" .. tostring(bytes_or_err))
      else
        print("emucap_gdbstub: savepixels failed " .. tostring(ok and height_or_err or width_or_err))
        ack_packet(socket, "E18")
      end
      return true
    elseif name == "finishload" then
      local ok, finish_err = pcall(function() manager.machine:finish_state_load() end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: finishload failed " .. tostring(finish_err))
        ack_packet(socket, "E17")
      end
      return true
    elseif name == "postloadhealth" then
      local ok, fields_or_error, holds = pcall(function()
        local rebound, fields_or_reason, reapplied = refresh_input_bindings(true)
        if not rebound then
          error(fields_or_reason)
        end
        return fields_or_reason, reapplied
      end)
      if ok then
        ack_packet(socket, "READY|" .. tostring(fields_or_error) .. "|" .. tostring(holds or 0))
      else
        print("emucap_gdbstub: post-load control health failed " .. tostring(fields_or_error))
        ack_packet(socket, "E1B")
      end
      return true
    elseif name == "loadpixels" then
      local path = hex_to_string(rest or "")
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, width_or_err, height_or_err, bytes_or_err = pcall(function() return restore_presented_framebuffer(path) end)
      if ok and width_or_err then
        ack_packet(socket, "OK|" .. tostring(width_or_err) .. "|" .. tostring(height_or_err) .. "|" .. tostring(bytes_or_err))
      else
        print("emucap_gdbstub: loadpixels failed " .. tostring(ok and height_or_err or width_or_err))
        ack_packet(socket, "E19")
      end
      return true
    elseif name == "regload" then
      local regs_hex = hex_to_string(rest or "")
      if not regs_hex or regs_hex == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, regs_or_err = pcall(function() return apply_regs_hex(regs_hex) end)
      if ok then
        ack_packet(socket, "OK|" .. regs_or_err)
        service_frozen_socket()
      else
        print("emucap_gdbstub: regload failed " .. tostring(regs_or_err))
        ack_packet(socket, "E14")
      end
      return true
    elseif name == "regprobe" then
      local spec = hex_to_string(rest or "")
      if not spec then
        ack_packet(socket, "E00")
        return true
      end
      local regs_hex, frames, addr_hex, len_hex = spec:match("^([0-9a-fA-F]+)|(%d+)|([0-9a-fA-F]+)|([0-9a-fA-F]+)$")
      local frame_count = tonumber(frames or "")
      local addr, len = parse_program_range(addr_hex, len_hex)
      if not regs_hex or not frame_count or not addr or not len
          or frame_count < 0 or frame_count > MAX_FRAME_WAIT_COUNT or frame_count ~= math.floor(frame_count)
          or len > MAX_REGPROBE_BYTES then
        ack_packet(socket, "E00")
        return true
      end
      local ok, regs_or_err = pcall(function() return apply_regs_hex(regs_hex) end)
      if not ok then
        print("emucap_gdbstub: regprobe register load failed " .. tostring(regs_or_err))
        ack_packet(socket, "E14")
        return true
      end
      if frame_count == 0 then
        local map = regmaps[cpu.shortname]
        ack_packet(socket, "HEX:" .. read_program_hex(addr, len) .. "|FRAME:" .. tostring(current_frame()) .. "|REGS:" .. regs_payload(map))
      else
        frame_wait_probe = { addr = addr, len = len }
        if not start_frame_wait(frame_count, true) then
          frame_wait_probe = nil
          ack_packet(socket, "E09")
        end
      end
      return true
    elseif name == "inputstatus" then
      if next(active_input_fields) == nil then
        ack_packet(socket, "0")
      elseif release_input_frame then
        ack_packet(socket, tostring(math.max(release_input_frame - current_frame(), 0)))
      else
        ack_packet(socket, "-1")
      end
      return true
    elseif name == "setinput" then
      local buttons = hex_to_string(rest or "")
      if not buttons then
        ack_packet(socket, "E00")
        return true
      end
      local ok, unresolved, input_error = set_inputs(split_csv(buttons))
      if ok then
        ack_packet(socket, "OK")
      elseif input_error then
        print("emucap_gdbstub: setinput failed " .. tostring(input_error))
        ack_packet(socket, "E1B")
      else
        ack_packet(socket, "E08:" .. tostring(unresolved or ""))
      end
      return true
    elseif name == "press" then
      local spec = hex_to_string(rest or "")
      if not spec then
        ack_packet(socket, "E00")
        return true
      end
      local frames, buttons = spec:match("^(%d+):(.*)$")
      frames = tonumber(frames or "")
      if not frames or frames < 1 or not buttons then
        ack_packet(socket, "E00")
        return true
      end
      local ok, unresolved, input_error = set_inputs(split_csv(buttons))
      if ok then
        release_input_frame = current_frame() + frames
        if start_frame_wait(frames, false, true) then
          -- Reply is deferred until every requested frame elapsed and clear_frame_wait released input.
        else
          clear_inputs()
          ack_packet(socket, "E09")
        end
      elseif input_error then
        print("emucap_gdbstub: press input failed " .. tostring(input_error))
        ack_packet(socket, "E1B")
      else
        ack_packet(socket, "E08:" .. tostring(unresolved or ""))
      end
      return true
    elseif name == "pointerstatus" then
      ack_packet(socket, pointer_relative_available and "RELATIVE" or "NONE")
      return true
    elseif name == "pointermove" then
      local spec = hex_to_string(rest or "")
      if not spec or not pointer_relative_available then
        ack_packet(socket, "E18")
        return true
      end
      local frames, dx, dy = spec:match("^(%d+):([+-]?%d+):([+-]?%d+)$")
      frames, dx, dy = tonumber(frames or ""), tonumber(dx or ""), tonumber(dy or "")
      if not frames or frames < 1 or not dx or not dy or (dx == 0 and dy == 0)
          or dx < -127 or dx > 127 or dy < -127 or dy > 127 then
        ack_packet(socket, "E00")
        return true
      end
      if frame_wait_target then
        ack_packet(socket, "E09")
        return true
      end
      local moved, move_error = pcall(function()
        if dx ~= 0 then pointer_fields.x:add_relative_value(dx) end
        if dy ~= 0 then pointer_fields.y:add_relative_value(dy) end
      end)
      if not moved then
        print("emucap_gdbstub: pointer move failed " .. tostring(move_error))
        ack_packet(socket, "E18")
      elseif start_frame_wait(frames, true) then
        -- Reply is deferred until the exact movement window ends frozen.
      else
        ack_packet(socket, "E09")
      end
      return true
    elseif name == "framestep" or name == "runframes" then
      local frames = tonumber(hex_to_string(rest or "") or "")
      if not frames or frames < 1 then
        ack_packet(socket, "E00")
        return true
      end
      if start_frame_wait(frames, name == "framestep") then
        -- Reply is deferred until the frame notifier reaches the target.
      else
        ack_packet(socket, "E09")
      end
      return true
    elseif name == "stop" then
      stop_debugger()
      ack_packet(socket, "OK")
      service_frozen_socket()
      return true
    elseif name == "callstack" then
      if not is_neogeo_profile or not cpu or running then
        ack_packet(socket, "E1A")
        return true
      end
      local ok, stack_or_error = pcall(function()
        local native = cpu.debug:callstack()
        local native_frames = native.frames or {}
        local map = regmaps[cpu.shortname]
        local pc = tonumber(cpu.state[map.pcreg].value) or 0
        local sp = tonumber(cpu.state.SP.value) or 0
        local parts = {
          "STACK",
          string.format("%x", pc),
          string.format("%x", sp),
          native.complete and "1" or "0",
          tostring(native.dropped or 0),
          tostring(#native_frames),
        }
        local first = math.max(1, #native_frames - 62)
        for index = first, #native_frames do
          local frame = native_frames[index]
          parts[#parts + 1] = string.format("%x,%x,%x,%x",
            frame.source or 0,
            frame.target or 0,
            frame.return_address or 0,
            frame.stack_pointer or 0)
        end
        return table.concat(parts, "|")
      end)
      if ok then
        ack_packet(socket, stack_or_error)
      else
        print("emucap_gdbstub: call stack failed " .. tostring(stack_or_error))
        ack_packet(socket, "E1A")
      end
      return true
    elseif name == "dasm" then
      local spec = hex_to_string(rest or "")
      if not spec then
        ack_packet(socket, "E00")
        return true
      end
      local path, addr, len = spec:match("^([^|]+)|([0-9a-fA-F]+)|([0-9a-fA-F]+)$")
      addr = tonumber(addr or "", 16)
      len = tonumber(len or "", 16)
      if not path or not addr or not len or len < 1 then
        ack_packet(socket, "E00")
        return true
      end
      local ok, err = pcall(function()
        run_debugger_command(string.format("dasm \"%s\",%X,%X,1", path, addr, len))
      end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: dasm failed " .. tostring(err))
        ack_packet(socket, "E0C")
      end
      return true
    elseif name == "tracestart" then
      local path = hex_to_string(rest or "")
      if not path or path == "" then
        ack_packet(socket, "E00")
        return true
      end
      local ok, err = pcall(function() run_debugger_command("trace " .. path .. ",,noloop") end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: trace start failed " .. tostring(err))
        ack_packet(socket, "E0E")
      end
      return true
    elseif name == "tracestop" then
      local ok, err = pcall(function() run_debugger_command("trace off") end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: trace stop failed " .. tostring(err))
        ack_packet(socket, "E0F")
      end
      return true
    elseif name == "traceflush" then
      local ok, err = pcall(function() run_debugger_command("traceflush") end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: trace flush failed " .. tostring(err))
        ack_packet(socket, "E10")
      end
      return true
    elseif name == "setpoint" then
      local spec = hex_to_string(rest or "")
      if not spec then
        ack_packet(socket, "E00")
        return true
      end
      -- 새 형식: btype|addr|len|pause|condition (condition은 마지막이라 '|' 포함 가능).
      local btype, addr_hex, len_hex, pause_s, condition =
        spec:match("^([^|]+)|([^|]+)|([^|]+)|([^|]+)|(.*)$")
      if not btype then
        -- 하위호환: pause 필드 없는 옛 형식(btype|addr|len|condition)
        btype, addr_hex, len_hex, condition = spec:match("^([^|]+)|([^|]+)|([^|]+)|(.*)$")
        pause_s = "1"
      end
      local addr = tonumber(addr_hex or "", 16)
      local len = tonumber(len_hex or "", 16)
      local pause_on_hit = pause_s ~= "0"
      if not btype or not addr or not len then
        ack_packet(socket, "E00")
        return true
      end
      if btype == "0" or btype == "1" then
        set_bp(addr, condition or "", true, pause_on_hit)
      elseif btype == "2" or btype == "3" or btype == "4" then
        set_wp(btype, addr, len, condition or "", true, pause_on_hit)
      else
        ack_packet(socket, "E00")
      end
      return true
    elseif name == "clearpoint" then
      local spec = hex_to_string(rest or "")
      if not spec then
        ack_packet(socket, "E00")
        return true
      end
      local kind, idx = spec:match("^([^|]+)|(%d+)$")
      if kind == "bp" then
        clear_bp_idx(idx)
      elseif kind == "wp" then
        clear_wp_idx(idx)
      elseif kind == "rp" then
        clear_rp_idx(idx)
      else
        ack_packet(socket, "E00")
      end
      return true
    elseif name == "setregpoint" then
      local raw = hex_to_string(rest or "")
      if not raw then
        ack_packet(socket, "E00")
        return true
      end
      -- 새 형식: pause|condition (pause는 0/1; condition은 '||' 포함 가능이라 prefix로 둔다).
      -- 옛 형식: condition만(pause 기본 freeze).
      local pause_s, condition = raw:match("^([01])|(.*)$")
      if not pause_s then
        pause_s = "1"
        condition = raw
      end
      set_rp(condition, pause_s ~= "0")
      return true
    elseif name == "reset" then
      local ok, err = pcall(function() manager.machine:soft_reset() end)
      if ok then
        ack_packet(socket, "OK")
      else
        print("emucap_gdbstub: reset failed " .. tostring(err))
        ack_packet(socket, "E05")
      end
      return true
    elseif name == "resetsync" then
      if pending_reset_reply then
        ack_packet(socket, "E09")
        return true
      end
      local reset_seq = tonumber(hex_to_string(rest or "") or "")
      if not reset_seq or reset_seq < 1 or reset_seq % 1 ~= 0 then
        ack_packet(socket, "E00")
        return true
      end
      pending_reset_reply = reset_seq
      local ok, err = pcall(function() manager.machine:soft_reset() end)
      if not ok then
        pending_reset_reply = false
        print("emucap_gdbstub: synchronous reset failed " .. tostring(err))
        ack_packet(socket, "E05:" .. tostring(reset_seq))
      end
      -- Success is acknowledged by the machine-reset notifier.
      return true
    elseif name == "breakonreset" then
      local enabled = hex_to_string(rest or "")
      break_on_reset_enabled = enabled == "1" or enabled == "true"
      ack_packet(socket, "OK")
      return true
    elseif name == "pollreset" then
      if pending_reset then
        ack_packet(socket, "RESET:" .. pending_reset)
        pending_reset = nil
      else
        ack_packet(socket, "NONE")
      end
      return true
    elseif name == "inputfields" then
      -- 이 머신이 런타임에 실제 등록한 디지털 입력 필드 이름을 정렬해 돌려준다. 브리지는
      -- 이를 status.input_buttons.available로 노출하고 미가용 버튼 에러에 가용 목록을 붙인다.
      local keys = {}
      for k, _ in pairs(input_fields) do
        keys[#keys + 1] = k
      end
      table.sort(keys)
      ack_packet(socket, table.concat(keys, ","))
      return true
    end

    ack_packet(socket, "")
    return true
  end

  handle = function(payload)
    if socket.terminal then return end
    if payload == "\x03" then
      if native_state_io_available() and debugger.execution_state ~= "stop"
          and not in_frozen_socket_service then
        clear_frame_wait()
        if frame_owner then frame_reply("CANCELLED") end
        request_settled_stop({ payload = "S05", interrupt = true })
        return
      end
      -- Cancelling a legacy PC-98 wait must remove its target before entering the
      -- frozen socket loop, otherwise that target immediately releases the pause.
      if not is_neogeo_profile or frame_owner then
        clear_frame_wait()
        if frame_owner then frame_reply("CANCELLED") end
      end
      debugger.execution_state = "stop"
      running = false
      hold_requested = true
      if not is_neogeo_profile and not in_frozen_socket_service then
        pending_interrupt_reply = "S05"
        service_frozen_socket()
      else
        packet(socket, "S05")
      end
      return
    end

    if control_unverified then
      ack_packet(socket, "STATE:load_failed_unverified")
      return
    end
    local cmd = payload:sub(1, 1)
    local map = regmaps[cpu.shortname]

    if handle_emucap(payload) then
      return
    elseif frame_owner and (cmd == "c" or cmd == "s" or cmd == "M" or cmd == "G" or cmd == "Z" or cmd == "z") then
      ack_packet(socket, "E09")
      return
    elseif cmd == "?" then
      ack_packet(socket, "S05")
    elseif cmd == "g" then
      ack_packet(socket, regs_payload(map))
    elseif cmd == "G" then
      local ok = pcall(apply_regs_hex, payload:sub(2))
      ack_packet(socket, ok and "OK" or "E14")
    elseif cmd == "m" then
      local addr_hex, len_hex = payload:match("^m(%x+),(%x+)$")
      local addr, len = parse_program_range(addr_hex, len_hex)
      if addr then
        ack_packet(socket, read_program_hex(addr, len) or "E1C")
      else
        ack_packet(socket, "E00")
      end
    elseif cmd == "M" then
      local count = 0
      local addr_hex, len_hex, data = payload:match("^M(%x+),(%x+):(%x*)$")
      local addr, len = parse_program_range(addr_hex, len_hex)
      if addr and data and #data == len * 2 then
        local space = cpu.spaces["program"]
        data:gsub("%x%x", function(s)
          space:writev_u8(addr + count, tonumber(s, 16))
          count = count + 1
        end)
        ack_packet(socket, "OK")
      else
        ack_packet(socket, "E00")
      end
    elseif cmd == "s" then
      if #payload == 1 then
        if not socket:ack() or not socket:flush() then return end
        -- emu.pause() 홀드 중이면 스케줄러가 멈춰 cpu.debug:step()이 1명령을 못 돈다(step 무동작인데
        -- S05 응답해 bridge가 completed로 오인). running=true로 스핀을 탈출(→emu.unpause)시킨 뒤 debugger step을 걸면,
        -- 머신이 1명령 진행하고 debugger가 재정지 → note_stop이 is_new_stop(running=true)로 S05 응답 + 다시 emu.pause로
        -- 홀드한다. 응답을 여기서 보내지 않는다(note_stop이 step 완료 후 정확히 1회 보냄 = 사후관측 가능).
        hold_requested = true  -- step 완료(temp BP 스톱) 후 홀드 의도 → note_stop이 홀드(부팅 temp BP와 구분)
        cold:release_pause()
        cpu.debug:step()
        running = true
      else
        ack_packet(socket, "E00")
      end
    elseif cmd == "c" then
      if #payload == 1 then
        if not socket:ack() or not socket:flush() then return end
        cold:release_pause()
        hold_requested = false  -- 재개 — 이후 내부/자동 스톱은 홀드 말고 넘긴다(user BP만 note_breakpoint가 홀드)
        cpu.debug:go()
        running = true
      else
        ack_packet(socket, "E00")
      end
    elseif cmd == "Z" then
      local btype, addr, len = payload:match("Z([0-4]),(%x+),(%x+)")
      addr = tonumber(addr or "", 16)
      if addr and (btype == "0" or btype == "1") then
        set_bp(addr, "", false, true)
      elseif addr and (btype == "2" or btype == "3" or btype == "4") then
        set_wp(btype, addr, tonumber(len or "1", 16), "", false, true)
      else
        ack_packet(socket, "E00")
      end
    elseif cmd == "z" then
      local btype, addr, len = payload:match("z([0-4]),(%x+),(%x+)")
      addr = tonumber(addr or "", 16)
      if addr and (btype == "0" or btype == "1") then
        clear_bp(addr)
      elseif addr and (btype == "2" or btype == "3" or btype == "4") then
        clear_wp(btype, addr, tonumber(len or "1", 16))
      else
        ack_packet(socket, "E00")
      end
    else
      ack_packet(socket, "")
    end
  end

  local function request_operation(payload)
    if payload == "\x03" then
      return "pause"
    end
    local name = payload:match("^qEmucap,([^,]+)")
    if name then
      return name:lower()
    end
    return payload:sub(1, 1)
  end

  -- Requests after which memory, registers or the stop may differ at one emulated time.
  local boundary_operations = {
    pause = true, M = true, G = true, s = true, c = true,
    framestep = true, runframes = true, framebegin = true, framecancel = true, framefinish = true,
    press = true, pointermove = true, stop = true,
    stateload = true, load = true, loadsync = true, loaditems = true, loadpixels = true,
    finishload = true, regload = true, reset = true, resetsync = true, mediachange = true,
  }

  -- An edit can replace architectural or media state without moving the
  -- oscillator. Peers must see another actual screen frame before rearming.
  local i386_mutations = {
    M=true, G=true, s=true, c=true, press=true, pointermove=true,
    stateload=true, load=true, loadsync=true, loaditems=true, loadpixels=true,
    finishload=true, regload=true, reset=true, resetsync=true, mediachange=true,
    clocknewtimeline=true,
  }

  handle_payload_safely = function(payload)
    local operation = request_operation(payload)
    if cold.pristine and i386_mutations[operation] then cold.pristine = false end
    if i386_mutations[operation] and m68k_trace_available() then
      cpu.debug:emucap_m68k_trace("savedinvalidate", 0, 0)
    end
    if i386_mutations[operation] and i386_trace_available() then
      i386_retired_frame = current_frame()
      cpu.debug:emucap_i386_trace("clear", 0, 0)
    end
    if boundary_operations[operation] then
      boundary_seq = boundary_seq + 1
    end
    local response_before = packet_sequence
    local ok, handler_error = pcall(function()
      if injected_failure_request ~= ""
          and not injected_failure_consumed
          and operation == injected_failure_request then
        injected_failure_consumed = true
        error("validation-only injected request failure")
      end
      handle(payload)
    end)
    if ok then
      return not socket.terminal
    end

    print("emucap_gdbstub: request handler failed operation=" .. tostring(operation)
      .. " error=" .. tostring(handler_error))
    running = false
    hold_requested = true
    pcall(clear_frame_wait)
    if debugger then
      debugger.execution_state = "stop"
    end

    -- Do not emit a second terminal packet if the handler failed after responding. If no
    -- response was written, convert the exception into an explicit request-local failure so
    -- the Rust bridge does not wait until its socket timeout and poison the backend stream.
    if socket.terminal then return false end
    if packet_sequence == response_before then
      local response_ok, response_error = pcall(function() ack_packet(socket, "E1B") end)
      if not response_ok then
        print("emucap_gdbstub: request error response failed operation=" .. tostring(operation)
          .. " error=" .. tostring(response_error))
        return false
      end
    end
    return not socket.terminal
  end

  -- Read-only requests answered inside a throttle wait. Serving them there keeps a status poll
  -- from ending the wait and advancing a slow guest early; any other request ends the wait so
  -- it is handled at the frame boundary.
  local mid_wait_operations = {
    frame = true, framepoll = true, haltstate = true, pacing = true, features = true, mediastatus = true,
    inputstatus = true, inputfields = true, pointerstatus = true,
  }

  local function pending_payload()
    return socket:peek()
  end

  -- Runs while MAME's native throttle sleeps between frames. Returning true ends the wait so a
  -- control request or a paced advance deadline is handled at any speed.
  throttle_wait_hook = function()
    if socket and socket.terminal then return true end
    if not socket or not cpu or manager.machine.paused then
      return false
    end
    if frame_wait_deadline and emu.osd_ticks() >= frame_wait_deadline then
      return true
    end
    local ok, available = pcall(read_socket)
    if not ok or not available then
      socket:close("throttle socket service failed")
      return true
    end
    for _ = 1, 16 do
      local payload = pending_payload()
      if not payload then
        return false
      end
      if payload == "\x03" then return true end
      local operation = request_operation(payload)
      local reject_owned = false
      if frame_owner then
        if operation == "framebegin" or operation == "framefinish" then
          reject_owned = true
        elseif operation == "framecancel" then
          local encoded = payload:match("^qEmucap,framecancel,?(.*)$")
          reject_owned = hex_to_string(encoded or "") ~= frame_owner.id
        end
      end
      -- A stale key or conflicting owner request must not release a slow pacing wait.
      if not mid_wait_operations[operation] and not reject_owned then
        return true
      end
      if not handle_payload_safely(next_packet()) then
        return true
      end
    end
    return false
  end

  emu.register_periodic(function()
    if not cpu or not debugger or socket.terminal then
      return
    end
    if not read_socket() then return end
    if pending_settled_stop then
      if not manager.machine.state_io_boundary then
        return
      end
      local reply = pending_settled_stop
      pending_settled_stop = nil
      local payload = reply.payload
      if reply.probe then
        local probe = reply.probe
        payload = "HEX:" .. (read_program_hex(probe.addr, probe.len) or "")
          .. "|FRAME:" .. tostring(current_frame()) .. "|REGS:" .. regs_payload(regmaps[cpu.shortname])
      end
      if reply.interrupt then
        packet(socket, payload)
      elseif not reply.owned then
        ack_packet(socket, payload)
      end
      service_frozen_socket()
      return
    end
    if control_unverified then return end
    check_input_release()
    if trace_enabled then
      local st = debugger.execution_state
      if st ~= trace_last_state then
        trace("tick execstate=" .. tostring(st) .. " running=" .. tostring(running) .. " fwt=" .. tostring(frame_wait_target))
        trace_last_state = st
      end
    end
    if note_breakpoint() or note_stop() then
      return
    end
    if debugger.execution_state == "run" then
      running = true
    end
    for _ = 1, 16 do
      local payload = next_packet()
      if not payload then
        break
      end
      if not handle_payload_safely(payload) or pending_settled_stop then
        return
      end
    end
  end)
end

return exports
