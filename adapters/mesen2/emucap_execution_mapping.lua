-- Resolve the CPU-bus instruction address with the mapper active at the exec callback.
-- A physical offset is relative to a Mesen memory view (e.g. PRG ROM or work RAM).
local M = {}

-- Bank tags used by breakpoints and the trace ring count 16 KiB pages of cartridge ROM.
function M.cartridge_bank_reader(api, cpu, bus, rom, end_address)
  if not api or type(api.convertAddress) ~= "function" then return end
  local bus_type, rom_type, cpu_type = api.memType[bus], api.memType[rom], api.cpuType[cpu]
  if not bus_type or not rom_type or not cpu_type then return end
  return function(pc)
    if pc < 0 or pc >= end_address then return end
    local mapped = api.convertAddress(pc, bus_type, cpu_type)
    if mapped and mapped.memType == rom_type and mapped.address >= 0 then return mapped.address // 0x4000 end
  end
end

function M.new(api)
  if type(api.convertAddress) ~= "function" then return nil end
  local names = {}
  for name, id in pairs(api.memType) do names[id] = name end
  local self = {capability = {
    boundary = "pre_execution_callback", source = "mesen_debug_address_translation",
    offset_unit = "byte", offset_origin = "native_memory_view",
  }}
  function self.resolve(target, bus_pc)
    local ok, mapped = pcall(api.convertAddress, bus_pc, api.memType[target.memory_type], target.native)
    local result = {cpu = target.id, bus_memory_type = target.memory_type, bus_address = bus_pc}
    if not ok then result.status = "unavailable"
    elseif mapped == nil then result.status = "unmapped"
    elseif math.type(mapped.address) == "integer" and mapped.address >= 0 and names[mapped.memType] then
      result.status = "mapped"
      result.memory_type = names[mapped.memType]
      result.offset = mapped.address
    else result.status = "unavailable" end
    return result
  end
  return self
end

return M
