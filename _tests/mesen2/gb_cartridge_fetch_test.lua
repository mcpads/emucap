local dir = os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2"
local fetch = dofile(dir .. "/emucap_gb_fetch.lua")
local hash = dofile(dir .. "/emucap_front_auth.lua").sha256_hex
local path = os.tmpname()
local raw = path .. ".gb"
assert(os.rename(path, raw))
local image = string.rep("\0", 32768)
local function write(bytes)
  local f = assert(io.open(raw,"wb")); assert(f:write(bytes)); assert(f:close())
end
local actual = image
local api = {
  getRomInfo=function() return {path=raw} end,
  getMemorySize=function() return #actual end,
  read32=function(offset) return string.unpack("<I4",actual,offset+1) end,
  memType={gbPrgRom=1,gameboyMemory=2,gbBootRom=3},
}
local ident={bytes=#image,sha256=hash(image),path_hint="raw.gb"}
write(image)
assert(fetch.bind(api, ident, hash) == image)
actual = image:sub(1,-2) .. "\1"
assert(not pcall(fetch.bind, api, ident, hash)) -- same length, difference outside executing bytes
actual = image .. "\0"
assert(not pcall(fetch.bind, api, ident, hash))
actual = image
write(image .. "\0")
assert(not pcall(fetch.bind, api, ident, hash))
write(image)
ident.path_hint="collection.zip"
assert(not pcall(fetch.bind, api, ident, hash))
local function denied_image(bytes)
  actual=bytes
  write(bytes)
  assert(not pcall(fetch.bind,api,{bytes=#actual,sha256=hash(bytes),path_hint="raw.gb"},hash))
end
denied_image(image:sub(1,0x147) .. "\x20" .. image:sub(0x149)) -- MBC6 has register reads in ROM windows
denied_image(image:sub(1,-5) .. "GBX!")
denied_image("GBS" .. image:sub(4))
assert(os.remove(raw))

local hooks,rows,failures={}, {}, {}
api.callbackType={opcodeFetch=7,operandFetch=8}
api.getCpuCycleCount=function() return 144 end
api.getControlState=function() return {instructionBoundaries=17} end
api.getProcessorClockEpoch=function() return 8 end
api.addMemoryCallback=function(f,kind) hooks[kind]=f; return kind end
api.removeMemoryCallback=function(ref,kind) assert(ref==kind); hooks[kind]=nil end
local mapped
api.convertAddress=function() return mapped end
local release=fetch.install(api,{native=1,memory_type="gameboyMemory"},image,
  function(tick,row) assert(tick==144); rows[#rows+1]=row end,
  function(reason) failures[#failures+1]=reason end)
mapped={memType=3,address=0}; hooks[7](0,0,1) -- boot ROM may equal raw bytes; view identity excludes it
mapped=nil; hooks[8](0,0,1)
mapped={memType=1,address=0x4001}; hooks[8](0x4001,0,1)
assert(#rows==1 and rows[1].operand and rows[1].content_offset==0x4001 and rows[1].cpu_boundary_count==17)
hooks[7](0x4001,0x20,1) -- cheat/override changed the serviced value
mapped={memType=1,address=0x4002}; hooks[8](0x4001,0,1)
assert(#rows==1 and #failures==2)
release()
assert(next(hooks)==nil)
