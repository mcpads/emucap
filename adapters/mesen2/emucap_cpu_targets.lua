-- CPU selection binds execution counters, decoder and register/address domains.
local M = {}
function M.new(sys, api)
  local main = sys.cpu_target
  main.native = api.cpuType[sys.cpu_type]
  main.memory_type = sys.default_memtype
  main.default = true
  local targets = {main}
  for _, target in ipairs(sys.auxiliary_cpu_targets or {}) do
    if type(api[target.required_api]) == 'function' then
      target.native = api.cpuType[target.cpu_type]
      if target.native ~= nil then targets[#targets + 1] = target end
    end
  end
  local self = {}
  function self:resolve(name)
    if name == nil then return main end
    if type(name) ~= 'string' or name == '' then return nil, 'cpu must be a non-empty string' end
    name = name:lower()
    for _, target in ipairs(targets) do
      if target.id:lower() == name then return target end
      for _, alias in ipairs(target.aliases or {}) do
        if alias:lower() == name then return target end
      end
    end
    return nil, "unknown cpu target '" .. name .. "'"
  end
  function self:memory(name)
    for _, target in ipairs(targets) do
      if target.memory_type == name then return target end
      for _, view in ipairs(target.physical_regions or {}) do
        if view == name then return target end
      end
    end
    for _, target in ipairs(sys.auxiliary_cpu_targets or {}) do
      if target.memory_type == name then return nil, target.id .. " requires the updated native host" end
      for _, view in ipairs(target.physical_regions or {}) do
        if view == name then return nil, target.id .. " requires the updated native host" end
      end
    end
    return main
  end
  function self:catalog(array)
    local out = {}
    for _, target in ipairs(targets) do
      out[#out+1] = {id=target.id, aliases=array(target.aliases or {}),
        default=target.default == true, disassembly_modes=array(target.disassembly_modes or {})}
    end
    return array(out)
  end
  function self:validate(method, p)
    local selected, err = self:resolve(p.cpu)
    if not selected then return err end
    p._cpu_type = type(api.disassembleSpc) == "function" and selected.native or nil
    if p.cpu ~= nil then p.cpu = selected.id end
    if selected ~= main and method == 'step' and (p.unit or 'frames') ~= 'instructions' then
      return 'auxiliary CPU selection requires instruction stepping'
    end
    if method == 'disassemble' then
      if p.mode ~= nil then
        local found = false
        if type(p.mode) == 'string' then
          for _, mode in ipairs(selected.disassembly_modes or {}) do
            if p.mode:lower() == mode then p.mode=mode; found=true end
          end
        end
        if not found then return 'unknown disassembly mode for ' .. selected.id end
      end
      if p.memory_type ~= nil then
        if self:memory(p.memory_type) ~= selected then return 'memory view does not belong to ' .. selected.id end
      end
    end
  end
  return self
end
return M
