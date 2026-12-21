-- Set EMUCAP_MESEN_PROBE_OUTPUT to a private output file before loading this probe.
local function probe()
  local output = os.getenv("EMUCAP_MESEN_PROBE_OUTPUT")
  assert(output and output ~= "", "Set EMUCAP_MESEN_PROBE_OUTPUT for the API report")
  local f = assert(io.open(output, "w"))

  f:write("=== emu.memType (CPU 레지스터 의사메모리/레지스터 공간 있나) ===\n")
  local mt = {}
  for k, v in pairs(emu.memType or {}) do mt[#mt + 1] = k .. " = " .. tostring(v) end
  table.sort(mt)
  f:write(table.concat(mt, "\n") .. "\n")

  f:write("\n=== emu.callbackType ===\n")
  for k, v in pairs(emu.callbackType or {}) do f:write(k .. " = " .. tostring(v) .. "\n") end

  f:write("\n=== emu.counterType ===\n")
  for k, v in pairs(emu.counterType or {}) do f:write(k .. " = " .. tostring(v) .. "\n") end

  f:write("\n=== getState 반환 키 전체(레지스터 외 무엇이 있나) ===\n")
  local ks = {}
  for k in pairs(emu.getState()) do ks[#ks + 1] = k end
  table.sort(ks)
  f:write("필드수=" .. #ks .. "\n" .. table.concat(ks, " ") .. "\n")

  f:close()
end

local done = false
emu.addEventCallback(function()
  if not done then done = true; probe() end
end, emu.eventType.startFrame)
