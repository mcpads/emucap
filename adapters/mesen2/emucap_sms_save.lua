local M = {fence="sms_save_instruction_fence"}
M.revisions = {
  ["4b4c083b3d9c37e2bf01b12e3bfd9969718fedcd30c6d0406b115082d72a96f7"] = "4ab936d95af569b539c4096675775b6df7231e6efbce2093ab48487dc4db8fc2",
  ["67996ebfe1f56f2a7037303d4d7f3138cf4758dff17e027ed991c6670d573563"] = "ec5e3a6e426e383997809f8aa7cdb81fd11522f73ae7622b03c60e1389eed71d",
}
M.contract = {clock="mesen_main_cycle", digest="d9600417397610712283634e68ca3719e6508faadb307c335ad54906075c89b7", payload_fields={
  {path="ordinal",kind="integer",min=0,max=9007199254740991},
  {path="epoch",kind="integer",min=0,max=9007199254740991},
  {path="native_count",kind="integer",min=0,max=9007199254740991},
  {path="primary_reads",kind="integer",min=0,max=9007199254740991},
  {path="pending_m1",kind="boolean"},
  {path="pending_pc",kind="integer",min=0,max=65535},
  {path="pending_tick",kind="integer",min=0,max=9007199254740991},
  {path="first_fetch_tick",kind="integer",min=0,max=9007199254740991},
  {path="content_offset",kind="integer",min=0,max=67109375},
  {path="opcode",kind="integer",min=0,max=255},
  {path="content_sha256",kind="sha256"},
  {path="save_sha256",kind="sha256"},
  {path="save_bytes",kind="integer",min=0,max=9007199254740991},
  {path="closing",kind="boolean"}
}}
local hash = require("emucap_front_auth").sha256_hex
local registers = require("emucap_dispatch").register_profiles.gamegear
function M.position(api)
  local c = api.getControlState(api.cpuType.sms)
  return {tick=api.getCpuCycleCount(api.cpuType.sms), epoch=api.getProcessorClockEpoch(),
    frame=api.getState().frameCount, pre=c.smsBeforeOpcode, reads=c.smsPrimaryOpcodeReads,
    count=c.instructionBoundaries}
end
function M.bind(api, identity, save)
  local a = save.alignment.saved_z80
  local info = api.getRomInfo()
  assert(info.path:lower():match("%."..a.model.."$") and (a.model=="gg" or a.model=="sms")
    and api.getControlState(api.cpuType.sms).smsRepeatableStart and a.repeatable_start
    and a.bios_sha256==hash("") and save.sha256==a.save_sha256 and save.bytes==a.save_bytes
    and info.fileSha1Hash:lower()==identity.sha1 and identity.sha256==a.content_sha256 and identity.bytes==a.cartridge_bytes,
    "saved Z80 model, profile, cartridge or state identity differs")
  local f=assert(io.open(info.path,"rb"))
  local bytes=f:read(identity.bytes+1); f:close()
  assert(bytes and #bytes==identity.bytes and hash(bytes)==identity.sha256 and bytes:byte(a.content_offset+1)==a.opcode,
    "saved Z80 cartridge bytes differ")
  assert(api.getControllerPolls(0,0).replay_remaining==0,"controller replay already active")
end
function M.first(api,a,restored)
  local n=M.position(api)
  local r=api.getCpuState(api.cpuType.sms)
  local loc=api.convertAddress(r.pc,api.memType.smsMemory,api.cpuType.sms)
  assert(r.pc==a.pc and n.tick==a.clock_tick and n.frame==a.native_frame and n.pre and n.epoch==restored.epoch and n.reads==restored.reads
    and loc and loc.memType==api.memType.smsPrgRom and loc.address==a.prg_offset
    and api.read(r.pc,api.memType.smsMemory)==a.opcode, "restored Z80 dispatch or bank differs")
  local first={ordinal=0,epoch=n.epoch,pc=r.pc,opcode_prefix=a.opcode}
  for _,kind in ipairs({"u8","u16","bool"}) do
    for key in registers[kind]:gmatch("%S+") do
      local name=key:gsub("%u",function(c)return "_"..c:lower() end)
      assert(r[key]~=nil and r[key]==a.registers[name],"restored Z80 register differs: "..name)
      first[name]=r[key]
    end
  end
  return first,n
end
function M.verify_fetch(api,state,address,byte,width)
  local a=state.save_start.alignment.saved_z80
  local n=M.position(api)
  local loc=api.convertAddress(address,api.memType.smsMemory,api.cpuType.sms)
  assert(width==1 and address==a.pc and byte==a.opcode and loc and loc.memType==api.memType.smsPrgRom
    and loc.address==a.prg_offset and n.epoch==state.dispatch_epoch and n.reads==state.sms_open_reads
    and n.count==state.dispatch_base+1 and n.tick==a.clock_tick+4
    and api.getCpuState(api.cpuType.sms).r==((a.registers.r&0x80)|((a.registers.r+1)&0x7f)), "first serviced Z80 M1 differs")
  state.sms_fetch_tick=n.tick
end
function M.fence_fields(api,state,payload,tick)
  local a=state.save_start.alignment.saved_z80
  local n=M.position(api)
  if not payload.closing then state.sms_open_reads=n.reads end
  local pending=payload.ordinal-(n.reads-state.sms_open_reads)
  assert(n.tick==tick and n.epoch==payload.epoch and (pending==0 or payload.closing and pending==1)
    and (not payload.closing or state.sms_fetch_tick), "Z80 M1 return count or first fetch differs")
  payload.primary_reads=n.reads
  payload.pending_m1=pending==1
  payload.pending_pc=pending==1 and state.sms_last_pc or 0
  payload.pending_tick=pending==1 and state.sms_last_tick or 0
  payload.first_fetch_tick=state.sms_fetch_tick or a.clock_tick+4
  payload.content_offset=a.content_offset
  payload.opcode=a.opcode
  payload.content_sha256=a.content_sha256
  payload.save_sha256=a.save_sha256
  payload.save_bytes=a.save_bytes
end
return M
