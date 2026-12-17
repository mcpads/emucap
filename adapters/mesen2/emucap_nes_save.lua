-- Clock the dispatch before the bus read; OAM DMA can intervene.
local M = {fence="nes_save_instruction_fence", revisions={
  ["0c0265cc90a228187b1486e718fb5b4a140256aa99ed9f112031bfd5d14d0744"]="47ee57240285d4a080a3fb4efd1af9145f8d6477b4e55920c5dd20a61d1d36bf",
  ["db45952077e2d569b8d67256919a1c29ddb7e653c9fcbd71af346017b4bd5637"]="9c2d372e76edb3585a1d9b2c0b3d3717d670774b8aa3a6673c6b89d8fbb77a3b",
}}
local function uint(path,max) return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff} end
local function sha(path) return {path=path,kind="sha256"} end
M.contract={clock="mesen_main_cycle",digest="3e103edb9bef64cc38c483d2e6de4fda43f18246ee5c1ed6f1380a118e9ab33b",payload_fields={
  uint("ordinal",9007199254740991),
  uint("epoch",9007199254740991),
  uint("native_count",9007199254740991),
  uint("native_fetch_count",9007199254740991),
  uint("observed_reads",9007199254740991),
  uint("pending_fetch_phase",2),
  uint("pending_pc",65535),
  uint("pending_dispatch_tick",9007199254740991),
  uint("native_frame",4294967295),
  uint("native_master_tick",9007199254740991),
  uint("fetch_tick",9007199254740991),
  uint("fetch_master_tick",9007199254740991),
  uint("content_offset",4178447),
  uint("prg_offset",4177919),
  uint("opcode",255),
  sha("content_sha256"),
  sha("runtime_components_sha256"),
  sha("save_sha256"),
  uint("save_bytes"),
  {path="closing",kind="boolean"}
}}
local hash = require("emucap_front_auth").sha256_hex
local cpu_regs = require("emucap_dispatch").register_profiles.nes.u8

