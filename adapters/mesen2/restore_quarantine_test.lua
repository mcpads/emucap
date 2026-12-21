-- Execute the production restore and dispatcher guards with a native host that
-- mutates before failing. No emulator or game image is needed for this boundary.
local dir = os.getenv("EMUCAP_ADAPTER_DIR") or "."
package.path = dir .. "/?.lua;" .. package.path
local file = assert(io.open(dir .. "/emucap-core.lua", "rb"))
local source = file:read("*a")
file:close()
local restore = assert(source:match("(function StateIo%.restore_guard%.quarantine%(%).-)\nlocal function on_io_exec"))
local function dispatcher(name)
  return assert(source:match("(local function " .. name .. "%(%w+%).-)\n  local selection_error")) .. "\nend\n"
end
local connect = assert(source:match("(local function connect%(%).-)\nlocal function send_line"))
local resume = assert(source:match("(resume_from_freeze = function%(%).-)\n%-%- A command%-line script"))
local chunk = restore .. "\n" .. dispatcher("dispatch") .. dispatcher("handle_in_freeze") .. connect .. "\n" .. resume
  .. "\nreturn StateIo.restore_guard.load, dispatch, handle_in_freeze, connect, resume_from_freeze"
local function check_restore(path, failure, external)
  local denied, native_loads = 0, 0
  local env = setmetatable({
    StateIo = require("emucap_state_io"), boundary_seq = 0,
    STATE = "running", deferred = {}, step_operation = {}, input_hold = {}, freeze_snapshot = {},
    session_epoch = 1, Rx = {reset=function() end}, Tx = {reset=function() end},
    socket = {gettime=function() return 0 end},
    FrontAuth = {poll=function(state) return state.status end},
    FreezeState = {halt=function(reason) return {reason=reason} end},
    parse_request=function() return 7, "resume", {} end,
    reply_err=function(id, kind)
      assert(id == 7 and kind == "restore_unverified")
      denied = denied + 1
    end,
    emu = {
      resume=function() error("quarantined guest must not resume") end,
      breakExecution=function() end,
      loadSavestate=function(bytes)
        native_loads = native_loads + 1
        assert(bytes == "state")
        if failure == "throw" then error("partially mutated") end
        return false
      end,
    },
  }, {__index=_G})
  env.StateIo.restore_guard = {unverified = false}
  local load_state, dispatch, frozen, reconnect, resume = assert(load(chunk, "production restore", "t", env))()
  if external then
    -- Rejection before native mutation must leave the running guest usable.
    local ok, reason = pcall(load_state, path, function() error("wrong save digest") end)
    assert(not ok and tostring(reason):match("wrong save digest"))
    assert(native_loads == 0 and not env.StateIo.restore_guard.unverified and env.STATE == "running")
    local verified = false
    assert(not pcall(load_state, path, function(bytes)
      assert(native_loads == 0 and bytes == "state")
      verified = true
    end))
    assert(verified)
  else
    assert(not pcall(load_state, path))
  end
  assert(native_loads == 1)
  assert(env.StateIo.restore_guard.unverified and env.STATE == "frozen")
  assert(env.deferred == nil and env.step_operation == nil and env.input_hold == nil)
  assert(env.freeze_snapshot == nil)
  local function check_quarantine()
    local before = denied
    assert(dispatch("resume") == nil and frozen("resume") == nil)
    assert(denied == before + 2)
    resume()
    assert(env.StateIo.restore_guard.unverified and env.STATE == "frozen")
  end
  check_quarantine()

  -- The front-auth tests cover the handshake. Exercise the production poll
  -- that installs a replacement connection only after authentication.
  local peer = {settimeout=function(_, timeout) assert(timeout == 0) end}
  local auth = {status="pending"}
  env.auth_pending = {socket=peer, state=auth}
  reconnect()
  assert(env.session_epoch == 1 and env.conn == nil and env.auth_pending.state == auth)
  check_quarantine()
  auth.status = "authenticated"
  reconnect()
  assert(env.session_epoch == 2 and env.conn == peer and env.auth_pending == nil)
  check_quarantine()
end

local path = os.tmpname()
local passed, message = xpcall(function()
  local state = assert(io.open(path, "wb")); state:write("state"); state:close()
  for _, failure in ipairs({false, "throw"}) do
    check_restore(path, failure, false)
    check_restore(path, failure, true)
  end
end, debug.traceback)
assert(os.remove(path))
assert(passed, message)

-- Every native restore caller uses the same generation-bound failure callback.
local native_calls = 0
for _ in source:gmatch("StateIo%.load%(") do native_calls = native_calls + 1 end
assert(native_calls == 1)
assert(source:match("pcall%(StateIo%.restore_guard%.load, p%.initial_state%.path%)"))
assert(source:match("if ok then StateIo%.restore_guard%.quarantine%(%) end"))
print("ALL RESTORE QUARANTINE TESTS PASSED")
