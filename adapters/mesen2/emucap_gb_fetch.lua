-- The maintained SM83 fetch hook receives the serviced address after any OAM DMA conflict.
-- Its mapping is an index into gbPrgRom, which must equal the complete managed raw image.
local M = {class="gb_cartridge_fetch", clock="mesen_main_cycle"}
local BANK, MAX_BYTES = 0x4000, 8 * 1024 * 1024

local function direct_prg_type(t)
  return t == 0 or (t >= 1 and t <= 3) or t == 0x05 or t == 0x06
    or (t >= 0x0f and t <= 0x13) or (t >= 0x19 and t <= 0x1e) or t == 0x22
end

-- Gameboy::GetHeader can prefer a header in the final 32 KiB when its logo CRC matches.
local function logo_crc32(data, offset)
  local crc = 0xffffffff
  for i=offset+0x104+1,offset+0x134 do
    crc = crc ~ data:byte(i)
    for _=1,8 do crc = (crc >> 1) ~ (0xedb88320 & -(crc & 1)) end
  end
  return (~crc) & 0xffffffff
end

local function admit_header(data, offset)
  local t = data:byte(offset+0x147+1)
  assert(direct_prg_type(t) and not (t == 0x10 and data:sub(offset+0x134+1,offset+0x13d+1):match("^TETRIS SET")),
    "GB cartridge mapper does not have a qualified direct PRG read window")
end

function M.bind(api, ident, sha256)
  local info = api.getRomInfo()
  assert(type(ident) == "table" and type(ident.sha256) == "string" and #ident.sha256 == 64
    and type(info.path) == "string" and info.path:lower():match("%.gbc?$")
    and type(ident.path_hint) == "string" and ident.path_hint:lower():match("%.gbc?$"),
    "GB fetch requires a managed raw .gb or .gbc image")
  local size = api.getMemorySize(api.memType.gbPrgRom)
  assert(size == ident.bytes and size >= 2*BANK and size <= MAX_BYTES and size % BANK == 0,
    "GB raw cartridge length differs from the native PRG view")
  local file = assert(io.open(info.path, "rb"))
  local data = file:read(size+1)
  file:close()
  assert(data and #data == size and sha256(data) == ident.sha256, "GB raw cartridge digest differs")
  assert(data:sub(1,3) ~= "GBS" and data:sub(-4) ~= "GBX!", "GB fetch requires a raw cartridge")
  admit_header(data, 0)
  local alternate = size-2*BANK
  if alternate > 0 and logo_crc32(data, alternate) == 0x46195417 then
    -- Either the alternate header or the beginning can be selected by the native checksum rules.
    admit_header(data, alternate)
    assert(data:byte(alternate+0x147+1) ~= 0x11, "alternate MMM01 cartridge header")
  end
  for offset=0,size-4,4 do
    assert((api.read32(offset, api.memType.gbPrgRom) & 0xffffffff) == string.unpack("<I4",data,offset+1),
      "native gbPrgRom bytes differ from the managed raw image")
  end
  return data
end

function M.install(api, target, image, observe, fail)
  local refs = {}
  local function release()
    for _, hook in ipairs(refs) do
      api.removeMemoryCallback(hook.ref, hook.kind, 0, 0x7fff, target.native, api.memType[target.memory_type])
    end
  end
  local ok, problem = pcall(function()
    for operation, kind in ipairs({api.callbackType.opcodeFetch, api.callbackType.operandFetch}) do
      local function fetch(addr, value, width)
        local success, failure = pcall(function()
          local loc = api.convertAddress(addr, api.memType[target.memory_type], target.native)
          if not loc or loc.memType ~= api.memType.gbPrgRom then return end
          local offset = loc.address
          assert(width == 1 and math.type(offset) == "integer" and offset >= 0 and offset < #image
            and offset % BANK == addr % BANK and image:byte(offset+1) == value,
            "serviced SM83 fetch disagrees with the raw cartridge")
          observe(api.getCpuCycleCount(target.native), {bus_address=addr, content_offset=offset,
            value=value, operand=operation == 2, epoch=api.getProcessorClockEpoch(),
            cpu_boundary_count=api.getControlState(target.native).instructionBoundaries})
        end)
        if not success then fail(tostring(failure)) end
      end
      refs[#refs+1] = {ref=assert(api.addMemoryCallback(fetch,kind,0,0x7fff,target.native,
        api.memType[target.memory_type])),kind=kind}
    end
  end)
  if not ok then release(); error(problem,0) end
  return release
end

return M