local function layout(api, header, file_size)
  assert(type(header) == "string" and #header == 16, "incomplete iNES header")
  local prg, chr, flags6, flags7 = header:byte(5,8)
  local mapper = (flags7 & 0xf0) | (flags6 >> 4)
  local base = 16 + ((flags6 & 4) ~= 0 and 512 or 0)
  local size = prg * 0x4000
  assert(header:sub(1,4) == "NES\026" and (flags7 & 15) == 0 and header:sub(13,16) == string.rep("\0",4)
    and (mapper == 0 and (prg == 1 or prg == 2) or mapper == 2 and prg >= 2)
    and file_size == base + size + chr*0x2000 and api.getMemorySize(api.memType.nesPrgRom) == size,
    "NES save requires a raw iNES NROM or UxROM PRG image")
  return base, size
end

function M.supported(api)
  local path = api.getRomInfo().path
  if type(path) ~= "string" or not path:lower():match("%.nes$") then return false end
  local f = io.open(path,"rb")
  if not f then return false end
  local header, size = f:read(16), f:seek("end")
  f:close()
  local ok = pcall(layout, api, header, size)
  return ok
end

function M.bind(api, identity, save, components)
  local a = save.alignment
  assert(a.cpu == "rp2a03" and save.alignment_frames == 0 and save.sha256 == a.save_sha256
    and type(components) == "string" and a.runtime_components_sha256 == components,
    "NES save or runtime identity differs")
  local info = api.getRomInfo()
  assert(identity.sha1 == info.fileSha1Hash:lower() and identity.sha256 == a.content_sha256
    and info.path:lower():match("%.nes$") and identity.bytes >= 16 and identity.bytes <= 16+512+255*(16384+8192),
    "NES save requires the managed iNES cartridge")
  local f = assert(io.open(info.path, "rb"))
  local data = f:read(identity.bytes + 1)
  f:close()
  assert(data and #data == identity.bytes and hash(data) == a.content_sha256, "NES cartridge bytes differ")
  local base, size = layout(api, data:sub(1,16), #data)
  for offset=0,size-4,4 do
    assert((api.read32(offset,api.memType.nesPrgRom) & 0xffffffff) == string.unpack("<I4",data,base+offset+1),
      "NES native PRG view differs from the declared image")
  end
  assert(api.getControllerPolls(0,0).replay_remaining == 0,"NES controller replay is active")
  return {bytes=data, base=base}
end

function M.position(api)
  local n = api.nesIrqInterval(0,1)
  api.nesIrqInterval(1)
  n.frame = api.getState().frameCount
  return n
end

function M.first(api, a, image, restored)
  local cpu = api.cpuType.nes
  local r, n = api.getCpuState(cpu), M.position(api)
  assert(r.pc == a.pc and n.epoch == restored.epoch and n.tick == a.clock_tick and n.master == a.master_tick
    and n.frame == a.native_frame and n.fetches == restored.fetches, "restored NES dispatch coordinate differs")
  local loc = api.convertAddress(r.pc, api.memType.nesMemory, cpu)
  assert(loc and loc.memType == api.memType.nesPrgRom and loc.address == a.prg_offset
    and image.base+loc.address == a.content_offset and image.bytes:byte(a.content_offset+1) == a.opcode,
    "restored NES PRG image offset or opcode differs")
  local first = {ordinal=0, epoch=n.epoch, pc=r.pc, opcode_prefix=a.opcode}
  for key in cpu_regs:gmatch("%S+") do
    assert(r[key] ~= nil and r[key] == a.registers[key], "restored NES register differs: "..key)
    first[key] = r[key]
  end
  return first, n
end

function M.verify_fetch(api,state,addr,value,width)
  local a = state.save_start.alignment
  local n = M.position(api)
  local loc = api.convertAddress(addr, api.memType.nesMemory, api.cpuType.nes)
  assert(width == 1 and addr == a.pc and value == a.opcode and loc and loc.memType == api.memType.nesPrgRom
    and loc.address == a.prg_offset and n.epoch == state.dispatch_epoch and n.fetches == state.first_nes_fetch_count
    and api.getControlState(api.cpuType.nes).instructionBoundaries == state.dispatch_base+1
    and n.tick == a.fetch_tick and n.master == a.fetch_master_tick, "NES first serviced opcode, clock or PRG mapping differs")
  state.nes_first_fetch = {prg_offset=loc.address, content_offset=loc.address+state.nes_prg_base,
    opcode=value, fetch_tick=n.tick, fetch_master_tick=n.master}
end

function M.fence_fields(api,state,payload,tick)
  local n = M.position(api)
  local save = state.save_start
  if not payload.closing then state.first_nes_fetch_count = n.fetches end
  local reads = state.nes_observed_bus or 0
  local returned = n.fetches - state.first_nes_fetch_count
  assert(n.epoch == payload.epoch and n.tick == tick and (not payload.closing or state.nes_first_fetch),
    "NES boundary epoch, CPU clock or first opcode differs")
  local phase, pc, dispatch_tick = 0, 0, 0
  if returned ~= payload.ordinal then
    -- The PPU can finish a frame in either half of the CPU's opcode read cycle.
    assert(payload.closing and returned+1 == payload.ordinal, "NES opcode return count differs from dispatches")
    pc, dispatch_tick = state.nes_last_pc, state.nes_last_dispatch_tick
    assert(api.getCpuState(api.cpuType.nes).pc == pc and dispatch_tick <= n.tick,
      "NES pending opcode no longer owns the last dispatch")
    if state.nes_pending_read then
      phase = 1
      assert(reads == returned, "NES pending bus read count differs")
    else
      phase = 2
      assert(reads == returned+1, "NES pending read return count differs")
    end
  else
    assert(not state.nes_pending_read and reads == returned, "NES bus and native opcode counts differ")
  end
  payload.observed_reads, payload.pending_fetch_phase = reads, phase
  payload.pending_pc, payload.pending_dispatch_tick = pc, dispatch_tick
  payload.native_master_tick, payload.native_frame, payload.native_fetch_count = n.master, n.frame, n.fetches
  local source = payload.closing and state.nes_first_fetch or save.alignment
  for _,key in ipairs({"prg_offset","content_offset","opcode","fetch_tick","fetch_master_tick"}) do
    payload[key] = source[key]
  end
  for _,key in ipairs({"content_sha256","runtime_components_sha256","save_sha256"}) do
    payload[key] = save.alignment[key]
  end
  payload.save_bytes = save.bytes
end
return M
