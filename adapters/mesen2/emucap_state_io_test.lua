-- Production savestate file helper tests.
-- Run: EMUCAP_ADAPTER_DIR=adapters/mesen2 lua adapters/mesen2/emucap_state_io_test.lua

local dir = os.getenv("EMUCAP_ADAPTER_DIR") or "."
package.path = dir .. "/?.lua;" .. package.path
local StateIo = require("emucap_state_io")

local base = os.tmpname()
os.remove(base)
local path = base .. ".mss"

local function write(pathname, data)
  local file = assert(io.open(pathname, "wb"))
  assert(file:write(data))
  assert(file:close())
end

local function read(pathname)
  local file = assert(io.open(pathname, "rb"))
  local data = assert(file:read("*a"))
  assert(file:close())
  return data
end

write(path, "old")
local saved_bytes = StateIo.save({
  createSavestate = function() return "new-state" end,
}, path, 1)
assert(saved_bytes == 9, "save must report serialized byte length")
assert(read(path) == "new-state", "save must replace the destination")

write(path, "keep-me")
local ok = pcall(StateIo.save, {
  createSavestate = function() error("serializer failed") end,
}, path, 2)
assert(not ok, "serializer failure must be reported")
assert(read(path) == "keep-me", "serializer failure must preserve the previous file")

-- A caller-derived staging entry is never removed or truncated.  Make the otherwise opaque
-- per-request suffix deterministic so both collision classes are exercised.
local original_tostring = tostring
_G.tostring = function(value)
  if type(value) == "table" then return "table-token" end
  return original_tostring(value)
end
local collision_suffix = "77table-token"
local temporary_collision = path .. ".emucap.tmp." .. collision_suffix
local backup_collision = path .. ".emucap.old." .. collision_suffix
write(path, "collision-destination")
write(temporary_collision, "caller-temporary")
ok = pcall(StateIo.save, { createSavestate = function() return "replacement" end }, path, 77)
assert(not ok, "an existing temporary staging entry must reject save")
assert(read(path) == "collision-destination")
assert(read(temporary_collision) == "caller-temporary")
os.remove(temporary_collision)
write(backup_collision, "caller-backup")
ok = pcall(StateIo.save, { createSavestate = function() return "replacement" end }, path, 77)
assert(not ok, "an existing backup staging entry must reject save")
assert(read(path) == "collision-destination")
assert(read(backup_collision) == "caller-backup")
os.remove(backup_collision)
_G.tostring = original_tostring

-- MCP fresh-output mode writes only the already-reserved empty leaf.  It does not inspect or
-- mutate derived sibling names, and a non-empty destination is never treated as a reservation.
write(path, "")
write(temporary_collision, "unrelated-temporary")
write(backup_collision, "unrelated-backup")
assert(StateIo.save({ createSavestate = function() return "fresh-state" end }, path, 77, true) == 11)
assert(read(path) == "fresh-state")
assert(read(temporary_collision) == "unrelated-temporary")
assert(read(backup_collision) == "unrelated-backup")
write(path, "caller-data")
ok = pcall(StateIo.save, { createSavestate = function() return "must-not-write" end }, path, 77, true)
assert(not ok and read(path) == "caller-data", "fresh mode requires the reserved empty leaf")
os.remove(temporary_collision)
os.remove(backup_collision)
write(path, "keep-me")

local loaded_data
local loaded_bytes = StateIo.load({
  loadSavestate = function(data)
    loaded_data = data
    return true
  end,
}, path)
assert(loaded_bytes == 7 and loaded_data == "keep-me", "load must pass exact file bytes to Mesen")

local entered = false
local FrontAuth = require("emucap_front_auth")
local approved = FrontAuth.sha256_hex("keep-me")
assert(StateIo.load({loadSavestate=function(data) entered=true; assert(data == "keep-me") end},
  path, nil, function(data) assert(FrontAuth.sha256_hex(data) == approved) end) == 7)
assert(entered)
entered = false
assert(not pcall(StateIo.load, {loadSavestate=function() entered=true end}, path, nil,
  function(data) assert(FrontAuth.sha256_hex(data) == string.rep("0", 64)) end))
assert(not entered, "a mismatched foreign save must not be passed to the emulator")

ok = pcall(StateIo.load, {
  loadSavestate = function() return false end,
}, path)
assert(not ok, "a rejected savestate must be reported")

os.remove(path)

write(path, "state")
for _, fail in ipairs({
  function() return false end,
  function() error("partial native mutation") end,
}) do
  local quarantined = false
  local ok = pcall(StateIo.load, { loadSavestate = fail }, path, function() quarantined = true end)
  assert(not ok and quarantined, "native failures must notify the generation owner")
end
os.remove(path)
local quarantined = false
assert(not pcall(StateIo.load, { loadSavestate = function() error("must not run") end }, path,
  function() quarantined = true end))
assert(not quarantined, "file admission failure must not quarantine untouched native state")

print("ALL EMUCAP STATE I/O TESTS PASSED")

-- Fake handles prove admission happens before allocation/native mutation and reads
-- are bounded even if the file grows after its length was sampled.
local original_open = io.open
for _, size in ipairs({0, 67108865, 1099511627776}) do
  local closed = false
  io.open = function() return {
    seek = function() return size end,
    read = function() error("oversized state must not be read") end,
    close = function() closed = true; return true end,
  } end
  local entered, quarantined = false, false
  assert(not pcall(StateIo.load, {loadSavestate=function() entered=true end}, "fake",
    function() quarantined=true end))
  assert(closed and not entered and not quarantined)
end
for _, data in ipairs({"ab", "abcd", "abc"}) do
  local entered, closed = false, false
  io.open = function() return {
    seek = function(_, where) return where == "end" and 3 or 0 end,
    read = function(_, n) assert(n == 4); return data end,
    close = function() closed=true; return true end,
  } end
  local ok = pcall(StateIo.load, {loadSavestate=function(actual) entered=true; assert(actual==data) end}, "fake")
  assert(ok == (#data == 3) and entered == ok and closed)
end
io.open = original_open
-- A sparse file exercises the real boundary without writing a 64 MiB fixture.
local f = assert(io.open(path, "wb"))
assert(f:seek("set", 67108863)); assert(f:write("x")); assert(f:close())
assert(StateIo.load({loadSavestate=function(data) assert(#data == 67108864) end}, path) == 67108864)
os.remove(path)
