-- Requirements: empty items do not truncate a save or get read, and presave refreshes
-- derived buffers before serialization. A read failure must never report success.
local root, dir = arg[1] or ".", assert(arg[2], "temporary output directory required")
local states = dofile(root .. "/adapters/mame-pc98/plugins/emucap_gdbstub/state_items.lua")
local prepared = false
local values = { "stale", "tail" }
manager = { machine = { prepare_state_save = function() prepared = true; values[1] = "fresh" end } }
local writes = {}
local items = {
  [0] = { size = 1, count = 5, read_block = function() return values[1] end,
    write = function(_, offset, value) writes[offset] = value end },
  [1] = { size = 1, count = 0, read_block = function() error("Invalid save item") end },
  [2] = { size = 1, count = 4, read_block = function() return values[2] end,
    write = function(_, offset, value) writes[5 + offset] = value end },
  [3] = { size = 0, count = 0 },
}
emu = { item = function(index) return items[index] end }
local count, skipped = states.save(dir)
assert(count == 2 and skipped == 0, "empty item truncated the save or caused a read failure")
assert(prepared, "save did not prepare current device state")
local function read(path)
  local f = assert(io.open(path, "rb")); local data = f:read("*a"); f:close(); return data
end
assert(read(dir .. "/item_000000.bin") == "fresh", "stale derived buffer saved")
assert(read(dir .. "/item_000002.bin") == "tail", "trailing device state missing")
local restored = states.load(dir)
assert(restored == 2 and writes[0] == string.byte("f") and writes[8] == string.byte("l"))
local expected_manifest = read(dir .. "/manifest.txt")
assert(os.remove(dir .. "/item_000000.bin"))
assert(os.remove(dir .. "/item_000002.bin"))
local packed, ignored = states.save(dir, true)
assert(packed == 2 and ignored == 0)
assert(read(dir .. "/manifest.txt") == expected_manifest)
assert(read(dir .. "/items.bin") == "freshtail")
assert(not io.open(dir .. "/item_000000.bin", "rb"), "packed save leaked loose items")
writes = {}
assert(states.load(dir, true) == 2 and writes[0] == 102 and writes[8] == 108)
for _, corrupt in ipairs({ "freshtai", "freshtail!" }) do
  local file = assert(io.open(dir .. "/items.bin", "wb"))
  assert(file:write(corrupt)); assert(file:close())
  writes = {}
  local result, why = states.load(dir, true)
  assert(not result and why:find("length") and next(writes) == nil)
end
items[2].read_block = function() error("device read failed") end
local failed, reason = states.save(dir)
assert(failed == nil and reason:find("device read failed", 1, true))
items[2].read_block = function() return "x" end
failed, reason = states.save(dir)
assert(failed == nil and reason:find("length", 1, true), "short item read reported success")
-- Older producers may explicitly encode zero-length entries. They restore no device bytes.
local manifest = assert(io.open(dir .. "/manifest.txt", "wb"))
assert(manifest:write("1|1|0|0|empty.bin\n")); manifest:close()
local empty = assert(io.open(dir .. "/empty.bin", "wb")); empty:close()
local empty_restored, empty_skipped = states.load(dir)
assert(empty_restored == 0 and empty_skipped == 0, "empty entries claimed device restoration")

local function write(path, data)
  local f = assert(io.open(path, "wb")); assert(f:write(data)); assert(f:close())
end
write(dir .. "/manifest.txt", "0|1|5|5|../outside.bin\n")
failed, reason = states.load(dir)
assert(failed == nil and reason:find("unsafe manifest filename", 1, true), "forward traversal was accepted")
write(dir .. "/manifest.txt", "0|1|5|5|..\\outside.bin\n")
failed, reason = states.load(dir)
assert(failed == nil and reason:find("unsafe manifest filename", 1, true), "Windows traversal was accepted")
write(dir .. "/manifest.txt", "0|1|5|4|item_000000.bin\n")
failed, reason = states.load(dir)
assert(failed == nil and reason:find("byte length mismatch", 1, true), "inconsistent byte length was accepted")
write(dir .. "/manifest.txt", "0|1|5|5|item_000000.bin\n")
write(dir .. "/item_000000.bin", "fresh!")
failed, reason = states.load(dir)
assert(failed == nil and reason:find("data length mismatch", 1, true), "trailing item bytes were accepted")
write(dir .. "/manifest.txt", "0|1|5|5|first.bin\n00|1|5|5|second.bin\n")
failed, reason = states.load(dir)
assert(failed == nil and reason:find("duplicate save item index", 1, true), "duplicate item index was accepted")
manager.machine.prepare_state_save = function() error("presave failed") end
local ok = pcall(states.save, dir)
assert(not ok, "presave failure must not produce a successful save")
-- Failed output writes still close both open files, so bridge staging cleanup can run.
manager.machine.prepare_state_save = function() end
local original_open, closed = io.open, 0
io.open = function()
  return { write = function() return nil, "disk full" end,
           close = function() closed = closed + 1; return true end }
end
failed, reason = states.save("virtual", true)
assert(failed == nil and reason:find("disk full", 1, true) and closed == 2)
closed = 0
failed, reason = states.save("virtual")
io.open = original_open
assert(failed == nil and reason:find("disk full", 1, true) and closed == 2)
print("PC-98 save item lifecycle tests passed")
